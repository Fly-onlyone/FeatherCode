use std::sync::Arc;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// A server that notes each request and gives the same answer until a test changes it.
pub(crate) struct Server {
    address: String,
    state: Arc<Mutex<State>>,
    task: tokio::task::JoinHandle<()>,
}

#[derive(Default)]
struct State {
    received: Vec<String>,
    answer: Vec<u8>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Server {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let state = Arc::new(Mutex::new(State::default()));
        let task = tokio::spawn({
            let state = state.clone();
            async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(answer(stream, state.clone()));
                }
            }
        });
        let server = Self {
            address,
            state,
            task,
        };
        server.reply_with("text/plain", "");
        server
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    pub fn reply_with(&self, content_type: &str, body: impl AsRef<[u8]>) {
        self.reply(&format!("Content-Type: {content_type}\r\n"), body);
    }

    /// `headers` are complete lines.
    pub fn reply(&self, headers: &str, body: impl AsRef<[u8]>) {
        let body = body.as_ref();
        let mut answer = format!(
            "HTTP/1.1 201 Created\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        answer.extend(body);
        self.state.lock().answer = answer;
    }

    /// Each request as it came, with its body.
    pub fn received(&self) -> Vec<String> {
        self.state.lock().received.clone()
    }

    pub fn paths(&self) -> Vec<String> {
        self.received()
            .iter()
            .map(|request| request.split(' ').nth(1).unwrap().to_string())
            .collect()
    }
}

async fn answer(mut stream: TcpStream, state: Arc<Mutex<State>>) {
    let mut request = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        let count = stream.read(&mut buffer).await.unwrap_or(0);
        if count == 0 {
            return;
        }
        request.extend(&buffer[..count]);
        let text = String::from_utf8_lossy(&request);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().unwrap())
                })
                .unwrap_or(0);
            if body.len() >= length {
                break;
            }
        }
    }
    let answer = {
        let mut state = state.lock();
        state
            .received
            .push(String::from_utf8_lossy(&request).into_owned());
        state.answer.clone()
    };
    // The client may be gone already.
    if stream.write_all(&answer).await.is_ok() {
        stream.shutdown().await.ok();
    }
}
