//! The tools that change files: formatting and renaming. They save what they changed, and leave
//! alone what the user has not saved.

#[cfg(test)]
mod tests;

use crate::{
    ToolSession,
    hosted_projects::{begin_change, use_language_servers},
    open_files::{
        OpenFile, SERVER_WAIT, Servers, bring_up_to_date, find_symbol, is_unsaved,
        name_ended_servers, open_text, servers_that_can, wait_for_all_servers,
    },
    routing::{ensure_in_project, place_of},
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::{HashMap, HashSet};
use futures::{FutureExt as _, channel::oneshot, lock::OwnedMutexGuard};
use gpui::{AsyncApp, Entity};
use language::{Buffer, LanguageServerId, LocalFile as _, PointUtf16, TransactionId, point_to_lsp};
use project::{
    File, LspStore, PrepareRenameResponse, Project,
    lsp_store::{EditCheck, FormatTrigger, LspFormatTarget},
    project_settings::ProjectSettings,
};
use serde::Serialize;
use settings::Settings as _;
use std::{
    rc::Rc,
    time::{Duration, Instant},
};
use util::ResultExt as _;

/// How long a program that formats one file may run.
const FORMATTER_LIMIT: Duration = Duration::from_secs(60);
/// No file is begun after this.
const LONGEST_CALL: Duration = Duration::from_secs(10 * 60);
const CHANGED_ON_DISK: &str = "The file changed on the disk meanwhile. Try again.";
const NAME_IN_EDITOR_ONLY: &str = "The user has unsaved edits in this file. The name is changed in the editor only, until the user \
     saves.";
const UNSAVED: &str =
    "The user has unsaved edits in this file, and the tools neither save nor drop them.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FormatStatus {
    Formatted,
    Unchanged,
    NoFormatter,
    UnsavedChanges,
    Failed,
}

#[derive(Debug, Serialize)]
pub(crate) struct FormattedFile {
    pub file: String,
    pub status: FormatStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub(crate) async fn format_files(
    session: &ToolSession,
    files: &[String],
    cx: &mut AsyncApp,
) -> Vec<FormattedFile> {
    let begin = cx.background_executor().now();
    // The files share the wait for the servers and for another change.
    let deadline = begin + SERVER_WAIT;
    let mut formatted = Vec::new();
    for file in files {
        let outcome = if cx.background_executor().now() - begin >= LONGEST_CALL {
            Err(anyhow!(
                "Not formatted, because this call has already taken {} minutes. Try again with \
                 fewer files.",
                LONGEST_CALL.as_secs() / 60
            ))
        } else {
            format_file(session, file, deadline, cx).await
        };
        let (status, note) = match outcome {
            Ok(outcome) => outcome,
            Err(error) => (FormatStatus::Failed, Some(format!("{error:#}"))),
        };
        formatted.push(FormattedFile {
            file: file.clone(),
            status,
            note,
        });
    }
    formatted
}

type FormatOutcome = (FormatStatus, Option<String>);

async fn format_file(
    session: &ToolSession,
    file: &str,
    deadline: Instant,
    cx: &mut AsyncApp,
) -> Result<FormatOutcome> {
    let place = place_of(session, file, cx).await?;
    let change = format!("the formatting of {}", place.abs_path.display());
    let writes = begin_change(&place.project, change, deadline, cx).await?;
    // Some formatters are programs of their own, so stopped servers matter only in the end.
    let servers = cx.update(|cx| use_language_servers(&place.project, cx));
    let (servers, servers_error) = match servers {
        Ok(servers) => (servers, None),
        Err(error) => (None, Some(format!("{error:#}"))),
    };
    let buffer = open_text(&place, cx).await?;
    if buffer.read_with(cx, |buffer, _| is_unsaved(buffer)) {
        return Ok((FormatStatus::UnsavedChanges, Some(UNSAVED.to_string())));
    }
    let file = OpenFile::register(place, buffer, servers, cx);
    if servers_error.is_none()
        && let Err(reason) = wait_for_all_servers(&file, deadline, cx).await
    {
        bail!("The file was not formatted: {reason}. Try again later.");
    }
    to_the_end(
        async move |cx| {
            let result = format_and_save(&file, servers_error, writes, cx).await;
            name_ended_servers(&file, result, cx)
        },
        cx,
    )
    .await?
}

/// Goes on when the call is cancelled. Otherwise edits could stay in the editor without being
/// saved, or in some files only.
async fn to_the_end<R: 'static>(
    work: impl AsyncFnOnce(&mut AsyncApp) -> R + 'static,
    cx: &mut AsyncApp,
) -> Result<R> {
    let (sender, receiver) = oneshot::channel();
    cx.spawn(async move |cx| {
        if sender.send(work(cx).await).is_err() {
            log::info!("an agent cancelled a change of files, which was made to the end");
        }
    })
    .detach();
    receiver.await.context("the change was interrupted")
}

