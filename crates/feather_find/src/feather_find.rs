//! The Find tool window, which keeps the results of each search in a tab of its own, and the
//! popup with the usages at the caret.

mod results;
#[cfg(test)]
mod tests;
mod usages_popup;

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::Path,
    sync::Arc,
    time::Duration,
};

use anyhow::Result;
use editor::{Editor, Usages, UsagesKind, UsagesPresenter};
use feather_shell::{empty_state, file_label, tree_row, tree_side_padding};
use file_icons::FileIcons;
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClickEvent, Context, Entity, EntityId,
    EventEmitter, FocusHandle, Focusable, KeyContext, Pixels, PromptLevel, SharedString, Task,
    TaskExt as _, WeakEntity, Window, actions, uniform_list,
};
use language::{Anchor, Buffer, BufferSnapshot, Location, Point, ToOffset as _, ToPoint as _};
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use picker::{MatchLocation, PreviewBackend, PreviewLayout, PreviewUpdate};
use project::{
    DocumentHighlight, Project, ProjectPath,
    search::{SearchQuery, SearchResult},
};
use schemars::JsonSchema;
use search::{
    SearchOptions,
    text_finder::{
        FindRequest, FindWindow, PreparedSearch, Scope, TextContext, TextKind, is_call,
        open_buffers, parsed_snapshot, text_kind,
    },
};
use serde::Deserialize;
use ui::{
    ContextMenu, Divider, HighlightedLabel, ListItem, ListItemSpacing, PopoverMenu,
    PopoverMenuHandle, ToolWindowHeader, ToolWindowTab, Tooltip, WithScrollbar, prelude::*,
};
use util::{ResultExt as _, paths::PathMatcher};
use workspace::{
    Toast, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotificationId,
};

use crate::{
    results::{GroupKind, ITEM_LIMIT, Row, Usage, UsageType},
    usages_popup::UsagesPopup,
};

actions!(
    feather_find,
    [
        /// Focuses the Find tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Goes to the next result of the Find tool window.
        NextOccurrence,
        /// Goes to the previous result of the Find tool window.
        PreviousOccurrence,
        /// Runs the search of the tab again.
        Rerun,
        /// Closes the tab of results.
        CloseTab,
        /// Shows the next tab of results.
        NextTab,
        /// Shows the previous tab of results.
        PreviousTab,
        /// Goes to the selected result in the editor.
        JumpToSource,
        /// Excludes the selected results, or takes them back in.
        ExcludeSelected,
        /// Takes the selected results back in.
        IncludeSelected,
        /// Opens every group of the tree.
        ExpandAll,
        /// Closes every group of the tree.
        CollapseAll,
        /// Replaces every result that is not excluded, after asking.
        ReplaceAll,
        /// Replaces the selected results, after asking.
        ReplaceSelected,
        /// Shows the results as excerpts in an editor tab.
        OpenResultsInEditor,
        /// Shows or hides the preview beside the results.
        TogglePreview,
        /// Keeps the tab when newer searches would take its place, or lets it go again.
        TogglePin,
        /// Groups the results by the kind of usage, or stops to.
        GroupByUsageType,
        /// Groups the results by directory, or stops to.
        GroupByDirectory,
        /// Groups the results by file, or stops to.
        GroupByFile,
        /// Shows or hides the usages that read.
        ShowReadAccess,
        /// Shows or hides the usages that write.
        ShowWriteAccess,
        /// Shows or hides the usages in import statements.
        ShowImportStatements,
    ]
);

const PANEL_KEY: &str = "FindPanel";
const TAB_LIMIT: usize = 10;
/// Searches the project for a text and shows the results in the Find tool window. Without a text
/// it opens Find in Files.
#[derive(Clone, PartialEq, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = feather_find)]
pub struct FindText {
    pub query: String,
}

/// How long results that arrive are gathered before the rows are built from them.
const ROWS_DELAY: Duration = Duration::from_millis(100);
/// Beyond this number of files the kind of a usage is not looked up.
const CLASSIFIED_FILES: usize = 200;
const TITLE_TARGET_LIMIT: usize = 40;

pub fn init(cx: &mut App) {
    cx.set_global(UsagesPresenter(present_usages));
    cx.set_global(FindWindow(show_search));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            if !workspace.toggle_panel_focus::<FindPanel>(window, cx) {
                workspace.close_panel::<FindPanel>(window, cx);
            }
        });
        workspace.register_action(|workspace, _: &NextOccurrence, window, cx| {
            step_occurrence(workspace, true, window, cx);
        });
        workspace.register_action(|workspace, _: &PreviousOccurrence, window, cx| {
            step_occurrence(workspace, false, window, cx);
        });
        workspace.register_action(|workspace, action: &FindText, window, cx| {
            find_text(&action.query, workspace, window, cx);
        });
    })
    .detach();
}

/// A search with the options of the Text tab of Search Everywhere: the letters as they are, in
/// either case, anywhere in the project.
fn find_text(
    query: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if query.is_empty() {
        if let Some(action) = cx.build_action("text_finder::Toggle", None).log_err() {
            window.dispatch_action(action, cx);
        }
        return;
    }
    let request = FindRequest {
        text: query.to_string(),
        options: SearchOptions::default(),
        file_mask: String::new(),
        exclude: PathMatcher::default(),
        scope: Scope::Project,
        context: TextContext::Anywhere,
        replacement: None,
        replace_all: false,
    };
    show_search(request, workspace, window, cx);
}

fn step_occurrence(
    workspace: &mut Workspace,
    forward: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let stepped = workspace
        .panel_of_project::<FindPanel>(cx)
        .is_some_and(|panel| {
            workspace
                .ask_main_window(
                    window,
                    cx,
                    |stepped| *stepped,
                    |_, window, cx| panel.update(cx, |panel, cx| panel.step(forward, window, cx)),
                )
                .unwrap_or(false)
        });
    // Without results the keys keep what they meant before.
    if !stepped {
        cx.propagate();
    }
}

