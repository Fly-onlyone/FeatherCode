//! Feather: what a tool has to know to say honestly that a file was checked or formatted. The
//! editor shows what the servers say, whenever they say it, and never needs this.

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use collections::{HashMap, HashSet};
use futures::future::LocalBoxFuture;
use gpui::{App, AsyncApp, Context, Entity, Task, WeakEntity};
use language::{BinaryStatus, Buffer, LocalFile as _, ServerHealth, point_to_lsp};
use lsp::{LanguageServerId, LanguageServerName};
use serde::{Deserialize, Serialize};
use text::BufferId;
use util::{ResultExt as _, rel_path::RelPath};
use worktree::File;

use super::clangd_ext::CLANGD_SERVER_NAME;
use super::{
    CachedLspAdapter, LanguageServer, LanguageServerSelector, LanguageServerStartMode,
    LanguageServerState, LocalLspStore, LspBufferSnapshot, LspStore, LspStoreMode,
    ManifestDelegate, ManifestQueryDelegate, buffer_supports_lsp_formatting,
    buffer_supports_lsp_range_formatting, file_path_to_lsp_url, text_document_sync_kind_for_buffer,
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
    /// When the servers said for the first time that they have loaded the project.
    loaded_project_at: HashMap<LanguageServerId, Instant>,
    /// When the servers that answer only one question at a time were asked last.
    asked_at: HashMap<LanguageServerId, Instant>,
    known_since: HashMap<LanguageServerId, Instant>,
    /// The servers that replace one that had ended, and have not confirmed a file yet.
    started_again: HashSet<LanguageServerId>,
    formatting: HashMap<BufferId, FormatReport>,
    edit_check: Option<EditCheck>,
    formatter_limits: HashMap<BufferId, Duration>,
}

/// Fails when an edit must not touch one of these files.
pub type EditCheck = Rc<dyn Fn(Vec<PathBuf>, AsyncApp) -> LocalBoxFuture<'static, Result<()>>>;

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

fn paths_of_edit(edit: &lsp::WorkspaceEdit) -> Result<Vec<PathBuf>> {
    let mut uris = Vec::new();
    match &edit.document_changes {
        Some(lsp::DocumentChanges::Edits(edits)) => {
            uris.extend(edits.iter().map(|edit| &edit.text_document.uri));
        }
        Some(lsp::DocumentChanges::Operations(operations)) => {
            for operation in operations {
                match operation {
                    lsp::DocumentChangeOperation::Edit(edit) => uris.push(&edit.text_document.uri),
                    lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Create(create)) => {
                        uris.push(&create.uri)
                    }
                    lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Rename(rename)) => {
                        uris.extend([&rename.old_uri, &rename.new_uri])
                    }
                    lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Delete(delete)) => {
                        uris.push(&delete.uri)
                    }
                }
            }
        }
        None => uris.extend(edit.changes.iter().flat_map(|changes| changes.keys())),
    }
    uris.into_iter()
        .map(|uri| {
            uri.to_file_path()
                .map_err(|()| anyhow!("the edit is for {uri:?}, which is no file"))
        })
        .collect()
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

/// The server of Tailwind sends this once it has read the configuration, also when that failed.
enum TailwindProjectInitialized {}

impl lsp::notification::Notification for TailwindProjectInitialized {
    type Params = Option<serde_json::Value>;
    const METHOD: &'static str = "@/tailwindCSS/projectInitialized";
}

pub const TAILWIND_SERVER: &str = "tailwindcss-language-server";

