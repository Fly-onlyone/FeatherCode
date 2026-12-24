//! The list of versions of a file, a folder or a selection, beside the difference to what the
//! files are now.

use std::{
    any::TypeId,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use buffer_diff::{BufferDiff, RestoreDiffOperations};
use collections::{BTreeMap, HashMap, HashSet};
use editor::{
    DiffHunkRenderer, Editor, EditorEvent, EditorSettings, MultiBuffer, SplittableEditor,
};
use file_icons::FileIcons;
use gpui::{
    AnyElement, AnyEntity, App, AppContext as _, AsyncWindowContext, Context, Div, Entity,
    EntityId, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, PromptLevel, Render,
    ScrollStrategy, SharedString, Stateful, Subscription, Task, UniformListScrollHandle,
    WeakEntity, Window, container_query, uniform_list,
};
use language::{Buffer, BufferEvent, Capability, OffsetRangeExt as _, Point, Rope};
use project::{Project, ProjectEntryId, ProjectPath, feather_local_history::is_available};
use settings::Settings as _;
use ui::{Button, Divider, ListItem, Metrics, Tooltip, field_shape, prelude::*};
use util::ResultExt as _;
use workspace::{
    Item, ItemHandle as _, Workspace,
    item::{ItemEvent, SaveOptions},
    searchable::SearchableItemHandle,
};
use zed_actions::local_history::{
    PutLabel, RecentlyDeleted, ShowHistory, ShowHistoryForSelection, ShowProjectHistory,
};

use crate::{
    LocalHistory, LocalHistoryEvent, format_time, project_folders,
    revert::{self, FileRevert},
    show_notice,
    store::{Cause, FileHistory, FileState, History, HistoryStore, Revision, Scope, path_key},
};

const REVISIONS_WIDTH_REMS: f32 = 22.;
const FILES_WIDTH_REMS: f32 = 18.;
/// Below this width the versions are above the difference, not beside it.
const WIDE_VIEW_REMS: f32 = 44.;
/// The button "Revert" of a change with the space around it.
const REVERT_BUTTON_WIDTH_REMS: f32 = 4.5;
const RELOAD_DELAY: Duration = Duration::from_millis(300);
const DIFF_DELAY: Duration = Duration::from_millis(250);
/// How many of the newest moments are looked at for one that differs from now.
const REVISIONS_TO_COMPARE: usize = 50;
/// The text of each version is read to find the selected lines in it.
const VERSIONS_OF_SELECTION: usize = 500;

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, action: &ShowHistory, window, cx| {
        match target_of_entry(workspace, action.entry_id, cx) {
            Some(target) => LocalHistoryView::open(target, workspace, window, cx),
            None => show_notice(
                "There is no local history here: it covers the files of a project on this computer.",
                cx,
            ),
        }
    });
    workspace.register_action(|workspace, _: &ShowHistoryForSelection, window, cx| {
        match target_of_selection(workspace, cx) {
            Some(target) => LocalHistoryView::open(target, workspace, window, cx),
            None => show_notice(
                "Select lines in a file of the project to see their local history.",
                cx,
            ),
        }
    });
    workspace.register_action(|workspace, _: &ShowProjectHistory, window, cx| {
        let project = workspace.project().clone();
        let folders = project_folders(&project, cx);
        if folders.is_empty() || !is_available(project.read(cx), cx) {
            show_notice(
                "There is no local history here: it covers the files of a project on this computer.",
                cx,
            );
            return;
        }
        let target = Target::Folder {
            name: "Project".into(),
            paths: folders,
        };
        LocalHistoryView::open(target, workspace, window, cx);
    });
}

fn target_of_entry(workspace: &Workspace, entry_id: Option<u64>, cx: &App) -> Option<Target> {
    let project = workspace.project().read(cx);
    if !is_available(project, cx) {
        return None;
    }
    let project_path = match entry_id {
        Some(entry_id) => project.path_for_entry(ProjectEntryId::from_proto(entry_id), cx)?,
        None => workspace.active_item(cx)?.project_path(cx)?,
    };
    let worktree = project.worktree_for_id(project_path.worktree_id, cx)?;
    if !worktree.read(cx).is_visible() {
        return None;
    }
    let path = project.absolute_path(&project_path, cx)?;
    let is_folder = project
        .entry_for_path(&project_path, cx)
        .is_some_and(|entry| entry.is_dir());
    Some(if is_folder {
        Target::Folder {
            name: file_name(&path),
            paths: vec![path],
        }
    } else {
        Target::File {
            path,
            selection: None,
        }
    })
}

fn target_of_selection(workspace: &Workspace, cx: &App) -> Option<Target> {
    let project = workspace.project().read(cx);
    if !is_available(project, cx) {
        return None;
    }
    let editor = workspace.active_item_as::<Editor>(cx)?;
    let editor = editor.read(cx);
    let multibuffer = editor.buffer().read(cx);
    let snapshot = multibuffer.snapshot(cx);
    let (buffer_snapshot, range) =
        snapshot.anchor_range_to_buffer_anchor_range(editor.selections.newest_anchor().range())?;
    let buffer = multibuffer.buffer(buffer_snapshot.remote_id())?;
    let file = project::File::from_dyn(buffer.read(cx).file())?;
    if !file.worktree.read(cx).is_visible() {
        return None;
    }
    let project_path = ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path.clone(),
    };
    Some(Target::File {
        path: project.absolute_path(&project_path, cx)?,
        selection: Some(SelectedLines {
            rows: rows_of(range.to_point(buffer_snapshot)),
            buffer,
        }),
    })
}

/// A selection that ends at the start of a line does not include that line.
fn rows_of(range: Range<Point>) -> Range<u32> {
    let end = if range.end.column == 0 && range.end.row > range.start.row {
        range.end.row
    } else {
        range.end.row + 1
    };
    range.start.row..end
}

fn file_name(path: &Path) -> SharedString {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
        .into()
}

#[derive(Clone, PartialEq)]
pub(crate) struct SelectedLines {
    pub buffer: Entity<Buffer>,
    pub rows: Range<u32>,
}

#[derive(Clone, PartialEq)]
pub(crate) enum Target {
    File {
        path: PathBuf,
        selection: Option<SelectedLines>,
    },
    Folder {
        name: SharedString,
        paths: Vec<PathBuf>,
    },
}

impl Target {
    fn is_file(&self) -> bool {
        matches!(self, Self::File { .. })
    }

