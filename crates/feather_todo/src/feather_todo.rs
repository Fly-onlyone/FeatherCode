//! The TODO tool window: the comments of the project, or of the current file, that match a
//! pattern.

mod filters_dialog;
mod scan;
#[cfg(test)]
mod tests;
mod todo_settings;

use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use collections::{HashMap, HashSet};
use editor::{Bias, Editor, EditorEvent};
use feather_shell::{
    FileTree, FocusFilter, PreviewSelectedEntry, empty_state, file_label, file_row, filter_field,
    tree_row, tree_side_padding,
};
use gpui::{
    Action, AnyElement, App, AsyncApp, AsyncWindowContext, ClickEvent, Context, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, FontWeight, Global, HighlightStyle, KeyContext, Pixels,
    SharedString, StyledText, Subscription, Task, WeakEntity, Window, actions, uniform_list,
};
use language::{Buffer, BufferEvent, Point};
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use picker::{MatchLocation, PreviewBackend, PreviewLayout, PreviewUpdate};
use project::{
    PathChange, Project, ProjectPath, WorktreeId,
    buffer_store::BufferStoreEvent,
    idea::{IdeaModels, ModuleFolders},
    search::SearchResult,
};
use settings::{Settings as _, SettingsStore};
use ui::{
    ContextMenu, HighlightedLabel, ListItem, PopoverMenu, ToolWindowHeader, ToolWindowTab, Tooltip,
    WithScrollbar, prelude::*,
};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotifyTaskExt as _,
};

use crate::{
    filters_dialog::FiltersDialog,
    scan::{Patterns, Scan, TodoLine, scan_buffer},
    todo_settings::{TodoPattern, TodoSettings},
};

actions!(
    feather_todo,
    [
        /// Focuses the TODO tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Switches between the TODO items of the project and of the current file.
        SwitchScope,
        /// Edits the TODO patterns, with their names, colours and case.
        EditFilters,
    ]
);

/// The changelist that new changes go to, by project. The Commit window tells it.
#[derive(Default)]
struct ActiveChangelists(std::collections::HashMap<EntityId, ActiveChangelist>);

impl Global for ActiveChangelists {}

struct ActiveChangelist {
    name: SharedString,
    files: HashSet<ProjectPath>,
}

/// What "Current Changelist" lists: the files of the changelist that new changes go to.
pub fn set_active_changelist(
    project: &Entity<Project>,
    name: SharedString,
    files: impl IntoIterator<Item = ProjectPath>,
    cx: &mut App,
) {
    let id = project.entity_id();
    let files = files.into_iter().collect::<HashSet<_>>();
    let known = cx
        .try_global::<ActiveChangelists>()
        .and_then(|all| all.0.get(&id));
    if known.is_some_and(|known| known.name == name && known.files == files) {
        return;
    }
    if known.is_none() {
        cx.observe_release(project, move |_, cx| {
            cx.default_global::<ActiveChangelists>().0.remove(&id);
        })
        .detach();
    }
    cx.default_global::<ActiveChangelists>()
        .0
        .insert(id, ActiveChangelist { name, files });
}

const PANEL_KEY: &str = "TodoPanel";
const DEBOUNCE: Duration = Duration::from_millis(500);
const ITEM_LIMIT: usize = 2_000;
/// Above this number of changed files one project search is cheaper than opening each of them.
const FILES_SCANNED_ONE_BY_ONE: usize = 200;

const MAXIMUM_ITEMS_OF_FILE: usize = 1000;

/// The TODO items of one file: the row, counted from zero, and the text. The Commit window shows the
/// new ones before it commits.
pub async fn todo_items(
    buffer: Entity<Buffer>,
    project: &Entity<Project>,
    cx: &mut AsyncApp,
) -> Vec<(u32, String)> {
    let (patterns, languages) = cx.update(|cx| {
        (
            Arc::new(Patterns::new(&TodoSettings::get_global(cx).patterns)),
            project.read(cx).languages().clone(),
        )
    });
    if patterns.is_empty() {
        return Vec::new();
    }
    scan_buffer(buffer, languages, patterns, MAXIMUM_ITEMS_OF_FILE, cx)
        .await
        .lines
        .into_iter()
        .map(|line| (line.row, line.text))
        .collect()
}

pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            if !workspace.toggle_panel_focus::<TodoPanel>(window, cx) {
                workspace.close_panel::<TodoPanel>(window, cx);
            }
        });
        workspace.register_action(|workspace, _: &EditFilters, window, cx| {
            edit_filters(workspace, window, cx);
        });
    })
    .detach();
}

fn edit_filters(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let fs = workspace.app_state().fs.clone();
    workspace.toggle_modal(window, cx, |window, cx| FiltersDialog::new(fs, window, cx));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    Project,
    CurrentFile,
    /// The files of a scope that is chosen below the tabs.
    ScopeBased,
    /// The files with uncommitted changes.
    Changelist,
}

/// What "Scope Based" lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ChosenScope {
    #[default]
    OpenFiles,
    Directory,
}

/// What the running scan is working on.
#[derive(Clone)]
enum Work {
    Project,
    File(ProjectPath),
}

struct CurrentFile {
    buffer: WeakEntity<Buffer>,
    path: Option<ProjectPath>,
    lines: Vec<TodoLine>,
    truncated: bool,
    revision: u64,
    scanned_revision: Option<u64>,
    _subscription: Subscription,
}

