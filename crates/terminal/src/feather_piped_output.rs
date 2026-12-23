//! Feather: a task that writes into a pipe and not into a pseudoterminal, so that its output can be
//! read on the way to the terminal. The test runner needs it: a pseudoterminal gives a screen, on
//! which long lines are cut and old ones are gone.

use crate::{
    PtyEvent, SubprocessHandle, TaskState, TaskStatus, Terminal, TerminalBackendEvent,
    TerminalBuilder, TerminalMode, TerminalModeKind,
    alacritty::{AlacrittyTermLock, OutputParser, RegexSearches},
    convert_lf_to_crlf,
};
use anyhow::{Context as _, Result};
use collections::HashMap;
use gpui::{Context, Task};
use std::{
    io::{ErrorKind, PipeReader, Read as _},
    path::PathBuf,
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use task::SpawnInTerminal;

/// Pauses between two looks into a pipe that holds nothing. The short one keeps a program that writes
/// much from waiting for the pipe to be emptied, which takes little on Windows.
const SHORTEST_PAUSE: Duration = Duration::from_millis(1);
const LONGEST_PAUSE: Duration = Duration::from_millis(20);
/// A process that the program left running holds the pipe for as long as it lives. After the end of
/// the program, the run ends when nothing has come for the first time, and at the latest after the
/// second one.
const QUIET_AFTER_EXIT: Duration = Duration::from_millis(200);
const LONGEST_AFTER_EXIT: Duration = Duration::from_secs(2);

/// Gets the output as it comes and gives what the terminal shows of it. It is called once more, with
/// nothing, when the output has ended.
pub type OutputFilter = Box<dyn FnMut(&[u8]) -> Vec<u8> + Send>;

impl TerminalMode {
    /// A task like that of [`TerminalMode::task`], without input. Its standard output and its error
    /// output go through `filter` in the order in which the program wrote them.
    pub fn filtered_task(spawned_task: SpawnInTerminal, filter: OutputFilter) -> Self {
        let (completion_tx, completion_rx) = async_channel::bounded(1);
        Self(TerminalModeKind::Task {
            state: TaskState {
                status: TaskStatus::Running,
                completion_rx,
                spawned_task,
            },
            completion_tx,
            output_filter: Some(filter),
        })
    }
}

impl TerminalBuilder {
    /// Makes the paths in the output of a display-only terminal links, as in every other one.
    pub fn with_path_links(mut self, regexes: Vec<String>, timeout: Duration) -> Self {
        self.terminal.hyperlink_regex_searches = RegexSearches::new(&regexes, timeout);
        self.terminal.template.path_hyperlink_regexes = regexes;
        self.terminal.template.path_hyperlink_timeout = timeout;
        self
    }
}

impl Terminal {
    /// Shows other output in a display-only terminal. Relative paths in it start at `directory`.
    pub fn show_output(
        &mut self,
        output: &[u8],
        directory: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        self.replace_display_output(output, cx)?;
        self.output_directory = directory;
        self.reset_cwd_history();
        Ok(())
    }
}

/// Starts the program with one pipe for both kinds of output, which keeps their order.
pub(crate) fn spawn_filtered(
    program: &str,
    arguments: &[String],
    environment: &HashMap<String, String>,
    working_directory: Option<PathBuf>,
    mut filter: OutputFilter,
    term: Arc<AlacrittyTermLock>,
    events_tx: futures::channel::mpsc::UnboundedSender<PtyEvent>,
) -> Result<SubprocessHandle> {
    let mut command = util::command::new_std_command(program);
    command.args(arguments);
    command.envs(environment);
    if let Some(directory) = &working_directory {
        command.current_dir(directory);
    }
    let (mut reader, writer) = std::io::pipe().context("no pipe for the output")?;
    #[cfg(unix)]
    do_not_wait(&reader)?;
    let error_writer = writer.try_clone().context("no pipe for the output")?;
    let child = util::process::Child::spawn(
        command,
        Stdio::null(),
        Stdio::from(writer),
        Stdio::from(error_writer),
    )?;
    let child = Arc::new(parking_lot::Mutex::new(Some(child)));

    // A thread of its own, which looks into the pipe and never waits in a read: a process that
    // outlives the program would keep it there for ever.
    std::thread::Builder::new()
        .name("test-output".to_string())
        .spawn({
            let child = child.clone();
            move || {
                let mut processor = OutputParser::new();
                let mut previous_byte_was_cr = false;
                let mut show = |output: Vec<u8>| {
                    if output.is_empty() {
                        return;
                    }
                    let converted = convert_lf_to_crlf(&output, &mut previous_byte_was_cr);
                    processor.advance(&mut term.lock(), &converted);
                    events_tx
                        .unbounded_send(PtyEvent::Event(TerminalBackendEvent::Wakeup, 0))
                        .ok();
                };
                let mut buffer = [0u8; 8192];
                let mut pause = SHORTEST_PAUSE;
                let mut is_open = true;
                // How the program ended, and when that was seen.
                let mut exit: Option<(Option<ExitStatus>, Instant)> = None;
                let mut last_output = Instant::now();
                loop {
                    if exit.is_none()
                        && let Some(status) = exit_status(&child)
                    {
                        last_output = Instant::now();
                        exit = Some((status, last_output));
                    }
                    let mut count = 0;
                    if is_open {
                        match read_available(&mut reader, &mut buffer) {
                            Ok(Some(0)) => is_open = false,
                            Ok(read) => count = read.unwrap_or_default(),
                            Err(error) if error.kind() == ErrorKind::Interrupted => {}
                            Err(error) => {
                                log::warn!("failed to read the output of a task: {error}");
                                is_open = false;
                            }
                        }
                    }
                    if count > 0 {
                        show(filter(buffer.get(..count).unwrap_or_default()));
                        last_output = Instant::now();
                        pause = SHORTEST_PAUSE;
                    }
                    if let Some((_, ended_at)) = exit
                        && (!is_open
                            || ended_at.elapsed() >= LONGEST_AFTER_EXIT
                            || count == 0 && last_output.elapsed() >= QUIET_AFTER_EXIT)
                    {
                        break;
                    }
                    if count == 0 {
                        std::thread::sleep(pause);
                        pause = (pause * 2).min(LONGEST_PAUSE);
                    }
                }
                show(filter(&[]));
                let event = match exit.and_then(|(status, _)| status) {
                    Some(status) => TerminalBackendEvent::ChildExit(status),
                    None => TerminalBackendEvent::Exit,
                };
                // Dropping it ends what the program left running, as closing its tab does.
                child.lock().take();
                events_tx.unbounded_send(PtyEvent::Event(event, 0)).ok();
            }
        })
        .context("no thread for the output")?;

    Ok(SubprocessHandle {
        child,
        _reader: Task::ready(()),
    })
}

/// `None` while the program runs, and `Some(None)` when nobody can tell how it ended.
fn exit_status(
    child: &parking_lot::Mutex<Option<util::process::Child>>,
) -> Option<Option<ExitStatus>> {
    let mut child = child.lock();
    let Some(child) = child.as_mut() else {
        return Some(None);
    };
    match child.try_status() {
        Ok(status) => status.map(Some),
        Err(error) => {
            log::warn!("failed to get the exit status of a task: {error}");
            Some(None)
        }
    }
}

/// Reads what the pipe holds now. `None` when that is nothing and more can come, and no bytes when
/// nobody can write into it anymore.
#[cfg(windows)]
fn read_available(reader: &mut PipeReader, buffer: &mut [u8]) -> std::io::Result<Option<usize>> {
    use std::os::windows::io::AsRawHandle as _;
    use windows::Win32::{
        Foundation::{ERROR_BROKEN_PIPE, HANDLE},
        System::Pipes::PeekNamedPipe,
    };

    let mut available = 0;
    // SAFETY: the handle is that of `reader`, which lives through the call, and only `available`
    // is written.
    let looked = unsafe {
        PeekNamedPipe(
            HANDLE(reader.as_raw_handle()),
            None,
            0,
            None,
            Some(&mut available),
            None,
        )
    };
    match looked {
        Ok(()) if available == 0 => Ok(None),
        Ok(()) => reader.read(buffer).map(Some),
        Err(error) if error.code() == ERROR_BROKEN_PIPE.to_hresult() => Ok(Some(0)),
        Err(error) => Err(error.into()),
    }
}

#[cfg(unix)]
fn read_available(reader: &mut PipeReader, buffer: &mut [u8]) -> std::io::Result<Option<usize>> {
    match reader.read(buffer) {
        Ok(count) => Ok(Some(count)),
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(unix)]
fn do_not_wait(reader: &PipeReader) -> Result<()> {
    use std::os::fd::AsRawFd as _;

    let descriptor = reader.as_raw_fd();
    // SAFETY: the descriptor is that of `reader`, and these commands take and give only numbers.
    let result = unsafe {
        let flags = libc::fcntl(descriptor, libc::F_GETFL);
        libc::fcntl(descriptor, libc::F_SETFL, flags | libc::O_NONBLOCK)
    };
    anyhow::ensure!(result != -1, "the pipe for the output cannot be set up");
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::terminal_settings::{AlternateScroll, CursorShape};
    use gpui::{AppContext as _, TestAppContext};
    use task::Shell;
    use util::paths::PathStyle;

    #[gpui::test]
    async fn a_run_ends_although_a_program_that_it_left_holds_the_output(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        // The second `ping` writes on for a minute into the same pipe, after `cmd` has ended.
        let shell = Shell::WithArguments {
            program: "cmd.exe".to_string(),
            args: vec![
                "/C".to_string(),
                "start /B ping -n 60 127.0.0.1 & echo left behind".to_string(),
            ],
            title_override: None,
        };
        let mode = TerminalMode::filtered_task(
            SpawnInTerminal::default(),
            Box::new(|output| output.to_vec()),
        );
        let started_at = Instant::now();
        let builder = cx
            .update(|cx| {
                TerminalBuilder::new(
                    None,
                    mode,
                    shell,
                    HashMap::default(),
                    CursorShape::default(),
                    AlternateScroll::On,
                    None,
                    Vec::new(),
                    Duration::ZERO,
                    false,
                    0,
                    cx,
                    Vec::new(),
                    PathStyle::local(),
                )
            })
            .await;
        let builder = match builder {
            Ok(builder) => builder,
            Err(error) => panic!("the program did not start: {error:#}"),
        };
        let terminal = cx.new(|cx| builder.subscribe(cx));

        let exit = terminal.read_with(cx, |terminal, cx| terminal.wait_for_completed_task(cx));
        assert_eq!(exit.await.and_then(|status| status.code()), Some(0));
        assert!(started_at.elapsed() < Duration::from_secs(30));
        let content = terminal.update(cx, |terminal, _| terminal.get_content());
        assert!(content.contains("left behind"), "{content}");
    }
}
