//! A project with fake files and fake language servers, for the tests of the tools.

use crate::{Released, SessionKeeper, ToolSession, open_files::POLL_INTERVAL};
use anyhow::Result;
use chrono::{DateTime, Local};
use fs::FakeFs;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::{App, AsyncApp, Entity, Task, TestAppContext};
use language::{Buffer, FakeLspAdapter};
use lsp::FakeLanguageServer;
use project::{LocalProjectFlags, Project, lsp_store::OpenLspBufferHandle};
use serde_json::{Value, json};
use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc, time::Duration};
use workspace::AppState;

pub(crate) const CHECK_TOKEN: &str = "cargo check";

pub(crate) struct Fixture {
    pub app_state: Arc<AppState>,
    pub fs: Arc<FakeFs>,
    pub keeper: Rc<TestKeeper>,
}

#[derive(Default)]
pub(crate) struct TestKeeper {
    pub kept: RefCell<Option<(String, DateTime<Local>)>>,
}

impl SessionKeeper for TestKeeper {
    fn keep(&self, reason: String, until: DateTime<Local>, _: &mut App) -> Result<()> {
        self.kept.replace(Some((reason, until)));
        Ok(())
    }

    fn release(&self, _: &mut App) -> Result<Released> {
        Ok(Released {
            was_kept: self.kept.take().is_some(),
            is_kept_by_user: false,
        })
    }
}

impl Fixture {
    pub fn new(cx: &mut TestAppContext) -> Self {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            AppState::set_global(app_state.clone(), cx);
            cx.set_global(db::AppDatabase::test_new());
            release_channel::init("0.0.0".parse().unwrap(), cx);
            app_state
        });
        app_state.languages.add(language::rust_lang());
        let fs = app_state.fs.as_fake();
        Self {
            app_state,
            fs,
            keeper: Rc::default(),
        }
    }

    /// A project of two Rust files, below a repository, and its session.
    pub async fn rust_project(&self, cx: &mut TestAppContext) -> (Entity<Project>, ToolSession) {
        self.fs
            .insert_tree(
                util::path!("/project"),
                json!({
                    ".git": {},
                    "Cargo.toml": "",
                    "main.rs": "fn main() {\n    let one = 1;\n}\n",
                    "other.rs": "fn other() {}\n",
                    "notes.txt": "a note\n",
                }),
            )
            .await;
        let project = self.open(&[util::path!("/project")], cx).await;
        let session = self.session(&project);
        (project, session)
    }

    pub async fn open(&self, roots: &[&str], cx: &mut TestAppContext) -> Entity<Project> {
        let project = cx.update(|cx| {
            Project::local(
                self.app_state.client.clone(),
                self.app_state.managed_resources.clone(),
                self.app_state.user_store.clone(),
                self.app_state.languages.clone(),
                self.app_state.fs.clone(),
                None,
                LocalProjectFlags::default(),
                cx,
            )
        });
        for root in roots {
            let (worktree, _) = project
                .update(cx, |project, cx| {
                    project.find_or_create_worktree(Path::new(root), true, cx)
                })
                .await
                .unwrap();
            worktree
                .read_with(cx, |worktree, _| {
                    worktree.as_local().unwrap().scan_complete()
                })
                .await;
        }
        cx.run_until_parked();
        project
    }

    pub fn session(&self, project: &Entity<Project>) -> ToolSession {
        ToolSession {
            project: project.downgrade(),
            keeper: self.keeper.clone(),
        }
    }

    pub fn rust_server(&self, adapter: FakeLspAdapter) -> UnboundedReceiver<FakeLanguageServer> {
        self.app_state.languages.register_fake_lsp("Rust", adapter)
    }

    pub fn disk_text(&self, path: &str) -> String {
        String::from_utf8(self.fs.read_file_sync(path).unwrap()).unwrap()
    }
}

/// A repository with a file, which a worktree of it has with another text.
pub(crate) async fn repository(fixture: &Fixture, folder: &str) {
    fixture
        .fs
        .insert_tree(
            folder,
            json!({ ".git": {}, "main.rs": "fn main_checkout() {}\n" }),
        )
        .await;
}