fn present_usages(
    usages: Usages,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if usages.locations.is_empty() {
        struct NoUsages;
        workspace.show_toast(
            Toast::new(NotificationId::unique::<NoUsages>(), "No usages found").autohide(),
            cx,
        );
        return;
    }
    if usages.at_caret {
        UsagesPopup::open(usages, workspace, window, cx);
    } else {
        show_usages(usages, workspace, window, cx);
    }
}

fn show_usages(
    usages: Usages,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel_of_project::<FindPanel>(cx) else {
        let title = title_of(usages.kind, &usages.target);
        Editor::open_usages_in_editor(workspace, usages.locations, title, window, cx);
        return;
    };
    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
        panel.update(cx, |panel, cx| panel.add_usages(usages, window, cx));
        workspace.focus_panel::<FindPanel>(window, cx);
    });
}

fn show_search(
    request: FindRequest,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel_of_project::<FindPanel>(cx) else {
        return;
    };
    let open_buffers = open_buffers(workspace, cx);
    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
        panel.update(cx, |panel, cx| {
            panel.add_search(request, open_buffers, window, cx)
        });
        workspace.focus_panel::<FindPanel>(window, cx);
    });
}

fn open_in_editor(
    workspace: &mut Workspace,
    buffer: Entity<Buffer>,
    range: &Range<Anchor>,
    focus_editor: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let point: Point = range.start.to_point(&buffer.read(cx).snapshot());
    let pane = workspace.active_pane().clone();
    let editor = workspace.open_project_item::<Editor>(
        Some(pane),
        buffer,
        true,
        focus_editor,
        true,
        // A result is opened to stay, not as a preview.
        false,
        window,
        cx,
    );
    editor.update(cx, |editor, cx| {
        editor.go_to_singleton_buffer_point(point, window, cx);
    });
}

fn shortened(text: &str) -> String {
    let mut characters = text.chars();
    let shown = characters
        .by_ref()
        .take(TITLE_TARGET_LIMIT)
        .collect::<String>();
    if characters.next().is_some() {
        format!("{shown}…")
    } else {
        shown
    }
}

fn title_of(kind: UsagesKind, target: &str) -> String {
    let name = match kind {
        UsagesKind::Usages => "Usages",
        UsagesKind::Definitions => "Definitions",
        UsagesKind::Declarations => "Declarations",
        UsagesKind::TypeDefinitions => "Type definitions",
        UsagesKind::Implementations => "Implementations",
        UsagesKind::Callers => "Callers",
        UsagesKind::Callees => "Callees",
    };
    if target.is_empty() {
        name.to_string()
    } else {
        format!("{name} of {}", shortened(target))
    }
}

