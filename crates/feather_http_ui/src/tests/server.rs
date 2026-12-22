//! Small servers on threads of their own.

use parking_lot::Mutex;
use std::{
    io::{Read as _, Write as _},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio_tungstenite::tungstenite;

pub enum Reply {
    /// Sent at once, then the connection is closed.
    Bytes(Vec<u8>),
    /// Waits for the client to give up.
    Silence,
}

pub struct Server {
    address: SocketAddr,
    /// The head of each request.
    received: Arc<Mutex<Vec<String>>>,
    given_up: Arc<AtomicUsize>,
}

impl Server {
    pub fn start(handler: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let received: Arc<Mutex<Vec<String>>> = Arc::default();
        let given_up: Arc<AtomicUsize> = Arc::default();
        let handler = Arc::new(handler);
        // It ends with the process of the tests.
        std::thread::spawn({
            let received = received.clone();
            let given_up = given_up.clone();
            move || {
                for stream in listener.incoming().flatten() {
                    let received = received.clone();
                    let given_up = given_up.clone();
                    let handler = handler.clone();
                    std::thread::spawn(move || {
                        serve(stream, &received, &given_up, handler.as_ref())
                    });
                }
            }
        });
        Self {
            address,
            received,
            given_up,
        }
    }

    pub fn host(&self) -> String {
        self.address.to_string()
    }

    pub fn received(&self) -> Vec<String> {
        self.received.lock().clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.received()
            .iter()
            .map(|head| head.split(' ').nth(1).unwrap_or_default().to_string())
            .collect()
    }

    pub fn given_up(&self) -> usize {
        self.given_up.load(Ordering::SeqCst)
    }
}

fn serve(
    mut stream: TcpStream,
    received: &Mutex<Vec<String>>,
    given_up: &AtomicUsize,
    handler: &(dyn Fn(&str) -> Reply + Send + Sync),
) {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8(head).unwrap();
    let reply = handler(&head);
    received.lock().push(head);
    match reply {
        Reply::Bytes(bytes) => {
            // The client can be gone already.
            stream.write_all(&bytes).ok();
        }
        Reply::Silence => {
            if !matches!(stream.read(&mut byte), Ok(count) if count > 0) {
                given_up.fetch_add(1, Ordering::SeqCst);
            }
        }
    }
}

pub fn reply(status: &str, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// Answers each text of a WebSocket with `echo: ` in front of it. Returns its address.
pub fn start_echo_socket() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut socket = tungstenite::accept(stream).unwrap();
                // The error is the end of the connection.
                while let Ok(message) = socket.read() {
                    if let tungstenite::Message::Text(text) = message {
                        let answer = tungstenite::Message::text(format!("echo: {text}"));
                        if socket.send(answer).is_err() {
                            break;
                        }
                    }
                }
            });
        }
    });
    address.to_string()
}