pub struct TodoPanel {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    /// The workspace with the tabs.
    editors: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    filter_editor: Entity<Editor>,
    tree: FileTree<Option<ProjectPath>>,
    scope: Scope,
    chosen_scope: ChosenScope,
    /// The filter whose items alone are listed, by its name.
    shown_filter: Option<String>,
    /// The files of the open tabs, read while the workspace can be read.
    open_files: HashSet<ProjectPath>,
    group_by_directory: bool,
    /// The file and the line of each item while they are grouped by directory.
    grouped: Vec<(ProjectPath, usize)>,
    preview: Option<Arc<dyn PreviewBackend>>,
    preview_shown: bool,
    preview_task: Task<()>,
    active: bool,
    pattern_settings: Vec<TodoPattern>,
    patterns: Arc<Patterns>,
    files: BTreeMap<ProjectPath, Vec<TodoLine>>,
    /// The files that changed since they were scanned.
    pending: BTreeSet<ProjectPath>,
    needs_project_search: bool,
    work: Option<Work>,
    scan_task: Task<()>,
    waiting_for_index: bool,
    search_error: Option<SharedString>,
    limit_reached: bool,
    item_limit: usize,
    current: Option<CurrentFile>,
    current_task: Task<()>,
    debounce_task: Task<()>,
    excluded_folders: Vec<(WorktreeId, ModuleFolders)>,
    buffer_watches: HashMap<EntityId, [Subscription; 2]>,
    #[cfg(test)]
    project_searches: usize,
    _subscriptions: Vec<Subscription>,
}

