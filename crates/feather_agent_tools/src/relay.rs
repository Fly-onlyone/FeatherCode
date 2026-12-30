//! `feathercode --agent-tools`: passes what an agent writes on to the running Feather, and back.
//!
//! It never outlives Feather. A relay that still ran would lock the program file, and Feather could
//! not be updated.

use anyhow::{Context as _, Result};
use std::{
    env,
    ffi::OsStr,
    io::{self, Read, Write},
    path::Path,
    process,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub(crate) const RELAY_ARGUMENT: &str = "--agent-tools";
pub(crate) const SOCKET_VARIABLE: &str = "FEATHER_AGENT_TOOLS_SOCKET";
pub(crate) const TOKEN_VARIABLE: &str = "FEATHER_AGENT_TOOLS_TOKEN";

/// How long the rest may take when one side has ended: answers that are on their way, or a client
/// that reads slowly.
const TIME_FOR_THE_REST: Duration = Duration::from_millis(500);

/// Runs the relay when the program was started as one. `false` otherwise.
pub fn run_if_invoked() -> bool {
    if env::args_os().nth(1).as_deref() != Some(OsStr::new(RELAY_ARGUMENT)) {
        return false;
    }
    let result = run();
    if let Err(error) = &result {
        // Without a reader for this either, nobody is left to tell.
        writeln!(io::stderr(), "{error}").ok();
    }
    // The thread that reads the input can still wait for more, so the program does not count on
    // coming to its end by itself.
    process::exit(if result.is_ok() { 0 } else { 1 })
}

fn run() -> Result<()> {
    let (Some(socket), Ok(token)) = (env::var_os(SOCKET_VARIABLE), env::var(TOKEN_VARIABLE)) else {
        anyhow::bail!("Only an agent that Feather started in a terminal can use its code tools.");
    };
    let (from_feather, mut to_feather) = connect(Path::new(&socket))
        .context("The code tools are not available, because this Feather is no longer running.")?;
    to_feather
        .write_all(format!("{token}\n").as_bytes())
        .context("Feather closed the connection to its code tools.")?;
    relay(io::stdin(), io::stdout(), from_feather, to_feather)
        .context("The connection to the code tools of Feather could not start.")
}

#[cfg(target_os = "windows")]
fn connect(socket: &Path) -> io::Result<(net::OwnedReadHalf, net::OwnedWriteHalf)> {
    Ok(net::UnixStream::connect(socket)?.into_split())
}

#[cfg(not(target_os = "windows"))]
fn connect(socket: &Path) -> io::Result<(net::UnixStream, net::UnixStream)> {
    let stream = net::UnixStream::connect(socket)?;
    Ok((stream.try_clone()?, stream))
}

#[derive(Debug, PartialEq, Eq)]
enum Ended {
    Input,
    Socket,
    /// Everything from the socket is written, or nobody reads it.
    Output,
}

/// Returns when the socket has closed or the client has gone, also while a thread still waits for
/// input. Only a thread that cannot start is an error: that one side ends is how each relay ends.
fn relay(
    input: impl Read + Send + 'static,
    mut output: impl Write + Send + 'static,
    from_feather: impl Read + Send + 'static,
    mut to_feather: impl Write + Send + 'static,
) -> io::Result<()> {
    let (ended, ends) = mpsc::channel();
    // Written by a thread of its own, so that a client that has stopped reading cannot hide that
    // the socket has closed.
    let (answers, answers_to_write) = mpsc::channel::<Vec<u8>>();

    thread::Builder::new().name("input".into()).spawn({
        let ended = ended.clone();
        move || {
            copy(input, |bytes| {
                to_feather.write_all(bytes)?;
                to_feather.flush()
            })
            .ok();
            ended.send(Ended::Input).ok();
        }
    })?;
    thread::Builder::new().name("socket".into()).spawn({
        let ended = ended.clone();
        move || {
            copy(from_feather, |bytes| {
                answers
                    .send(bytes.to_vec())
                    .map_err(|_| io::ErrorKind::BrokenPipe.into())
            })
            .ok();
            ended.send(Ended::Socket).ok();
        }
    })?;
    thread::Builder::new()
        .name("output".into())
        .spawn(move || {
            for bytes in answers_to_write {
                if output
                    .write_all(&bytes)
                    .and_then(|_| output.flush())
                    .is_err()
                {
                    break;
                }
            }
            ended.send(Ended::Output).ok();
        })?;

    if ends.recv() == Ok(Ended::Output) {
        return Ok(());
    }
    let deadline = Instant::now() + TIME_FOR_THE_REST;
    while let Ok(end) = ends.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        if end == Ended::Output {
            break;
        }
    }
    Ok(())
}