pub(super) fn register_notifications(
    lsp_store: WeakEntity<LspStore>,
    language_server: &LanguageServer,
) {
    let server_id = language_server.server_id();
    let remember = move |cx: &mut AsyncApp| {
        lsp_store
            .update(cx, |lsp_store, cx| {
                let now = cx.background_executor().now();
                lsp_store
                    .feather_reports
                    .loaded_project_at
                    .entry(server_id)
                    .or_insert(now);
                cx.notify();
            })
            .log_err();
    };
    language_server
        .on_notification::<ProjectInitializationComplete, _>({
            let remember = remember.clone();
            move |_, cx| remember(cx)
        })
        .detach();
    language_server
        .on_notification::<TailwindProjectInitialized, _>(move |_, cx| remember(cx))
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
    /// Of a server that starts, runs or has ended.
    pub id: Option<LanguageServerId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileServerState {
    /// The user, or the window that closed, stopped it.
    Stopped,
    /// With what it does right now.
    Starting(&'static str),
    Failed(String),
    /// It ran, and its process ended by itself.
    Ended {
        /// It had already replaced one that ended, and has not confirmed a file since.
        was_started_again: bool,
    },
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
        self.loaded_project_at.remove(&server_id);
        self.asked_at.remove(&server_id);
        self.known_since.remove(&server_id);
        self.started_again.remove(&server_id);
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

    /// When the server said for the first time that it has loaded the project. Only those of C# and
    /// Tailwind do.
    pub fn loaded_project_at(&self, server_id: LanguageServerId) -> Option<Instant> {
        self.feather_reports
            .loaded_project_at
            .get(&server_id)
            .copied()
    }

    /// Whether the server may be asked now, because the last question is at least `pause` ago. When
    /// it may, this counts as the next question.
    pub fn take_turn(&mut self, server_id: LanguageServerId, pause: Duration, cx: &App) -> bool {
        let now = cx.background_executor().now();
        let asked_at = &mut self.feather_reports.asked_at;
        if asked_at
            .get(&server_id)
            .is_some_and(|asked_at| now - *asked_at < pause)
        {
            return false;
        }
        asked_at.insert(server_id, now);
        true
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

    /// As long as this is set, each edit that a server sends by itself has to pass the check, and
    /// each rename that asks for it. The editor's own renames do not. Returns what was set before.
    pub fn check_edits(&mut self, check: Option<EditCheck>) -> Option<EditCheck> {
        std::mem::replace(&mut self.feather_reports.edit_check, check)
    }

    pub fn edit_check(&self) -> Option<&EditCheck> {
        self.feather_reports.edit_check.as_ref()
    }

    /// How long a program that formats the buffer may run before it is ended. The editor sets no
    /// limit for its own saves.
    pub fn limit_formatter(&mut self, buffer_id: BufferId, limit: Option<Duration>) {
        let limits = &mut self.feather_reports.formatter_limits;
        match limit {
            Some(limit) => limits.insert(buffer_id, limit),
            None => limits.remove(&buffer_id),
        };
    }

    pub(super) fn formatter_limit(&self, buffer_id: BufferId) -> Option<Duration> {
        self.feather_reports
            .formatter_limits
            .get(&buffer_id)
            .copied()
    }

    /// Looks at the whole edit before the first part of it is made.
    pub(crate) async fn ensure_edit_is_allowed(
        lsp_store: &Entity<Self>,
        edit: &lsp::WorkspaceEdit,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let check = lsp_store.read_with(cx, |lsp_store, _| lsp_store.edit_check().cloned());
        match check {
            Some(check) => check(paths_of_edit(edit)?, cx.clone()).await,
            None => Ok(()),
        }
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
        let started_again = &self.feather_reports.started_again;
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
                            FileServerState::Ended {
                                was_started_again: started_again.contains(&id),
                            }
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
                let id = server_id.filter(|_| {
                    !matches!(state, FileServerState::Stopped | FileServerState::Failed(_))
                });
                Some(FileServer { name, state, id })
            })
            .collect()
    }

    /// Starts the servers of an open file again that have ended, each one once until it has
    /// confirmed a file. Otherwise one that ends at every start would do so for ever.
    pub fn start_ended_servers_again(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let ended = self
            .servers_of_file(buffer, cx)
            .into_iter()
            .filter(|server| {
                server.state
                    == FileServerState::Ended {
                        was_started_again: false,
                    }
            })
            .filter_map(|server| server.id)
            .collect::<HashSet<_>>();
        let Some(local) = self.as_local() else {
            return;
        };
        let seeds = local
            .language_server_ids
            .iter()
            .filter(|(_, state)| ended.contains(&state.id))
            .map(|(seed, _)| seed.clone())
            .collect::<Vec<_>>();
        if seeds.is_empty() {
            return;
        }
        let stopped = self.take_out_servers(ended, cx);
        let task = cx.spawn(async move |lsp_store, cx| {
            // The status of the old one must not come after that of the new one.
            stopped.await;
            lsp_store
                .update(cx, |lsp_store, cx| {
                    let buffers = lsp_store
                        .buffer_store
                        .read(cx)
                        .buffers()
                        .collect::<Vec<_>>();
                    let Some(local) = lsp_store.as_local_mut() else {
                        return;
                    };
                    for buffer in buffers {
                        if local
                            .registered_buffers
                            .contains_key(&buffer.read(cx).remote_id())
                        {
                            local.register_buffer_with_language_servers(
                                &buffer,
                                HashSet::default(),
                                LanguageServerStartMode::Automatic,
                                cx,
                            );
                        }
                    }
                    let started = seeds
                        .iter()
                        .filter_map(|seed| Some(local.language_server_ids.get(seed)?.id))
                        .collect::<Vec<_>>();
                    lsp_store.feather_reports.started_again.extend(started);
                })
                .log_err();
        });
        if let Some(local) = self.as_local_mut() {
            local
                .language_server_restart_tasks
                .retain(|task| !task.is_ready());
            local.language_server_restart_tasks.push(task);
        }
    }

    /// The server has confirmed a file, so it may be started again when it ends the next time.
    pub fn remember_confirmation(&mut self, server_id: LanguageServerId) {
        self.feather_reports.started_again.remove(&server_id);
    }

    /// Takes out the servers that have ended or did not start. The next file that needs one starts
    /// it. A restart reaches only those that have an open file.
    pub(super) fn take_out_dead_servers(&mut self, cx: &mut Context<Self>) {
        let Some(local) = self.as_local() else {
            return;
        };
        let dead = local
            .language_servers
            .iter()
            .filter(|(_, state)| match state {
                LanguageServerState::Running { server, .. } => !server.is_connected(),
                LanguageServerState::Starting { startup, .. } => startup.is_ready(),
            })
            .map(|(id, _)| *id)
            .collect::<HashSet<_>>();
        if !dead.is_empty() {
            self.take_out_servers(dead, cx).detach();
        }
    }

    fn take_out_servers(
        &mut self,
        servers: HashSet<LanguageServerId>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let servers = servers
            .into_iter()
            .map(LanguageServerSelector::Id)
            .collect::<HashSet<_>>();
        let (_, stopped) = self.stop_local_language_servers_for_buffers(&[], servers, cx);
        stopped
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

    /// After an error in a CSS file is mended, the server of Tailwind stays silent until a file is
    /// opened. A new text on the disk is the moment to try, as long as it has never said anything
    /// about the file. It names a project that it gave up, and none where Tailwind is not used.
    pub(super) fn wake_silent_tailwind(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let Some(abs_path) = File::from_dyn(buffer.read(cx).file()).map(|file| file.abs_path(cx))
        else {
            return;
        };
        let silent = self
            .language_server_ids_for_opened_buffer(buffer.read(cx).remote_id())
            .into_iter()
            .flatten()
            .copied()
            .filter(|id| {
                self.language_server_adapter_for_id(*id)
                    .is_some_and(|adapter| adapter.name == *TAILWIND_SERVER)
                    && self.loaded_project_at(*id).is_some()
                    && self.last_publish(*id, &abs_path).count == 0
            })
            .collect::<Vec<_>>();
        for id in silent {
            self.send_text_again(buffer, id, cx);
        }
    }

    /// Sends the server the text again. A server that does not answer questions about problems says
    /// something about a text only after a change, and some do nothing when the new text is the
    /// same. So this makes a change and takes it back. That of C does not look at a change that
    /// another one follows, but has a way to ask for a new look.
    ///
    /// The changes have a range when the server takes parts of a text, as those of the editor.
    /// vtsls computes the range that is missing from the wrong text, and ends itself.
    ///
    /// That of Tailwind gives up the whole project when a CSS file of it has an error, without a
    /// word. It tries again only when a file is opened, so this closes the file and opens it.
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
        if adapter.name == *TAILWIND_SERVER {
            let language_id = adapter.language_id(&buffer.language()?.name());
            let version = sent.last()?.version + 1;
            sent.push(LspBufferSnapshot { version, snapshot });
            server.unregister_buffer(uri.clone());
            server.register_buffer(uri, language_id, version, text);
            return Some(());
        }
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