async fn format_and_save(
    file: &OpenFile,
    servers_error: Option<String>,
    _writes: OwnedMutexGuard<()>,
    cx: &mut AsyncApp,
) -> Result<FormatOutcome> {
    let project = &file.place.project;
    let lsp_store = file.lsp_store(cx);
    let (buffer_id, line_ending, clean_version, is_unsaved_now) =
        file.buffer.read_with(cx, |buffer, _| {
            (
                buffer.remote_id(),
                buffer.line_ending(),
                buffer.version(),
                is_unsaved(buffer),
            )
        });
    if is_unsaved_now {
        return Ok((FormatStatus::UnsavedChanges, Some(UNSAVED.to_string())));
    }
    lsp_store.update(cx, |lsp_store, _| {
        lsp_store.take_format_report(buffer_id);
        lsp_store.limit_formatter(buffer_id, Some(FORMATTER_LIMIT));
    });
    let result = project
        .update(cx, |project, cx| {
            project.format(
                HashSet::from_iter([file.buffer.clone()]),
                LspFormatTarget::Buffers,
                true,
                FormatTrigger::Manual,
                cx,
            )
        })
        .await;
    let report = lsp_store.update(cx, |lsp_store, _| {
        lsp_store.limit_formatter(buffer_id, None);
        lsp_store.take_format_report(buffer_id)
    });
    let Some(report) = report else {
        result?;
        bail!("The editor formats this file right now. Try again.");
    };
    if let Some(error) = result
        .err()
        .map(|error| format!("{error:#}"))
        .or(report.error)
    {
        // What happened before the error, such as removed spaces, must not stay half done.
        file.buffer.update(cx, |buffer, cx| {
            buffer.undo_transaction(report.transaction_id, cx)
        });
        bail!("The formatter failed: {error}");
    }

    let is_changed = file.buffer.read_with(cx, |buffer, _| {
        buffer.is_dirty() || buffer.line_ending() != line_ending
    });
    if !is_changed {
        return if report.has_formatter {
            Ok((FormatStatus::Unchanged, None))
        } else if let Some(error) = servers_error {
            Err(anyhow!(error))
        } else {
            Ok((FormatStatus::NoFormatter, None))
        };
    }
    match save(
        project,
        &file.buffer,
        report.transaction_id,
        &clean_version,
        cx,
    )
    .await?
    {
        Saved::Yes => {}
        Saved::UserEdits => {
            return Ok((
                FormatStatus::UnsavedChanges,
                Some(
                    "The user began to edit the file while it was formatted. It is formatted in \
                     the editor, and not saved."
                        .to_string(),
                ),
            ));
        }
        Saved::ChangedOnDisk => bail!(CHANGED_ON_DISK),
    }
    let note = (!report.has_formatter).then(|| {
        "There is no formatter for this file. Only spaces at the ends of lines and the end of the \
         file were changed."
            .to_string()
    });
    Ok((FormatStatus::Formatted, note))
}

