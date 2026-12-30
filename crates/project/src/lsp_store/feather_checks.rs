//! Feather: what a tool has to know to say honestly that a file was checked or formatted. The
//! editor shows what the servers say, whenever they say it, and never needs this.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use collections::HashMap;
use gpui::{App, Context, Entity};
use language::{BinaryStatus, Buffer, LocalFile as _, ServerHealth};
use lsp::{LanguageServerId, LanguageServerName};
use text::BufferId;
use util::{ResultExt as _, rel_path::RelPath};
use worktree::File;

use super::{
    CachedLspAdapter, LanguageServer, LanguageServerState, LocalLspStore, LspBufferSnapshot,
    LspStore, LspStoreMode, ManifestDelegate, ManifestQueryDelegate,
    buffer_supports_lsp_formatting, buffer_supports_lsp_range_formatting, file_path_to_lsp_url,
    text_document_sync_kind_for_buffer,
};
use crate::ProjectPath;

/// What the servers told about themselves, and what became of the last formatting of each buffer.
#[derive(Default)]
pub(super) struct ServerReports {
    binaries: HashMap<LanguageServerName, BinaryStatus>,
    complaints: HashMap<LanguageServerId, (ServerHealth, String)>,
    publishes: HashMap<LanguageServerId, HashMap<PathBuf, Publish>>,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileServerState {
    /// The user, or the window that closed, stopped it.
    Stopped,
    /// With what it does right now.
    Starting(&'static str),
    Failed(String),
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
    }

    pub(super) fn forget_buffer(&mut self, buffer_id: BufferId) {
        self.formatting.remove(&buffer_id);
    }
}

impl LocalLspStore {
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
        abs_path: PathBuf,
        version: Option<i32>,
        cx: &App,
    ) {
        // Servers write the letter of a drive in their own way.
        let worktrees = self.worktree_store.read(cx);
        let abs_path = worktrees
            .project_path_for_absolute_path(&abs_path, cx)
            .and_then(|path| worktrees.absolutize(&path, cx))
            .unwrap_or(abs_path);
        let publish = self
            .feather_reports
            .publishes
            .entry(server_id)
            .or_default()
            .entry(abs_path)
            .or_default();
        publish.count += 1;
        publish.version = version;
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
                    (Some(id), Some(LanguageServerState::Running { .. })) => {
                        FileServerState::Running(id)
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
                Some(FileServer { name, state })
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

    /// Sends the server the same text again, as a new version. A server that does not answer
    /// questions about problems says something about a text only after a change.
    pub fn send_text_again(
        &mut self,
        buffer_handle: &Entity<Buffer>,
        server_id: LanguageServerId,
        cx: &mut Context<Self>,
    ) -> Option<()> {
        let buffer = buffer_handle.read(cx);
        let abs_path = File::from_dyn(buffer.file())?.abs_path(cx);
        let uri = file_path_to_lsp_url(&abs_path).log_err()?;
        let snapshot = buffer.text_snapshot();
        let buffer_id = buffer.remote_id();
        let local = self.as_local_mut()?;
        let Some(LanguageServerState::Running {
            server, adapter, ..
        }) = local.language_servers.get(&server_id)
        else {
            return None;
        };
        let server = server.clone();
        match text_document_sync_kind_for_buffer(local, buffer, adapter, &server, cx) {
            Some(lsp::TextDocumentSyncKind::FULL | lsp::TextDocumentSyncKind::INCREMENTAL) => {}
            _ => return None,
        }
        let sent = local
            .buffer_snapshots
            .get_mut(&buffer_id)?
            .get_mut(&server_id)?;
        let version = sent.last()?.version + 1;
        let text = snapshot.text_with_line_endings();
        sent.push(LspBufferSnapshot { version, snapshot });
        server
            .notify::<lsp::notification::DidChangeTextDocument>(lsp::DidChangeTextDocumentParams {
                text_document: lsp::VersionedTextDocumentIdentifier::new(uri, version),
                content_changes: vec![lsp::TextDocumentContentChangeEvent {
                    range: None,
                    range_length: None,
                    text,
                }],
            })
            .log_err()
    }
}
