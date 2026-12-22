//! Carries what the engine reports and asks from Tokio to the window.

use async_trait::async_trait;
use bytes::Bytes;
use feather_http::{
    DeviceCode, HttpError, HttpFile, Interaction, Place, RequestResult, Response, RunEvent,
    ScriptReport, StreamHandle, StreamMessage, parse,
};
use futures::channel::{mpsc, oneshot};
use http::{HeaderMap, StatusCode};
use parking_lot::Mutex;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

/// How much of a response that is still arriving is shown.
pub const PREVIEW_LIMIT: u64 = 256 * 1024;

pub struct StartedRequest {
    pub file: PathBuf,
    pub name: String,
    pub index: usize,
    pub iteration: usize,
    pub method: String,
    /// As it is written.
    pub address: String,
    /// Grows with the bytes of the body.
    pub received: Arc<AtomicU64>,
}

pub struct FinishedRequest {
    pub response: Result<Arc<Response>, RequestFailure>,
    pub scripts: ScriptReport,
    pub notes: Vec<String>,
    pub history_file: Option<PathBuf>,
    pub output_file: Option<PathBuf>,
    pub has_failed: bool,
}

pub struct RequestFailure {
    pub message: String,
    /// The first variable without a value.
    pub place: Option<Place>,
}

impl RequestFailure {
    pub fn new(error: &HttpError) -> Self {
        Self {
            message: error.to_string(),
            place: match error {
                HttpError::Variables(problems) => {
                    problems.first().map(|problem| problem.place.clone())
                }
                _ => None,
            },
        }
    }
}

pub enum RequestEvent {
    Started(StartedRequest),
    Head {
        status: StatusCode,
        headers: HeaderMap,
    },
    Preview(Bytes),
    Opened(StreamHandle),
    Message(StreamMessage),
    DeviceCode(DeviceCode),
    Finished(Box<FinishedRequest>),
}

/// The request waits until the user has answered.
pub enum Question {
    AllowWrite(PathBuf, oneshot::Sender<bool>),
    OpenBrowser(String, oneshot::Sender<Result<(), String>>),
    Passphrase(PathBuf, oneshot::Sender<Option<String>>),
}

pub enum EngineMessage {
    Event(RequestEvent),
    Question(Question),
}

pub struct WindowInteraction {
    messages: mpsc::UnboundedSender<EngineMessage>,
    file: PathBuf,
    parsed: Arc<HttpFile>,
    received: Mutex<Arc<AtomicU64>>,
}

impl WindowInteraction {
    pub fn new(
        file: PathBuf,
        parsed: Arc<HttpFile>,
    ) -> (Self, mpsc::UnboundedReceiver<EngineMessage>) {
        let (messages, receiver) = mpsc::unbounded();
        let interaction = Self {
            messages,
            file,
            parsed,
            received: Mutex::default(),
        };
        (interaction, receiver)
    }

    fn send(&self, message: EngineMessage) {
        if self.messages.unbounded_send(message).is_err() {
            log::debug!("the window that sent a request is gone");
        }
    }

    fn describe(&self, file: &Path, index: usize) -> (String, String) {
        let describe = |parsed: &HttpFile| {
            parsed.requests.get(index).map(|request| {
                (
                    request.method_name().to_string(),
                    request.target.as_str().to_string(),
                )
            })
        };
        let described = if file == self.file {
            describe(&self.parsed)
        } else {
            // The engine has read the same file a moment ago.
            std::fs::read_to_string(file)
                .ok()
                .and_then(|text| describe(&parse(&text)))
        };
        described.unwrap_or_default()
    }
}

#[async_trait]
impl Interaction for WindowInteraction {
    async fn allow_write(&self, path: &Path) -> bool {
        let (answer, receiver) = oneshot::channel();
        self.send(EngineMessage::Question(Question::AllowWrite(
            path.to_path_buf(),
            answer,
        )));
        receiver.await.unwrap_or(false)
    }

    async fn open_browser(&self, url: &str) -> Result<(), String> {
        let (answer, receiver) = oneshot::channel();
        self.send(EngineMessage::Question(Question::OpenBrowser(
            url.to_string(),
            answer,
        )));
        receiver
            .await
            .unwrap_or_else(|_| Err("the window is closed".to_string()))
    }

    async fn show_device_code(&self, code: &DeviceCode) {
        self.send(EngineMessage::Event(RequestEvent::DeviceCode(code.clone())));
    }

    async fn certificate_passphrase(&self, certificate: &Path) -> Option<String> {
        let (answer, receiver) = oneshot::channel();
        self.send(EngineMessage::Question(Question::Passphrase(
            certificate.to_path_buf(),
            answer,
        )));
        receiver.await.ok().flatten()
    }

    fn event(&self, event: RunEvent<'_>) {
        let event = match event {
            RunEvent::Started {
                file,
                name,
                index,
                iteration,
            } => {
                let received = Arc::<AtomicU64>::default();
                *self.received.lock() = received.clone();
                let (method, address) = self.describe(file, index);
                RequestEvent::Started(StartedRequest {
                    file: file.to_path_buf(),
                    name: name.to_string(),
                    index,
                    iteration,
                    method,
                    address,
                    received,
                })
            }
            RunEvent::Head { status, headers } => RequestEvent::Head { status, headers },
            RunEvent::Chunk(chunk) => {
                let length = chunk.len() as u64;
                let before = self.received.lock().fetch_add(length, Ordering::Relaxed);
                // The rest is only counted, so that a fast server can't flood the window.
                let Some(room) = PREVIEW_LIMIT.checked_sub(before).filter(|room| *room > 0) else {
                    return;
                };
                let end = usize::try_from(room.min(length)).unwrap_or(chunk.len());
                RequestEvent::Preview(chunk.slice(..end))
            }
            RunEvent::Opened(handle) => RequestEvent::Opened(handle),
            RunEvent::Message(message) => RequestEvent::Message(message),
            RunEvent::Finished(result) => {
                RequestEvent::Finished(Box::new(FinishedRequest::new(result)))
            }
        };
        self.send(EngineMessage::Event(event));
    }
}

impl FinishedRequest {
    fn new(result: &RequestResult) -> Self {
        Self {
            has_failed: result.has_failed(),
            response: match &result.response {
                Ok(response) => Ok(response.clone()),
                Err(error) => Err(RequestFailure::new(error)),
            },
            scripts: result.scripts.clone(),
            notes: result.notes.clone(),
            history_file: result.history_file.clone(),
            output_file: result.output_file.clone(),
        }
    }
}
