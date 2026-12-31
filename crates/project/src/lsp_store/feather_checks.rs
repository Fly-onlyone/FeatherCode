//! Feather: what a tool has to know to say honestly that a file was checked or formatted. The
//! editor shows what the servers say, whenever they say it, and never needs this.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use anyhow::Result;
use collections::{HashMap, HashSet};
use gpui::{App, AsyncApp, Context, Entity, WeakEntity};
use language::{BinaryStatus, Buffer, LocalFile as _, ServerHealth, point_to_lsp};
use lsp::{LanguageServerId, LanguageServerName};
use serde::{Deserialize, Serialize};
use text::BufferId;
use util::{ResultExt as _, rel_path::RelPath};
use worktree::File;

use super::clangd_ext::CLANGD_SERVER_NAME;
use super::{
    CachedLspAdapter, LanguageServer, LanguageServerState, LocalLspStore, LspBufferSnapshot,
    LspStore, LspStoreMode, ManifestDelegate, ManifestQueryDelegate,
    buffer_supports_lsp_formatting, buffer_supports_lsp_range_formatting, file_path_to_lsp_url,
    text_document_sync_kind_for_buffer,
};
use crate::{ProjectPath, ProjectTransaction};

/// What the servers told about themselves, and what became of the last formatting of each buffer.
#[derive(Default)]
pub(super) struct ServerReports {
    binaries: HashMap<LanguageServerName, BinaryStatus>,
    complaints: HashMap<LanguageServerId, (ServerHealth, String)>,
    publishes: HashMap<LanguageServerId, HashMap<PathBuf, Publish>>,
    /// The files in which the check of saved files found errors, by server.
    failed_checks: HashMap<LanguageServerId, BTreeSet<PathBuf>>,
    /// The servers that said that they have loaded the project.
    has_loaded_project: HashSet<LanguageServerId>,
    known_since: HashMap<LanguageServerId, Instant>,
    formatting: HashMap<BufferId, FormatReport>,
}

/// The last time that a server sent the problems of a file on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Publish {
    /// How often it has done so. An event for the problems of a file does not come when there were
    /// none and there still are none.
    pub count: usize,
    /// The version of the text that the problems are for, when the server says it.
    pub version: Option<i32>,
    pub at: Option<Instant>,
}

/// What a server sent about a file.
pub(super) struct PublishedFile {
    abs_path: PathBuf,
    version: Option<i32>,
    has_check_errors: bool,
}

impl PublishedFile {
    pub(super) fn new(
        params: &lsp::PublishDiagnosticsParams,
        server: &LanguageServerName,
    ) -> Option<Self> {
        Some(Self {
            abs_path: params.uri.to_file_path().ok()?,
            version: params.version,
            // The compiler and its lints have names of their own.
            has_check_errors: params.diagnostics.iter().any(|diagnostic| {
                diagnostic
                    .severity
                    .is_none_or(|severity| severity == lsp::DiagnosticSeverity::ERROR)
                    && diagnostic
                        .source
                        .as_ref()
                        .is_some_and(|source| source.as_str() != server.0.as_ref())
            }),
        })
    }
}

/// What an edit of a server has done so far, also when it fails later.
#[derive(Default)]
pub(super) struct AppliedWorkspaceEdit {
    pub(super) transaction: ProjectTransaction,
    pub(super) moved: Vec<(PathBuf, PathBuf)>,
}

/// The C# server sends this once it has read the projects. Before that it knows only the syntax.
enum ProjectInitializationComplete {}

impl lsp::notification::Notification for ProjectInitializationComplete {
    type Params = Option<serde_json::Value>;
    const METHOD: &'static str = "workspace/projectInitializationComplete";
}

/// clangd adds these two fields to a change. A rebuild also sees a changed header.
enum DidChangeWithRebuild {}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeWithRebuild {
    #[serde(flatten)]
    change: lsp::DidChangeTextDocumentParams,
    want_diagnostics: bool,
    force_rebuild: bool,
}

impl lsp::notification::Notification for DidChangeWithRebuild {
    type Params = ChangeWithRebuild;
    const METHOD: &'static str =
        <lsp::notification::DidChangeTextDocument as lsp::notification::Notification>::METHOD;
}

pub(super) fn register_notifications(
    lsp_store: WeakEntity<LspStore>,
    language_server: &LanguageServer,
) {
    let server_id = language_server.server_id();
    language_server
        .on_notification::<ProjectInitializationComplete, _>(move |_, cx| {
            lsp_store
                .update(cx, |lsp_store, cx| {
                    lsp_store
                        .feather_reports
                        .has_loaded_project
                        .insert(server_id);
                    cx.notify();
                })
                .log_err();
        })
        .detach();
}

