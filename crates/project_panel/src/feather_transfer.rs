//! Move, Copy and Safe Delete of the Project tool window, and the search for the usages of
//! files that Safe Delete and Find Usages share.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
    path::{Component, PathBuf},
    sync::Arc,
    time::Duration,
};

use editor::{Editor, MultibufferSelectionMode};
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, PromptLevel, SharedString, Window,
    actions,
};
use language::{Bias, Buffer, Point, SymbolKind, ToPoint as _};
use notifications::status_toast::StatusToast;
use project::{
    DocumentSymbol, Project, ProjectEntryId, ProjectPath, WorktreeId,
    search::{SearchQuery, SearchResult},
};
use settings::{Settings as _, update_settings_file};
use ui::prelude::*;
use util::{ResultExt as _, paths::PathMatcher, rel_path::RelPath};
use workspace::{
    feather_user_files::{UserFileChange, user_changed_files},
    notifications::NotifyResultExt as _,
};
use worktree::CreatedEntry;

use crate::{
    ProjectPanel, SelectedEntry,
    feather_dialog::{TransferAnswer, TransferDialog, TransferOptions},
    project_panel_settings::ProjectPanelSettings,
    undo::{Change, missing_parent_dirs},
};

/// Says which files and folders these changes made at the user's request.
pub(crate) fn report_created(
    project: &Entity<Project>,
    changes: &[Change],
    window: &Window,
    cx: &mut App,
) {
    let created = changes
        .iter()
        .filter_map(|change| match change {
            Change::Created(path) => Some(path.clone()),
            _ => None,
        })
        .collect();
    user_changed_files(
        project,
        UserFileChange::Created,
        created,
        window.window_handle(),
        cx,
    );
}

actions!(
    project_panel,
    [
        /// Moves the selected files and folders to another folder.
        MoveFiles,
        /// Copies the selected files and folders to another folder.
        CopyFiles,
        /// Deletes the selected files after a search for their usages.
        SafeDelete,
        /// Shows where the symbols of the selected files are used.
        FindUsagesOfFile,
    ]
);

/// The most files whose usages one search looks for.
const FILE_LIMIT: usize = 100;
/// The most symbols of one file that one search looks for.
const SYMBOL_LIMIT: usize = 200;
/// The most usages that the question before a deletion names.
const LINES_IN_QUESTION: usize = 10;
const SERVER_WAIT: Duration = Duration::from_millis(100);
const SERVER_WAIT_TRIES: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferKind {
    Move,
    Copy,
}

struct Transfer {
    from: SelectedEntry,
    from_path: ProjectPath,
    to: ProjectPath,
}

/// What a search for usages found, and why it may have missed some.
#[derive(Default)]
struct Usages {
    locations: HashMap<Entity<Buffer>, Vec<Range<Point>>>,
    lines: Vec<String>,
    problems: BTreeSet<&'static str>,
    /// Whether imports of the files were looked for in their text.
    searched_imports: bool,
}

const IMPORTS_BY_TEXT: &str = "Imports are looked for by a text search, which can miss some and \
                               cannot tell files of one name apart.";
/// The most names that the text search for imports looks for.
const IMPORTED_NAME_LIMIT: usize = 20;

const NO_SERVER: &str = "No language server looks after some of these files.";
const SERVER_NOT_READY: &str = "The language server did not start in time.";
const SERVER_BUSY: &str = "The language server is still working, so some usages may be missing.";
const SEARCH_FAILED: &str = "The language server could not answer.";
const TOO_MANY: &str = "There are too many files or symbols to search all of them.";

/// The entry of an id, in whichever folder of the project it is.
pub(crate) fn project_entry<'a>(
    project: &Project,
    entry_id: ProjectEntryId,
    cx: &'a App,
) -> Option<&'a project::Entry> {
    project
        .worktree_for_entry(entry_id, cx)?
        .read(cx)
        .entry_for_id(entry_id)
}

/// The symbols that others can use: the outer ones, and those inside of modules.
fn symbols_to_search(symbols: Vec<DocumentSymbol>, found: &mut Vec<DocumentSymbol>) {
    for mut symbol in symbols {
        let children = std::mem::take(&mut symbol.children);
        let holds_more = matches!(
            symbol.kind,
            SymbolKind::Module | SymbolKind::Namespace | SymbolKind::Package | SymbolKind::Object
        );
        found.push(symbol);
        if holds_more {
            symbols_to_search(children, found);
        }
    }
}