impl TodoPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            Self::new(workspace, window, cx)
        })
    }

    pub fn new(
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let workspace_entity = cx.entity();
        // In a window of its own this follows the tabs of the main window.
        let editors = workspace.editor_workspace(cx);
        let initial_buffer = if workspace.own_tool_window().is_some() {
            active_buffer(editors.read(cx), cx)
        } else {
            active_buffer(workspace, cx)
        };

        cx.new(|cx| {
            let filter_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Filter TODO items", window, cx);
                editor
            });
            let buffer_store = project.read(cx).buffer_store().clone();
            let subscriptions = vec![
                cx.subscribe(&filter_editor, |this: &mut Self, _, event, cx| {
                    if let EditorEvent::BufferEdited = event {
                        this.show(cx);
                    }
                }),
                cx.subscribe(&editors, |this, workspace, event, cx| {
                    if matches!(
                        event,
                        workspace::Event::ActiveItemChanged
                            | workspace::Event::ItemAdded { .. }
                            | workspace::Event::ItemRemoved { .. }
                    ) {
                        this.read_open_files(workspace.read(cx), cx);
                        if this.scope == Scope::ScopeBased {
                            this.show(cx);
                        }
                    }
                    if let workspace::Event::ActiveItemChanged = event {
                        let buffer = active_buffer(workspace.read(cx), cx);
                        this.set_current_buffer(buffer, cx);
                    }
                }),
                cx.subscribe(&project, Self::on_project_event),
                cx.subscribe(&project.read(cx).git_store().clone(), |this, _, _, cx| {
                    if this.scope == Scope::Changelist {
                        this.show(cx);
                    }
                }),
                cx.subscribe(&buffer_store, |this, _, event, cx| {
                    if let BufferStoreEvent::BufferAdded(buffer) = event {
                        this.watch_buffer(buffer, cx);
                    }
                }),
                cx.observe_global::<SettingsStore>(Self::settings_changed),
                cx.observe_global::<ActiveChangelists>(|this, cx| {
                    if this.scope == Scope::Changelist {
                        this.show(cx);
                    }
                }),
                cx.observe_global::<IdeaModels>(Self::excluded_folders_changed),
            ];

            let pattern_settings = TodoSettings::get_global(cx).patterns.clone();
            let mut this = Self {
                project: project.clone(),
                workspace: workspace_entity.downgrade(),
                editors: editors.downgrade(),
                focus_handle: cx.focus_handle(),
                filter_editor,
                tree: FileTree::default(),
                scope: Scope::Project,
                chosen_scope: ChosenScope::default(),
                shown_filter: None,
                open_files: HashSet::default(),
                group_by_directory: false,
                grouped: Vec::new(),
                preview: None,
                preview_shown: false,
                preview_task: Task::ready(()),
                active: false,
                patterns: Arc::new(Patterns::new(&pattern_settings)),
                pattern_settings,
                files: BTreeMap::new(),
                pending: BTreeSet::new(),
                needs_project_search: true,
                work: None,
                scan_task: Task::ready(()),
                waiting_for_index: false,
                search_error: None,
                limit_reached: false,
                item_limit: ITEM_LIMIT,
                current: None,
                current_task: Task::ready(()),
                debounce_task: Task::ready(()),
                excluded_folders: Vec::new(),
                buffer_watches: HashMap::default(),
                #[cfg(test)]
                project_searches: 0,
                _subscriptions: subscriptions,
            };
            this.excluded_folders = this.read_excluded_folders(cx);
            for buffer in project.read(cx).opened_buffers(cx) {
                this.watch_buffer(&buffer, cx);
            }
            this.set_current_buffer(initial_buffer, cx);
            this
        })
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let settings = TodoSettings::get_global(cx);
        if settings.patterns != self.pattern_settings {
            self.pattern_settings = settings.patterns.clone();
            self.patterns = Arc::new(Patterns::new(&self.pattern_settings));
            let is_gone = self
                .shown_filter
                .as_deref()
                .is_some_and(|shown| !self.patterns.filters().contains(&shown));
            if is_gone {
                self.shown_filter = None;
            }
            self.restart(cx);
        }
        cx.notify();
    }

    fn read_excluded_folders(&self, cx: &App) -> Vec<(WorktreeId, ModuleFolders)> {
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .filter_map(|worktree| {
                let id = worktree.read(cx).id();
                IdeaModels::model(id, cx).map(|model| (id, model.folders.clone()))
            })
            // A model that names no folder changes nothing when it arrives.
            .filter(|(_, folders)| *folders != ModuleFolders::default())
            .collect()
    }

    fn excluded_folders_changed(&mut self, cx: &mut Context<Self>) {
        let excluded_folders = self.read_excluded_folders(cx);
        if excluded_folders != self.excluded_folders {
            self.excluded_folders = excluded_folders;
            self.restart(cx);
        }
    }

    /// Whether the project view lists the matches of this file.
    fn is_listed(&self, path: &ProjectPath, cx: &App) -> bool {
        let Some(worktree) = self.project.read(cx).worktree_for_id(path.worktree_id, cx) else {
            return false;
        };
        let worktree = worktree.read(cx);
        worktree.is_visible()
            && worktree
                .entry_for_path(&path.path)
                .is_some_and(|entry| entry.is_file() && !entry.is_ignored)
            && !IdeaModels::model(path.worktree_id, cx)
                .is_some_and(|model| model.folders.is_excluded(&path.path))
    }

    fn on_project_event(
        &mut self,
        project: Entity<Project>,
        event: &project::Event,
        cx: &mut Context<Self>,
    ) {
        match event {
            project::Event::WorktreeAdded(worktree_id) => {
                let is_visible = project
                    .read(cx)
                    .worktree_for_id(*worktree_id, cx)
                    .is_some_and(|worktree| worktree.read(cx).is_visible());
                if is_visible {
                    self.restart(cx);
                }
            }
            project::Event::WorktreeRemoved(worktree_id) => {
                self.files
                    .retain(|path, _| path.worktree_id != *worktree_id);
                self.pending.retain(|path| path.worktree_id != *worktree_id);
                self.show(cx);
            }
            project::Event::WorktreeUpdatedEntries(worktree_id, entries) => {
                if self.needs_project_search {
                    return;
                }
                let mut removed = false;
                for (path, _, change) in entries.iter() {
                    // The first scan of a folder, which the project search waits for.
                    if *change == PathChange::Loaded {
                        continue;
                    }
                    let path = ProjectPath {
                        worktree_id: *worktree_id,
                        path: path.clone(),
                    };
                    if self.is_listed(&path, cx) {
                        self.pending.insert(path);
                    } else {
                        self.pending.remove(&path);
                        removed |= self.files.remove(&path).is_some();
                    }
                }
                if removed {
                    self.show(cx);
                }
                if !self.pending.is_empty() {
                    self.schedule_update(cx);
                }
            }
            _ => {}
        }
    }

    fn watch_buffer(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let buffer_id = buffer.entity_id();
        if self.buffer_watches.contains_key(&buffer_id) {
            return;
        }
        let events = cx.subscribe(buffer, |this, buffer, event, cx| {
            if matches!(
                event,
                BufferEvent::Edited { .. }
                    | BufferEvent::Reloaded
                    | BufferEvent::LanguageChanged(false)
            ) {
                let path = buffer_path(buffer.read(cx), cx);
                this.file_changed(path, cx);
            }
        });
        let release = cx.observe_release(buffer, move |this, buffer, cx| {
            this.buffer_watches.remove(&buffer_id);
            // Edits that were never saved are gone with the buffer.
            if buffer.is_dirty() {
                let path = buffer_path(buffer, cx);
                this.file_changed(path, cx);
            }
        });
        self.buffer_watches.insert(buffer_id, [events, release]);
    }

    fn file_changed(&mut self, path: Option<ProjectPath>, cx: &mut Context<Self>) {
        let Some(path) = path else {
            return;
        };
        if !self.needs_project_search
            && (self.files.contains_key(&path) || self.is_listed(&path, cx))
        {
            self.pending.insert(path);
            self.schedule_update(cx);
        }
    }

    fn set_current_buffer(&mut self, buffer: Option<Entity<Buffer>>, cx: &mut Context<Self>) {
        let previous = self
            .current
            .as_ref()
            .map(|current| current.buffer.entity_id());
        if previous == buffer.as_ref().map(|buffer| buffer.entity_id()) {
            return;
        }
        self.current_task = Task::ready(());
        self.current = buffer.map(|buffer| {
            let subscription = cx.subscribe(&buffer, |this, buffer, event, cx| {
                if !matches!(
                    event,
                    BufferEvent::Edited { .. }
                        | BufferEvent::Reloaded
                        | BufferEvent::Reparsed
                        | BufferEvent::LanguageChanged(_)
                        | BufferEvent::FileHandleChanged
                ) {
                    return;
                }
                let path = buffer_path(buffer.read(cx), cx);
                if let Some(current) = &mut this.current
                    && current.buffer.entity_id() == buffer.entity_id()
                {
                    current.revision += 1;
                    current.path = path;
                    this.schedule_update(cx);
                }
            });
            CurrentFile {
                path: buffer_path(buffer.read(cx), cx),
                buffer: buffer.downgrade(),
                lines: Vec::new(),
                truncated: false,
                revision: 0,
                scanned_revision: None,
                _subscription: subscription,
            }
        });
        if self.scope == Scope::CurrentFile {
            self.show(cx);
            self.update_results(cx);
        }
    }

    /// Forgets every result, for when more than single files changed.
    fn restart(&mut self, cx: &mut Context<Self>) {
        self.cancel_scan();
        self.files.clear();
        self.pending.clear();
        self.needs_project_search = true;
        self.limit_reached = false;
        if let Some(current) = &mut self.current {
            current.scanned_revision = None;
            current.lines.clear();
        }
        self.show(cx);
        self.update_results(cx);
    }

    fn schedule_update(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        self.debounce_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            this.update(cx, |this, cx| this.update_results(cx))
                .log_err();
        });
    }

    /// Brings the shown scope up to date. Nothing is searched while the panel is hidden.
    fn update_results(&mut self, cx: &mut Context<Self>) {
        if !self.active || self.patterns.is_empty() {
            return;
        }
        match self.scope {
            Scope::Project | Scope::ScopeBased | Scope::Changelist => self.scan_project(cx),
            Scope::CurrentFile => self.scan_current_file(cx),
        }
    }

    fn cancel_scan(&mut self) {
        self.scan_task = Task::ready(());
        self.waiting_for_index = false;
        match self.work.take() {
            Some(Work::Project) => self.needs_project_search = true,
            Some(Work::File(path)) => {
                self.pending.insert(path);
            }
            None => {}
        }
    }

    fn next_work(&mut self, cx: &mut Context<Self>) -> Option<Work> {
        self.work = if self.needs_project_search || self.pending.len() > FILES_SCANNED_ONE_BY_ONE {
            self.needs_project_search = false;
            self.pending.clear();
            Some(Work::Project)
        } else {
            self.pending.pop_first().map(Work::File)
        };
        cx.notify();
        self.work.clone()
    }

    fn scan_project(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() {
            return;
        }
        let Some(first_work) = self.next_work(cx) else {
            return;
        };
        self.scan_task = cx.spawn(async move |this, cx| {
            let mut work = first_work;
            loop {
                let result = match work {
                    Work::Project => Self::search_project(&this, cx).await,
                    Work::File(path) => Self::scan_file(&this, path, cx).await,
                };
                result.log_err();
                match this.update(cx, |this, cx| this.next_work(cx)) {
                    Ok(Some(next)) => work = next,
                    _ => break,
                }
            }
        });
    }

    async fn search_project(this: &WeakEntity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (project, query) = this.update(cx, |this, cx| {
            #[cfg(test)]
            {
                this.project_searches += 1;
            }
            this.files.clear();
            this.limit_reached = false;
            this.search_error = None;
            this.show(cx);
            let query = this.patterns.search_query();
            let query = match query {
                Ok(query) => Some(query),
                Err(error) => {
                    this.search_error =
                        Some(format!("The TODO patterns cannot be searched: {error}").into());
                    cx.notify();
                    None
                }
            };
            (this.project.clone(), query)
        })?;
        let Some(query) = query else {
            return Ok(());
        };
        let search = project.update(cx, |project, cx| project.search(query, cx));
        // Dropping the task stops the search.
        let _search_task = search.task_handle;
        let results = search.rx;

        while let Ok(result) = results.recv().await {
            match result {
                SearchResult::Buffer { buffer, .. } => {
                    let listed = this.update(cx, |this, cx| {
                        buffer_path(buffer.read(cx), cx)
                            .filter(|path| this.is_listed(path, cx))
                            .map(|path| (path, this.patterns.clone(), this.item_limit))
                    })?;
                    let Some((path, patterns, limit)) = listed else {
                        continue;
                    };
                    let languages = project.read_with(cx, |project, _| project.languages().clone());
                    let scan = scan_buffer(buffer, languages, patterns, limit, cx).await;
                    let is_full = this.update(cx, |this, cx| {
                        this.apply(path, scan);
                        // Rows are rebuilt once for all the results that are waiting.
                        if results.is_empty() {
                            this.show(cx);
                        }
                        this.limit_reached && this.item_count() >= this.item_limit
                    })?;
                    if is_full {
                        break;
                    }
                }
                SearchResult::LimitReached => {
                    this.update(cx, |this, _| this.limit_reached = true)?;
                }
                SearchResult::WaitingForScan => {
                    this.update(cx, |this, cx| {
                        this.waiting_for_index = true;
                        cx.notify();
                    })?;
                }
                SearchResult::Searching => {
                    this.update(cx, |this, cx| {
                        this.waiting_for_index = false;
                        cx.notify();
                    })?;
                }
            }
        }
        this.update(cx, |this, cx| this.show(cx))
    }

    async fn scan_file(
        this: &WeakEntity<Self>,
        path: ProjectPath,
        cx: &mut AsyncApp,
    ) -> Result<()> {
        let listed = this.update(cx, |this, cx| {
            this.is_listed(&path, cx)
                .then(|| (this.project.clone(), this.patterns.clone(), this.item_limit))
        })?;
        let Some((project, patterns, limit)) = listed else {
            return this.update(cx, |this, cx| {
                this.apply_and_show(path, Scan::default(), cx)
            });
        };
        let buffer = project
            .update(cx, |project, cx| project.open_buffer(path.clone(), cx))
            .await;
        let scan = match buffer {
            Ok(buffer) => {
                let languages = project.read_with(cx, |project, _| project.languages().clone());
                scan_buffer(buffer, languages, patterns, limit, cx).await
            }
            // A binary file, or one that is gone again, has no TODO items.
            Err(error) => {
                log::debug!("not searching {path:?} for TODO items: {error}");
                Scan::default()
            }
        };
        this.update(cx, |this, cx| this.apply_and_show(path, scan, cx))
    }

    fn apply(&mut self, path: ProjectPath, mut scan: Scan) {
        self.files.remove(&path);
        let room = self.item_limit.saturating_sub(self.item_count());
        if scan.truncated || scan.lines.len() > room {
            self.limit_reached = true;
        }
        scan.lines.truncate(room);
        if !scan.lines.is_empty() {
            self.files.insert(path, scan.lines);
        }
    }

    fn apply_and_show(&mut self, path: ProjectPath, scan: Scan, cx: &mut Context<Self>) {
        self.apply(path, scan);
        // Files were left out at the limit, and by now most of their room is free again.
        if self.limit_reached && self.item_count() < self.item_limit / 2 {
            self.needs_project_search = true;
        }
        self.show(cx);
    }

    fn item_count(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    fn scan_current_file(&mut self, cx: &mut Context<Self>) {
        let Some(current) = &self.current else {
            return;
        };
        if current.scanned_revision == Some(current.revision) {
            return;
        }
        let Some(buffer) = current.buffer.upgrade() else {
            return;
        };
        let revision = current.revision;
        let languages = self.project.read(cx).languages().clone();
        let patterns = self.patterns.clone();
        let limit = self.item_limit;
        self.current_task = cx.spawn(async move |this, cx| {
            let buffer_id = buffer.entity_id();
            let scan = scan_buffer(buffer, languages, patterns, limit, cx).await;
            this.update(cx, |this, cx| {
                if let Some(current) = &mut this.current
                    && current.buffer.entity_id() == buffer_id
                {
                    current.lines = scan.lines;
                    current.truncated = scan.truncated;
                    current.scanned_revision = Some(revision);
                    this.show(cx);
                }
            })
            .log_err();
        });
    }

    /// Rebuilds the rows from the results and the filter.
    fn show(&mut self, cx: &mut Context<Self>) {
        let query = self.filter_editor.read(cx).text(cx).to_lowercase();
        let matching = |path: Option<&ProjectPath>, lines: &[TodoLine]| {
            let path_matches =
                path.is_some_and(|path| path.path.as_unix_str().to_lowercase().contains(&query));
            let items = lines
                .iter()
                .enumerate()
                .filter(|(_, line)| {
                    self.is_shown_by_filter(line)
                        && (query.is_empty()
                            || path_matches
                            || line.text.to_lowercase().contains(&query))
                })
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            (!items.is_empty()).then_some(items)
        };
        let files: Vec<_> = match self.scope {
            Scope::CurrentFile => self
                .current
                .iter()
                .filter_map(|current| {
                    let items = matching(current.path.as_ref(), &current.lines)?;
                    Some((current.path.clone(), items))
                })
                .collect(),
            Scope::Project | Scope::ScopeBased | Scope::Changelist => {
                let included = self.scope_filter(cx);
                self.files
                    .iter()
                    .filter(|(path, _)| included.as_ref().is_none_or(|included| included(path)))
                    .filter_map(|(path, lines)| {
                        Some((Some(path.clone()), matching(Some(path), lines)?))
                    })
                    .collect()
            }
        };
        self.grouped.clear();
        let files = if self.groups_by_directory() {
            let mut directories: BTreeMap<ProjectPath, Vec<usize>> = BTreeMap::new();
            for (path, lines) in files {
                let Some(path) = path else {
                    continue;
                };
                let Some(parent) = path.path.parent() else {
                    continue;
                };
                let directory = ProjectPath {
                    worktree_id: path.worktree_id,
                    path: parent.into(),
                };
                for line in lines {
                    directories
                        .entry(directory.clone())
                        .or_default()
                        .push(self.grouped.len());
                    self.grouped.push((path.clone(), line));
                }
            }
            directories
                .into_iter()
                .map(|(directory, items)| (Some(directory), items))
                .collect()
        } else {
            files
        };
        self.tree.set_files(files);
        cx.notify();
    }

    fn is_shown_by_filter(&self, line: &TodoLine) -> bool {
        self.shown_filter
            .as_deref()
            .is_none_or(|filter| self.patterns.is_in_filter(line, filter))
    }

    fn active_changelist<'a>(&self, cx: &'a App) -> Option<&'a ActiveChangelist> {
        cx.try_global::<ActiveChangelists>()?
            .0
            .get(&self.project.entity_id())
    }

    /// Which files of the project the scope lists, `None` for all of them.
    fn scope_filter(&self, cx: &App) -> Option<Box<dyn Fn(&ProjectPath) -> bool>> {
        let listed: HashSet<ProjectPath> = match self.scope {
            Scope::Project | Scope::CurrentFile => return None,
            Scope::ScopeBased => match self.chosen_scope {
                ChosenScope::OpenFiles => self.open_files.clone(),
                ChosenScope::Directory => {
                    let directory = self
                        .current
                        .as_ref()
                        .and_then(|current| current.path.clone())
                        .and_then(|path| {
                            let parent: Arc<RelPath> = path.path.parent()?.into();
                            Some((path.worktree_id, parent))
                        });
                    return Some(Box::new(move |path: &ProjectPath| {
                        directory.as_ref().is_some_and(|(worktree_id, parent)| {
                            path.worktree_id == *worktree_id && path.path.starts_with(parent)
                        })
                    }));
                }
            },
            // Without the Commit window, every file with uncommitted changes.
            Scope::Changelist => match self.active_changelist(cx) {
                Some(changelist) => changelist.files.clone(),
                None => self
                    .project
                    .read(cx)
                    .active_repository(cx)
                    .map(|repository| {
                        let repository = repository.read(cx);
                        repository
                            .cached_status()
                            .filter_map(|entry| {
                                repository.repo_path_to_project_path(&entry.repo_path, cx)
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        };
        Some(Box::new(move |path: &ProjectPath| listed.contains(path)))
    }

    fn read_open_files(&mut self, workspace: &Workspace, cx: &App) {
        self.open_files = workspace
            .items(cx)
            .filter_map(|item| item.project_path(cx))
            .collect();
    }

    fn groups_by_directory(&self) -> bool {
        self.group_by_directory && self.scope != Scope::CurrentFile
    }

    /// The file and the line of an item row.
    fn item(
        &self,
        key: &Option<ProjectPath>,
        item: usize,
    ) -> Option<(Option<ProjectPath>, &TodoLine)> {
        if self.groups_by_directory() {
            let (path, line) = self.grouped.get(item)?;
            let line = self.files.get(path)?.get(*line)?;
            Some((Some(path.clone()), line))
        } else {
            Some((key.clone(), self.lines(key.as_ref())?.get(item)?))
        }
    }

    /// How many items a row of a file or a directory holds.
    fn item_count_under(&self, key: &Option<ProjectPath>) -> usize {
        if !self.groups_by_directory() {
            return self.lines(key.as_ref()).map_or(0, |lines| {
                lines
                    .iter()
                    .filter(|line| self.is_shown_by_filter(line))
                    .count()
            });
        }
        let Some(directory) = key else {
            return 0;
        };
        self.grouped
            .iter()
            .filter(|(path, _)| {
                path.worktree_id == directory.worktree_id
                    && path.path.parent() == Some(&*directory.path)
            })
            .count()
    }

    fn lines(&self, path: Option<&ProjectPath>) -> Option<&[TodoLine]> {
        match self.scope {
            Scope::Project | Scope::ScopeBased | Scope::Changelist => {
                self.files.get(path?).map(Vec::as_slice)
            }
            Scope::CurrentFile => self
                .current
                .as_ref()
                .map(|current| current.lines.as_slice()),
        }
    }

    fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        if self.scope == scope {
            return;
        }
        self.scope = scope;
        if scope == Scope::ScopeBased
            && let Some(workspace) = self.editors.upgrade()
        {
            self.read_open_files(workspace.read(cx), cx);
        }
        self.show(cx);
        self.update_results(cx);
    }

    /// Selects the next or the previous item and shows its place, without leaving the list.
    fn step_item(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let items = (0..self.tree.len())
            .filter(|index| matches!(self.tree.row(*index), Some((_, Some(_)))))
            .collect::<Vec<_>>();
        let current = self.tree.selected();
        let next = if forward {
            items
                .iter()
                .find(|index| current.is_none_or(|current| **index > current))
                .or_else(|| items.first())
        } else {
            items
                .iter()
                .rev()
                .find(|index| current.is_none_or(|current| **index < current))
                .or_else(|| items.last())
        };
        if let Some(index) = next.copied() {
            self.tree.select(index);
            self.open_row(index, false, window, cx);
            self.show_preview(window, cx);
            cx.notify();
        }
    }

    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_shown = !self.preview_shown;
        if self.preview.is_none() {
            self.preview = Some(picker_preview::editor_preview(
                self.project.clone(),
                window,
                cx,
            ));
        }
        self.show_preview(window, cx);
        cx.notify();
    }

    /// Puts the place of the selected item into the preview pane.
    fn show_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.preview_shown {
            return;
        }
        let Some(preview) = self.preview.clone() else {
            return;
        };
        let selected = self.tree.selected_row().and_then(|(key, item)| {
            let (path, line) = self.item(key, item?)?;
            Some((path?, Point::new(line.row, line.column)))
        });
        let Some((path, point)) = selected else {
            preview.clear(cx);
            return;
        };
        let buffer = self
            .project
            .update(cx, |project, cx| project.open_buffer(path, cx));
        self.preview_task = cx.spawn_in(window, async move |this, cx| {
            let Some(buffer) = buffer.await.log_err() else {
                return;
            };
            this.update_in(cx, |_, window, cx| {
                let snapshot = buffer.read(cx).snapshot();
                let start = snapshot.clip_point(point, Bias::Left);
                let end = Point::new(start.row, snapshot.line_len(start.row));
                let range = snapshot.point_to_offset(start)..snapshot.point_to_offset(end);
                let update = PreviewUpdate::from_buffer(
                    buffer.clone(),
                    MatchLocation {
                        anchor_range: snapshot.anchor_before(start)..snapshot.anchor_after(end),
                        range,
                    },
                );
                preview.update(update, window, cx);
                cx.notify();
            })
            .log_err();
        });
    }

    fn switch_scope(&mut self, _: &SwitchScope, _: &mut Window, cx: &mut Context<Self>) {
        let scope = match self.scope {
            Scope::Project => Scope::CurrentFile,
            Scope::CurrentFile => Scope::ScopeBased,
            Scope::ScopeBased => Scope::Changelist,
            Scope::Changelist => Scope::Project,
        };
        self.set_scope(scope, cx);
    }

    /// Opens a file or closes it, or goes to the place of a match. Without `focus_editor` the
    /// place is shown in a preview tab and the focus stays here.
    fn open_row(
        &mut self,
        index: usize,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((path, item)) = self.tree.row(index) else {
            return;
        };
        let path = path.clone();
        let Some(item) = item else {
            self.tree.toggle(&path);
            cx.notify();
            return;
        };
        let Some((path, line)) = self.item(&path, item) else {
            return;
        };
        let point = Point::new(line.row, line.column);
        let current_buffer = match self.scope {
            Scope::Project | Scope::ScopeBased | Scope::Changelist => None,
            Scope::CurrentFile => self
                .current
                .as_ref()
                .and_then(|current| current.buffer.upgrade()),
        };
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let editor = if let Some(buffer) = current_buffer {
                Some(workspace.update_in(cx, |workspace, window, cx| {
                    workspace.open_project_item::<Editor>(
                        None,
                        buffer,
                        true,
                        focus_editor,
                        focus_editor,
                        !focus_editor,
                        window,
                        cx,
                    )
                })?)
            } else if let Some(path) = path {
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        workspace.open_path_preview(
                            path,
                            None,
                            focus_editor,
                            !focus_editor,
                            true,
                            window,
                            cx,
                        )
                    })?
                    .await?
                    .downcast::<Editor>()
            } else {
                None
            };
            if let Some(editor) = editor {
                editor.update_in(cx, |editor, window, cx| {
                    // The file can have changed since it was scanned.
                    let point = editor
                        .buffer()
                        .read(cx)
                        .as_singleton()
                        .map_or(point, |buffer| {
                            buffer.read(cx).clip_point(point, Bias::Left)
                        });
                    editor.go_to_singleton_buffer_point(point, window, cx);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    /// The selected row, or else the first match.
    fn row_to_open(&self) -> Option<usize> {
        self.tree.selected().or_else(|| {
            (0..self.tree.len()).find(|index| matches!(self.tree.row(*index), Some((_, Some(_)))))
        })
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.row_to_open() {
            self.tree.select(index);
            self.open_row(index, true, window, cx);
        }
    }

    fn preview(&mut self, _: &PreviewSelectedEntry, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.row_to_open() {
            self.tree.select(index);
            self.open_row(index, false, window, cx);
        }
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let filter_is_focused = self.filter_editor.focus_handle(cx).is_focused(window);
        if !self.filter_editor.read(cx).text(cx).is_empty() {
            self.filter_editor
                .update(cx, |editor, cx| editor.set_text("", window, cx));
            self.show(cx);
        } else if filter_is_focused {
            window.focus(&self.focus_handle, cx);
        } else {
            // Escape then goes back to the editor.
            cx.propagate();
        }
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.filter_editor.focus_handle(cx), cx);
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        self.tree.select_next();
        self.show_preview(window, cx);
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        self.tree.select_previous();
        self.show_preview(window, cx);
        cx.notify();
    }

    fn select_first(&mut self, _: &SelectFirst, window: &mut Window, cx: &mut Context<Self>) {
        self.tree.select_first();
        self.show_preview(window, cx);
        cx.notify();
    }

    fn select_last(&mut self, _: &SelectLast, window: &mut Window, cx: &mut Context<Self>) {
        self.tree.select_last();
        self.show_preview(window, cx);
        cx.notify();
    }

    fn expand_selected(&mut self, _: &SelectChild, _: &mut Window, cx: &mut Context<Self>) {
        self.tree.expand_selected();
        cx.notify();
    }

    fn collapse_selected(&mut self, _: &SelectParent, _: &mut Window, cx: &mut Context<Self>) {
        self.tree.collapse_selected();
        cx.notify();
    }

    fn dispatch_context(&self, window: &Window, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults(cx.platform_info().os);
        context.add(PANEL_KEY);
        context.add("menu");
        context.add(if self.filter_editor.focus_handle(cx).is_focused(window) {
            "editing"
        } else {
            "not_editing"
        });
        context
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (path, item) = self.tree.row(index)?;
        let selected = self.tree.selected() == Some(index);
        let row = match item {
            None => {
                let (name, directory) = match path {
                    Some(path) => file_label(self.project.read(cx), path, cx),
                    None => ("untitled".into(), SharedString::default()),
                };
                file_row(
                    index,
                    name,
                    directory,
                    self.item_count_under(path),
                    self.tree.is_expanded(path),
                    selected,
                    cx,
                )
            }
            Some(item) => {
                let (file, line) = self.item(path, item)?;
                // Under a directory a row has to say which file it is in.
                let file_name = file
                    .filter(|_| self.groups_by_directory())
                    .and_then(|file| file.path.file_name().map(str::to_string));
                tree_row(ListItem::new(("tool-window-row", index)), 1, cx)
                    .aria_label(format!("{}: {}", line.row + 1, line.text))
                    .toggle_state(selected)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .when_some(file_name, |this, file_name| {
                                this.child(Label::new(file_name).single_line())
                            })
                            .child(
                                Label::new((line.row + 1).to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Placeholder),
                            )
                            .child(self.render_line_text(line, cx)),
                    )
            }
        };
        Some(
            row.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.tree.select(index);
                window.focus(&this.focus_handle, cx);
                this.open_row(index, event.click_count() > 1, window, cx);
                this.show_preview(window, cx);
                cx.notify();
            }))
            .into_any_element(),
        )
    }

    /// The text of an item with its matches, in the colours of their patterns.
    fn render_line_text(&self, line: &TodoLine, cx: &App) -> AnyElement {
        let has_colors = line
            .highlight_patterns
            .iter()
            .any(|pattern| self.patterns.color(*pattern).is_some());
        if !has_colors {
            return HighlightedLabel::from_ranges(line.text.clone(), line.highlights.clone())
                .single_line()
                .truncate()
                .into_any_element();
        }
        let accent = cx.theme().colors().text_accent;
        let highlights = line
            .highlights
            .iter()
            .zip(&line.highlight_patterns)
            .map(|(range, pattern)| {
                let style = HighlightStyle {
                    color: Some(self.patterns.color(*pattern).unwrap_or(accent)),
                    font_weight: Some(FontWeight::BOLD),
                    ..Default::default()
                };
                (range.clone(), style)
            })
            .collect::<Vec<_>>();
        div()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ui(cx)
            .child(StyledText::new(line.text.clone()).with_highlights(highlights))
            .into_any_element()
    }

    /// "Filter TODO Items": one of the filters, or all patterns.
    fn render_filter_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let panel = cx.weak_entity();
        let filters = self
            .patterns
            .filters()
            .into_iter()
            .map(str::to_string)
            .collect::<Vec<_>>();
        let shown = self.shown_filter.clone();
        PopoverMenu::new("todo-filter-menu")
            .trigger_with_tooltip(
                ToolWindowHeader::button("todo-filter", IconName::Filter)
                    .aria_label("Filter TODO Items")
                    .toggle_state(shown.is_some())
                    .tab_index(0isize),
                Tooltip::text("Filter TODO Items"),
            )
            .menu(move |window, cx| {
                let panel = panel.clone();
                let filters = filters.clone();
                let shown = shown.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    let choices = std::iter::once(None).chain(filters.into_iter().map(Some));
                    for choice in choices {
                        let label: SharedString = choice
                            .clone()
                            .map_or_else(|| "All Patterns".into(), SharedString::from);
                        let panel = panel.clone();
                        menu = menu.toggleable_entry(
                            label,
                            choice == shown,
                            IconPosition::Start,
                            None,
                            move |_, cx| {
                                let choice = choice.clone();
                                panel
                                    .update(cx, |panel, cx| {
                                        panel.shown_filter = choice;
                                        panel.show(cx);
                                    })
                                    .log_err();
                            },
                        );
                    }
                    menu.separator()
                        .action("Edit Filters…", Box::new(EditFilters))
                }))
            })
    }

    fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = |id: &'static str, label: &'static str, scope: Scope| {
            ToolWindowTab::new(id, label)
                .toggle_state(self.scope == scope)
                .on_click(cx.listener(move |this, _, _, cx| this.set_scope(scope, cx)))
        };
        let project_tab = tab("todo-project-tab", "Project", Scope::Project);
        let current_file_tab = tab("todo-current-file-tab", "Current File", Scope::CurrentFile);
        let scope_tab = tab("todo-scope-tab", "Scope Based", Scope::ScopeBased);
        let changelist_tab = tab(
            "todo-changelist-tab",
            "Current Changelist",
            Scope::Changelist,
        );
        let filter_is_focused = self.filter_editor.focus_handle(cx).is_focused(window);
        let chosen_scope = (self.scope == Scope::ScopeBased).then(|| {
            let (label, other) = match self.chosen_scope {
                ChosenScope::OpenFiles => ("Open Files", ChosenScope::Directory),
                ChosenScope::Directory => ("Current Directory", ChosenScope::OpenFiles),
            };
            Button::new("todo-chosen-scope", format!("Scope: {label}"))
                .label_size(LabelSize::Small)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.chosen_scope = other;
                    this.show(cx);
                }))
        });
        // The list that "Current Changelist" is of.
        let changelist = (self.scope == Scope::Changelist)
            .then(|| self.active_changelist(cx))
            .flatten()
            .map(|changelist| {
                Label::new(changelist.name.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted)
            });
        ToolWindowHeader::new("todo-header")
            .tab(project_tab)
            .tab(current_file_tab)
            .tab(scope_tab)
            .tab(changelist_tab)
            .child(filter_field(&self.filter_editor, filter_is_focused, cx))
            .children(chosen_scope)
            .children(changelist)
            .action(self.render_filter_menu(cx))
            .action(
                ToolWindowHeader::button("todo-previous", IconName::ArrowUp)
                    .tooltip(Tooltip::text("Previous TODO"))
                    .on_click(cx.listener(|this, _, window, cx| this.step_item(false, window, cx))),
            )
            .action(
                ToolWindowHeader::button("todo-next", IconName::ArrowDown)
                    .tooltip(Tooltip::text("Next TODO"))
                    .on_click(cx.listener(|this, _, window, cx| this.step_item(true, window, cx))),
            )
            .action(
                ToolWindowHeader::button("todo-group", IconName::Folder)
                    .toggle_state(self.group_by_directory)
                    .tooltip(Tooltip::text("Group by Directory"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.group_by_directory = !this.group_by_directory;
                        this.show(cx);
                    })),
            )
            .action(
                ToolWindowHeader::button("todo-preview", IconName::Eye)
                    .toggle_state(self.preview_shown)
                    .tooltip(Tooltip::text("Preview Source"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_preview(window, cx))),
            )
            // Feather: Options and Hide, as every tool window has them.
            .action(workspace::tool_window_actions(cx.entity_id(), cx))
    }

    fn notices(&self) -> Vec<SharedString> {
        let mut notices = Vec::new();
        if !self.patterns.invalid.is_empty() {
            notices.push(
                format!(
                    "These TODO patterns are not valid regular expressions: {}",
                    self.patterns.invalid.join(", ")
                )
                .into(),
            );
        }
        if let Some(error) = &self.search_error {
            notices.push(error.clone());
        }
        let limit_reached = match self.scope {
            Scope::Project | Scope::ScopeBased | Scope::Changelist => self.limit_reached,
            Scope::CurrentFile => self
                .current
                .as_ref()
                .is_some_and(|current| current.truncated),
        };
        if limit_reached {
            notices.push(
                format!(
                    "The list stops at {} items, so some are not shown.",
                    self.item_limit
                )
                .into(),
            );
        }
        if self.scope == Scope::Project && self.waiting_for_index {
            notices.push("Waiting for the project to be indexed…".into());
        } else if self.scope == Scope::Project
            && matches!(self.work, Some(Work::Project))
            && !self.tree.is_empty()
        {
            notices.push("Searching the project…".into());
        }
        notices
    }

    fn empty_sentence(&self, cx: &App) -> &'static str {
        if self.patterns.is_empty() {
            return "Add a pattern with Edit Filters to find TODO items.";
        }
        let is_filtered = !self.filter_editor.read(cx).text(cx).is_empty();
        match self.scope {
            Scope::Project if self.project.read(cx).visible_worktrees(cx).next().is_none() => {
                "Open a folder to see its TODO comments."
            }
            Scope::Project if matches!(self.work, Some(Work::Project)) => "Searching the project…",
            Scope::CurrentFile if self.current.is_none() => "Open a file to see its TODO comments.",
            _ if is_filtered => "No TODO item matches the filter.",
            Scope::Project => "Comments that match a TODO pattern appear here.",
            Scope::ScopeBased => "No file of this scope has a TODO comment.",
            Scope::Changelist => "No changed file has a TODO comment.",
            Scope::CurrentFile => "This file has no comment that matches a TODO pattern.",
        }
    }
}