pub(crate) async fn add_worktree(fixture: &Fixture, repository: &str, name: &str, folder: &str) {
    let git_folder = Path::new(repository)
        .join(".git")
        .join("worktrees")
        .join(name);
    let dot_git = Path::new(folder).join(".git");
    fixture
        .fs
        .insert_tree(
            &git_folder,
            json!({
                "HEAD": format!("ref: refs/heads/{name}"),
                "commondir": "../..",
                "gitdir": dot_git.display().to_string(),
            }),
        )
        .await;
    fixture
        .fs
        .insert_tree(
            folder,
            json!({
                ".git": format!("gitdir: {}", git_folder.display()),
                "main.rs": "fn worktree() {}\n",
            }),
        )
        .await;
}

/// Opens a file as an editor of the user does.
pub(crate) async fn open_in_editor(
    project: &Entity<Project>,
    path: &str,
    cx: &mut TestAppContext,
) -> (Entity<Buffer>, OpenLspBufferHandle) {
    project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(Path::new(path), cx)
        })
        .await
        .unwrap()
}

/// A server that wants to know about changes and saves.
pub(crate) fn capabilities() -> lsp::ServerCapabilities {
    lsp::ServerCapabilities {
        text_document_sync: Some(lsp::TextDocumentSyncCapability::Options(
            lsp::TextDocumentSyncOptions {
                open_close: Some(true),
                change: Some(lsp::TextDocumentSyncKind::INCREMENTAL),
                save: Some(lsp::TextDocumentSyncSaveOptions::Supported(true)),
                ..Default::default()
            },
        )),
        ..Default::default()
    }
}

pub(crate) fn problem(
    line: u32,
    columns: std::ops::Range<u32>,
    severity: lsp::DiagnosticSeverity,
    message: &str,
) -> lsp::Diagnostic {
    lsp::Diagnostic {
        range: lsp::Range::new(
            lsp::Position::new(line, columns.start),
            lsp::Position::new(line, columns.end),
        ),
        severity: Some(severity),
        source: Some("the server".to_string()),
        message: message.to_string().into(),
        ..Default::default()
    }
}

pub(crate) fn publish(
    server: &FakeLanguageServer,
    path: &str,
    version: Option<i32>,
    diagnostics: Vec<lsp::Diagnostic>,
) {
    server.notify::<lsp::notification::PublishDiagnostics>(lsp::PublishDiagnosticsParams {
        uri: uri(path),
        diagnostics,
        version,
    });
}

pub(crate) fn uri(path: &str) -> lsp::Uri {
    lsp::Uri::from_file_path(path).unwrap()
}

/// Starts a call as the server does.
pub(crate) fn call<T: 'static>(
    call: impl AsyncFnOnce(&mut AsyncApp) -> T + 'static,
    cx: &mut TestAppContext,
) -> Task<T> {
    cx.spawn(async move |mut cx| call(&mut cx).await)
}

/// Lets the time pass in small steps, because the tools look again after each.
pub(crate) fn wait(time: Duration, cx: &mut TestAppContext) {
    let mut waited = Duration::ZERO;
    cx.run_until_parked();
    while waited < time {
        cx.executor().advance_clock(POLL_INTERVAL);
        cx.run_until_parked();
        waited += POLL_INTERVAL;
    }
}

/// Lets the time pass until the call ends.
pub(crate) async fn finish<T: 'static>(call: Task<T>, cx: &mut TestAppContext) -> T {
    const LONGEST_CALL: usize = 20 * 60 * 10;
    for _ in 0..LONGEST_CALL {
        cx.run_until_parked();
        if call.is_ready() {
            return call.await;
        }
        cx.executor().advance_clock(POLL_INTERVAL);
    }
    panic!("the call does not end");
}

/// The JSON that an agent gets, or the text of the error.
pub(crate) fn parse(
    response: Result<context_server::listener::ToolResponse<()>>,
) -> Result<Value, String> {
    let response = response.map_err(|error| error.to_string())?;
    let [context_server::types::ToolResponseContent::Text { text }] = response.content.as_slice()
    else {
        panic!("a tool answers with one text");
    };
    Ok(serde_json::from_str(text).unwrap())
}