fn is_under(path: &ProjectPath, deleted: &[ProjectPath]) -> bool {
    deleted.iter().any(|deleted| {
        deleted.worktree_id == path.worktree_id && path.path.starts_with(&deleted.path)
    })
}

/// What imports call the deleted files and folders: the name of a file without its ending, or
/// the name of its folder for a file that stands for one.
fn imported_names(files: &[ProjectPath], deleted: &[ProjectPath]) -> BTreeSet<String> {
    let folders = deleted
        .iter()
        .filter(|deleted| !files.contains(deleted))
        .filter_map(|folder| folder.path.file_name());
    let file_names = files.iter().filter_map(|file| {
        let name = file.path.file_name()?;
        let stem = name.split('.').next().unwrap_or(name);
        match stem {
            "mod" | "index" | "__init__" => file.path.parent()?.file_name(),
            // Nothing imports these by their names.
            "lib" | "main" => None,
            stem => Some(stem),
        }
    });
    folders
        .chain(file_names)
        .filter(|name| name.len() > 1)
        .map(str::to_string)
        .collect()
}

/// Whether a line reads as one that imports something by this name. A text search knows no more.
fn is_import_of(line: &str, name: &str) -> bool {
    let is_part_of_name =
        |character: char| character.is_alphanumeric() || character == '_' || character == '-';
    let has_name = line.match_indices(name).any(|(start, found)| {
        let before = line
            .get(..start)
            .and_then(|before| before.chars().next_back());
        let after = line
            .get(start + found.len()..)
            .and_then(|after| after.chars().next());
        !before.is_some_and(is_part_of_name) && !after.is_some_and(is_part_of_name)
    });
    if !has_name {
        return false;
    }
    let mut statement = line.trim_start();
    // `pub use` and `pub(crate) mod`.
    if let Some(rest) = statement.strip_prefix("pub") {
        statement = rest
            .trim_start_matches(|character| character != ' ')
            .trim_start();
    }
    const STARTS: [&str; 9] = [
        "mod ",
        "use ",
        "import ",
        "from ",
        "#include ",
        "@import ",
        "} from ",
        "require ",
        "require_relative ",
    ];
    STARTS.iter().any(|start| statement.starts_with(start))
        || statement.starts_with("export ") && statement.contains(" from ")
        || statement.contains("require(")
        || statement.contains("import(")
}

/// Adds the lines of the project that import one of the deleted files or folders by name.
async fn search_imports(
    project: &Entity<Project>,
    files: &[ProjectPath],
    deleted: &[ProjectPath],
    usages: &mut Usages,
    seen: &mut HashSet<(ProjectPath, u32)>,
    cx: &mut AsyncWindowContext,
) {
    let names = imported_names(files, deleted);
    if names.len() > IMPORTED_NAME_LIMIT {
        usages.problems.insert(TOO_MANY);
    }
    for name in names.iter().take(IMPORTED_NAME_LIMIT) {
        let query = SearchQuery::text(
            name,
            true,
            true,
            false,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            None,
        );
        let Some(query) = query.log_err() else {
            usages.problems.insert(SEARCH_FAILED);
            continue;
        };
        usages.searched_imports = true;
        let search = project.update(cx, |project, cx| project.search(query, cx));
        // Dropping the task stops the search.
        let _search_task = search.task_handle;
        let results = search.rx;
        while let Ok(result) = results.recv().await {
            let SearchResult::Buffer { buffer, ranges } = result else {
                continue;
            };
            let found = buffer.read_with(cx, |buffer, cx| {
                let file = project::File::from_dyn(buffer.file())?;
                let path = ProjectPath {
                    worktree_id: file.worktree_id(cx),
                    path: file.path.clone(),
                };
                let snapshot = buffer.snapshot();
                let lines = ranges
                    .iter()
                    .map(|range| {
                        let start = range.start.to_point(&snapshot);
                        let end = range.end.to_point(&snapshot);
                        let line_start = Point::new(start.row, 0);
                        let line_end = Point::new(start.row, snapshot.line_len(start.row));
                        let text: String = snapshot.text_for_range(line_start..line_end).collect();
                        (start..end, text)
                    })
                    .collect::<Vec<_>>();
                Some((path, lines))
            });
            let Some((path, lines)) = found else {
                continue;
            };
            if is_under(&path, deleted) {
                continue;
            }
            for (range, text) in lines {
                if !is_import_of(&text, name) || !seen.insert((path.clone(), range.start.row)) {
                    continue;
                }
                let shown: String = text.trim().chars().take(60).collect();
                usages.lines.push(format!(
                    "{}:{}  {shown}  (text search)",
                    path.path.as_unix_str(),
                    range.start.row + 1
                ));
                usages
                    .locations
                    .entry(buffer.clone())
                    .or_default()
                    .push(range);
            }
        }
    }
}