    fn name(&self) -> SharedString {
        match self {
            Self::File {
                path,
                selection: Some(selection),
            } => format!(
                "{}:{}-{}",
                file_name(path),
                selection.rows.start + 1,
                selection.rows.end
            )
            .into(),
            Self::File { path, .. } => file_name(path),
            Self::Folder { name, .. } => name.clone(),
        }
    }

    fn scope(&self) -> Scope {
        let paths = match self {
            Self::File { path, .. } => std::slice::from_ref(path),
            Self::Folder { paths, .. } => paths.as_slice(),
        };
        Scope {
            keys: paths.iter().filter_map(|path| path_key(path)).collect(),
            is_file: self.is_file(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChangeKind {
    Changed,
    /// The file is gone now.
    Deleted,
    /// The file was not there then.
    Added,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChangedFile {
    pub path: PathBuf,
    pub kind: ChangeKind,
    pub state: FileState,
}

/// The files that are different now from what they were at the moment of the revision.
pub(crate) fn changed_files(files: &[FileHistory], revision: i64) -> Vec<ChangedFile> {
    files
        .iter()
        .filter_map(|file| {
            let state = file.state_at(revision);
            let kind = match (state, file.latest()) {
                (FileState::Content(old), FileState::Content(new)) if old != new => {
                    ChangeKind::Changed
                }
                (FileState::Content(_), FileState::Missing) => ChangeKind::Deleted,
                (FileState::Missing, FileState::Content(_)) => ChangeKind::Added,
                _ => return None,
            };
            Some(ChangedFile {
                path: file.path.clone(),
                kind,
                state,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TreeRow {
    pub name: SharedString,
    pub depth: usize,
    /// A position in the changed files; a folder has none.
    pub file: Option<usize>,
}

/// The changed files under their folders. Folders that contain only one folder share its row.
pub(crate) fn tree_rows(files: &[ChangedFile], roots: &[PathBuf]) -> Vec<TreeRow> {
    #[derive(Default)]
    struct Folder {
        folders: BTreeMap<String, Folder>,
        files: Vec<(SharedString, usize)>,
    }

    fn add_rows(folder: &Folder, depth: usize, rows: &mut Vec<TreeRow>) {
        for (name, child) in &folder.folders {
            let mut name = name.clone();
            let mut child = child;
            while child.files.is_empty()
                && child.folders.len() == 1
                && let Some((next_name, next)) = child.folders.iter().next()
            {
                name = format!("{name}/{next_name}");
                child = next;
            }
            rows.push(TreeRow {
                name: name.into(),
                depth,
                file: None,
            });
            add_rows(child, depth + 1, rows);
        }
        for (name, file) in &folder.files {
            rows.push(TreeRow {
                name: name.clone(),
                depth,
                file: Some(*file),
            });
        }
    }

    let mut tree = Folder::default();
    for (index, file) in files.iter().enumerate() {
        let root = roots.iter().find(|root| file.path.starts_with(root));
        let relative = root
            .and_then(|root| file.path.strip_prefix(root).ok())
            .unwrap_or(&file.path);
        let mut folder = &mut tree;
        if roots.len() > 1
            && let Some(root) = root
        {
            folder = folder
                .folders
                .entry(file_name(root).to_string())
                .or_default();
        }
        for component in relative.parent().into_iter().flat_map(Path::components) {
            let name = component.as_os_str().to_string_lossy().into_owned();
            folder = folder.folders.entry(name).or_default();
        }
        folder.files.push((file_name(&file.path), index));
    }
    let mut rows = Vec::new();
    add_rows(&tree, 0, &mut rows);
    rows
}

/// Where rows of the old text are in the new one.
fn map_rows(hunks: &[(Range<u32>, Range<u32>)], rows: Range<u32>) -> Range<u32> {
    let shifted = |row: u32, offset: i64| u32::try_from(i64::from(row) + offset).unwrap_or(0);
    let offset_after = |old: &Range<u32>, new: &Range<u32>| i64::from(new.end) - i64::from(old.end);

    let mut offset = 0;
    let mut start = None;
    for (old, new) in hunks {
        if old.end <= rows.start {
            offset = offset_after(old, new);
        } else {
            if old.start <= rows.start {
                start = Some(new.start);
            }
            break;
        }
    }
    let start = start.unwrap_or_else(|| shifted(rows.start, offset));

    let mut offset = 0;
    let mut end = None;
    for (old, new) in hunks {
        if old.start >= rows.end {
            break;
        }
        if old.end > rows.end {
            end = Some(new.end);
            break;
        }
        offset = offset_after(old, new);
    }
    let end = end.unwrap_or_else(|| shifted(rows.end, offset));
    start..end.max(start)
}

/// The versions, given with the newest first, after which the lines were different. `None` is a
/// moment at which the file was gone.
pub(crate) fn revisions_of_rows(
    current_text: &str,
    rows: Range<u32>,
    versions: &[(i64, Option<String>)],
) -> HashSet<i64> {
    let mut text = current_text;
    let mut rows = rows;
    let mut fragments: Vec<(i64, Option<Vec<&str>>)> = Vec::new();
    for (revision, version) in versions {
        let fragment = version.as_deref().map(|version| {
            rows = map_rows(&language::line_diff(text, version), rows.clone());
            text = version;
            version
                .lines()
                .skip(rows.start as usize)
                .take(rows.len())
                .collect()
        });
        fragments.push((*revision, fragment));
    }
    fragments
        .iter()
        .enumerate()
        .filter(|(index, (_, fragment))| {
            fragments
                .get(index + 1)
                .is_none_or(|(_, older)| older != fragment)
        })
        .map(|(_, (revision, _))| *revision)
        .collect()
}

/// Blocks, so it runs in the background.
fn load_history(
    store: &HistoryStore,
    scope: &Scope,
    selection: Option<(Rope, Range<u32>)>,
) -> Result<History> {
    let mut history = store.history(scope)?;
    if let Some((text, rows)) = selection
        && let Some(file) = history.files.first()
    {
        let mut versions = Vec::new();
        for (revision, content) in file.contents().take(VERSIONS_OF_SELECTION) {
            let text = match content {
                Some(content) => match revert::decode(store.content(content)?) {
                    Some(decoded) => Some(decoded.text),
                    None => continue,
                },
                None => None,
            };
            versions.push((revision, text));
        }
        let shown = revisions_of_rows(&text.to_string(), rows, &versions);
        history
            .revisions
            .retain(|revision| shown.contains(&revision.id));
    }
    Ok(history)
}

/// The versions whose label, or whose text of one of the files, holds `query`, which is in lower
/// case. Blocks, so it runs in the background.
fn revisions_with_text(
    store: &HistoryStore,
    files: &[FileHistory],
    revisions: &[Revision],
    query: &str,
) -> Result<HashSet<i64>> {
    let mut holds: HashMap<i64, bool> = HashMap::default();
    let mut found = HashSet::default();
    for revision in revisions {
        if revision
            .label
            .as_ref()
            .is_some_and(|label| label.to_lowercase().contains(query))
        {
            found.insert(revision.id);
            continue;
        }
        for file in files {
            let FileState::Content(content) = file.state_at(revision.id) else {
                continue;
            };
            let has_text = match holds.get(&content) {
                Some(has_text) => *has_text,
                None => {
                    let has_text = revert::decode(store.content(content)?)
                        .is_some_and(|decoded| decoded.text.to_lowercase().contains(query));
                    holds.insert(content, has_text);
                    has_text
                }
            };
            if has_text {
                found.insert(revision.id);
                break;
            }
        }
    }
    Ok(found)
}

/// The changes from the version to what was recorded last, as a patch with paths from the project's
/// folder. Files that are not text are left out. Blocks, so it runs in the background.
fn patch_since(
    store: &HistoryStore,
    files: &[FileHistory],
    revision: i64,
    roots: &[Arc<Path>],
) -> Result<String> {
    let text_of = |state: FileState| -> Result<Option<String>> {
        Ok(match state {
            FileState::Content(content) => {
                revert::decode(store.content(content)?).map(|decoded| decoded.text)
            }
            FileState::Missing | FileState::Unknown => None,
        })
    };
    let mut patch = String::new();
    for file in changed_files(files, revision) {
        let Some(latest) = files
            .iter()
            .find(|history| history.path == file.path)
            .map(FileHistory::latest)
        else {
            continue;
        };
        let old = text_of(file.state)?;
        let new = text_of(latest)?;
        if old.is_none() && new.is_none() {
            continue;
        }
        let relative = roots
            .iter()
            .find_map(|root| file.path.strip_prefix(root).ok())
            .unwrap_or(&file.path)
            .to_string_lossy()
            .replace('\\', "/");
        match &old {
            Some(_) => patch.push_str(&format!("--- a/{relative}\n")),
            None => patch.push_str("--- /dev/null\n"),
        }
        match &new {
            Some(_) => patch.push_str(&format!("+++ b/{relative}\n")),
            None => patch.push_str("+++ /dev/null\n"),
        }
        patch.push_str(&language::unified_diff(
            old.as_deref().unwrap_or_default(),
            new.as_deref().unwrap_or_default(),
        ));
        if !patch.ends_with('\n') {
            patch.push('\n');
        }
    }
    Ok(patch)
}

/// The moment to start with: the last one at which something was different from now.
fn first_revision_to_show(history: &History) -> Option<i64> {
    history
        .revisions
        .iter()
        .take(REVISIONS_TO_COMPARE)
        .find(|revision| !changed_files(&history.files, revision.id).is_empty())
        .or_else(|| history.revisions.first())
        .map(|revision| revision.id)
}

struct ShownDiff {
    editor: Entity<SplittableEditor>,
    buffer: Entity<Buffer>,
    _recalculate: Task<()>,
    _subscriptions: [Subscription; 2],
}

enum DiffPane {
    Message(SharedString),
    Diff(ShownDiff),
}

struct LoadedDiff {
    buffer: Entity<Buffer>,
    diff: Entity<BufferDiff>,
    base_text: Option<Arc<str>>,
}

pub(crate) struct LocalHistoryView {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    store: Arc<HistoryStore>,
    target: Target,
    history: History,
    filter: Entity<Editor>,
    /// All versions, of which `history` holds those that the search found.
    all_revisions: Vec<Revision>,
    matching: Option<HashSet<i64>>,
    _search: Task<()>,
    is_loaded: bool,
    problem: Option<SharedString>,
    selected_revision: Option<i64>,
    changed_files: Vec<ChangedFile>,
    rows: Vec<TreeRow>,
    selected_file: Option<PathBuf>,
    shown: Option<(PathBuf, FileState)>,
    diff: DiffPane,
    revisions_focus: FocusHandle,
    files_focus: FocusHandle,
    revisions_scroll: UniformListScrollHandle,
    files_scroll: UniformListScrollHandle,
    _load: Task<()>,
    _show: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl LocalHistoryView {
    fn open(
        target: Target,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let existing = workspace
            .items_of_type::<Self>(cx)
            .find(|view| view.read(cx).target == target);
        if let Some(existing) = existing {
            workspace.activate_item(&existing, true, true, window, cx);
            return;
        }
        let project = workspace.project().clone();
        let weak_workspace = workspace.weak_handle();
        let Some(history) = LocalHistory::global(cx) else {
            return;
        };
        let view = cx.new(|cx| Self::new(target, project, weak_workspace, &history, window, cx));
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    }

    pub(crate) fn new(
        target: Target,
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        history: &Entity<LocalHistory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search in revisions", window, cx);
            editor
        });
        let subscriptions = vec![
            cx.subscribe_in(
                history,
                window,
                |this, _, event: &LocalHistoryEvent, window, cx| match event {
                    LocalHistoryEvent::Changed => this.load(RELOAD_DELAY, window, cx),
                },
            ),
            cx.subscribe_in(
                &filter,
                window,
                |this, _, event: &EditorEvent, window, cx| {
                    if matches!(event, EditorEvent::BufferEdited) {
                        this.search(window, cx);
                    }
                },
            ),
        ];
        let mut this = Self {
            project,
            workspace,
            store: history.read(cx).store.clone(),
            target,
            history: History::default(),
            filter,
            all_revisions: Vec::new(),
            matching: None,
            _search: Task::ready(()),
            is_loaded: false,
            problem: None,
            selected_revision: None,
            changed_files: Vec::new(),
            rows: Vec::new(),
            selected_file: None,
            shown: None,
            diff: DiffPane::Message("Reading the local history\u{2026}".into()),
            revisions_focus: cx.focus_handle(),
            files_focus: cx.focus_handle(),
            revisions_scroll: UniformListScrollHandle::new(),
            files_scroll: UniformListScrollHandle::new(),
            _load: Task::ready(()),
            _show: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.load(Duration::ZERO, window, cx);
        this
    }

    fn load(&mut self, delay: Duration, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let scope = self.target.scope();
        let selection = match &self.target {
            Target::File {
                selection: Some(selection),
                ..
            } => Some((
                selection.buffer.read(cx).as_rope().clone(),
                selection.rows.clone(),
            )),
            _ => None,
        };
        self._load = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let history = cx
                .background_spawn(async move { load_history(&store, &scope, selection) })
                .await;
            this.update_in(cx, |this, window, cx| this.set_history(history, window, cx))
                .log_err();
        });
    }

    fn set_history(
        &mut self,
        history: Result<History>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_loaded = true;
        match history {
            Ok(history) => {
                self.all_revisions = history.revisions.clone();
                self.history = history;
                self.problem = None;
                self.show_matching();
                // New versions may hold the searched text too.
                if self.matching.is_some() {
                    self.search(window, cx);
                }
            }
            Err(error) => {
                self.problem = Some(format!("The local history cannot be read: {error:#}").into());
            }
        }
        let is_selected = |id: &i64| {
            self.history
                .revisions
                .iter()
                .any(|revision| revision.id == *id)
        };
        let selected = self
            .selected_revision
            .filter(is_selected)
            .or_else(|| first_revision_to_show(&self.history));
        self.select_revision(selected, window, cx);
    }

    fn select_revision(
        &mut self,
        revision: Option<i64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_revision = revision;
        if let Some(position) = self.selected_revision_position() {
            self.revisions_scroll
                .scroll_to_item(position, ScrollStrategy::Nearest);
        }
        self.changed_files = match revision {
            Some(revision) if !self.target.is_file() => {
                changed_files(&self.history.files, revision)
            }
            _ => Vec::new(),
        };
        let roots = match &self.target {
            Target::Folder { paths, .. } => paths.as_slice(),
            Target::File { .. } => &[],
        };
        self.rows = tree_rows(&self.changed_files, roots);
        let is_still_there = self
            .selected_file
            .as_ref()
            .is_some_and(|selected| self.changed_files.iter().any(|file| file.path == *selected));
        if !is_still_there {
            self.selected_file = self
                .rows
                .iter()
                .find_map(|row| self.changed_files.get(row.file?))
                .map(|file| file.path.clone());
        }
        self.show_selected(window, cx);
        cx.notify();
    }

    fn show_matching(&mut self) {
        self.history.revisions = match &self.matching {
            Some(matching) => self
                .all_revisions
                .iter()
                .filter(|revision| matching.contains(&revision.id))
                .cloned()
                .collect(),
            None => self.all_revisions.clone(),
        };
    }

    /// Keeps the versions whose label or text holds what was typed.
    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).text(cx).to_lowercase();
        if query.is_empty() {
            self._search = Task::ready(());
            self.matching = None;
            self.apply_search(window, cx);
            return;
        }
        let store = self.store.clone();
        let files = self.history.files.clone();
        let revisions = self.all_revisions.clone();
        self._search = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(DIFF_DELAY).await;
            let found = cx
                .background_spawn(
                    async move { revisions_with_text(&store, &files, &revisions, &query) },
                )
                .await;
            this.update_in(cx, |this, window, cx| {
                match found {
                    Ok(found) => this.matching = Some(found),
                    Err(error) => {
                        show_notice(format!("The revisions cannot be searched: {error:#}"), cx);
                        this.matching = None;
                    }
                }
                this.apply_search(window, cx);
            })
            .log_err();
        });
    }

    fn apply_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_matching();
        let selected = self
            .selected_revision
            .filter(|selected| {
                self.history
                    .revisions
                    .iter()
                    .any(|revision| revision.id == *selected)
            })
            .or_else(|| first_revision_to_show(&self.history));
        self.select_revision(selected, window, cx);
    }

    /// Writes what changed since the selected version as a patch to a file that the user picks.
    fn create_patch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(revision) = self.selected_revision else {
            return;
        };
        let roots = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path())
            .collect::<Vec<_>>();
        let directory = roots
            .first()
            .map_or_else(PathBuf::new, |root| root.to_path_buf());
        let store = self.store.clone();
        let files = self.history.files.clone();
        let fs = self.project.read(cx).fs().clone();
        let path = cx.prompt_for_new_path(&directory, Some("changes.patch"));
        cx.spawn_in(window, async move |_, cx| {
            let Some(path) = path
                .await
                .ok()
                .and_then(|chosen| chosen.log_err())
                .flatten()
            else {
                return;
            };
            let written = async {
                let patch = cx
                    .background_spawn(async move { patch_since(&store, &files, revision, &roots) })
                    .await?;
                anyhow::ensure!(!patch.is_empty(), "nothing changed since this version");
                fs.atomic_write(path.clone(), patch).await?;
                anyhow::Ok(())
            }
            .await;
            cx.update(|_, cx| match written {
                Ok(()) => show_notice(format!("Patch saved to {}", path.display()), cx),
                Err(error) => show_notice(format!("No patch was saved: {error:#}"), cx),
            })
            .log_err();
        })
        .detach();
    }

    fn selected_revision_position(&self) -> Option<usize> {
        let selected = self.selected_revision?;
        self.history
            .revisions
            .iter()
            .position(|revision| revision.id == selected)
    }

    fn selected_revision(&self) -> Option<&Revision> {
        self.history
            .revisions
            .get(self.selected_revision_position()?)
    }

    fn selected_row(&self) -> Option<usize> {
        let selected = self.selected_file.as_ref()?;
        self.rows.iter().position(|row| {
            row.file
                .and_then(|file| self.changed_files.get(file))
                .is_some_and(|file| file.path == *selected)
        })
    }

    fn select_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let path = self
            .rows
            .get(row)
            .and_then(|row| self.changed_files.get(row.file?))
            .map(|file| file.path.clone());
        if path.is_some() {
            self.selected_file = path;
            self.files_scroll
                .scroll_to_item(row, ScrollStrategy::Nearest);
            self.show_selected(window, cx);
            cx.notify();
        }
    }