/// What `LspStore::format` did with a buffer. Its result does not tell a file without a formatter
/// from a file that needed no change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatReport {
    pub transaction_id: clock::Lamport,
    pub has_formatter: bool,
    /// Also of a formatter that was chosen automatically, which otherwise only the log tells.
    pub error: Option<String>,
}

/// A language server that the settings choose for a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileServer {
    pub name: LanguageServerName,
    pub state: FileServerState,
    /// Of a server that starts or runs.
    pub live_id: Option<LanguageServerId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileServerState {
    /// The user, or the window that closed, stopped it.
    Stopped,
    /// With what it does right now.
    Starting(&'static str),
    Failed(String),
    /// It ran, and its process ended by itself.
    Ended,
    Running(LanguageServerId),
}

impl ServerReports {
    pub(super) fn remember_binary(&mut self, name: &LanguageServerName, status: &BinaryStatus) {
        self.binaries.insert(name.clone(), status.clone());
    }

    pub(super) fn remember_health(
        &mut self,
        server_id: LanguageServerId,
        health: ServerHealth,
        message: Option<&str>,
    ) {
        if health == ServerHealth::Ok {
            self.complaints.remove(&server_id);
        } else {
            let message = message.unwrap_or("it has a problem").trim().to_string();
            self.complaints.insert(server_id, (health, message));
        }
    }

    pub(super) fn remember_format(&mut self, buffer_id: BufferId, report: FormatReport) {
        self.formatting.insert(buffer_id, report);
    }

    pub(super) fn forget_server(&mut self, server_id: LanguageServerId) {
        self.complaints.remove(&server_id);
        self.publishes.remove(&server_id);
        self.failed_checks.remove(&server_id);
        self.has_loaded_project.remove(&server_id);
        self.known_since.remove(&server_id);
    }

    pub(super) fn forget_buffer(&mut self, buffer_id: BufferId) {
        self.formatting.remove(&buffer_id);
    }
}

impl LocalLspStore {
    /// Like `deserialize_workspace_edit`, but after an error the open files have their text back.
    /// The error names the files that are already moved.
    pub(crate) async fn deserialize_workspace_edit_or_undo(
        lsp_store: Entity<LspStore>,
        edit: lsp::WorkspaceEdit,
        push_to_history: bool,
        language_server: Arc<LanguageServer>,
        cx: &mut AsyncApp,
    ) -> Result<ProjectTransaction> {
        let mut applied = AppliedWorkspaceEdit::default();
        let result = Self::apply_workspace_edit(
            lsp_store,
            edit,
            push_to_history,
            language_server,
            &mut applied,
            cx,
        )
        .await;
        let Err(error) = result else {
            return Ok(applied.transaction);
        };
        for (buffer, transaction) in applied.transaction.0 {
            buffer.update(cx, |buffer, cx| {
                // A file that was moved was saved before, with the edit.
                if buffer.is_dirty() {
                    buffer.undo_transaction(transaction.id, cx);
                }
            });
        }
        if applied.moved.is_empty() {
            return Err(error);
        }
        let moved = applied
            .moved
            .iter()
            .map(|(from, to)| format!("{} to {}", from.display(), to.display()))
            .collect::<Vec<_>>()
            .join(", ");
        Err(error.context(format!(
            "Some files are already moved, and stay so: {moved}"
        )))
    }

    pub(super) fn can_format(
        &self,
        buffer: &Buffer,
        adapter: &CachedLspAdapter,
        server: &LanguageServer,
        cx: &App,
    ) -> bool {
        buffer_supports_lsp_formatting(self, buffer, adapter, server, cx)
            || buffer_supports_lsp_range_formatting(self, buffer, adapter, server, cx)
    }
}

impl LspStore {
    pub(super) fn remember_publish(
        &mut self,
        server_id: LanguageServerId,
        publish: PublishedFile,
        cx: &App,
    ) {
        // Servers write the letter of a drive in their own way.
        let worktrees = self.worktree_store.read(cx);
        let abs_path = worktrees
            .project_path_for_absolute_path(&publish.abs_path, cx)
            .and_then(|path| worktrees.absolutize(&path, cx))
            .unwrap_or(publish.abs_path);
        let failed_checks = self
            .feather_reports
            .failed_checks
            .entry(server_id)
            .or_default();
        if publish.has_check_errors {
            failed_checks.insert(abs_path.clone());
        } else {
            failed_checks.remove(&abs_path);
        }
        let last = self
            .feather_reports
            .publishes
            .entry(server_id)
            .or_default()
            .entry(abs_path)
            .or_default();
        last.count += 1;
        last.version = publish.version;
        last.at = Some(cx.background_executor().now());
    }

    /// The other files in which the server's check of saved files found errors. A compiler may not
    /// get to a file when another one that it needs has errors.
    pub fn failed_checks_elsewhere(
        &self,
        server_id: LanguageServerId,
        abs_path: &Path,
    ) -> Vec<PathBuf> {
        self.feather_reports
            .failed_checks
            .get(&server_id)
            .into_iter()
            .flatten()
            .filter(|failed| failed.as_path() != abs_path)
            .cloned()
            .collect()
    }

    /// Whether the server said that it has loaded the project. Only that of C# does.
    pub fn has_loaded_project(&self, server_id: LanguageServerId) -> bool {
        self.feather_reports.has_loaded_project.contains(&server_id)
    }

    /// The last problems that the server sent for a file on its own, not as an answer.
    pub fn last_publish(&self, server_id: LanguageServerId, abs_path: &Path) -> Publish {
        self.feather_reports
            .publishes
            .get(&server_id)
            .and_then(|publishes| publishes.get(abs_path))
            .copied()
            .unwrap_or_default()
    }

    /// When this was asked for the first time about the server, which must run.
    pub fn known_since(&mut self, server_id: LanguageServerId, cx: &App) -> Instant {
        *self
            .feather_reports
            .known_since
            .entry(server_id)
            .or_insert_with(|| cx.background_executor().now())
    }

    /// Whether the server has sent problems on its own since it started, for any file.
    pub fn has_published(&self, server_id: LanguageServerId) -> bool {
        self.feather_reports.publishes.contains_key(&server_id)
    }

    /// What the server says is wrong with itself.
    pub fn server_complaint(&self, server_id: LanguageServerId) -> Option<(ServerHealth, &str)> {
        self.feather_reports
            .complaints
            .get(&server_id)
            .map(|(health, message)| (*health, message.as_str()))
    }

    /// Takes what became of the last formatting of a buffer.
    pub fn take_format_report(&mut self, buffer_id: BufferId) -> Option<FormatReport> {
        self.feather_reports.formatting.remove(&buffer_id)
    }

    /// The servers that the settings choose for the file, also those that do not run.
    pub fn servers_of_file(
        &mut self,
        buffer: &Entity<Buffer>,
        cx: &mut Context<Self>,
    ) -> Vec<FileServer> {
        let LspStoreMode::Local(local) = &mut self.mode else {
            return Vec::new();
        };
        let Some((worktree_id, path, language)) = ({
            let buffer = buffer.read(cx);
            File::from_dyn(buffer.file())
                .zip(buffer.language().cloned())
                .map(|(file, language)| {
                    let path: Arc<RelPath> = file
                        .path
                        .parent()
                        .map(Arc::from)
                        .unwrap_or_else(|| file.path.clone());
                    (file.worktree.read(cx).id(), path, language)
                })
        }) else {
            return Vec::new();
        };
        let Some(worktree) = local
            .worktree_store
            .read(cx)
            .worktree_for_id(worktree_id, cx)
        else {
            return Vec::new();
        };
        let delegate: Arc<dyn ManifestDelegate> =
            Arc::new(ManifestQueryDelegate::new(worktree.read(cx).snapshot()));
        let nodes = local
            .lsp_tree
            .walk(
                ProjectPath { worktree_id, path },
                language.name(),
                language.manifest(),
                &delegate,
                cx,
            )
            .collect::<Vec<_>>();
        let binaries = &self.feather_reports.binaries;
        nodes
            .into_iter()
            .filter_map(|node| {
                let name = node.name()?;
                let server_id = node.server_id();
                let state = server_id.and_then(|id| local.language_servers.get(&id));
                let state = match (server_id, state) {
                    (Some(id), Some(LanguageServerState::Running { server, .. })) => {
                        if server.is_connected() {
                            FileServerState::Running(id)
                        } else {
                            FileServerState::Ended
                        }
                    }
                    (_, Some(LanguageServerState::Starting { startup, .. }))
                        if startup.is_ready() =>
                    {
                        FileServerState::Failed(match binaries.get(&name) {
                            Some(BinaryStatus::Failed { error }) => error.clone(),
                            _ => "it did not start".to_string(),
                        })
                    }
                    (_, None) if !local.can_start_language_server(&name) => {
                        FileServerState::Stopped
                    }
                    _ => FileServerState::Starting(match binaries.get(&name) {
                        Some(BinaryStatus::Downloading) => "is being downloaded",
                        Some(BinaryStatus::CheckingForUpdate) => "is looking for an update",
                        _ => "is starting",
                    }),
                };
                let live_id = server_id.filter(|_| {
                    matches!(
                        state,
                        FileServerState::Starting(_) | FileServerState::Running(_)
                    )
                });
                Some(FileServer {
                    name,
                    state,
                    live_id,
                })
            })
            .collect()
    }

    /// The length of the longest line and the limit, when the file is not given to the servers
    /// because of it.
    pub fn exceeds_line_length_limit(&self, buffer: &Buffer, cx: &App) -> Option<(u32, u32)> {
        LocalLspStore::language_server_line_length_limit_exceeded(buffer, cx)
    }

    /// Whether the server answers when it is asked for the problems of the file.
    pub fn answers_for_diagnostics(
        &self,
        buffer: &Entity<Buffer>,
        server_id: LanguageServerId,
        cx: &mut Context<Self>,
    ) -> bool {
        self.text_document_capability_matches_for_server(
            buffer,
            server_id,
            "textDocument/diagnostic",
            |capabilities| {
                capabilities
                    .server_capabilities
                    .diagnostic_provider
                    .is_some()
            },
            cx,
        )
    }

    /// Whether the server checks saved files with a program of its own, as rust-analyzer does with
    /// `cargo check`, and reports when that begins and ends.
    pub fn has_disk_based_check(&self, server_id: LanguageServerId) -> bool {
        self.language_server_adapter_for_id(server_id)
            .is_some_and(|adapter| adapter.disk_based_diagnostics_progress_token.is_some())
    }

    /// The version of the text that the server got last.
    pub fn text_version_at_server(
        &self,
        buffer_id: BufferId,
        server_id: LanguageServerId,
    ) -> Option<i32> {
        self.as_local()?
            .buffer_snapshots
            .get(&buffer_id)?
            .get(&server_id)?
            .last()
            .map(|snapshot| snapshot.version)
    }

    /// Sends the server the text again. A server that does not answer questions about problems says
    /// something about a text only after a change, and some do nothing when the new text is the
    /// same. So this makes a change and takes it back. That of C does not look at a change that
    /// another one follows, but has a way to ask for a new look.
    ///
    /// The changes have a range when the server takes parts of a text, as those of the editor.
    /// vtsls computes the range that is missing from the wrong text, and ends itself.
    pub fn send_text_again(
        &mut self,
        buffer_handle: &Entity<Buffer>,
        server_id: LanguageServerId,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let buffer = buffer_handle.read(cx);
        let abs_path = File::from_dyn(buffer.file())?.abs_path(cx);
        let uri = file_path_to_lsp_url(&abs_path).log_err()?;
        let buffer_id = buffer.remote_id();
        let local = self.as_local_mut()?;
        let Some(LanguageServerState::Running {
            server, adapter, ..
        }) = local.language_servers.get(&server_id)
        else {
            return None;
        };
        let server = server.clone();
        let takes_parts =
            match text_document_sync_kind_for_buffer(local, buffer, adapter, &server, cx) {
                Some(lsp::TextDocumentSyncKind::INCREMENTAL) => true,
                Some(lsp::TextDocumentSyncKind::FULL) => false,
                _ => return None,
            };
        let sent = local
            .buffer_snapshots
            .get_mut(&buffer_id)?
            .get_mut(&server_id)?;
        let snapshot = sent.last()?.snapshot.clone();
        let text = snapshot.text_with_line_endings();
        let line_break = snapshot.line_ending().as_str();
        let start = lsp::Position::new(0, 0);
        let end = point_to_lsp(snapshot.max_point_utf16());
        let end_with_break = lsp::Position::new(end.line + 1, 0);
        let has_rebuild = adapter.name == CLANGD_SERVER_NAME;
        let changes = match (has_rebuild, takes_parts) {
            (true, true) => vec![(Some((start, end)), text)],
            (true, false) => vec![(None, text)],
            (false, true) => vec![
                (Some((end, end)), line_break.to_string()),
                (Some((end, end_with_break)), String::new()),
            ],
            (false, false) => vec![(None, format!("{text}{line_break}")), (None, text)],
        };
        for (range, text) in changes {
            let version = sent.last()?.version + 1;
            sent.push(LspBufferSnapshot {
                version,
                snapshot: snapshot.clone(),
            });
            let change = lsp::DidChangeTextDocumentParams {
                text_document: lsp::VersionedTextDocumentIdentifier::new(uri.clone(), version),
                content_changes: vec![lsp::TextDocumentContentChangeEvent {
                    range: range.map(|(start, end)| lsp::Range::new(start, end)),
                    range_length: None,
                    text,
                }],
            };
            if has_rebuild {
                server
                    .notify::<DidChangeWithRebuild>(ChangeWithRebuild {
                        change,
                        want_diagnostics: true,
                        force_rebuild: true,
                    })
                    .log_err()?;
            } else {
                server
                    .notify::<lsp::notification::DidChangeTextDocument>(change)
                    .log_err()?;
            }
        }
        Some(())
    }
}