/// Asks the language servers for the usages of the symbols of `files`, outside of `deleted`,
/// and searches the text for imports.
async fn search_usages(
    project: Entity<Project>,
    files: Vec<ProjectPath>,
    deleted: Vec<ProjectPath>,
    cx: &mut AsyncWindowContext,
) -> Usages {
    let mut usages = Usages::default();
    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    let mut seen = HashSet::new();
    let mut seen_rows = HashSet::new();
    for file in files.iter().cloned() {
        let open = project.update(cx, |project, cx| project.open_buffer(file, cx));
        let Some(buffer) = open.await.log_err() else {
            usages.problems.insert(SEARCH_FAILED);
            continue;
        };
        // The language of a buffer that was just opened is found a moment later.
        let mut language = None;
        for _ in 0..SERVER_WAIT_TRIES / 5 {
            language = buffer.read_with(cx, |buffer, _| buffer.language().cloned());
            if language.is_some() {
                break;
            }
            cx.background_executor().timer(SERVER_WAIT).await;
        }
        let has_server = language.is_some_and(|language| {
            project.read_with(cx, |project, _| {
                !project
                    .languages()
                    .lsp_adapters(&language.name())
                    .is_empty()
            })
        });
        if !has_server {
            usages.problems.insert(NO_SERVER);
            continue;
        }
        let _registration = project.update(cx, |project, cx| {
            project.register_buffer_with_language_servers(&buffer, cx)
        });
        let mut is_ready = false;
        for _ in 0..SERVER_WAIT_TRIES {
            is_ready = buffer.update(cx, |buffer, cx| {
                lsp_store.update(cx, |lsp_store, cx| {
                    lsp_store
                        .running_language_servers_for_local_buffer(buffer, cx)
                        .any(|(_, server)| {
                            let capabilities = server.capabilities();
                            capabilities
                                .document_symbol_provider
                                .is_some_and(|provider| provider != lsp::OneOf::Left(false))
                                && capabilities
                                    .references_provider
                                    .is_some_and(|provider| provider != lsp::OneOf::Left(false))
                        })
                })
            });
            if is_ready {
                break;
            }
            cx.background_executor().timer(SERVER_WAIT).await;
        }
        if !is_ready {
            usages.problems.insert(SERVER_NOT_READY);
            continue;
        }
        let symbols = project.update(cx, |project, cx| project.document_symbols(&buffer, cx));
        let Some(symbols) = symbols.await.log_err() else {
            usages.problems.insert(SEARCH_FAILED);
            continue;
        };
        let mut searched = Vec::new();
        symbols_to_search(symbols, &mut searched);
        if searched.len() > SYMBOL_LIMIT {
            usages.problems.insert(TOO_MANY);
            searched.truncate(SYMBOL_LIMIT);
        }
        for symbol in searched {
            let position = buffer.read_with(cx, |buffer, _| {
                buffer.clip_point_utf16(symbol.selection_range.start, Bias::Left)
            });
            let references =
                project.update(cx, |project, cx| project.references(&buffer, position, cx));
            let Some(Some(locations)) = references.await.log_err() else {
                usages.problems.insert(SEARCH_FAILED);
                continue;
            };
            for location in locations {
                let found = location.buffer.read_with(cx, |buffer, cx| {
                    let file = project::File::from_dyn(buffer.file())?;
                    let path = ProjectPath {
                        worktree_id: file.worktree_id(cx),
                        path: file.path.clone(),
                    };
                    let snapshot = buffer.snapshot();
                    let start = location.range.start.to_point(&snapshot);
                    let end = location.range.end.to_point(&snapshot);
                    let line_start = Point::new(start.row, 0);
                    let line_end = Point::new(start.row, snapshot.line_len(start.row));
                    let text: String = snapshot.text_for_range(line_start..line_end).collect();
                    Some((path, start..end, text))
                });
                let Some((path, range, text)) = found else {
                    continue;
                };
                if is_under(&path, &deleted) || !seen.insert((path.clone(), range.start)) {
                    continue;
                }
                seen_rows.insert((path.clone(), range.start.row));
                let shown: String = text.trim().chars().take(60).collect();
                usages.lines.push(format!(
                    "{}:{}  {shown}",
                    path.path.as_unix_str(),
                    range.start.row + 1
                ));
                usages
                    .locations
                    .entry(location.buffer)
                    .or_default()
                    .push(range);
            }
        }
    }
    // A server does not name the line that imports a file, such as `mod library;`.
    search_imports(&project, &files, &deleted, &mut usages, &mut seen_rows, cx).await;
    let is_busy = project.read_with(cx, |project, cx| {
        project
            .language_server_statuses(cx)
            .any(|(_, status)| !status.pending_work.is_empty())
    });
    if is_busy {
        usages.problems.insert(SERVER_BUSY);
    }
    usages
}