fn copy(mut from: impl Read, mut pass_on: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    loop {
        match from.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(length) => pass_on(buffer.get(..length).unwrap_or_default())?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives what it is sent, and ends when the sender is gone.
    struct Pipe {
        chunks: mpsc::Receiver<Vec<u8>>,
    }

    impl Read for Pipe {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let Ok(chunk) = self.chunks.recv() else {
                return Ok(0);
            };
            buffer[..chunk.len()].copy_from_slice(&chunk);
            Ok(chunk.len())
        }
    }

    /// Passes on each flushed piece.
    struct Sink {
        unflushed: Vec<u8>,
        flushed: mpsc::Sender<Vec<u8>>,
    }

    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.unflushed.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.flushed
                .send(std::mem::take(&mut self.unflushed))
                .map_err(|_| io::ErrorKind::BrokenPipe.into())
        }
    }

    /// A client that never reads.
    struct Stuck;

    impl Write for Stuck {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            loop {
                thread::park();
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn pipe() -> (mpsc::Sender<Vec<u8>>, Pipe) {
        let (sender, chunks) = mpsc::channel();
        (sender, Pipe { chunks })
    }

    fn sink() -> (Sink, mpsc::Receiver<Vec<u8>>) {
        let (flushed, pieces) = mpsc::channel();
        let sink = Sink {
            unflushed: Vec::new(),
            flushed,
        };
        (sink, pieces)
    }

    const LONG: Duration = Duration::from_secs(10);

    /// Tells when the relay has returned.
    fn start(
        input: impl Read + Send + 'static,
        output: impl Write + Send + 'static,
        from_feather: impl Read + Send + 'static,
        to_feather: impl Write + Send + 'static,
    ) -> mpsc::Receiver<()> {
        let (returned, has_returned) = mpsc::channel();
        thread::spawn(move || {
            relay(input, output, from_feather, to_feather).unwrap();
            returned.send(()).ok();
        });
        has_returned
    }

    #[test]
    fn copies_both_ways_and_flushes_each_piece() {
        let (write_input, input) = pipe();
        let (output, read_output) = sink();
        let (write_socket, from_feather) = pipe();
        let (to_feather, read_socket) = sink();
        let _has_returned = start(input, output, from_feather, to_feather);

        write_input.send(b"question\n".to_vec()).unwrap();
        assert_eq!(read_socket.recv_timeout(LONG).unwrap(), b"question\n");
        write_socket.send(b"answer\n".to_vec()).unwrap();
        assert_eq!(read_output.recv_timeout(LONG).unwrap(), b"answer\n");
        write_input.send(b"another\n".to_vec()).unwrap();
        assert_eq!(read_socket.recv_timeout(LONG).unwrap(), b"another\n");
    }

    #[test]
    fn ends_when_the_socket_closes_while_the_input_stays_open() {
        let (_write_input, input) = pipe();
        let (output, read_output) = sink();
        let (write_socket, from_feather) = pipe();
        let (to_feather, _read_socket) = sink();
        let has_returned = start(input, output, from_feather, to_feather);

        write_socket.send(b"last answer\n".to_vec()).unwrap();
        drop(write_socket);
        has_returned.recv_timeout(LONG).unwrap();
        assert_eq!(read_output.recv_timeout(LONG).unwrap(), b"last answer\n");
    }

    #[test]
    fn ends_when_the_socket_closes_while_the_client_does_not_read() {
        let (_write_input, input) = pipe();
        let (write_socket, from_feather) = pipe();
        let (to_feather, _read_socket) = sink();
        let has_returned = start(input, Stuck, from_feather, to_feather);

        write_socket.send(b"answer\n".to_vec()).unwrap();
        drop(write_socket);
        has_returned.recv_timeout(LONG).unwrap();
    }

    #[test]
    fn answers_over_a_real_socket_while_it_waits_for_input() {
        let folder = tempfile::tempdir().unwrap();
        let socket = folder.path().join("s");
        let listener = net::UnixListener::bind(&socket).unwrap();
        let (from_feather, to_feather) = connect(&socket).unwrap();
        let (mut feather, _) = listener.accept().unwrap();

        let (write_input, input) = pipe();
        let (output, read_output) = sink();
        let has_returned = start(input, output, from_feather, to_feather);

        // The relay already waits for an answer when it writes the question.
        feather.write_all(b"first\n").unwrap();
        assert_eq!(read_output.recv_timeout(LONG).unwrap(), b"first\n");
        write_input.send(b"question\n".to_vec()).unwrap();
        let mut question = [0; 9];
        feather.read_exact(&mut question).unwrap();
        assert_eq!(&question, b"question\n");

        drop(feather);
        has_returned.recv_timeout(LONG).unwrap();
    }

    #[test]
    fn waits_a_moment_for_answers_when_the_input_ends() {
        let (write_input, input) = pipe();
        let (output, read_output) = sink();
        let (write_socket, from_feather) = pipe();
        let (to_feather, read_socket) = sink();
        let has_returned = start(input, output, from_feather, to_feather);

        write_input.send(b"question\n".to_vec()).unwrap();
        drop(write_input);
        assert_eq!(read_socket.recv_timeout(LONG).unwrap(), b"question\n");
        write_socket.send(b"answer\n".to_vec()).unwrap();
        assert_eq!(read_output.recv_timeout(LONG).unwrap(), b"answer\n");
        // Feather keeps the socket open, and the relay ends all the same.
        has_returned.recv_timeout(LONG).unwrap();
    }
}