fn counted(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The places as rows of a result, each file looked at once.
fn usages_of(
    project: &Project,
    places: impl IntoIterator<Item = (Entity<Buffer>, Range<Anchor>)>,
    cx: &App,
) -> Vec<Usage> {
    let mut files: HashMap<EntityId, (BufferSnapshot, Arc<str>, Arc<str>)> = HashMap::new();
    let mut seen = HashSet::new();
    places
        .into_iter()
        .filter_map(|(buffer, range)| {
            let (snapshot, directory, file_name) =
                files.entry(buffer.entity_id()).or_insert_with(|| {
                    let snapshot = buffer.read(cx).snapshot();
                    let (name, directory) = match snapshot.file() {
                        Some(file) => file_label(
                            project,
                            &ProjectPath {
                                worktree_id: file.worktree_id(cx),
                                path: file.path().clone(),
                            },
                            cx,
                        ),
                        None => ("untitled".into(), SharedString::default()),
                    };
                    (snapshot, Arc::from(&*directory), Arc::from(&*name))
                });
            let offsets = (
                buffer.entity_id(),
                range.start.to_offset(snapshot),
                range.end.to_offset(snapshot),
            );
            // A server can name one place twice.
            seen.insert(offsets).then(|| {
                Usage::new(
                    buffer.clone(),
                    snapshot,
                    range,
                    directory.clone(),
                    file_name.clone(),
                )
            })
        })
        .collect()
}

/// Where the results of a tab come from, which says how to get them again.
enum Source {
    References {
        buffer: Entity<Buffer>,
        position: Anchor,
    },
    Search {
        request: FindRequest,
        /// The query of the run that filled the tab.
        query: Option<SearchQuery>,
    },
    /// Places that only the one who handed them over can find again.
    Fixed,
}

struct Tab {
    id: usize,
    title: SharedString,
    source: Source,
    results: results::Results,
    pinned: bool,
    searching: bool,
    limit_reached: bool,
    notice: Option<SharedString>,
    replacement: Option<Entity<Editor>>,
    replace_all_when_done: bool,
    rows_scheduled: bool,
    search_task: Task<()>,
    classify_task: Task<()>,
}

pub struct FindPanel {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    tabs: Vec<Tab>,
    active_tab: usize,
    next_tab_id: usize,
    preview: Arc<dyn PreviewBackend>,
    preview_shown: bool,
    previewed: Option<(EntityId, Anchor)>,
    view_menu: PopoverMenuHandle<ContextMenu>,
}

impl FindPanel {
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
        let weak_workspace = workspace.weak_handle();
        cx.new(|cx| Self {
            preview: picker_preview::editor_preview(project.clone(), window, cx),
            project,
            workspace: weak_workspace,
            focus_handle: cx.focus_handle(),
            tabs: Vec::new(),
            active_tab: 0,
            next_tab_id: 0,
            preview_shown: true,
            previewed: None,
            view_menu: PopoverMenuHandle::default(),
        })
    }

    fn tab(&self) -> Option<&Tab> {
        self.tabs.get(self.active_tab)
    }

    fn tab_mut(&mut self) -> Option<&mut Tab> {
        self.tabs.get_mut(self.active_tab)
    }

    fn tab_by_id(&mut self, id: usize) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.id == id)
    }

    /// A tab for a search. It takes the place of an unpinned one of the same search.
    fn add_tab(&mut self, title: SharedString, source: Source) -> usize {
        self.tabs.retain(|tab| tab.pinned || tab.title != title);
        while self.tabs.iter().filter(|tab| !tab.pinned).count() >= TAB_LIMIT {
            let Some(oldest) = self.tabs.iter().position(|tab| !tab.pinned) else {
                break;
            };
            self.tabs.remove(oldest);
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.push(Tab {
            id,
            title,
            source,
            results: results::Results::default(),
            pinned: false,
            searching: false,
            limit_reached: false,
            notice: None,
            replacement: None,
            replace_all_when_done: false,
            rows_scheduled: false,
            search_task: Task::ready(()),
            classify_task: Task::ready(()),
        });
        self.active_tab = self.tabs.len() - 1;
        id
    }

    fn add_usages(&mut self, usages: Usages, window: &mut Window, cx: &mut Context<Self>) {
        let title = title_of(usages.kind, &usages.target);
        let source = match (usages.kind, usages.symbol) {
            (UsagesKind::Usages, Some((buffer, position))) => {
                Source::References { buffer, position }
            }
            _ => Source::Fixed,
        };
        let id = self.add_tab(title.into(), source);
        self.fill(id, usages.locations, window, cx);
    }

    fn fill(
        &mut self,
        id: usize,
        locations: Vec<Location>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let usages = usages_of(
            self.project.read(cx),
            locations
                .into_iter()
                .map(|location| (location.buffer, location.range)),
            cx,
        );
        let Some(tab) = self.tab_by_id(id) else {
            return;
        };
        tab.searching = false;
        tab.results.clear();
        tab.limit_reached = tab.results.add(usages);
        tab.results.rebuild();
        tab.results.step(true);
        self.classify(id, window, cx);
        self.sync_preview(window, cx);
        cx.notify();
    }

    fn add_search(
        &mut self,
        request: FindRequest,
        open_buffers: Vec<Entity<Buffer>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = shortened(&request.text);
        let title = match &request.replacement {
            Some(replacement) => format!("Replace '{text}' with '{}'", shortened(replacement)),
            None => format!("Occurrences of '{text}'"),
        };
        let replacement = request.replacement.clone().map(|replacement| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Replace with", window, cx);
                editor.set_text(replacement, window, cx);
                editor
            })
        });
        let replace_all = request.replace_all;
        let id = self.add_tab(
            title.into(),
            Source::Search {
                request,
                query: None,
            },
        );
        if let Some(tab) = self.tab_by_id(id) {
            tab.replacement = replacement;
            tab.replace_all_when_done = replace_all;
        }
        self.run_search(id, open_buffers, window, cx);
    }

    fn run_search(
        &mut self,
        id: usize,
        open_buffers: Vec<Entity<Buffer>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let Source::Search { request, query } = &mut tab.source else {
            return;
        };
        tab.results.clear();
        tab.limit_reached = false;
        tab.notice = None;
        tab.searching = false;
        tab.search_task = Task::ready(());
        tab.classify_task = Task::ready(());
        let PreparedSearch {
            query: search_query,
            filter,
        } = match request.prepare(&project, &open_buffers, cx) {
            Ok(Some(prepared)) => prepared,
            Ok(None) => {
                tab.notice = Some("No changed files".into());
                self.sync_preview(window, cx);
                cx.notify();
                return;
            }
            Err(error) => {
                tab.notice = Some(format!("The search did not start: {error}").into());
                self.sync_preview(window, cx);
                cx.notify();
                return;
            }
        };
        *query = Some(search_query.clone());
        tab.searching = true;
        tab.search_task = cx.spawn_in(window, async move |this, cx| {
            let search = project.update(cx, |project, cx| project.search(search_query, cx));
            // Dropping the task stops the search.
            let _search_task = search.task_handle;
            let results = search.rx;
            while let Ok(result) = results.recv().await {
                match result {
                    SearchResult::Buffer { buffer, ranges } => {
                        let ranges = filter.apply(&buffer, ranges, cx).await;
                        let full = this.update_in(cx, |this, window, cx| {
                            this.add_matches(id, &buffer, ranges, window, cx)
                        });
                        if !matches!(full, Ok(false)) {
                            break;
                        }
                    }
                    SearchResult::LimitReached => {
                        this.update(cx, |this, _| {
                            if let Some(tab) = this.tab_by_id(id) {
                                tab.limit_reached = true;
                            }
                        })
                        .log_err();
                    }
                    SearchResult::WaitingForScan | SearchResult::Searching => {}
                }
                // Results that are waiting must not keep the window from being drawn.
                smol::future::yield_now().await;
            }
            this.update_in(cx, |this, window, cx| {
                this.search_finished(id, window, cx);
            })
            .log_err();
        });
        self.sync_preview(window, cx);
        cx.notify();
    }

    /// Returns whether the tab has no room for more.
    fn add_matches(
        &mut self,
        id: usize,
        buffer: &Entity<Buffer>,
        ranges: Vec<Range<Anchor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let usages = usages_of(
            self.project.read(cx),
            ranges.into_iter().map(|range| (buffer.clone(), range)),
            cx,
        );
        let Some(tab) = self.tab_by_id(id) else {
            return true;
        };
        let full = tab.results.add(usages);
        tab.limit_reached |= full;
        if !tab.rows_scheduled {
            tab.rows_scheduled = true;
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(ROWS_DELAY).await;
                this.update_in(cx, |this, window, cx| this.show_rows(id, window, cx))
                    .log_err();
            })
            .detach();
        }
        full
    }

    fn show_rows(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tab_by_id(id) {
            tab.rows_scheduled = false;
            tab.results.rebuild();
            if tab.results.selected_row().is_none() {
                tab.results.step(true);
            }
        }
        self.sync_preview(window, cx);
        cx.notify();
    }

    fn search_finished(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tab_by_id(id) else {
            return;
        };
        tab.searching = false;
        let replace_all = std::mem::take(&mut tab.replace_all_when_done);
        self.show_rows(id, window, cx);
        self.classify(id, window, cx);
        if replace_all {
            self.replace(id, false, window, cx);
        }
    }

    /// Finds out what kind of usage each result is: from the syntax, and for references from the
    /// server, which tells reading from writing in one file at a time.
    fn classify(&mut self, id: usize, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let languages = project.read(cx).languages().clone();
        let Some(tab) = self.tabs.iter_mut().find(|tab| tab.id == id) else {
            return;
        };
        let asks_server = matches!(tab.source, Source::References { .. });
        let mut seen = HashSet::new();
        let buffers = tab
            .results
            .usages
            .iter()
            .filter(|usage| seen.insert(usage.buffer.entity_id()))
            .take(CLASSIFIED_FILES)
            .map(|usage| (usage.buffer.clone(), usage.range.start))
            .collect::<Vec<_>>();
        tab.classify_task = cx.spawn_in(window, async move |this, cx| {
            for (buffer, position) in buffers {
                let (parsed, original) = parsed_snapshot(&buffer, languages.clone(), cx).await;
                let applied = this.update(cx, |this, _| {
                    this.apply_syntax(id, &buffer, &parsed, &original);
                });
                if applied.is_err() {
                    return;
                }
                if asks_server {
                    let highlights = project
                        .update(cx, |project, cx| {
                            project.document_highlights(&buffer, position, cx)
                        })
                        .await;
                    // A server without this answer leaves the kind unknown.
                    if let Some(highlights) = highlights.log_err() {
                        this.update(cx, |this, cx| {
                            this.apply_access(id, &buffer, &highlights, cx);
                        })
                        .log_err();
                    }
                }
            }
            this.update_in(cx, |this, window, cx| this.show_rows(id, window, cx))
                .log_err();
        });
    }

    fn apply_syntax(
        &mut self,
        id: usize,
        buffer: &Entity<Buffer>,
        parsed: &BufferSnapshot,
        original: &language::TextBufferSnapshot,
    ) {
        let Some(tab) = self.tab_by_id(id) else {
            return;
        };
        for usage in &mut tab.results.usages {
            if usage.buffer != *buffer {
                continue;
            }
            let offset: usize = original.summary_for_anchor(&usage.range.start);
            usage.usage_type = match text_kind(parsed, offset) {
                TextKind::Code if is_call(parsed, offset) => UsageType::Call,
                TextKind::Code => continue,
                TextKind::Comment => UsageType::Comment,
                TextKind::StringLiteral => UsageType::StringLiteral,
                TextKind::Import => UsageType::Import,
            };
        }
    }

    fn apply_access(
        &mut self,
        id: usize,
        buffer: &Entity<Buffer>,
        highlights: &[DocumentHighlight],
        cx: &App,
    ) {
        let snapshot = buffer.read(cx).snapshot();
        let highlights = highlights
            .iter()
            .map(|highlight| (highlight.range.start.to_offset(&snapshot), highlight.kind))
            .collect::<HashMap<_, _>>();
        let Some(tab) = self.tab_by_id(id) else {
            return;
        };
        for usage in &mut tab.results.usages {
            if usage.buffer != *buffer || usage.usage_type != UsageType::Unclassified {
                continue;
            }
            match highlights.get(&usage.range.start.to_offset(&snapshot)) {
                Some(&lsp::DocumentHighlightKind::WRITE) => usage.usage_type = UsageType::Write,
                Some(&lsp::DocumentHighlightKind::READ) => usage.usage_type = UsageType::Read,
                _ => {}
            }
        }
    }

    fn rerun(&mut self, _: &Rerun, window: &mut Window, cx: &mut Context<Self>) {
        let project = self.project.clone();
        let Some(tab) = self.tab() else {
            return;
        };
        let id = tab.id;
        match &tab.source {
            Source::References { buffer, position } => {
                let (buffer, position) = (buffer.clone(), *position);
                let references =
                    project.update(cx, |project, cx| project.usages(&buffer, position, cx));
                let task = cx.spawn_in(window, async move |this, cx| {
                    let references = references.await;
                    this.update_in(cx, |this, window, cx| match references {
                        Ok(locations) => {
                            this.fill(id, locations.unwrap_or_default(), window, cx);
                        }
                        Err(error) => {
                            if let Some(tab) = this.tab_by_id(id) {
                                tab.searching = false;
                                tab.notice =
                                    Some(format!("The usages were not found: {error}").into());
                                cx.notify();
                            }
                        }
                    })
                    .log_err();
                });
                if let Some(tab) = self.tab_by_id(id) {
                    tab.searching = true;
                    tab.notice = None;
                    tab.search_task = task;
                }
                cx.notify();
            }
            Source::Search { .. } => {
                let open_buffers = self
                    .workspace
                    .upgrade()
                    .map(|workspace| open_buffers(workspace.read(cx), cx))
                    .unwrap_or_default();
                self.run_search(id, open_buffers, window, cx);
            }
            Source::Fixed => {}
        }
    }

    fn replace_all(&mut self, _: &ReplaceAll, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.tab().map(|tab| tab.id) {
            self.replace(id, false, window, cx);
        }
    }

    fn replace_selected(
        &mut self,
        _: &ReplaceSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.tab().map(|tab| tab.id) {
            self.replace(id, true, window, cx);
        }
    }

    /// Asks, and then replaces the results that are listed and not excluded.
    fn replace(
        &mut self,
        id: usize,
        selected_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tabs.iter().find(|tab| tab.id == id) else {
            return;
        };
        let (
            Source::Search {
                request,
                query: Some(query),
            },
            Some(replacement),
        ) = (&tab.source, &tab.replacement)
        else {
            return;
        };
        if tab.searching {
            return;
        }
        let chosen = if selected_only {
            tab.results.under_selection()
        } else {
            tab.results.ordered()
        };
        let targets = chosen
            .into_iter()
            .filter_map(|index| tab.results.usages.get(index))
            .filter(|usage| !usage.excluded)
            .cloned()
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return;
        }
        let replacement = replacement.read(cx).text(cx);
        let files = targets
            .iter()
            .map(|usage| usage.buffer.entity_id())
            .collect::<HashSet<_>>()
            .len();
        let message = format!(
            "Replace {} in {}?",
            counted(targets.len(), "occurrence", "occurrences"),
            counted(files, "file", "files"),
        );
        let mut detail = if replacement.is_empty() {
            format!("'{}' is removed.", shortened(&request.text))
        } else {
            format!(
                "'{}' is replaced with '{}'.",
                shortened(&request.text),
                shortened(&replacement)
            )
        };
        if tab.limit_reached {
            detail.push_str(" The search stopped at its limit, so there can be more.");
        }
        let query = query.clone().with_replacement(replacement);
        let answer = window.prompt(
            PromptLevel::Warning,
            &message,
            Some(&detail),
            &["Replace", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await? != 0 {
                return anyhow::Ok(());
            }
            this.update_in(cx, |this, window, cx| {
                this.apply_replacement(id, &query, targets, window, cx);
            })
        })
        .detach_and_log_err(cx);
    }

    fn apply_replacement(
        &mut self,
        id: usize,
        query: &SearchQuery,
        targets: Vec<Usage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut by_buffer: Vec<(Entity<Buffer>, Vec<Usage>)> = Vec::new();
        for usage in targets {
            match by_buffer
                .iter_mut()
                .find(|(buffer, _)| *buffer == usage.buffer)
            {
                Some((_, usages)) => usages.push(usage),
                None => by_buffer.push((usage.buffer.clone(), vec![usage])),
            }
        }

        let mut replaced: Vec<(EntityId, Range<Anchor>)> = Vec::new();
        let mut replaced_files = 0;
        let mut changed = 0;
        let mut read_only = 0;
        let mut unsaved = 0;
        let mut saves = Vec::new();
        for (buffer, mut usages) in by_buffer {
            usages.sort_by_key(|usage| usage.offset);
            let current = buffer.read(cx);
            if current.read_only() {
                read_only += usages.len();
                continue;
            }
            let was_clean = !current.is_dirty();
            let snapshot = current.snapshot();
            let mut edits = Vec::new();
            for usage in usages {
                let range =
                    usage.range.start.to_offset(&snapshot)..usage.range.end.to_offset(&snapshot);
                // The file can have changed since it was searched.
                if snapshot.text_for_range(range.clone()).collect::<String>() != usage.found {
                    changed += 1;
                    continue;
                }
                let start: Point = range.start.to_point(&snapshot);
                let end: Point = range.end.to_point(&snapshot);
                let line_start = snapshot.point_to_offset(Point::new(start.row, 0));
                let line_end =
                    snapshot.point_to_offset(Point::new(end.row, snapshot.line_len(end.row)));
                let line = snapshot
                    .text_for_range(line_start..line_end)
                    .collect::<String>();
                let Some(new_text) =
                    query.replacement_for(&line, range.start - line_start..range.end - line_start)
                else {
                    changed += 1;
                    continue;
                };
                replaced.push((buffer.entity_id(), usage.range));
                edits.push((range, new_text.into_owned()));
            }
            if edits.is_empty() {
                continue;
            }
            replaced_files += 1;
            buffer.update(cx, |buffer, cx| {
                buffer.start_transaction();
                buffer.edit(edits, None, cx);
                buffer.end_transaction(cx);
            });
            // Saving would also write what the user has typed and not saved, or write over what
            // another program has written.
            if was_clean && !buffer.read(cx).has_conflict() {
                saves.push(
                    self.project
                        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx)),
                );
            } else {
                unsaved += 1;
            }
        }

        let mut notice = format!(
            "Replaced {} in {}.",
            counted(replaced.len(), "occurrence", "occurrences"),
            counted(replaced_files, "file", "files"),
        );
        if unsaved > 0 {
            notice.push_str(&format!(
                " {} unsaved changes and not saved.",
                counted(unsaved, "file is left with", "files are left with")
            ));
        }
        if changed > 0 {
            notice.push_str(&format!(
                " {} changed since the search and left alone.",
                counted(changed, "occurrence had", "occurrences had")
            ));
        }
        if read_only > 0 {
            notice.push_str(&format!(
                " {} in read-only files.",
                counted(read_only, "occurrence is", "occurrences are")
            ));
        }

        if let Some(tab) = self.tab_by_id(id) {
            let gone = tab
                .results
                .usages
                .iter()
                .enumerate()
                .filter(|(_, usage)| {
                    replaced.iter().any(|(buffer, range)| {
                        *buffer == usage.buffer.entity_id() && *range == usage.range
                    })
                })
                .map(|(index, _)| index)
                .collect::<HashSet<_>>();
            tab.results.remove(&gone);
            tab.notice = Some(notice.clone().into());
        }
        cx.spawn(async move |this, cx| {
            let mut failures = Vec::new();
            for save in saves {
                if let Err(error) = save.await {
                    failures.push(error.to_string());
                }
            }
            if failures.is_empty() {
                return;
            }
            this.update(cx, |this, cx| {
                if let Some(tab) = this.tab_by_id(id) {
                    tab.notice =
                        Some(format!("{notice} Not saved: {}", failures.join("; ")).into());
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
        self.sync_preview(window, cx);
        cx.notify();
    }

    fn sync_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.tab().and_then(|tab| {
            let usage = tab.results.usages.get(tab.results.selected_usage()?)?;
            Some((
                usage.buffer.clone(),
                usage.range.clone(),
                usage.offset..usage.offset + usage.found.len(),
            ))
        });
        let key = target
            .as_ref()
            .map(|(buffer, range, _)| (buffer.entity_id(), range.start));
        if key == self.previewed {
            return;
        }
        self.previewed = key;
        match target {
            Some((buffer, anchor_range, range)) => self.preview.update(
                PreviewUpdate::from_buffer(
                    buffer,
                    MatchLocation {
                        anchor_range,
                        range,
                    },
                ),
                window,
                cx,
            ),
            None => self.preview.clear(cx),
        }
    }

    fn open_selected(&mut self, focus_editor: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((buffer, range)) = self.tab().and_then(|tab| {
            let usage = tab.results.usages.get(tab.results.selected_usage()?)?;
            Some((usage.buffer.clone(), usage.range.clone()))
        }) else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    open_in_editor(workspace, buffer, &range, focus_editor, window, cx);
                })
                .log_err();
        });
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.tab_mut() else {
            return false;
        };
        if tab.results.step(forward).is_none() {
            return false;
        }
        self.sync_preview(window, cx);
        self.open_selected(true, window, cx);
        cx.notify();
        true
    }

    /// Changes the active tab, and brings the preview along.
    fn update_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Tab),
    ) {
        let Some(tab) = self.tab_mut() else {
            return;
        };
        change(tab);
        self.sync_preview(window, cx);
        cx.notify();
    }

    fn activate_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.active_tab = index;
            self.sync_preview(window, cx);
            cx.notify();
        }
    }

    fn close_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        self.tabs.remove(index);
        if index < self.active_tab || self.active_tab >= self.tabs.len() {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
        self.sync_preview(window, cx);
        if self.tabs.is_empty() {
            cx.emit(PanelEvent::Close);
        }
        cx.notify();
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_at(self.active_tab, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            self.activate_tab((self.active_tab + 1) % self.tabs.len(), window, cx);
        }
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_empty() {
            let previous = (self.active_tab + self.tabs.len() - 1) % self.tabs.len();
            self.activate_tab(previous, window, cx);
        }
    }

    fn jump_to_source(&mut self, _: &JumpToSource, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected(true, window, cx);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_replacement_focused(window, cx) {
            cx.propagate();
            return;
        }
        let group =
            self.tab().and_then(
                |tab| match tab.results.rows.get(tab.results.selected_row()?)? {
                    Row::Group { key, .. } => Some(key.clone()),
                    Row::Usage { .. } => None,
                },
            );
        match group {
            Some(key) => self.update_tab(window, cx, |tab| tab.results.toggle(&key)),
            None => self.open_selected(true, window, cx),
        }
    }

    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_replacement_focused(window, cx) {
            window.focus(&self.focus_handle, cx);
        } else {
            // Escape then goes back to the editor.
            cx.propagate();
        }
    }

    fn open_results_in_editor(
        &mut self,
        _: &OpenResultsInEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.tab() else {
            return;
        };
        let title = tab.title.to_string();
        let locations = tab
            .results
            .ordered()
            .into_iter()
            .filter_map(|index| tab.results.usages.get(index))
            .filter(|usage| !usage.excluded)
            .map(|usage| Location {
                buffer: usage.buffer.clone(),
                range: usage.range.clone(),
            })
            .collect::<Vec<_>>();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    Editor::open_usages_in_editor(workspace, locations, title, window, cx);
                })
                .log_err();
        });
    }

    fn toggle_preview(&mut self, _: &TogglePreview, window: &mut Window, cx: &mut Context<Self>) {
        self.preview_shown = !self.preview_shown;
        self.previewed = None;
        self.sync_preview(window, cx);
        cx.notify();
    }

    fn toggle_group(&mut self, key: &Arc<str>, window: &mut Window, cx: &mut Context<Self>) {
        self.update_tab(window, cx, |tab| tab.results.toggle(key));
    }

    fn is_replacement_focused(&self, window: &Window, cx: &App) -> bool {
        self.tab()
            .and_then(|tab| tab.replacement.as_ref())
            .is_some_and(|replacement| replacement.focus_handle(cx).is_focused(window))
    }

    fn dispatch_context(&self, window: &Window, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults(cx.platform_info().os);
        context.add(PANEL_KEY);
        context.add("menu");
        context.add(if self.is_replacement_focused(window, cx) {
            "editing"
        } else {
            "not_editing"
        });
        context
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.tab()?;
        let selected = tab.results.selected_row() == Some(index);
        let row = tab.results.rows.get(index)?;
        let item = match row {
            Row::Group {
                key,
                kind,
                label,
                depth,
                count,
                excluded,
            } => {
                let icon = match kind {
                    GroupKind::UsageType => None,
                    GroupKind::Directory => Some(Icon::new(IconName::Folder)),
                    GroupKind::File => Some(
                        FileIcons::get_icon(Path::new(label.split("  ").next()?), cx)
                            .map(Icon::from_path)
                            .unwrap_or_else(|| Icon::new(IconName::File)),
                    ),
                };
                let toggle_key = key.clone();
                tree_row(ListItem::new(("find-row", index)), *depth, cx)
                    .spacing(ListItemSpacing::Dense)
                    .toggle_state(selected)
                    .toggle(Some(tab.results.is_expanded(key)))
                    .aria_label(label.clone())
                    .on_toggle(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.toggle_group(&toggle_key, window, cx);
                    }))
                    .when_some(icon, |this, icon| {
                        this.start_slot(icon.size(IconSize::Small).color(Color::Muted))
                    })
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child({
                                let label = Label::new(label.clone()).single_line();
                                if *excluded {
                                    label.strikethrough().color(Color::Muted)
                                } else {
                                    label
                                }
                            })
                            .child(
                                Label::new(count.to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Placeholder),
                            ),
                    )
            }
            Row::Usage {
                index: usage_index,
                depth,
            } => {
                let usage = tab.results.usages.get(*usage_index)?;
                let text = HighlightedLabel::from_ranges(
                    usage.text.clone(),
                    vec![usage.highlight.clone()],
                )
                .single_line()
                .truncate();
                let text = if usage.excluded {
                    text.strikethrough().color(Color::Muted)
                } else {
                    text
                };
                let file = (!tab.results.grouping.file).then(|| {
                    Label::new(usage.file_name.to_string())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .single_line()
                });
                tree_row(ListItem::new(("find-row", index)), *depth, cx)
                    .aria_label(format!(
                        "{}:{} {}",
                        usage.file_name,
                        usage.row + 1,
                        usage.text
                    ))
                    .spacing(ListItemSpacing::Dense)
                    .toggle_state(selected)
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .children(file)
                            .child(
                                Label::new((usage.row + 1).to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Placeholder),
                            )
                            .child(text),
                    )
            }
        };
        Some(
            item.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.update_tab(window, cx, |tab| tab.results.select(index));
                if event.click_count() > 1 {
                    this.confirm(&Confirm, window, cx);
                }
            }))
            .into_any_element(),
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self
            .tabs
            .iter()
            .enumerate()
            .map(|(index, tab)| {
                let close = IconButton::new(("find-close-tab", tab.id), IconName::Close)
                    .icon_size(IconSize::XSmall)
                    .tooltip(Tooltip::text("Close"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tab_at(index, window, cx);
                    }));
                let tab_element = ToolWindowTab::new(("find-tab", tab.id), tab.title.clone())
                    .toggle_state(index == self.active_tab)
                    .end_slot(close)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_tab(index, window, cx);
                    }));
                if tab.pinned {
                    tab_element.icon(IconName::Pin)
                } else {
                    tab_element
                }
            })
            .collect::<Vec<_>>();
        ToolWindowHeader::new("find-header")
            .title("Find")
            .tabs(tabs)
            .action(workspace::tool_window_actions(cx.entity_id(), cx))
    }

    fn button(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        action: impl Action + Clone,
    ) -> IconButton {
        let focus_handle = self.focus_handle.clone();
        let tooltip_action = action.clone();
        let tooltip_focus_handle = focus_handle.clone();
        ToolWindowHeader::button(id, icon)
            .aria_label(label)
            .tooltip(move |_window, cx| {
                Tooltip::for_action_in(label, &tooltip_action, &tooltip_focus_handle, cx)
            })
            .on_click(move |_, window, cx| {
                // The action is handled by the tool window, so the focus has to be there.
                window.focus(&focus_handle, cx);
                focus_handle.dispatch_action(&action, window, cx);
            })
    }

    fn render_view_menu(&self, tab: &Tab) -> impl IntoElement + use<> {
        let grouping = tab.results.grouping;
        let filters = tab.results.filters;
        let has_access = matches!(tab.source, Source::References { .. });
        let focus_handle = self.focus_handle.clone();
        PopoverMenu::new("find-view-menu")
            .with_handle(self.view_menu.clone())
            .trigger(ToolWindowHeader::button(
                "find-group-by",
                IconName::ListTree,
            ))
            .menu(move |window, cx| {
                let focus_handle = focus_handle.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    let entry = |menu: ContextMenu,
                                 label: &'static str,
                                 checked: bool,
                                 action: Box<dyn Action>| {
                        let focus_handle = focus_handle.clone();
                        menu.toggleable_entry(
                            label,
                            checked,
                            IconPosition::End,
                            Some(action.boxed_clone()),
                            move |window, cx| {
                                focus_handle.dispatch_action(&*action, window, cx);
                            },
                        )
                    };
                    let menu = menu.header("Group By");
                    let menu = entry(
                        menu,
                        "Usage Type",
                        grouping.usage_type,
                        Box::new(GroupByUsageType),
                    );
                    let menu = entry(
                        menu,
                        "Directory",
                        grouping.directory,
                        Box::new(GroupByDirectory),
                    );
                    let menu = entry(menu, "File", grouping.file, Box::new(GroupByFile));
                    let menu = menu.separator();
                    let menu = entry(
                        menu,
                        "Show Import Statements",
                        filters.import,
                        Box::new(ShowImportStatements),
                    );
                    if !has_access {
                        return menu;
                    }
                    let menu = entry(
                        menu,
                        "Show Read Access",
                        filters.read,
                        Box::new(ShowReadAccess),
                    );
                    entry(
                        menu,
                        "Show Write Access",
                        filters.write,
                        Box::new(ShowWriteAccess),
                    )
                }))
            })
    }

    fn render_toolbar(&self, tab: &Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let can_rerun = !matches!(tab.source, Source::Fixed);
        let (pin_icon, pin_label) = if tab.pinned {
            (IconName::Unpin, "Unpin Tab")
        } else {
            (IconName::Pin, "Pin Tab")
        };
        let mut summary = format!(
            "{} in {}",
            if matches!(tab.source, Source::Search { .. }) {
                counted(tab.results.usages.len(), "occurrence", "occurrences")
            } else {
                counted(tab.results.usages.len(), "usage", "usages")
            },
            counted(tab.results.file_count(), "file", "files"),
        );
        if tab.searching {
            summary.push_str(", searching…");
        }

        h_flex()
            .flex_none()
            .w_full()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .when(can_rerun, |this| {
                this.child(self.button("find-rerun", IconName::RotateCw, "Rerun", Rerun))
            })
            .child(self.button(
                "find-previous",
                IconName::ArrowUp,
                "Previous Occurrence",
                PreviousOccurrence,
            ))
            .child(self.button(
                "find-next",
                IconName::ArrowDown,
                "Next Occurrence",
                NextOccurrence,
            ))
            .child(self.render_view_menu(tab))
            .child(self.button(
                "find-expand",
                IconName::ExpandVertical,
                "Expand All",
                ExpandAll,
            ))
            .child(self.button(
                "find-collapse",
                IconName::ListCollapse,
                "Collapse All",
                CollapseAll,
            ))
            .child(
                self.button(
                    "find-preview",
                    IconName::Eye,
                    "Preview Usages",
                    TogglePreview,
                )
                .toggle_state(self.preview_shown),
            )
            .child(self.button("find-pin", pin_icon, pin_label, TogglePin))
            .child(self.button(
                "find-open-in-editor",
                IconName::ArrowUpRight,
                "Open Results in Editor",
                OpenResultsInEditor,
            ))
            .child(
                Label::new(summary)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .single_line(),
            )
            .child(div().flex_1())
            .when_some(tab.replacement.clone(), |this, replacement| {
                this.child(Divider::vertical())
                    .child(
                        div()
                            .w_48()
                            .px_1()
                            .border_1()
                            .rounded_sm()
                            .border_color(cx.theme().colors().border)
                            .child(replacement),
                    )
                    .child(
                        Button::new("find-replace-all", "Replace All")
                            .label_size(LabelSize::Small)
                            .disabled(tab.searching || tab.results.usages.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.replace_all(&ReplaceAll, window, cx);
                            })),
                    )
                    .child(
                        Button::new("find-replace-selected", "Replace Selected")
                            .label_size(LabelSize::Small)
                            .disabled(tab.searching || tab.results.usages.is_empty())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.replace_selected(&ReplaceSelected, window, cx);
                            })),
                    )
            })
    }

    fn render_results(&self, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if tab.results.rows.is_empty() {
            let sentence = if tab.searching {
                "Searching…"
            } else if tab.results.usages.is_empty() {
                "Nothing was found."
            } else {
                "Every result is hidden by the filters of this view."
            };
            return empty_state(sentence).into_any_element();
        }
        let list = uniform_list(
            "find-rows",
            tab.results.rows.len(),
            cx.processor(|this, range: Range<usize>, _, cx| {
                range
                    .filter_map(|index| this.render_row(index, cx))
                    .collect::<Vec<_>>()
            }),
        )
        .size_full()
        .px(tree_side_padding(cx))
        .py_1()
        .track_scroll(&tab.results.scroll_handle);
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(list)
            .vertical_scrollbar_for(&tab.results.scroll_handle, window, cx)
            .into_any_element()
    }
}