impl ProjectPanel {
    /// The files of the entries, those in their folders included, without the files that git
    /// ignores. The flag tells that there are more than `limit`.
    pub(crate) fn files_of_entries(
        &self,
        entries: &BTreeSet<SelectedEntry>,
        limit: usize,
        cx: &App,
    ) -> (Vec<ProjectPath>, bool) {
        let project = self.project.read(cx);
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        for selected in entries {
            let Some(worktree) = project.worktree_for_id(selected.worktree_id, cx) else {
                continue;
            };
            let snapshot = worktree.read(cx).snapshot();
            let Some(entry) = snapshot.entry_for_id(selected.entry_id) else {
                continue;
            };
            // The entry itself, or the files in it.
            let found: Vec<&project::Entry> = if entry.is_file() {
                vec![entry]
            } else {
                snapshot
                    .entries(false, 0)
                    .filter(|file| file.is_file() && file.path.starts_with(&entry.path))
                    .collect()
            };
            for file in found {
                if !seen.insert((selected.worktree_id, file.id)) {
                    continue;
                }
                if files.len() == limit {
                    return (files, true);
                }
                files.push(ProjectPath {
                    worktree_id: selected.worktree_id,
                    path: file.path.clone(),
                });
            }
        }
        (files, false)
    }

    pub(crate) fn feather_toast(
        &self,
        message: impl Into<SharedString>,
        icon: IconName,
        cx: &mut Context<Self>,
    ) -> Entity<StatusToast> {
        let toast = StatusToast::new(message.into(), cx, move |this, _| {
            this.icon(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                .dismiss_button(true)
        });
        self.workspace
            .update(cx, |workspace, cx| {
                workspace.toggle_status_toast(toast.clone(), cx);
            })
            .log_err();
        toast
    }

    fn entry_name(&self, selected: &SelectedEntry, cx: &App) -> Option<String> {
        self.project
            .read(cx)
            .path_for_entry(selected.entry_id, cx)?
            .path
            .file_name()
            .map(str::to_string)
    }

    fn describe_entries(&self, entries: &BTreeSet<SelectedEntry>, cx: &App) -> String {
        let Some(only) = entries.iter().next().filter(|_| entries.len() == 1) else {
            return format!("{} items", entries.len());
        };
        let is_dir = project_entry(self.project.read(cx), only.entry_id, cx)
            .is_some_and(|entry| entry.is_dir());
        let kind = if is_dir { "directory" } else { "file" };
        let name = self.entry_name(only, cx).unwrap_or_default();
        format!("{kind} {name}")
    }

    pub(crate) fn move_files(
        &mut self,
        _: &MoveFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.disjoint_effective_entries_excluding_roots(cx);
        self.open_transfer_dialog(TransferKind::Move, entries, None, false, window, cx);
    }

    pub(crate) fn copy_files(
        &mut self,
        _: &CopyFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.disjoint_effective_entries_excluding_roots(cx);
        self.open_transfer_dialog(TransferKind::Copy, entries, None, false, window, cx);
    }

    /// Asks where the dragged entries go before anything happens to them.
    pub(crate) fn ask_before_drop(
        &mut self,
        mut entries: BTreeSet<SelectedEntry>,
        target_entry_id: ProjectEntryId,
        kind: TransferKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.read(cx);
        let Some(target) = project.path_for_entry(target_entry_id, cx) else {
            return;
        };
        let is_file =
            project_entry(project, target_entry_id, cx).is_some_and(|entry| entry.is_file());
        let directory: Arc<RelPath> = if is_file {
            target
                .path
                .parent()
                .map_or_else(RelPath::empty_arc, Into::into)
        } else {
            target.path.clone()
        };
        if kind == TransferKind::Move {
            entries.retain(|selected| {
                project
                    .path_for_entry(selected.entry_id, cx)
                    .is_some_and(|source| {
                        source.worktree_id != target.worktree_id
                            || source.path.parent() != Some(directory.as_ref())
                    })
            });
        }
        let destination = (target.worktree_id, directory);
        self.open_transfer_dialog(kind, entries, Some(destination), true, window, cx);
    }

    fn open_transfer_dialog(
        &mut self,
        kind: TransferKind,
        entries: BTreeSet<SelectedEntry>,
        destination: Option<(WorktreeId, Arc<RelPath>)>,
        is_after_drop: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.read(cx);
        let Some(first) = entries.iter().next().copied() else {
            return;
        };
        let Some(first_path) = project.path_for_entry(first.entry_id, cx) else {
            return;
        };
        let (worktree_id, directory) = destination.unwrap_or_else(|| {
            (
                first_path.worktree_id,
                first_path
                    .path
                    .parent()
                    .map_or_else(RelPath::empty_arc, Into::into),
            )
        });
        let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
            return;
        };
        let directory = worktree.read(cx).absolutize(&directory);
        let lsp_store = project.lsp_store();
        let offers_references = kind == TransferKind::Move
            && entries.iter().any(|selected| {
                let Some(worktree) = project.worktree_for_id(selected.worktree_id, cx) else {
                    return false;
                };
                let worktree = worktree.read(cx);
                worktree
                    .entry_for_id(selected.entry_id)
                    .is_some_and(|entry| {
                        lsp_store.read(cx).updates_references_on_rename(
                            selected.worktree_id,
                            &worktree.absolutize(&entry.path),
                            entry.is_dir(),
                        )
                    })
            });
        let verb = match kind {
            TransferKind::Move => "Move",
            TransferKind::Copy => "Copy",
        };
        let options = TransferOptions {
            title: verb.into(),
            message: format!("{verb} {}", self.describe_entries(&entries, cx)).into(),
            confirm_label: match kind {
                TransferKind::Move => "Refactor".into(),
                TransferKind::Copy => "OK".into(),
            },
            name: (kind == TransferKind::Copy && entries.len() == 1)
                .then(|| self.entry_name(&first, cx))
                .flatten(),
            directory: directory.to_string_lossy().into_owned(),
            offers_references,
            offers_do_not_ask: is_after_drop,
        };
        let panel = cx.weak_entity();
        let on_confirm = move |answer: TransferAnswer, window: &mut Window, cx: &mut App| {
            panel
                .update(cx, |panel, cx| {
                    panel.confirm_transfer(kind, &entries, worktree_id, &answer, window, cx)
                })
                .unwrap_or_else(|error| Err(error.to_string()))
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| {
                        TransferDialog::new(options, on_confirm, window, cx)
                    });
                })
                .log_err();
        });
    }

    /// The folder that was typed, which has to be in the project.
    fn parse_directory(
        &self,
        text: &str,
        worktree_id: WorktreeId,
        cx: &App,
    ) -> Result<(WorktreeId, Arc<RelPath>), String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("Enter a directory.".to_string());
        }
        let project = self.project.read(cx);
        let typed = PathBuf::from(text);
        let absolute = if typed.is_absolute() {
            typed
        } else {
            let Some(worktree) = project.worktree_for_id(worktree_id, cx) else {
                return Err("The project folder is gone.".to_string());
            };
            worktree.read(cx).abs_path().join(typed)
        };
        if absolute
            .components()
            .any(|component| component == Component::ParentDir)
        {
            return Err("Enter the directory without \"..\".".to_string());
        }
        let Some((worktree, path)) = project
            .find_worktree(&absolute, cx)
            .filter(|(worktree, _)| worktree.read(cx).is_visible())
        else {
            return Err("The directory is outside of the project.".to_string());
        };
        let worktree = worktree.read(cx);
        if worktree
            .entry_for_path(&path)
            .is_some_and(|entry| entry.is_file())
        {
            return Err(format!("\"{text}\" is a file."));
        }
        Ok((worktree.id(), path))
    }

    fn plan_transfers(
        &self,
        kind: TransferKind,
        entries: &BTreeSet<SelectedEntry>,
        (worktree_id, directory): (WorktreeId, Arc<RelPath>),
        new_name: Option<&str>,
        cx: &App,
    ) -> Result<Vec<Transfer>, String> {
        let project = self.project.read(cx);
        let Some(destination) = project.worktree_for_id(worktree_id, cx) else {
            return Err("The project folder is gone.".to_string());
        };
        let destination = destination.read(cx);
        let mut transfers = Vec::new();
        let mut targets = HashSet::new();
        for selected in entries {
            let Some(from_path) = project.path_for_entry(selected.entry_id, cx) else {
                return Err("A file that was selected is gone.".to_string());
            };
            let is_dir =
                project_entry(project, selected.entry_id, cx).is_some_and(|entry| entry.is_dir());
            let name = match new_name {
                Some(name) => name.trim(),
                None => from_path.path.file_name().unwrap_or_default(),
            };
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
                return Err("Enter the name of the file, without a directory.".to_string());
            }
            let Ok(name_path) = RelPath::from_unix_str(name) else {
                return Err(format!("\"{name}\" is not a name for a file."));
            };
            let path: Arc<RelPath> = directory.join(name_path).into();
            let is_same_worktree = from_path.worktree_id == worktree_id;
            if is_same_worktree && path == from_path.path {
                match kind {
                    TransferKind::Move => continue,
                    TransferKind::Copy => {
                        return Err(format!("\"{name}\" cannot be copied onto itself."));
                    }
                }
            }
            if is_dir && is_same_worktree && path.starts_with(&from_path.path) {
                return Err(format!("A directory cannot go into itself: \"{name}\"."));
            }
            // A change of the case alone is the same entry where the case does not count.
            let existing = destination
                .entry_for_path(&path)
                .is_some_and(|entry| entry.id != selected.entry_id);
            if existing || !targets.insert(path.clone()) {
                return Err(format!(
                    "\"{name}\" already exists in the directory. Choose another one."
                ));
            }
            transfers.push(Transfer {
                from: *selected,
                from_path,
                to: ProjectPath { worktree_id, path },
            });
        }
        Ok(transfers)
    }

    fn confirm_transfer(
        &mut self,
        kind: TransferKind,
        entries: &BTreeSet<SelectedEntry>,
        worktree_id: WorktreeId,
        answer: &TransferAnswer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let destination = self.parse_directory(&answer.directory, worktree_id, cx)?;
        let transfers =
            self.plan_transfers(kind, entries, destination, answer.name.as_deref(), cx)?;
        if answer.do_not_ask {
            update_settings_file(self.fs.clone(), cx, |settings, _| {
                settings.project_panel.get_or_insert_default().confirm_move = Some(false);
            });
        }
        self.run_transfers(kind, transfers, answer.search_references, window, cx);
        Ok(())
    }

    fn run_transfers(
        &mut self,
        kind: TransferKind,
        transfers: Vec<Transfer>,
        update_references: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut changes = Vec::new();
            let mut last = None;
            for transfer in transfers {
                let Transfer {
                    from,
                    from_path,
                    to,
                } = transfer;
                let missing = project.read_with(cx, |project, cx| {
                    project
                        .worktree_for_id(to.worktree_id, cx)
                        .map(|worktree| {
                            missing_parent_dirs(worktree.read(cx), to.worktree_id, &to.path)
                        })
                        .unwrap_or_default()
                });
                let entry = match kind {
                    TransferKind::Move => {
                        let rename = project.update(cx, |project, cx| {
                            project.rename_entry_updating_references(
                                from.entry_id,
                                to.clone(),
                                update_references,
                                cx,
                            )
                        });
                        match rename
                            .await
                            .notify_workspace_async_err(workspace.clone(), cx)
                        {
                            Some(CreatedEntry::Included(entry)) => Some(entry),
                            _ => None,
                        }
                    }
                    TransferKind::Copy => {
                        // A copy does not make the folders that it goes into.
                        if let Some(parent) = missing.first().cloned() {
                            let create = project
                                .update(cx, |project, cx| project.create_entry(parent, true, cx));
                            if create
                                .await
                                .notify_workspace_async_err(workspace.clone(), cx)
                                .is_none()
                            {
                                continue;
                            }
                        }
                        let copy = project.update(cx, |project, cx| {
                            project.copy_entry(from.entry_id, to.clone(), cx)
                        });
                        copy.await
                            .notify_workspace_async_err(workspace.clone(), cx)
                            .flatten()
                    }
                };
                let Some(entry) = entry else {
                    continue;
                };
                // The folders first, so that undo removes what is in them before them.
                changes.extend(missing.into_iter().rev().map(Change::DirCreated));
                changes.push(match kind {
                    TransferKind::Move => Change::Renamed(from_path, to.clone()),
                    TransferKind::Copy => Change::Created(to.clone()),
                });
                last = Some((to.worktree_id, entry.id));
            }
            this.update_in(cx, |this, window, cx| {
                report_created(&this.project, &changes, window, cx);
                this.undo_manager.record(changes).log_err();
                let Some((worktree_id, entry_id)) = last else {
                    return;
                };
                this.marked_entries.clear();
                this.expand_entry(worktree_id, entry_id, cx);
                this.update_visible_entries(Some((worktree_id, entry_id)), false, true, window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    /// The entries that an operation on files is for, without the roots of the project.
    fn entries_to_search(&self, cx: &App) -> BTreeSet<SelectedEntry> {
        self.effective_entries()
            .into_iter()
            .filter(|selected| {
                project_entry(self.project.read(cx), selected.entry_id, cx).is_some()
            })
            .collect()
    }

    fn start_usage_search(
        &mut self,
        entries: BTreeSet<SelectedEntry>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, BTreeSet<SelectedEntry>, Usages, &mut Window, &mut Context<Self>)
        + 'static,
    ) {
        let (files, is_cut_off) = self.files_of_entries(&entries, FILE_LIMIT, cx);
        let deleted = {
            let project = self.project.read(cx);
            entries
                .iter()
                .filter_map(|selected| project.path_for_entry(selected.entry_id, cx))
                .collect()
        };
        let message = format!(
            "Searching for usages of {}…",
            self.describe_entries(&entries, cx)
        );
        let toast = self.feather_toast(message, IconName::MagnifyingGlass, cx);
        let project = self.project.clone();
        self.feather.usage_search = Some(cx.spawn_in(window, async move |this, cx| {
            let mut usages = search_usages(project, files, deleted, cx).await;
            if is_cut_off {
                usages.problems.insert(TOO_MANY);
            }
            this.update_in(cx, |this, window, cx| {
                this.feather.usage_search = None;
                toast.update(cx, |_, cx| cx.emit(DismissEvent));
                then(this, entries, usages, window, cx);
            })
            .log_err();
        }));
    }

    pub(crate) fn safe_delete(
        &mut self,
        _: &SafeDelete,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.disjoint_effective_entries_excluding_roots(cx);
        if entries.is_empty() {
            return;
        }
        self.start_usage_search(entries, window, cx, Self::ask_to_delete);
    }

    fn ask_to_delete(
        &mut self,
        entries: BTreeSet<SelectedEntry>,
        usages: Usages,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let what = self.describe_entries(&entries, cx);
        let project = self.project.read(cx);
        let dirty = entries
            .iter()
            .filter_map(|selected| project.path_for_entry(selected.entry_id, cx))
            .flat_map(|deleted| {
                project
                    .dirty_buffers(cx)
                    .filter(move |path| is_under(path, std::slice::from_ref(&deleted)))
            })
            .count();
        let mut detail = Vec::new();
        let count = usages.lines.len();
        let (message, buttons): (String, &[&str]) = if count > 0 {
            let noun = if count == 1 { "usage" } else { "usages" };
            detail.push(format!("{count} {noun} of {what}:"));
            detail.extend(usages.lines.iter().take(LINES_IN_QUESTION).cloned());
            if count > LINES_IN_QUESTION {
                detail.push(format!("and {} more", count - LINES_IN_QUESTION));
            }
            (
                "Usages Detected".to_string(),
                &["View Usages", "Delete Anyway", "Cancel"],
            )
        } else if usages.problems.is_empty() {
            detail.push("No usages were found.".to_string());
            (format!("Delete {what}?"), &["Delete", "Cancel"])
        } else {
            detail.push("Usages could not be searched completely.".to_string());
            (format!("Delete {what}?"), &["Delete Anyway", "Cancel"])
        };
        detail.extend(usages.problems.iter().map(|problem| problem.to_string()));
        if usages.searched_imports {
            detail.push(IMPORTS_BY_TEXT.to_string());
        }
        if dirty > 0 {
            detail.push("Unsaved changes will be lost.".to_string());
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(&detail.join("\n")),
            buttons,
            cx,
        );
        let buttons = buttons
            .iter()
            .map(|button| button.to_string())
            .collect::<Vec<_>>();
        cx.spawn_in(window, async move |this, cx| {
            let chosen = answer
                .await
                .ok()
                .and_then(|index| buttons.get(index).cloned());
            this.update_in(cx, |this, window, cx| match chosen.as_deref() {
                Some("View Usages") => this.show_usages(usages, window, cx),
                Some("Delete" | "Delete Anyway") => {
                    let trash = !this.project.read(cx).is_via_collab();
                    this.remove_entries(entries, trash, true, window, cx);
                }
                _ => {}
            })
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn find_usages_of_file(
        &mut self,
        _: &FindUsagesOfFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.entries_to_search(cx);
        if entries.is_empty() {
            return;
        }
        self.start_usage_search(entries, window, cx, |this, entries, usages, window, cx| {
            if usages.lines.is_empty() {
                let mut message = format!(
                    "No usages of {} were found.",
                    this.describe_entries(&entries, cx)
                );
                for problem in &usages.problems {
                    message.push(' ');
                    message.push_str(problem);
                }
                this.feather_toast(message, IconName::Info, cx);
            } else {
                this.show_usages(usages, window, cx);
            }
        });
    }

    fn show_usages(&mut self, usages: Usages, window: &mut Window, cx: &mut Context<Self>) {
        if usages.locations.is_empty() {
            return;
        }
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    Editor::open_locations_in_multibuffer(
                        workspace,
                        usages.locations.into_iter().collect(),
                        "Usages".to_string(),
                        false,
                        false,
                        MultibufferSelectionMode::First,
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }

    /// Stops a search for usages. Returns whether one ran.
    pub(crate) fn cancel_usage_search(&mut self) -> bool {
        self.feather.usage_search.take().is_some()
    }
}

/// Whether drag and drop asks first.
pub(crate) fn confirms_drop(cx: &App) -> bool {
    ProjectPanelSettings::get_global(cx).confirm_move
}

#[cfg(test)]
mod import_tests {
    use super::is_import_of;

    #[test]
    fn test_lines_that_import_a_file_by_name() {
        for line in [
            "mod library;",
            "pub(crate) mod library;",
            "pub use crate::library::used;",
            "import { used } from \"./library\";",
            "} from './library';",
            "export * from './library';",
            "const used = require('./library');",
            "from package.library import used",
            "#include \"library.h\"",
        ] {
            assert!(is_import_of(line, "library"), "{line}");
        }
        for line in [
            "let library = 1;",
            "// the library is described here",
            "import { used } from \"./library-extra\";",
            "export const library = 2;",
            "mod libraries;",
        ] {
            assert!(!is_import_of(line, "library"), "{line}");
        }
    }
}