fn active_buffer(workspace: &Workspace, cx: &App) -> Option<Entity<Buffer>> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    let editor = editor.read(cx);
    if !editor.mode().is_full() {
        return None;
    }
    editor.buffer().read(cx).as_singleton()
}

fn buffer_path(buffer: &Buffer, cx: &App) -> Option<ProjectPath> {
    buffer.file().map(|file| ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    })
}

impl Render for TodoPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.tree.is_empty() {
            empty_state(self.empty_sentence(cx)).into_any_element()
        } else {
            let list = uniform_list(
                "todo-rows",
                self.tree.len(),
                cx.processor(|this, range: Range<usize>, _, cx| {
                    range
                        .filter_map(|index| this.render_row(index, cx))
                        .collect::<Vec<_>>()
                }),
            )
            .size_full()
            .px(tree_side_padding(cx))
            .py_1()
            .track_scroll(&self.tree.scroll_handle);
            div()
                .flex_1()
                .min_h_0()
                .size_full()
                .child(list)
                .vertical_scrollbar_for(&self.tree.scroll_handle, window, cx)
                .into_any_element()
        };

        let preview = self
            .preview
            .clone()
            .filter(|_| self.preview_shown)
            .map(|preview| {
                div()
                    .h(gpui::rems(14.))
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(preview.render(PreviewLayout::Below, cx))
            });

        v_flex()
            .id("todo-panel")
            .size_full()
            .overflow_hidden()
            .key_context(self.dispatch_context(window, cx))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::preview))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::switch_scope))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::expand_selected))
            .on_action(cx.listener(Self::collapse_selected))
            .child(self.render_header(window, cx))
            .children(self.notices().into_iter().map(|notice| {
                div().px_2().py_1().child(
                    Label::new(notice)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            }))
            .child(content)
            .children(preview)
    }
}

impl Focusable for TodoPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for TodoPanel {}

impl Panel for TodoPanel {
    fn persistent_name() -> &'static str {
        "Todo Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        TodoSettings::get_global(cx).dock
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            let dock = match position {
                DockPosition::Left => settings::DockPosition::Left,
                DockPosition::Bottom => settings::DockPosition::Bottom,
                DockPosition::Right => settings::DockPosition::Right,
            };
            settings.todo.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        let settings = TodoSettings::get_global(cx);
        match self.position(window, cx) {
            DockPosition::Left | DockPosition::Right => settings.default_width,
            DockPosition::Bottom => settings.default_height,
        }
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        TodoSettings::get_global(cx)
            .button
            .then_some(IconName::ListTodo)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("TODO")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn set_active(&mut self, active: bool, _: &mut Window, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.update_results(cx);
        } else {
            self.debounce_task = Task::ready(());
            self.current_task = Task::ready(());
            self.cancel_scan();
        }
    }

    fn activation_priority(&self) -> u32 {
        9
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.todo.get_or_insert_default().button = Some(false);
        }))
    }
}
