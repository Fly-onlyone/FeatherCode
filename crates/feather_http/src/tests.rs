mod grpc;
mod parsing;
mod sending;
mod server;
mod sessions;
mod sign_in;
mod streams;
mod tls;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use parking_lot::Mutex;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject as _;
use tempfile::TempDir;

use crate::{
    ClientSettings, DeviceCode, HttpError, HttpSession, Interaction, ProxyChoice, RequestResult,
    Response, RootCertificates, RunEvent, RunReport, RunRequest, ScriptEngine, Selection,
    StreamContent, StreamDirection, StreamHandle, StreamMessage,
};

pub(crate) fn authority() -> Vec<u8> {
    CertificateDer::from_pem_slice(include_bytes!("../test_data/ca.pem"))
        .unwrap()
        .to_vec()
}

pub(crate) fn settings() -> ClientSettings {
    ClientSettings {
        user_agent: "test".to_string(),
        proxy: ProxyChoice::Direct,
        root_certificates: RootCertificates::Only(vec![authority()]),
        ..ClientSettings::default()
    }
}

/// A project in a temporary folder with a session.
pub(crate) struct Project {
    pub directory: TempDir,
    pub session: HttpSession,
    pub environment: Option<String>,
}

impl Project {
    pub fn new() -> Self {
        Self::with(settings(), None)
    }

    pub fn with(settings: ClientSettings, engine: Option<Arc<dyn ScriptEngine>>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let session = HttpSession::new(directory.path().join("project"), settings, engine);
        std::fs::create_dir(directory.path().join("project")).unwrap();
        Self {
            directory,
            session,
            environment: None,
        }
    }

    pub fn root(&self) -> PathBuf {
        self.directory.path().join("project")
    }

    pub fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    pub fn private_environment(&mut self, content: &str) {
        self.write("http-client.private.env.json", content);
        self.environment = Some("dev".to_string());
    }

    pub fn request(&self, name: &str) -> RunRequest {
        let mut request = RunRequest::new(self.root().join(name), Selection::All, true);
        request.environment = self.environment.clone();
        request
    }

    pub async fn run_with(
        &self,
        text: &str,
        interaction: &dyn Interaction,
    ) -> Result<RunReport, HttpError> {
        self.write("test.http", text);
        self.session
            .run(self.request("test.http"), interaction)
            .await
    }

    pub async fn run(&self, text: &str) -> RunReport {
        self.run_with(text, &Answers::default()).await.unwrap()
    }

    /// Sends the only request of the text.
    pub async fn run_one(&self, text: &str) -> RequestResult {
        let mut report = self.run(text).await;
        assert_eq!(report.results.len(), 1);
        report.results.remove(0)
    }

    pub async fn send(&self, text: &str) -> Arc<Response> {
        self.run_one(text).await.response.unwrap()
    }

    pub async fn send_error(&self, text: &str) -> HttpError {
        self.run_one(text).await.response.unwrap_err()
    }

    /// Every file that Feather wrote for the project.
    pub fn history(&self) -> Vec<(String, Vec<u8>)> {
        let folder = crate::history_folder(&self.root());
        let Ok(entries) = std::fs::read_dir(folder) else {
            return Vec::new();
        };
        let mut files: Vec<_> = entries
            .map(|entry| {
                let path = entry.unwrap().path();
                (
                    path.file_name().unwrap().to_string_lossy().into_owned(),
                    std::fs::read(path).unwrap(),
                )
            })
            .collect();
        files.sort();
        files
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(crate::history_folder(&self.root()).join(crate::LOG_FILE))
            .unwrap_or_default()
    }
}

pub(crate) async fn body_text(response: &Response) -> String {
    response.text(u64::MAX).await.unwrap()
}

/// Answers the questions of a session.
#[derive(Default)]
pub(crate) struct Answers {
    pub allows_write: bool,
    pub passphrase: Option<String>,
    /// Follows the sign-in page like a browser with a user who agrees.
    pub signs_in: bool,
    pub opened: Mutex<Vec<String>>,
    pub codes: Mutex<Vec<DeviceCode>>,
}

#[async_trait]
impl Interaction for Answers {
    async fn allow_write(&self, _path: &Path) -> bool {
        self.allows_write
    }

    async fn certificate_passphrase(&self, _certificate: &Path) -> Option<String> {
        self.passphrase.clone()
    }

    async fn open_browser(&self, url: &str) -> Result<(), String> {
        self.opened.lock().push(url.to_string());
        if self.signs_in {
            sign_in::agree(url).await;
        }
        Ok(())
    }

    async fn show_device_code(&self, code: &DeviceCode) {
        self.codes.lock().push(code.clone());
    }
}

/// Watches the streams of a session, and can keep the handle like the view of an open stream.
#[derive(Default)]
pub(crate) struct Watcher {
    pub keeps_handle: bool,
    pub handle: Mutex<Option<StreamHandle>>,
    pub messages: Mutex<Vec<StreamMessage>>,
}

impl Watcher {
    pub fn keeping() -> Self {
        Self {
            keeps_handle: true,
            ..Self::default()
        }
    }

    pub fn received(&self) -> Vec<StreamContent> {
        self.messages
            .lock()
            .iter()
            .filter(|message| message.direction == StreamDirection::Received)
            .map(|message| message.content.clone())
            .collect()
    }

    /// Waits until the stream is open and the given number of messages arrived.
    pub async fn wait_for(&self, count: usize) -> StreamHandle {
        for _ in 0..1000 {
            let handle = self.handle.lock().clone();
            if let Some(handle) = handle
                && self.received().len() >= count
            {
                return handle;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!("only {:?} arrived", self.received());
    }
}

#[async_trait]
impl Interaction for Watcher {
    fn event(&self, event: RunEvent<'_>) {
        match event {
            RunEvent::Opened(handle) if self.keeps_handle => *self.handle.lock() = Some(handle),
            RunEvent::Message(message) => self.messages.lock().push(message),
            RunEvent::Finished(_) => *self.handle.lock() = None,
            _ => {}
        }
    }
}

/// The text messages that a result lists, in one direction.
pub(crate) fn texts(response: &Response, direction: StreamDirection) -> Vec<String> {
    response
        .conversation()
        .unwrap()
        .messages
        .iter()
        .filter(|message| message.direction == direction)
        .filter_map(|message| match &message.content {
            StreamContent::Text(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// No file of the history has a secret in it.
pub(crate) fn assert_masked(project: &Project, secrets: &[&str]) {
    let history = project.history();
    assert!(!history.is_empty());
    for (name, content) in history {
        let content = String::from_utf8_lossy(&content).into_owned();
        for secret in secrets {
            assert!(!content.contains(secret), "{name} has {secret}:\n{content}");
        }
    }
}