    /// The file that the difference is shown for, and what it was at the selected moment.
    fn selected_state(&self) -> Option<(PathBuf, FileState)> {
        let revision = self.selected_revision?;
        match &self.target {
            Target::File { path, .. } => {
                let state = self
                    .history
                    .files
                    .first()
                    .map_or(FileState::Unknown, |file| file.state_at(revision));
                Some((path.clone(), state))
            }
            Target::Folder { .. } => {
                let selected = self.selected_file.as_ref()?;
                self.changed_files
                    .iter()
                    .find(|file| file.path == *selected)
                    .map(|file| (file.path.clone(), file.state))
            }
        }
    }

    fn show_message(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.shown = None;
        self._show = Task::ready(());
        self.diff = DiffPane::Message(message.into());
        cx.notify();
    }

    fn show_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(problem) = self.problem.clone() {
            return self.show_message(problem, cx);
        }
        let Some((path, state)) = self.selected_state() else {
            let message = if self.history.revisions.is_empty() && self.matching.is_some() {
                "No version holds the searched text."
            } else if self.history.revisions.is_empty() {
                "Nothing is kept here yet. A version is kept at each save, at each change from \
                outside, and before actions that can lose work."
            } else {
                "The files are the same now as they were then."
            };
            return self.show_message(message, cx);
        };
        if self.shown.as_ref() == Some(&(path.clone(), state)) {
            return;
        }
        self.shown = Some((path.clone(), state));
        let project = self.project.clone();
        let store = self.store.clone();
        self._show = cx.spawn_in(window, async move |this, cx| {
            let loaded = load_diff(&project, store, path, state, cx).await;
            this.update_in(cx, |this, window, cx| match loaded {
                Ok(loaded) => this.set_diff(loaded, window, cx),
                Err(message) => {
                    this.diff = DiffPane::Message(message);
                    cx.notify();
                }
            })
            .log_err();
        });
    }

    fn set_diff(&mut self, loaded: LoadedDiff, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let LoadedDiff {
            buffer,
            diff,
            base_text,
        } = loaded;
        let selected_rows = match &self.target {
            Target::File {
                selection: Some(selection),
                ..
            } => Some(selection.rows.clone()),
            _ => None,
        };
        let multibuffer = cx.new(|cx| {
            let mut multibuffer = match selected_rows {
                Some(rows) => {
                    let end = buffer.read(cx).max_point();
                    let range =
                        Point::new(rows.start, 0).min(end)..Point::new(rows.end, 0).min(end);
                    let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
                    multibuffer.set_excerpts_for_buffer(buffer.clone(), [range], 0, cx);
                    multibuffer
                }
                None => MultiBuffer::singleton(buffer.clone(), cx),
            };
            multibuffer.add_diff(diff.clone(), cx);
            multibuffer
        });
        let view = cx.weak_entity();
        let project = self.project.clone();
        let editor = cx.new(|cx| {
            let editor = SplittableEditor::new(
                EditorSettings::get_global(cx).diff_view_style,
                multibuffer,
                project,
                workspace,
                window,
                cx,
            );
            editor.set_diff_hunk_renderer(Some(Arc::new(RevertHunkRenderer { view })), cx);
            editor
        });

        let subscriptions = [
            cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                cx.emit(event.clone())
            }),
            cx.subscribe(&buffer, move |this, buffer, event: &BufferEvent, cx| {
                if !matches!(event, BufferEvent::Edited { .. }) {
                    return;
                }
                let DiffPane::Diff(shown) = &mut this.diff else {
                    return;
                };
                let diff = diff.clone();
                let base_text = base_text.clone();
                shown._recalculate = cx.spawn(async move |_, cx| {
                    cx.background_executor().timer(DIFF_DELAY).await;
                    let snapshot = buffer.read_with(cx, |buffer, _| buffer.text_snapshot());
                    diff.update(cx, |diff, cx| diff.set_base_text(base_text, snapshot, cx))
                        .await;
                });
            }),
        ];
        let had_focus = matches!(
            &self.diff,
            DiffPane::Diff(shown) if shown.editor.focus_handle(cx).contains_focused(window, cx)
        );
        if had_focus {
            window.focus(&editor.focus_handle(cx), cx);
        }
        self.diff = DiffPane::Diff(ShownDiff {
            editor,
            buffer,
            _recalculate: Task::ready(()),
            _subscriptions: subscriptions,
        });
        cx.emit(EditorEvent::TitleChanged);
        cx.notify();
    }

    fn editor(&self) -> Option<&Entity<SplittableEditor>> {
        match &self.diff {
            DiffPane::Diff(shown) => Some(&shown.editor),
            DiffPane::Message(_) => None,
        }
    }

    /// Edits that are not saved are nowhere else.
    fn keep_unsaved(&self, cx: &mut App) {
        if let DiffPane::Diff(shown) = &self.diff
            && let Some(history) = LocalHistory::global(cx)
        {
            history.update(cx, |history, cx| {
                history.keep_unsaved(&self.project, &shown.buffer, cx);
            });
        }
    }

    fn revert(&mut self, only_selected_file: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(revision) = self.selected_revision() else {
            return;
        };
        let time = format_time(revision.time);
        let files = if self.target.is_file() || only_selected_file {
            self.selected_state().into_iter().collect::<Vec<_>>()
        } else {
            self.changed_files
                .iter()
                .map(|file| (file.path.clone(), file.state))
                .collect()
        };
        let files = files
            .into_iter()
            .filter(|(_, state)| *state != FileState::Unknown)
            .collect::<Vec<_>>();
        if files.is_empty() {
            show_notice("There is nothing to revert.", cx);
            return;
        }

        let deletions = files
            .iter()
            .filter(|(_, state)| *state == FileState::Missing)
            .count();
        let answer = (files.len() > 1 || deletions > 0).then(|| {
            let message = if let [(path, _)] = files.as_slice() {
                format!("Revert {} to {time}?", file_name(path))
            } else {
                format!("Revert {} files to {time}?", files.len())
            };
            let detail = match deletions {
                0 => String::new(),
                1 => "One file was not there at that time and is moved to the trash. ".to_string(),
                count => format!(
                    "{count} files were not there at that time and are moved to the trash. "
                ),
            } + "What the files are now is kept in the local history first.";
            window.prompt(
                PromptLevel::Warning,
                &message,
                Some(detail.as_str()),
                &["Revert", "Cancel"],
                cx,
            )
        });

        let project = self.project.clone();
        let store = self.store.clone();
        cx.spawn_in(window, async move |_, cx| {
            if let Some(answer) = answer
                && answer.await != Ok(0)
            {
                return;
            }
            let files = cx
                .background_spawn(async move {
                    files
                        .into_iter()
                        .map(|(path, state)| {
                            let content = match state {
                                FileState::Content(content) => Some(store.content(content)?),
                                FileState::Missing | FileState::Unknown => None,
                            };
                            Ok(FileRevert { path, content })
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .await;
            let problems = match files {
                Ok(files) => {
                    let label = format!("Revert to {time}");
                    let Ok(reverted) = cx.update(|_, cx| revert::revert(project, files, label, cx))
                    else {
                        return;
                    };
                    reverted.await
                }
                Err(error) => vec![format!("Nothing was reverted: {error:#}")],
            };
            if !problems.is_empty() {
                cx.update(|_, cx| show_notice(problems.join("\n"), cx))
                    .log_err();
            }
        })
        .detach();
    }

    fn step(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        if self.files_focus.is_focused(window) {
            let files = self
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.file.is_some())
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            let selected = self
                .selected_row()
                .and_then(|selected| files.iter().position(|row| *row == selected));
            if let Some(row) = step
                .apply(selected, files.len())
                .and_then(|position| files.get(position).copied())
            {
                self.select_row(row, window, cx);
            }
        } else {
            let revision = step
                .apply(
                    self.selected_revision_position(),
                    self.history.revisions.len(),
                )
                .and_then(|position| self.history.revisions.get(position))
                .map(|revision| revision.id);
            if revision.is_some() {
                self.select_revision(revision, window, cx);
            }
        }
    }

    fn focus_next_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.revisions_focus.is_focused(window) && !self.rows.is_empty() {
            window.focus(&self.files_focus, cx);
        } else if let Some(editor) = self.editor() {
            let focus_handle = editor.focus_handle(cx);
            window.focus(&focus_handle, cx);
        }
        cx.notify();
    }

    fn focus_previous_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_in_files = self.files_focus.is_focused(window);
        if !is_in_files && !self.rows.is_empty() && !self.revisions_focus.is_focused(window) {
            window.focus(&self.files_focus, cx);
        } else {
            window.focus(&self.revisions_focus, cx);
        }
        cx.notify();
    }

    fn render_revision(&self, index: usize, cx: &mut Context<Self>) -> Option<ListItem> {
        let revision = self.history.revisions.get(index)?;
        let id = revision.id;
        let is_label = revision.cause == Cause::Label || revision.cause == Cause::Action;
        let title = revision_title(revision);
        let time = format_time(revision.time);
        let files = (!self.target.is_file() && revision.files > 0).then(|| {
            let count = revision.files;
            let noun = if count == 1 { "file" } else { "files" };
            Label::new(format!("{count} {noun}"))
                .size(LabelSize::Small)
                .color(Color::Muted)
        });
        Some(
            ListItem::new(("local-history-revision", index))
                .inset(true)
                .toggle_state(self.selected_revision == Some(id))
                .aria_label(format!("{time}, {title}"))
                .start_slot(
                    Icon::new(if is_label {
                        IconName::Bookmark
                    } else {
                        IconName::Clock
                    })
                    .size(IconSize::Small)
                    .color(if is_label {
                        Color::Accent
                    } else {
                        Color::Muted
                    }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .overflow_hidden()
                        .child(Label::new(time.clone()).single_line())
                        .child(
                            Label::new(title.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted)
                                .truncate(),
                        ),
                )
                .end_slot::<Label>(files)
                .tooltip(Tooltip::text(format!("{time}\n{title}")))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.revisions_focus, cx);
                    this.select_revision(Some(id), window, cx);
                })),
        )
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<ListItem> {
        let row = self.rows.get(index)?;
        let file = row.file.and_then(|file| self.changed_files.get(file));
        let item = ListItem::new(("local-history-file", index))
            .inset(true)
            .indent_level(row.depth)
            .indent_step_size(Metrics::get(cx).tree_indent.pixels());
        let Some(file) = file else {
            return Some(
                item.selectable(false)
                    .start_slot(Icon::new(IconName::Folder).color(Color::Muted))
                    .child(
                        Label::new(row.name.clone())
                            .color(Color::Muted)
                            .single_line(),
                    ),
            );
        };
        let (color, kind) = match file.kind {
            ChangeKind::Changed => (Color::Modified, "changed since"),
            ChangeKind::Deleted => (Color::Deleted, "deleted since"),
            ChangeKind::Added => (Color::Created, "added since"),
        };
        let icon = FileIcons::get_icon(&file.path, cx)
            .map(Icon::from_path)
            .unwrap_or_else(|| Icon::new(IconName::File));
        Some(
            item.toggle_state(self.selected_file.as_ref() == Some(&file.path))
                .aria_label(format!("{}, {kind}", row.name))
                .start_slot(icon.color(Color::Muted))
                .child(
                    Label::new(row.name.clone())
                        .color(color)
                        // A name that is too long loses its middle, so that its end stays.
                        .truncate_middle()
                        .when(file.kind == ChangeKind::Deleted, |label| {
                            label.strikethrough()
                        }),
                )
                .tooltip(Tooltip::text(format!("{}, {kind}", file.path.display())))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.files_focus, cx);
                    this.select_row(index, window, cx);
                })),
        )
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> Div {
        let has_revision = self.selected_revision.is_some();
        let is_file = self.target.is_file();
        let can_revert = if is_file {
            self.selected_state()
                .is_some_and(|(_, state)| state != FileState::Unknown)
        } else {
            !self.changed_files.is_empty()
        };
        let metrics = Metrics::get(cx);
        h_flex()
            .w_full()
            .px(metrics.header_inset.rems())
            .py(metrics.panel_toolbar_inset_y.rems())
            .gap(metrics.dialog_column_gap.rems())
            .justify_between()
            .child(
                Label::new(format!("Local History of {}", self.target.name()))
                    .single_line()
                    .truncate(),
            )
            .child(
                h_flex()
                    .gap(metrics.dialog_label_gap.rems())
                    .flex_none()
                    .child(
                        Button::new(
                            "local-history-revert",
                            if is_file { "Revert" } else { "Revert All" },
                        )
                        .for_dialog()
                        .style(ButtonStyle::Filled)
                        .tab_index(0_isize)
                        .disabled(!has_revision || !can_revert)
                        .tooltip(Tooltip::text("Make it what it was at the selected moment"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.revert(false, window, cx);
                        })),
                    )
                    .when(!is_file, |toolbar| {
                        toolbar.child(
                            Button::new("local-history-revert-file", "Revert File")
                                .for_dialog()
                                .style(ButtonStyle::Outlined)
                                .tab_index(0_isize)
                                .disabled(self.selected_file.is_none())
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.revert(true, window, cx);
                                })),
                        )
                    })
                    .child(
                        Button::new("local-history-patch", "Create Patch\u{2026}")
                            .for_dialog()
                            .tab_index(0_isize)
                            .disabled(!has_revision)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.create_patch(window, cx);
                            })),
                    )
                    .child(
                        Button::new("local-history-label", "Put Label\u{2026}")
                            .for_dialog()
                            .tab_index(0_isize)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(PutLabel), cx);
                            }),
                    )
                    .child(
                        Button::new("local-history-deleted", "Recently Deleted\u{2026}")
                            .for_dialog()
                            .tab_index(0_isize)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(RecentlyDeleted), cx);
                            }),
                    ),
            )
    }

    fn render_revisions(
        &self,
        is_wide: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let count = self.history.revisions.len();
        let border = cx.theme().colors().border_variant;
        v_flex()
            .id("local-history-revisions")
            .key_context("LocalHistoryList")
            .track_focus(&self.revisions_focus)
            .debug_selector(|| "local-history-revisions".into())
            .h_full()
            .map(|list| match is_wide {
                true => list.w(rems(REVISIONS_WIDTH_REMS)).flex_none(),
                false => list.flex_1().min_w_0(),
            })
            .px_1p5()
            .py_1()
            .border_r_1()
            .border_color(border)
            .child(
                div()
                    .flex_none()
                    .py_1()
                    .child(self.render_search_field(window, cx)),
            )
            .when(count == 0 && self.is_loaded, |list| {
                list.child(
                    div()
                        .p_2()
                        .child(Label::new("No versions").color(Color::Muted)),
                )
            })
            .child(
                uniform_list(
                    "local-history-revision-list",
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .filter_map(|index| this.render_revision(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .track_scroll(&self.revisions_scroll),
            )
    }

    fn render_search_field(&self, window: &Window, cx: &App) -> Div {
        let metrics = Metrics::get(cx);
        let is_focused = self.filter.focus_handle(cx).is_focused(window);
        field_shape(h_flex(), is_focused, cx)
            .w_full()
            .h(metrics.control_height.rems())
            .px(metrics.control_inset.rems())
            .gap_1()
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(div().flex_1().min_w_0().child(self.filter.clone()))
    }

    /// The names of the two sides of the difference: the version that is selected, and the file as
    /// it is now.
    fn render_diff_header(&self, cx: &App) -> Option<Div> {
        let (path, _) = self.shown.as_ref()?;
        let name = path.file_name()?.to_string_lossy().into_owned();
        let selected = self.selected_revision?;
        let revision = self
            .history
            .revisions
            .iter()
            .find(|revision| revision.id == selected)?;
        let version = format!(
            "{}, {}",
            format_time(revision.time),
            revision_title(revision)
        );
        let metrics = Metrics::get(cx);
        Some(
            h_flex()
                .debug_selector(|| "local-history-diff-header".into())
                .flex_none()
                .w_full()
                .h(metrics.header_height.rems())
                .px(metrics.header_inset.rems())
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(name).single_line())
                .child(
                    div().flex_1().min_w_0().child(
                        Label::new(version)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .truncate(),
                    ),
                )
                .child(
                    Label::new("Compared with the current file")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
        )
    }

    fn render_files(&self, is_wide: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let border = cx.theme().colors().border_variant;
        v_flex()
            .id("local-history-files")
            .key_context("LocalHistoryList")
            .track_focus(&self.files_focus)
            .h_full()
            .map(|list| match is_wide {
                true => list.w(rems(FILES_WIDTH_REMS)).flex_none(),
                false => list.flex_1().min_w_0(),
            })
            .px_1p5()
            .py_1()
            .border_r_1()
            .border_color(border)
            .child(
                uniform_list(
                    "local-history-file-list",
                    self.rows.len(),
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .filter_map(|index| this.render_row(index, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .track_scroll(&self.files_scroll),
            )
    }

    fn render_content(&self, is_wide: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let diff = match &self.diff {
            DiffPane::Message(message) => div()
                .p_4()
                .child(Label::new(message.clone()).color(Color::Muted))
                .into_any_element(),
            DiffPane::Diff(shown) => v_flex()
                .size_full()
                .children(self.render_diff_header(cx))
                .child(div().flex_1().min_h_0().child(shown.editor.clone()))
                .into_any_element(),
        };
        let diff = div()
            .debug_selector(|| "local-history-diff".into())
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(diff);
        let revisions = self.render_revisions(is_wide, window, cx);
        let files = (!self.target.is_file()).then(|| self.render_files(is_wide, cx));
        if is_wide {
            return h_flex()
                .size_full()
                .items_start()
                .child(revisions)
                .children(files)
                .child(diff.h_full());
        }
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .w_full()
                    .h(relative(0.4))
                    .flex_none()
                    .items_start()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(revisions)
                    .children(files),
            )
            .child(diff.w_full())
    }

    #[cfg(test)]
    pub(crate) fn revisions(&self) -> &[Revision] {
        &self.history.revisions
    }

    #[cfg(test)]
    pub(crate) fn changed(&self) -> &[ChangedFile] {
        &self.changed_files
    }

    #[cfg(test)]
    pub(crate) fn select_for_test(
        &mut self,
        revision: i64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_revision(Some(revision), window, cx);
    }

    #[cfg(test)]
    pub(crate) fn search_for_test(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter
            .update(cx, |editor, cx| editor.set_text(query, window, cx));
    }

    #[cfg(test)]
    pub(crate) fn create_patch_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.create_patch(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn revert_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.revert(false, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn diff_editor(&self) -> Option<Entity<SplittableEditor>> {
        self.editor().cloned()
    }

    #[cfg(test)]
    pub(crate) fn message(&self) -> Option<SharedString> {
        match &self.diff {
            DiffPane::Message(message) => Some(message.clone()),
            DiffPane::Diff(_) => None,
        }
    }
}

fn revision_title(revision: &Revision) -> SharedString {
    if let Some(label) = &revision.label {
        label.clone().into()
    } else if revision.is_deleted {
        Cause::Deleted.description().into()
    } else {
        revision.cause.description().into()
    }
}

#[derive(Clone, Copy)]
enum Step {
    Next,
    Previous,
    First,
    Last,
}

impl Step {
    fn apply(self, selected: Option<usize>, count: usize) -> Option<usize> {
        let last = count.checked_sub(1)?;
        Some(match (self, selected) {
            (Self::First, _) | (_, None) => 0,
            (Self::Last, _) => last,
            (Self::Next, Some(selected)) => (selected + 1).min(last),
            (Self::Previous, Some(selected)) => selected.saturating_sub(1),
        })
    }
}

/// The error is a sentence that takes the place of the difference.
async fn load_diff(
    project: &Entity<Project>,
    store: Arc<HistoryStore>,
    path: PathBuf,
    state: FileState,
    cx: &mut AsyncWindowContext,
) -> Result<LoadedDiff, SharedString> {
    let base_text = match state {
        FileState::Unknown => {
            return Err("Nothing was kept that says what the file was at that time.".into());
        }
        FileState::Missing => None,
        FileState::Content(content) => {
            let decoded = cx
                .background_spawn(async move {
                    let content = store.content(content)?;
                    let size = content.len();
                    anyhow::Ok((revert::decode(content), size))
                })
                .await
                .map_err(|error| SharedString::from(format!("{error:#}")))?;
            match decoded {
                (Some(decoded), _) => Some(Arc::<str>::from(decoded.text)),
                (None, size) => {
                    return Err(format!(
                        "This version is a binary file of {size} bytes. It can be reverted, but \
                        not shown."
                    )
                    .into());
                }
            }
        }
    };

    let buffer = project.update(cx, |project, cx| {
        let project_path = project.find_project_path(&path, cx)?;
        Some(project.open_buffer(project_path, cx))
    });
    let Some(buffer) = buffer else {
        return Err("The project does not contain the file any more.".into());
    };
    let buffer = buffer
        .await
        .map_err(|error| SharedString::from(format!("The file cannot be shown: {error:#}")))?;

    let (snapshot, language_registry) = buffer.read_with(cx, |buffer, _| {
        (buffer.snapshot(), buffer.language_registry())
    });
    let diff = cx.new(|cx| {
        let mut diff = BufferDiff::new(
            &snapshot.text,
            snapshot.language().cloned(),
            language_registry,
            cx,
        );
        diff.set_operations(Arc::new(RestoreDiffOperations));
        diff
    });
    diff.update(cx, |diff, cx| {
        diff.set_base_text(base_text.clone(), snapshot.text.clone(), cx)
    })
    .await;
    Ok(LoadedDiff {
        buffer,
        diff,
        base_text,
    })
}

/// A button on each hunk that brings back the older lines.
struct RevertHunkRenderer {
    view: WeakEntity<LocalHistoryView>,
}

impl DiffHunkRenderer for RevertHunkRenderer {
    fn render_hunk_controls(
        &self,
        row: u32,
        _status: &buffer_diff::DiffHunkStatus,
        hunk_range: Range<editor::Anchor>,
        is_created_file: bool,
        editor: &Entity<Editor>,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<AnyElement> {
        // There are no older lines when the file was not there.
        if is_created_file {
            return None;
        }
        let editor = editor.clone();
        let view = self.view.clone();
        Some(
            Button::new(("local-history-revert-hunk", row as u64), "Revert")
                .size(ButtonSize::Compact)
                .tooltip(Tooltip::text("Bring back the older lines"))
                .on_click(move |_, window, cx| {
                    view.update(cx, |view, cx| view.keep_unsaved(cx)).log_err();
                    revert_hunk(&editor, hunk_range.start, window, cx);
                })
                .into_any_element(),
        )
    }

    fn render_hunk_as_staged(&self, _status: &buffer_diff::DiffHunkStatus, _cx: &App) -> bool {
        false
    }

    fn controls_width(&self, window: &Window, _cx: &App) -> Pixels {
        window.rem_size() * REVERT_BUTTON_WIDTH_REMS
    }
}

fn revert_hunk(
    editor: &Entity<Editor>,
    position: editor::Anchor,
    window: &mut Window,
    cx: &mut App,
) {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let row = editor::ToPoint::to_point(&position, &snapshot).row;
        let hunks = snapshot
            .diff_hunks_in_range(Point::new(row, 0)..Point::new(row + 1, 0))
            .filter(|hunk| {
                hunk.multi_buffer_range
                    .start
                    .cmp(&position, &snapshot)
                    .is_eq()
            })
            .collect();
        editor.apply_restore(hunks, window, cx);
    });
}

impl EventEmitter<EditorEvent> for LocalHistoryView {}

impl Focusable for LocalHistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.revisions_focus.clone()
    }
}

impl Item for LocalHistoryView {
    type Event = EditorEvent;

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Clock).color(Color::Muted))
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        format!("History of {}", self.target.name()).into()
    }

    fn tab_tooltip_text(&self, _: &App) -> Option<SharedString> {
        let path = match &self.target {
            Target::File { path, .. } => path.display().to_string(),
            Target::Folder { paths, .. } => paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
        };
        Some(format!("Local History of {path}").into())
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        cx: &'a App,
    ) -> Option<AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            Some(self_handle.clone().into())
        } else {
            self.editor()?.act_as_type(type_id, cx)
        }
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.editor()?.clone()))
    }

    fn for_each_project_item(
        &self,
        cx: &App,
        f: &mut dyn FnMut(EntityId, &dyn project::ProjectItem),
    ) {
        if let Some(editor) = self.editor() {
            editor.read(cx).for_each_project_item(cx, f);
        }
    }

    fn active_project_path(&self, cx: &App) -> Option<ProjectPath> {
        self.editor()?.read(cx).active_project_path(cx)
    }

    fn is_dirty(&self, cx: &App) -> bool {
        self.editor()
            .is_some_and(|editor| editor.read(cx).is_dirty(cx))
    }

    fn has_conflict(&self, cx: &App) -> bool {
        self.editor()
            .is_some_and(|editor| editor.read(cx).has_conflict(cx))
    }

    fn can_save(&self, cx: &App) -> bool {
        self.editor()
            .is_some_and(|editor| editor.read(cx).can_save(cx))
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        match self.editor().cloned() {
            Some(editor) => {
                editor.update(cx, |editor, cx| editor.save(options, project, window, cx))
            }
            None => Task::ready(Ok(())),
        }
    }

    fn reload(
        &mut self,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        match self.editor().cloned() {
            Some(editor) => editor.update(cx, |editor, cx| editor.reload(project, window, cx)),
            None => Task::ready(Ok(())),
        }
    }
}

impl Render for LocalHistoryView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        v_flex()
            .key_context("LocalHistory")
            .size_full()
            .bg(cx.theme().colors().editor_background)
            // The editor's own command goes past `keep_unsaved`.
            .capture_action(cx.listener(|this, _: &git::Restore, _, cx| this.keep_unsaved(cx)))
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.step(Step::Next, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.step(Step::Previous, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectFirst, window, cx| {
                this.step(Step::First, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectLast, window, cx| {
                this.step(Step::Last, window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::SelectChild, window, cx| {
                this.focus_next_part(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.focus_next_part(window, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectParent, window, cx| {
                this.focus_previous_part(window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &editor::actions::Cancel, window, cx| {
                    this.focus_previous_part(window, cx)
                }),
            )
            .child(self.render_toolbar(cx))
            .child(Divider::horizontal())
            .child(
                container_query(move |size, window, cx| {
                    let is_wide = size.width >= window.rem_size() * WIDE_VIEW_REMS;
                    view.update(cx, |this, cx| this.render_content(is_wide, window, cx))
                })
                .w_full()
                .flex_1()
                .min_h_0(),
            )
    }
}