pub(crate) struct Rename {
    pub file: String,
    pub line: u32,
    pub symbol: String,
    pub new_name: String,
    pub column: Option<u32>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct Renamed {
    pub changed_files: Vec<ChangedFile>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ChangedFile {
    pub file: String,
    pub edits: usize,
    pub saved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub(crate) async fn rename(
    session: &ToolSession,
    rename: Rename,
    cx: &mut AsyncApp,
) -> Result<Renamed> {
    let new_name = rename.new_name.trim().to_string();
    ensure!(
        !new_name.is_empty() && !new_name.contains(char::is_control),
        "`new_name` must be a name."
    );
    let place = place_of(session, &rename.file, cx).await?;
    let change = format!("the renaming of `{}`", rename.symbol);
    let deadline = cx.background_executor().now() + SERVER_WAIT;
    let writes = begin_change(&place.project, change, deadline, cx).await?;
    // The server changes all files that use the name, and it knows the open ones only from here.
    let open_buffers = place
        .project
        .read_with(cx, |project, cx| project.opened_buffers(cx));
    for buffer in open_buffers {
        bring_up_to_date(&place.project, &buffer, cx)
            .await
            .log_err();
    }
    let file = OpenFile::open(place, cx).await?;
    let servers = servers_that_can(
        &file,
        "rename symbols",
        |capabilities| match &capabilities.rename_provider {
            Some(lsp::OneOf::Left(can_rename)) => *can_rename,
            Some(lsp::OneOf::Right(_)) => true,
            None => false,
        },
        cx,
    )
    .await?;
    let servers = match servers {
        Servers::Ready(servers) => servers,
        Servers::NotReady(reason) => {
            bail!("Nothing was renamed: {reason}. Try again later.")
        }
    };

    let snapshot = file.snapshot(cx);
    let position = find_symbol(&snapshot, rename.line, &rename.symbol, rename.column);
    let position = match position {
        Err(error) if file.is_unsaved(cx) => Err(error).context(
            "The user has unsaved edits in this file, and the lines are those of the editor",
        )?,
        position => snapshot.point_to_point_utf16(position?),
    };
    let prepared = file
        .place
        .project
        .update(cx, |project, cx| {
            project.prepare_rename(file.buffer.clone(), position, cx)
        })
        .await
        .context("The language server refuses to rename this");
    let prepared = name_ended_servers(&file, prepared, cx)?;
    let server_id = match prepared {
        PrepareRenameResponse::Success {
            language_server_id, ..
        } => language_server_id,
        PrepareRenameResponse::OnlyUnpreparedRenameSupported => None,
        PrepareRenameResponse::InvalidPosition => bail!(
            "The language server refuses to rename `{}` in line {}.",
            rename.symbol,
            rename.line
        ),
    };
    let edits_in_project = EditsInProject::new(&file, cx);
    if let Some(server_id) = server_id.or(servers.first().copied()) {
        let result = ensure_unsaved_files_stay(&file, position, &new_name, server_id, cx).await;
        name_ended_servers(&file, result, cx)?;
    }
    to_the_end(
        async move |cx| {
            let _edits_in_project = edits_in_project;
            let result = rename_and_save(&file, position, new_name, server_id, writes, cx).await;
            name_ended_servers(&file, result, cx)
        },
        cx,
    )
    .await?
}

/// As long as this lives, the servers cannot change a file outside of the project.
struct EditsInProject {
    lsp_store: Entity<LspStore>,
    check: EditCheck,
    cx: AsyncApp,
}

impl EditsInProject {
    fn new(file: &OpenFile, cx: &mut AsyncApp) -> Self {
        let project = file.place.project.downgrade();
        let check: EditCheck = Rc::new(move |paths, mut cx| {
            let project = project.clone();
            async move {
                let project = project.upgrade().context("the project was closed")?;
                ensure_in_project(&project, &paths, &mut cx).await
            }
            .boxed_local()
        });
        let lsp_store = file.lsp_store(cx);
        lsp_store.update(cx, |lsp_store, _| {
            lsp_store.check_edits(Some(check.clone()))
        });
        Self {
            lsp_store,
            check,
            cx: cx.clone(),
        }
    }
}

impl Drop for EditsInProject {
    fn drop(&mut self) {
        let (lsp_store, check) = (self.lsp_store.downgrade(), self.check.clone());
        // The app can be borrowed where this is dropped, and the next rename can have begun.
        self.cx
            .spawn(async move |cx| {
                lsp_store
                    .update(cx, |lsp_store, _| {
                        if lsp_store
                            .edit_check()
                            .is_some_and(|present| Rc::ptr_eq(present, &check))
                        {
                            lsp_store.check_edits(None);
                        }
                    })
                    .ok();
            })
            .detach();
    }
}

fn unsaved_buffers(project: &Entity<Project>, cx: &AsyncApp) -> HashSet<Entity<Buffer>> {
    project.read_with(cx, |project, cx| {
        project
            .opened_buffers(cx)
            .into_iter()
            .filter(|buffer| is_unsaved(buffer.read(cx)))
            .collect()
    })
}

/// A server can give a file the new name as well, as for a module of Rust. The editor would save
/// the file before it moves it, so this asks the server first when there are unsaved edits.
async fn ensure_unsaved_files_stay(
    file: &OpenFile,
    position: PointUtf16,
    new_name: &str,
    server_id: LanguageServerId,
    cx: &mut AsyncApp,
) -> Result<()> {
    let unsaved = unsaved_buffers(&file.place.project, cx);
    if unsaved.is_empty() {
        return Ok(());
    }
    let lsp_store = file.lsp_store(cx);
    let request = cx.update(|cx| {
        let path = File::from_dyn(file.buffer.read(cx).file())?.abs_path(cx);
        let uri = lsp::Uri::from_file_path(path).ok()?;
        let server = lsp_store.read(cx).language_server_for_id(server_id)?;
        let timeout = ProjectSettings::get_global(cx)
            .global_lsp_settings
            .get_request_timeout();
        Some(server.request::<lsp::request::Rename>(
            lsp::RenameParams {
                text_document_position: lsp::TextDocumentPositionParams {
                    text_document: lsp::TextDocumentIdentifier { uri },
                    position: point_to_lsp(position),
                },
                new_name: new_name.to_string(),
                work_done_progress_params: Default::default(),
            },
            timeout,
        ))
    });
    let edit = request
        .context("The language server has just stopped")?
        .await
        .into_response()
        .context("The language server could not rename this")?;
    let Some(lsp::DocumentChanges::Operations(operations)) =
        edit.and_then(|edit| edit.document_changes)
    else {
        return Ok(());
    };
    let moved = operations
        .into_iter()
        .filter_map(|operation| match operation {
            lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Rename(rename)) => {
                rename.old_uri.to_file_path().ok()
            }
            lsp::DocumentChangeOperation::Op(lsp::ResourceOp::Delete(delete)) => {
                delete.uri.to_file_path().ok()
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    for buffer in unsaved {
        let path = buffer.read_with(cx, |buffer, cx| {
            Some(File::from_dyn(buffer.file())?.abs_path(cx))
        });
        if let Some(path) = path
            && moved.iter().any(|moved| path.starts_with(moved))
        {
            bail!(
                "Nothing was renamed. The language server would also move {}, where the user has \
                 unsaved edits. Ask the user to save it first.",
                path.display()
            );
        }
    }
    Ok(())
}

async fn rename_and_save(
    file: &OpenFile,
    position: PointUtf16,
    new_name: String,
    server_id: Option<LanguageServerId>,
    _writes: OwnedMutexGuard<()>,
    cx: &mut AsyncApp,
) -> Result<Renamed> {
    let project = &file.place.project;
    let unsaved_before = unsaved_buffers(project, cx);
    let versions_before = project.read_with(cx, |project, cx| {
        project
            .opened_buffers(cx)
            .into_iter()
            .map(|buffer| (buffer.entity_id(), buffer.read(cx).version()))
            .collect::<HashMap<_, _>>()
    });
    let transaction = project
        .update(cx, |project, cx| {
            project.perform_rename_with(
                file.buffer.clone(),
                position,
                new_name,
                server_id,
                true,
                cx,
            )
        })
        .await
        .context("The language server could not rename this")?;
    // Before anything is saved, because one file cannot stay behind.
    let mut changed_on_disk = None;
    for (buffer, _) in &transaction.0 {
        // A file that the server moved is saved already.
        let needs_save =
            !unsaved_before.contains(buffer) && buffer.read_with(cx, |buffer, _| buffer.is_dirty());
        if needs_save && is_changed_on_disk(project, buffer, cx).await {
            changed_on_disk = Some(buffer.read_with(cx, |buffer, cx| path_of(buffer, cx)));
        }
    }
    if let Some(path) = changed_on_disk {
        for (buffer, transaction) in transaction.0 {
            buffer.update(cx, |buffer, cx| {
                if buffer.is_dirty() {
                    buffer.undo_transaction(transaction.id, cx);
                }
            });
        }
        bail!("Nothing was renamed: {path} changed on the disk meanwhile. Try again.");
    }

    let mut renamed = Renamed::default();
    for (buffer, transaction) in transaction.0 {
        let (path, edits) = buffer.read_with(cx, |buffer, cx| {
            (
                path_of(buffer, cx),
                buffer
                    .edited_ranges_for_transaction::<usize>(&transaction)
                    .count(),
            )
        });
        if edits == 0 {
            continue;
        }
        let note = if unsaved_before.contains(&buffer) {
            Some(NAME_IN_EDITOR_ONLY.to_string())
        } else if !buffer.read_with(cx, |buffer, _| buffer.is_dirty()) {
            None
        } else {
            let clean_version = versions_before
                .get(&buffer.entity_id())
                .cloned()
                .unwrap_or_else(|| {
                    buffer.read_with(cx, |buffer, _| buffer.saved_version().clone())
                });
            match save(project, &buffer, transaction.id, &clean_version, cx).await {
                Ok(Saved::Yes) => None,
                Ok(Saved::UserEdits) => Some(NAME_IN_EDITOR_ONLY.to_string()),
                Ok(Saved::ChangedOnDisk) => Some(format!("Not renamed here: {CHANGED_ON_DISK}")),
                Err(error) => Some(format!("{error:#}")),
            }
        };
        renamed.changed_files.push(ChangedFile {
            file: path,
            edits,
            saved: note.is_none(),
            note,
        });
    }
    ensure!(
        !renamed.changed_files.is_empty(),
        "The language server renamed nothing."
    );
    renamed.changed_files.sort_by(|a, b| a.file.cmp(&b.file));
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    if !fs.is_file(&file.place.abs_path).await {
        renamed.note = Some(format!(
            "The language server also gave the file {} a new name.",
            file.place.abs_path.display()
        ));
    }
    Ok(renamed)
}

enum Saved {
    Yes,
    UserEdits,
    /// The change of the tool is undone.
    ChangedOnDisk,
}

/// Saves the change that a tool made with one transaction. Leaves the file alone when the user has
/// typed something meanwhile, and does not write over a change from outside. `clean_version` is a
/// version from before the transaction, when nothing was unsaved.
async fn save(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    transaction_id: TransactionId,
    clean_version: &clock::Global,
    cx: &mut AsyncApp,
) -> Result<Saved> {
    if is_changed_on_disk(project, buffer, cx).await {
        buffer.update(cx, |buffer, cx| buffer.undo_transaction(transaction_id, cx));
        return Ok(Saved::ChangedOnDisk);
    }
    // Nothing may happen between this look and the save, which takes the text at once.
    let save = project.update(cx, |project, cx| {
        is_only_change(buffer.read(cx), transaction_id, clean_version)
            .then(|| project.save_buffer(buffer.clone(), cx))
    });
    let Some(save) = save else {
        return Ok(Saved::UserEdits);
    };
    if let Err(error) = save.await {
        // Otherwise the next call would take the change for edits of the user.
        let is_undone = buffer.update(cx, |buffer, cx| {
            is_only_change(buffer, transaction_id, clean_version)
                && buffer.undo_transaction(transaction_id, cx)
        });
        return Err(error.context(if is_undone {
            "The file could not be saved, so the change is undone"
        } else {
            "The file is changed in the editor, but could not be saved"
        }));
    }
    Ok(Saved::Yes)
}

/// Whether nothing but this transaction has changed the text since a version, or since the text was
/// last saved or read.
fn is_only_change(
    buffer: &Buffer,
    transaction_id: TransactionId,
    clean_version: &clock::Global,
) -> bool {
    if !buffer.is_dirty() {
        return true;
    }
    let is_last = buffer
        .peek_undo_stack()
        .is_some_and(|entry| entry.transaction_id() == transaction_id);
    is_last
        && buffer
            .get_transaction(transaction_id)
            .is_some_and(|transaction| {
                !transaction.start.changed_since(clean_version)
                    || !transaction.start.changed_since(buffer.saved_version())
            })
}

/// The news of a change on the disk can come late, so this looks at the file itself.
async fn is_changed_on_disk(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &AsyncApp,
) -> bool {
    let (path, saved_mtime, has_conflict) = buffer.read_with(cx, |buffer, cx| {
        (
            File::from_dyn(buffer.file()).map(|file| file.abs_path(cx)),
            buffer.saved_mtime(),
            buffer.has_conflict(),
        )
    });
    let Some(path) = path else {
        return false;
    };
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    match fs.metadata(&path).await {
        Ok(Some(metadata)) => has_conflict || saved_mtime != Some(metadata.mtime),
        // Deleted, or not to be read.
        Ok(None) | Err(_) => true,
    }
}

pub(crate) fn path_of(buffer: &Buffer, cx: &gpui::App) -> String {
    match File::from_dyn(buffer.file()) {
        Some(file) => file.abs_path(cx).display().to_string(),
        None => "a text without a file".to_string(),
    }
}
