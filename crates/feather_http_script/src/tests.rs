mod api;
mod crypto;
mod limits;
mod modules;
mod requests;
mod server;

use std::path::PathBuf;
use std::sync::Arc;

use feather_http::{
    ClientSettings, HttpSession, NoInteraction, ProxyChoice, RequestResult, RootCertificates,
    RunReport, RunRequest, ScriptReport, Selection,
};
use tempfile::TempDir;

use crate::{QuickJsEngine, ScriptLimits};
use server::Server;

/// A project in a temporary folder with a session and a server that answers it.
struct Project {
    directory: TempDir,
    session: HttpSession,
    server: Server,
    environment: Option<String>,
}

impl Project {
    async fn new() -> Self {
        Self::with(ScriptLimits::default()).await
    }

    async fn with(limits: ScriptLimits) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let settings = ClientSettings {
            proxy: ProxyChoice::Direct,
            root_certificates: RootCertificates::Only(Vec::new()),
            ..ClientSettings::default()
        };
        let engine = Arc::new(QuickJsEngine::new(limits));
        Self {
            session: HttpSession::new(&root, settings, Some(engine)),
            directory,
            server: Server::start().await,
            environment: None,
        }
    }

    fn root(&self) -> PathBuf {
        self.directory.path().join("project")
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.root().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    fn request(&self, text: &str) -> RunRequest {
        let file = self.write("test.http", text);
        let mut request = RunRequest::new(file, Selection::All, true);
        request.environment = self.environment.clone();
        request
    }

    async fn run(&self, text: &str) -> RunReport {
        self.session
            .run(self.request(text), &NoInteraction)
            .await
            .unwrap()
    }

    async fn run_one(&self, text: &str) -> RequestResult {
        let mut report = self.run(text).await;
        assert_eq!(report.results.len(), 1);
        report.results.remove(0)
    }

    /// Runs a script before a request.
    async fn before(&self, script: &str) -> ScriptReport {
        let text = format!("< {{%\n{script}\n%}}\nGET {}\n", self.server.url("/"));
        self.run_one(&text).await.scripts
    }

    /// Runs a script after a response with this content.
    async fn after(
        &self,
        content_type: &str,
        body: impl AsRef<[u8]>,
        script: &str,
    ) -> ScriptReport {
        self.server.reply_with(content_type, body);
        let text = format!("GET {}\n\n> {{%\n{script}\n%}}\n", self.server.url("/"));
        self.run_one(&text).await.scripts
    }

    /// The part of `test.http` that an error points at.
    fn marked(&self, report: &ScriptReport) -> String {
        let place = report.error_place.as_ref().unwrap();
        let text = std::fs::read_to_string(&place.path).unwrap();
        text[place.range.clone()].to_string()
    }
}

/// The log of a script that must not fail.
fn log(report: &ScriptReport) -> Vec<&str> {
    assert_eq!(report.error, None);
    report.log.iter().map(String::as_str).collect()
}

fn error(report: &ScriptReport) -> &str {
    report.error.as_deref().unwrap_or("no error")
}