impl Render for FindPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.tab() {
            None => v_flex()
                .flex_1()
                .child(empty_state(
                    "Find Usages (Alt+F7) and Find in Files (Ctrl+Shift+F) show their results here.",
                ))
                .into_any_element(),
            Some(tab) => {
                let notices = tab
                    .limit_reached
                    .then(|| {
                        SharedString::from(format!(
                            "The list stops at {ITEM_LIMIT} results, so some are not shown."
                        ))
                    })
                    .into_iter()
                    .chain(tab.notice.clone())
                    .collect::<Vec<_>>();
                let toolbar = self.render_toolbar(tab, cx).into_any_element();
                let results = self.render_results(tab, window, cx);
                let preview = self.preview_shown.then(|| {
                    div()
                        .w(relative(0.4))
                        .flex_none()
                        .h_full()
                        .border_l_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(self.preview.render(PreviewLayout::Right, cx))
                });
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .child(toolbar)
                    .children(notices.into_iter().map(|notice| {
                        div().px_2().py_1().child(
                            Label::new(notice)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .items_start()
                            .child(results)
                            .children(preview),
                    )
                    .into_any_element()
            }
        };

        v_flex()
            .id("find-panel")
            .size_full()
            .overflow_hidden()
            .key_context(self.dispatch_context(window, cx))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::rerun))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::jump_to_source))
            .on_action(cx.listener(Self::replace_all))
            .on_action(cx.listener(Self::replace_selected))
            .on_action(cx.listener(Self::open_results_in_editor))
            .on_action(cx.listener(Self::toggle_preview))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.select_next());
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.select_previous());
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.select(0));
            }))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.select_last());
            }))
            .on_action(cx.listener(|this, _: &SelectChild, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.expand_selected());
            }))
            .on_action(cx.listener(|this, _: &SelectParent, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.collapse_selected());
            }))
            .on_action(cx.listener(|this, _: &ExcludeSelected, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.toggle_excluded());
            }))
            .on_action(cx.listener(|this, _: &IncludeSelected, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.set_excluded(false));
            }))
            .on_action(cx.listener(|this, _: &ExpandAll, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.expand_all());
            }))
            .on_action(cx.listener(|this, _: &CollapseAll, window, cx| {
                this.update_tab(window, cx, |tab| tab.results.collapse_all());
            }))
            .on_action(cx.listener(|this, _: &TogglePin, window, cx| {
                this.update_tab(window, cx, |tab| tab.pinned = !tab.pinned);
            }))
            .on_action(cx.listener(|this, _: &GroupByUsageType, window, cx| {
                this.update_tab(window, cx, |tab| {
                    tab.results.grouping.usage_type = !tab.results.grouping.usage_type;
                    tab.results.rebuild();
                });
            }))
            .on_action(cx.listener(|this, _: &GroupByDirectory, window, cx| {
                this.update_tab(window, cx, |tab| {
                    tab.results.grouping.directory = !tab.results.grouping.directory;
                    tab.results.rebuild();
                });
            }))
            .on_action(cx.listener(|this, _: &GroupByFile, window, cx| {
                this.update_tab(window, cx, |tab| {
                    tab.results.grouping.file = !tab.results.grouping.file;
                    tab.results.rebuild();
                });
            }))
            .on_action(cx.listener(|this, _: &ShowReadAccess, window, cx| {
                this.update_tab(window, cx, |tab| {
                    tab.results.filters.read = !tab.results.filters.read;
                    tab.results.rebuild();
                });
            }))
            .on_action(cx.listener(|this, _: &ShowWriteAccess, window, cx| {
                this.update_tab(window, cx, |tab| {
                    tab.results.filters.write = !tab.results.filters.write;
                    tab.results.rebuild();
                });
            }))
            .on_action(cx.listener(|this, _: &ShowImportStatements, window, cx| {
                this.update_tab(window, cx, |tab| {
                    tab.results.filters.import = !tab.results.filters.import;
                    tab.results.rebuild();
                });
            }))
            .child(self.render_header(cx))
            .child(content)
    }
}

impl Focusable for FindPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for FindPanel {}

impl Panel for FindPanel {
    fn persistent_name() -> &'static str {
        "Find Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(300.)
    }

    // The button appears with the first result, as in JetBrains.
    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        (!self.tabs.is_empty()).then_some(IconName::MagnifyingGlass)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Find")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleFocus)
    }

    fn activation_priority(&self) -> u32 {
        21
    }
}
