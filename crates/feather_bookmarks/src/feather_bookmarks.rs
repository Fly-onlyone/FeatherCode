//! The Bookmarks tool window: the bookmark lists of the project, with the descriptions.

mod bookmarks_panel_settings;
mod marks;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use editor::{Editor, EditorEvent, FeatherBookmarkMnemonic, actions::SelectAll};
use feather_shell::{
    FocusFilter, PreviewSelectedEntry, empty_state, file_label, file_row, filter_field, tree_row,
    tree_side_padding,
};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClickEvent, Context, DismissEvent, Entity,
    EventEmitter, FocusHandle, Focusable, KeyContext, MouseDownEvent, Pixels, Point as ScreenPoint,
    PromptLevel, ScrollStrategy, SharedString, Subscription, Task, UniformListScrollHandle,
    WeakEntity, Window, actions, anchored, deferred, point, uniform_list,
};
use language::{Buffer, BufferEvent};
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use project::{
    Project, ProjectPath,
    bookmark_store::{BookmarkStore, BookmarkStoreEvent, ProjectBookmark},
};
use schemars::JsonSchema;
use serde::Deserialize;
use settings::{Settings as _, SettingsStore};
use text::{Anchor, Point};
use ui::{
    ContextMenu, IconButtonShape, ListItem, ListItemSpacing, Metrics, PopoverMenu,
    ToolWindowHeader, Tooltip, WithScrollbar, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotifyTaskExt as _,
};

use crate::{
    bookmarks_panel_settings::BookmarksPanelSettings,
    marks::{BookmarkList, MarkTarget, Marks, MarksChanged},
};

actions!(
    feather_bookmarks,
    [
        /// Focuses the Bookmarks tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Edits the description of the selected bookmark, or the name of the selected list.
        EditDescription,
        /// Removes the selected bookmark, the bookmarks of the selected file, or the selected
        /// list with its bookmarks.
        RemoveSelected,
        /// Chooses a digit or a letter for the bookmark of the line, file or folder.
        ChooseMnemonic,
        /// Takes the digit or letter from the selected bookmark.
        RemoveMnemonic,
        /// Creates a bookmark list.
        CreateList,
        /// Makes new bookmarks go to the selected list.
        MarkListAsDefault,
        /// Sorts the bookmarks of the selected list by type and name.
        SortList,
        /// Moves the selected bookmark or list up.
        MoveBookmarkUp,
        /// Moves the selected bookmark or list down.
        MoveBookmarkDown,
        /// Shows the line bookmarks of a file together below it, or each in its place.
        ToggleGroupLineBookmarks,
        /// Opens the menu of the selected row.
        OpenContextMenu,
    ]
);

/// Sets the bookmark with this mnemonic here, or removes it when it is here already.
#[derive(Clone, PartialEq, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = feather_bookmarks)]
pub struct ToggleMnemonic(pub String);

/// Goes to the bookmark that has this mnemonic.
#[derive(Clone, PartialEq, Debug, Deserialize, JsonSchema, Action)]
#[action(namespace = feather_bookmarks)]
pub struct GoToMnemonic(pub String);

const PANEL_KEY: &str = "BookmarksPanel";
const DEBOUNCE: Duration = Duration::from_millis(200);
/// The most of a line that a row shows, in characters.
const LINE_LIMIT: usize = 200;

pub fn init(cx: &mut App) {
    cx.set_global(FeatherBookmarkMnemonic(marks::gutter_mnemonic));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            if !workspace.toggle_panel_focus::<BookmarksPanel>(window, cx) {
                workspace.close_panel::<BookmarksPanel>(window, cx);
            }
        });
        workspace.register_action(|workspace, _: &ChooseMnemonic, window, cx| {
            marks::choose_mnemonic(workspace, window, cx);
        });
        workspace.register_action(|workspace, action: &ToggleMnemonic, window, cx| {
            if let Some(mnemonic) = action.0.chars().next() {
                marks::toggle_mnemonic(workspace, mnemonic.to_ascii_uppercase(), window, cx);
            }
        });
        workspace.register_action(|workspace, action: &GoToMnemonic, window, cx| {
            if let Some(mnemonic) = action.0.chars().next() {
                marks::go_to_mnemonic(workspace, mnemonic.to_ascii_uppercase(), window, cx);
            }
        });
        workspace.register_action(|workspace, _: &project_panel::ToggleFileBookmark, _, cx| {
            marks::toggle_selected_file(workspace, cx);
        });
    })
    .detach();
}

struct BookmarkRow {
    buffer: Entity<Buffer>,
    anchor: Anchor,
    line: String,
    description: String,
}

struct Editing {
    buffer: Entity<Buffer>,
    anchor: Anchor,
    editor: Entity<Editor>,
    _blur: Subscription,
}

/// What a row of the tree stands for. Lists are told apart by their names.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Node {
    List(String),
    /// A bookmarked file or folder, or the file that line bookmarks are grouped below.
    File(String, PathBuf),
    Line(String, PathBuf, u32),
}

impl Node {
    fn list(&self) -> &str {
        match self {
            Node::List(list) | Node::File(list, _) | Node::Line(list, _, _) => list,
        }
    }
}

struct TreeRow {
    node: Node,
    depth: usize,
    /// The bookmarks below this row.
    count: usize,
    mnemonic: Option<char>,
}

#[derive(Default)]
struct BookmarkTree {
    rows: Vec<TreeRow>,
    selected: Option<usize>,
    collapsed: HashSet<Node>,
    scroll_handle: UniformListScrollHandle,
}

impl BookmarkTree {
    /// The selected row stays selected for as long as it is shown.
    fn set_rows(&mut self, rows: Vec<TreeRow>) {
        let selected = self.selected_node().cloned();
        let previous = self.selected;
        self.rows = rows;
        self.selected = selected
            .and_then(|node| self.rows.iter().position(|row| row.node == node))
            .or_else(|| previous.map(|index| index.min(self.rows.len().saturating_sub(1))))
            .filter(|_| !self.rows.is_empty());
    }

    fn selected_node(&self) -> Option<&Node> {
        Some(&self.rows.get(self.selected?)?.node)
    }

    fn select(&mut self, index: usize) {
        if index < self.rows.len() {
            self.selected = Some(index);
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
        }
    }

    fn select_next(&mut self) {
        let next = match self.selected {
            Some(index) if index + 1 < self.rows.len() => index + 1,
            _ => 0,
        };
        self.select(next);
    }

    fn select_previous(&mut self) {
        let previous = match self.selected {
            Some(index) if index > 0 => index - 1,
            _ => self.rows.len().saturating_sub(1),
        };
        self.select(previous);
    }

    fn is_expanded(&self, node: &Node) -> bool {
        !self.collapsed.contains(node)
    }

    fn toggle(&mut self, node: Node) {
        if !self.collapsed.remove(&node) {
            self.collapsed.insert(node);
        }
    }

    /// The row that the row at `index` is below.
    fn parent(&self, index: usize) -> Option<usize> {
        let depth = self.rows.get(index)?.depth;
        self.rows
            .get(..index)?
            .iter()
            .rposition(|row| row.depth < depth)
    }
}

pub struct BookmarksPanel {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    filter_editor: Entity<Editor>,
    tree: BookmarkTree,
    /// The line bookmarks whose files are open, by their absolute paths and rows.
    lines: HashMap<(PathBuf, u32), BookmarkRow>,
    marks: Entity<Marks>,
    /// The bookmarked files that could not be opened.
    missing_files: usize,
    is_loaded: bool,
    load_error: Option<SharedString>,
    active: bool,
    editing: Option<Editing>,
    context_menu: Option<(Entity<ContextMenu>, ScreenPoint<Pixels>, Subscription)>,
    refresh_task: Task<()>,
    debounce_task: Task<()>,
    buffer_subscriptions: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl BookmarksPanel {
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
        let workspace_handle = cx.entity().downgrade();

        cx.new(|cx| {
            let filter_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Filter", window, cx);
                editor
            });
            let bookmark_store = project.read(cx).bookmark_store();
            let marks = Marks::of(&project, cx);
            let subscriptions = vec![
                cx.subscribe(&marks, |this: &mut Self, _, _: &MarksChanged, cx| {
                    this.show(cx);
                    this.refresh(cx);
                }),
                cx.subscribe(&filter_editor, |this: &mut Self, _, event, cx| {
                    if let EditorEvent::BufferEdited = event {
                        this.show(cx);
                    }
                }),
                cx.subscribe(
                    &bookmark_store,
                    |this: &mut Self, _, _: &BookmarkStoreEvent, cx| {
                        this.refresh(cx);
                    },
                ),
                cx.observe_global::<SettingsStore>(|this, cx| this.show(cx)),
            ];

            Self {
                project,
                workspace: workspace_handle,
                focus_handle: cx.focus_handle(),
                filter_editor,
                tree: BookmarkTree::default(),
                lines: HashMap::new(),
                marks,
                missing_files: 0,
                is_loaded: false,
                load_error: None,
                active: false,
                editing: None,
                context_menu: None,
                refresh_task: Task::ready(()),
                debounce_task: Task::ready(()),
                buffer_subscriptions: Vec::new(),
                _subscriptions: subscriptions,
            }
        })
    }

    /// Reads the bookmarks from the store, which opens their files. Nothing is read while the
    /// panel is hidden.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        let store = self.project.read(cx).bookmark_store();
        // Loads the marks, should the project have had no folder before.
        Marks::of(&self.project, cx);
        self.refresh_task = cx.spawn(async move |this, cx| {
            let bookmarks = BookmarkStore::all_bookmarks(&store, cx).await;
            this.update(cx, |this, cx| match bookmarks {
                Ok(bookmarks) => this.set_bookmarks(bookmarks, cx),
                Err(error) => {
                    this.load_error =
                        Some(format!("The bookmarks could not be read: {error}").into());
                    cx.notify();
                }
            })
            .log_err();
        });
    }

    fn schedule_refresh(&mut self, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        self.debounce_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            this.update(cx, |this, cx| this.refresh(cx)).log_err();
        });
    }

    fn set_bookmarks(&mut self, bookmarks: Vec<ProjectBookmark>, cx: &mut Context<Self>) {
        let store = self.project.read(cx).bookmark_store();
        let mut lines = HashMap::new();
        let mut buffers = Vec::new();
        let mut shown_paths = HashSet::new();
        for ProjectBookmark { buffer, anchor, .. } in bookmarks {
            let Some(path) = BookmarkStore::abs_path_from_buffer(&buffer, cx) else {
                continue;
            };
            // The store's own list has the line's text in place of a missing description.
            let description = store
                .update(cx, |store, cx| {
                    store
                        .find_bookmark(&buffer, anchor, cx)
                        .map(|bookmark| bookmark.label.clone())
                })
                .unwrap_or_default();
            let snapshot = buffer.read(cx).snapshot();
            let row = snapshot.summary_for_anchor::<Point>(&anchor).row;
            let line = snapshot
                .text_for_range(Point::new(row, 0)..Point::new(row, snapshot.line_len(row)))
                .collect::<String>()
                .trim()
                .chars()
                .take(LINE_LIMIT)
                .collect();
            if !buffers.contains(&buffer) {
                buffers.push(buffer.clone());
            }
            lines.insert(
                (path.to_path_buf(), row),
                BookmarkRow {
                    buffer,
                    anchor,
                    line,
                    description,
                },
            );
            shown_paths.insert(path);
        }

        // Edits move bookmarks and change the text of their lines.
        self.buffer_subscriptions = buffers
            .iter()
            .map(|buffer| {
                cx.subscribe(buffer, |this, _, event, cx| {
                    if matches!(event, BufferEvent::Edited { .. } | BufferEvent::Reloaded) {
                        this.schedule_refresh(cx);
                    }
                })
            })
            .collect();
        self.missing_files = store
            .read(cx)
            .all_serialized_bookmarks(cx)
            .keys()
            .filter(|path| !shown_paths.contains(*path))
            .count();
        self.lines = lines;
        self.is_loaded = true;
        self.load_error = None;
        self.marks.update(cx, |marks, cx| marks.sync(cx));
        self.show(cx);
    }

    /// The path as the filter and the grouping see it: from the project's folder, if it is in one.
    fn shown_path(&self, path: &Path, cx: &App) -> String {
        match self
            .project
            .read(cx)
            .project_path_for_absolute_path(path, cx)
        {
            Some(project_path) => project_path.path.as_unix_str().to_string(),
            None => path.display().to_string(),
        }
    }

    /// Rebuilds the rows from the lists and the filter.
    fn show(&mut self, cx: &mut Context<Self>) {
        let query = self.filter_editor.read(cx).text(cx).to_lowercase();
        let is_grouped = BookmarksPanelSettings::get_global(cx).group_line_bookmarks;
        let lists = self.marks.read(cx).lists();
        // A single list without bookmarks says nothing, and neither do the lists before their
        // lines have been read.
        let is_bare =
            !self.is_loaded || (lists.len() <= 1 && lists.iter().all(|list| list.marks.is_empty()));
        let mut rows = Vec::new();
        for list in lists.iter().filter(|_| !is_bare) {
            let shown = list
                .marks
                .iter()
                .filter_map(|mark| {
                    let row = mark.row(cx);
                    let line = match row {
                        Some(row) => Some(self.lines.get(&(mark.path.clone(), row))?),
                        None => None,
                    };
                    let matches = query.is_empty()
                        || self
                            .shown_path(&mark.path, cx)
                            .to_lowercase()
                            .contains(&query)
                        || line.is_some_and(|line| {
                            line.line.to_lowercase().contains(&query)
                                || line.description.to_lowercase().contains(&query)
                        });
                    matches.then(|| (mark.path.clone(), row, mark.mnemonic))
                })
                .collect::<Vec<_>>();
            if !query.is_empty() && shown.is_empty() {
                continue;
            }
            let list_node = Node::List(list.name.clone());
            let is_expanded = self.tree.is_expanded(&list_node);
            rows.push(TreeRow {
                node: list_node,
                depth: 0,
                count: shown.len(),
                mnemonic: None,
            });
            if !is_expanded {
                continue;
            }
            let name = &list.name;
            let line_node = |path: &Path, row: u32, mnemonic, depth| TreeRow {
                node: Node::Line(name.clone(), path.to_path_buf(), row),
                depth,
                count: 0,
                mnemonic,
            };
            let file_node = |path: &Path, mnemonic, count| TreeRow {
                node: Node::File(name.clone(), path.to_path_buf()),
                depth: 1,
                count,
                mnemonic,
            };
            if !is_grouped {
                rows.extend(shown.iter().map(|(path, row, mnemonic)| match row {
                    Some(row) => line_node(path, *row, *mnemonic, 1),
                    None => file_node(path, *mnemonic, 0),
                }));
                continue;
            }
            let mut grouped = HashSet::new();
            for (path, _, _) in &shown {
                if !grouped.insert(path) {
                    continue;
                }
                let of_file = || shown.iter().filter(move |(other, _, _)| other == path);
                let mnemonic = of_file()
                    .find(|(_, row, _)| row.is_none())
                    .and_then(|(_, _, mnemonic)| *mnemonic);
                let count = of_file().filter(|(_, row, _)| row.is_some()).count();
                let is_expanded = self
                    .tree
                    .is_expanded(&Node::File(name.clone(), path.clone()));
                rows.push(file_node(path, mnemonic, count));
                if is_expanded {
                    rows.extend(of_file().filter_map(|(path, row, mnemonic)| {
                        Some(line_node(path, (*row)?, *mnemonic, 2))
                    }));
                }
            }
        }
        self.tree.set_rows(rows);
        cx.notify();
    }

    fn line(&self, path: &Path, row: u32) -> Option<&BookmarkRow> {
        self.lines.get(&(path.to_path_buf(), row))
    }

    fn target(&self, path: &Path, row: Option<u32>) -> Option<MarkTarget> {
        match row {
            Some(row) => Some(MarkTarget::Line {
                buffer: self.line(path, row)?.buffer.clone(),
                path: path.to_path_buf(),
                row,
            }),
            None => Some(MarkTarget::Path(path.to_path_buf())),
        }
    }

    /// The bookmark of a row. A file that only groups line bookmarks has none of its own.
    fn selected_target(&self, cx: &App) -> Option<MarkTarget> {
        match self.tree.selected_node()? {
            Node::List(_) => None,
            Node::Line(_, path, row) => self.target(path, Some(*row)),
            Node::File(list, path) => {
                let is_bookmarked = self.list(list, cx).is_some_and(|list| {
                    list.marks
                        .iter()
                        .any(|mark| &mark.path == path && mark.row(cx).is_none())
                });
                is_bookmarked.then(|| MarkTarget::Path(path.clone()))
            }
        }
    }

    fn list<'a>(&self, name: &str, cx: &'a App) -> Option<&'a BookmarkList> {
        self.marks
            .read(cx)
            .lists()
            .iter()
            .find(|list| list.name == name)
    }

    /// Goes to a bookmark. Without `focus_editor` its file is shown in a preview tab and the
    /// focus stays here.
    fn open_row(
        &mut self,
        index: usize,
        focus_editor: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.tree.rows.get(index) else {
            return;
        };
        let (node, count) = (row.node.clone(), row.count);
        match &node {
            Node::File(_, path) if count == 0 => {
                if focus_editor {
                    let workspace = self.workspace.clone();
                    let path = path.clone();
                    window.defer(cx, move |window, cx| {
                        workspace
                            .update(cx, |workspace, cx| {
                                marks::go_to(workspace, path, None, window, cx)
                            })
                            .log_err();
                    });
                }
                return;
            }
            Node::List(_) | Node::File(..) => {
                self.tree.toggle(node);
                self.show(cx);
                return;
            }
            Node::Line(..) => {}
        }
        let Node::Line(_, path, row) = &node else {
            return;
        };
        let Some(bookmark) = self.line(path, *row) else {
            return;
        };
        let buffer = bookmark.buffer.clone();
        let anchor = bookmark.anchor;
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let editor = workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_project_item::<Editor>(
                    None,
                    buffer.clone(),
                    true,
                    focus_editor,
                    focus_editor,
                    !focus_editor,
                    window,
                    cx,
                )
            })?;
            editor.update_in(cx, |editor, window, cx| {
                let point = buffer
                    .read(cx)
                    .snapshot()
                    .summary_for_anchor::<Point>(&anchor);
                editor.go_to_singleton_buffer_point(point, window, cx);
            })?;
            anyhow::Ok(())
        })
        .detach_and_notify_err(self.workspace.clone(), window, cx);
    }

    /// The description of a line bookmark is edited in its row, the name of a list in a dialog.
    fn edit_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.tree.rows.get(index).map(|row| row.node.clone()) else {
            return;
        };
        match node {
            Node::List(name) => self.show_list_dialog(Some(name), window, cx),
            Node::File(..) => {}
            Node::Line(_, path, row) => {
                let Some(bookmark) = self.line(&path, row) else {
                    return;
                };
                let buffer = bookmark.buffer.clone();
                let anchor = bookmark.anchor;
                let description = bookmark.description.clone();
                let editor = cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_placeholder_text("Description", window, cx);
                    editor.set_text(description, window, cx);
                    editor.select_all(&SelectAll, window, cx);
                    editor
                });
                let focus_handle = editor.focus_handle(cx);
                let blur = cx.on_blur(&focus_handle, window, |this, _, cx| {
                    this.editing = None;
                    cx.notify();
                });
                self.editing = Some(Editing {
                    buffer,
                    anchor,
                    editor,
                    _blur: blur,
                });
                window.focus(&focus_handle, cx);
                cx.notify();
            }
        }
    }

    fn show_list_dialog(
        &mut self,
        renames: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    marks::show_list_dialog(workspace, renames, window, cx)
                })
                .log_err();
        });
    }

    /// Removes the bookmark of a row. A list, or several bookmarks of a file, only after a
    /// question.
    fn remove_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.tree.rows.get(index) else {
            return;
        };
        let node = row.node.clone();
        let (question, answer_label, targets, deleted_list) = match &node {
            Node::Line(_, path, row) => {
                let targets = self.target(path, Some(*row)).into_iter().collect();
                (None, "", targets, None)
            }
            Node::File(list, path) => {
                // Ungrouped, the row is the bookmark of the file alone.
                let targets = if BookmarksPanelSettings::get_global(cx).group_line_bookmarks {
                    self.targets_of(list, |other| other == path, cx)
                } else {
                    vec![MarkTarget::Path(path.clone())]
                };
                let lines = targets
                    .iter()
                    .filter(|target| matches!(target, MarkTarget::Line { .. }))
                    .count();
                let question = (lines > 0).then(|| {
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string());
                    format!("Remove all {lines} bookmarks in {name}?")
                });
                (question, "Remove All", targets, None)
            }
            Node::List(name) => {
                let targets = self.targets_of(name, |_| true, cx);
                let is_empty = self.list(name, cx).is_none_or(|list| list.marks.is_empty());
                let question = (!is_empty).then(|| {
                    format!(
                        "Are you sure you want to delete '{name}' bookmark list? \
                         This action can't be undone."
                    )
                });
                (question, "Delete", targets, Some(name.clone()))
            }
        };
        let Some(question) = question else {
            self.remove_targets(targets, deleted_list, cx);
            return;
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            None,
            &[answer_label, "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| {
                    this.remove_targets(targets, deleted_list, cx)
                })
                .log_err();
            }
        })
        .detach();
    }

    fn targets_of(
        &self,
        list: &str,
        is_wanted: impl Fn(&Path) -> bool,
        cx: &App,
    ) -> Vec<MarkTarget> {
        self.list(list, cx)
            .into_iter()
            .flat_map(|list| &list.marks)
            .filter(|mark| is_wanted(&mark.path))
            .filter_map(|mark| self.target(&mark.path, mark.row(cx)))
            .collect()
    }

    fn remove_targets(
        &mut self,
        targets: Vec<MarkTarget>,
        deleted_list: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.marks.update(cx, |marks, cx| {
            for target in &targets {
                marks.remove(target, cx);
            }
            if let Some(name) = deleted_list {
                marks.delete_list(&name, cx);
            }
        });
    }

    /// The selected row, or else the first line bookmark.
    fn row_to_open(&self) -> Option<usize> {
        self.tree.selected.or_else(|| {
            self.tree
                .rows
                .iter()
                .position(|row| matches!(row.node, Node::Line(..)))
        })
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editing) = self.editing.take() {
            let description = editing.editor.read(cx).text(cx);
            let store = self.project.read(cx).bookmark_store();
            store.update(cx, |store, cx| {
                store.edit_bookmark(&editing.buffer, editing.anchor, description, cx);
            });
            window.focus(&self.focus_handle, cx);
            cx.notify();
        } else if let Some(index) = self.row_to_open() {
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
        if self.editing.take().is_some() {
            window.focus(&self.focus_handle, cx);
            cx.notify();
        } else if !self.filter_editor.read(cx).text(cx).is_empty() {
            self.filter_editor
                .update(cx, |editor, cx| editor.set_text("", window, cx));
            self.show(cx);
        } else if self.filter_editor.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus_handle, cx);
        } else {
            // Escape then goes back to the editor.
            cx.propagate();
        }
    }

    fn edit_selected(&mut self, _: &EditDescription, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tree.selected {
            self.edit_row(index, window, cx);
        }
    }

    fn remove_selected(&mut self, _: &RemoveSelected, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tree.selected {
            self.remove_row(index, window, cx);
        }
    }

    fn choose_mnemonic(&mut self, _: &ChooseMnemonic, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected_target(cx) else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    marks::show_mnemonic_popup(workspace, target, window, cx)
                })
                .log_err();
        });
    }

    fn toggle_mnemonic(
        &mut self,
        action: &ToggleMnemonic,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(mnemonic) = action.0.chars().next()
            && let Some(target) = self.selected_target(cx)
        {
            let mnemonic = mnemonic.to_ascii_uppercase();
            marks::toggle_target_mnemonic(self.marks.clone(), target, mnemonic, window, cx);
        }
    }

    fn remove_mnemonic(&mut self, _: &RemoveMnemonic, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.selected_target(cx) {
            self.marks
                .update(cx, |marks, cx| marks.set(&target, None, cx));
        }
    }

    fn create_list(&mut self, _: &CreateList, window: &mut Window, cx: &mut Context<Self>) {
        self.show_list_dialog(None, window, cx);
    }

    fn mark_as_default(&mut self, _: &MarkListAsDefault, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(name) = self
            .tree
            .selected_node()
            .map(|node| node.list().to_string())
        {
            self.marks
                .update(cx, |marks, cx| marks.set_default(&name, cx));
        }
    }

    fn sort_list(&mut self, _: &SortList, _: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self
            .tree
            .selected_node()
            .map(|node| node.list().to_string())
        else {
            return;
        };
        let project = self.project.read(cx);
        let folders = self
            .list(&name, cx)
            .into_iter()
            .flat_map(|list| &list.marks)
            .filter(|mark| {
                project
                    .project_path_for_absolute_path(&mark.path, cx)
                    .and_then(|path| project.entry_for_path(&path, cx))
                    .is_some_and(|entry| entry.is_dir())
            })
            .map(|mark| mark.path.clone())
            .collect::<HashSet<_>>();
        self.marks.update(cx, |marks, cx| {
            marks.sort_list(&name, &|path| folders.contains(path), cx)
        });
    }

    fn move_up(&mut self, _: &MoveBookmarkUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selected(false, cx);
    }

    fn move_down(&mut self, _: &MoveBookmarkDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selected(true, cx);
    }

    /// The bookmarks that the selected row stands for, as places in its list.
    fn selected_places(&self, cx: &App) -> Option<(String, Vec<usize>)> {
        let node = self.tree.selected_node()?;
        let list = self.list(node.list(), cx)?;
        let places = list
            .marks
            .iter()
            .enumerate()
            .filter(|(_, mark)| match node {
                Node::List(_) => false,
                Node::File(_, path) => {
                    let is_grouped = BookmarksPanelSettings::get_global(cx).group_line_bookmarks;
                    &mark.path == path && (is_grouped || mark.row(cx).is_none())
                }
                Node::Line(_, path, row) => &mark.path == path && mark.row(cx) == Some(*row),
            })
            .map(|(place, _)| place)
            .collect::<Vec<_>>();
        Some((list.name.clone(), places))
    }

    /// Swaps the selected row with the one before or after it below the same parent.
    fn move_selected(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(node) = self.tree.selected_node().cloned() else {
            return;
        };
        if let Node::List(name) = &node {
            self.marks
                .update(cx, |marks, cx| marks.move_list(name, down, cx));
            return;
        }
        // With a filter, the neighbour in the window is not the neighbour in the list.
        if !self.filter_editor.read(cx).text(cx).is_empty() {
            return;
        }
        let Some((name, places)) = self.selected_places(cx) else {
            return;
        };
        let Some(first) = places.first().copied() else {
            return;
        };
        let Some(list) = self.list(&name, cx) else {
            return;
        };
        let is_grouped = BookmarksPanelSettings::get_global(cx).group_line_bookmarks;
        let is_shown = |place: &usize| {
            list.marks
                .get(*place)
                .is_some_and(|mark| match mark.row(cx) {
                    Some(row) => self.line(&mark.path, row).is_some(),
                    None => true,
                })
        };
        // The list as the window shows it: the blocks of places that move together.
        let mut blocks: Vec<Vec<usize>> = Vec::new();
        if is_grouped {
            let mut block_of_path = HashMap::new();
            for (place, mark) in list.marks.iter().enumerate() {
                let block = *block_of_path
                    .entry(mark.path.clone())
                    .or_insert_with(|| blocks.len());
                match blocks.get_mut(block) {
                    Some(block) => block.push(place),
                    None => blocks.push(vec![place]),
                }
            }
        } else {
            blocks = (0..list.marks.len()).map(|place| vec![place]).collect();
        }
        let Some(current) = blocks.iter().position(|block| block.contains(&first)) else {
            return;
        };
        if is_grouped && matches!(node, Node::Line(..)) {
            let Some(block) = blocks.get_mut(current) else {
                return;
            };
            let Some(position) = block.iter().position(|place| *place == first) else {
                return;
            };
            let is_line = |place: &usize| {
                is_shown(place)
                    && list
                        .marks
                        .get(*place)
                        .is_some_and(|mark| mark.row(cx).is_some())
            };
            let Some(other) = neighbour(block, position, down, is_line) else {
                return;
            };
            block.swap(position, other);
        } else {
            let Some(other) =
                neighbour(&blocks, current, down, |block| block.iter().any(&is_shown))
            else {
                return;
            };
            blocks.swap(current, other);
        }
        let order = blocks.into_iter().flatten().collect::<Vec<_>>();
        self.marks
            .update(cx, |marks, cx| marks.arrange(&name, &order, cx));
    }

    fn move_selected_to(&mut self, list: &str, cx: &mut Context<Self>) {
        let Some((from, places)) = self.selected_places(cx) else {
            return;
        };
        self.marks
            .update(cx, |marks, cx| marks.move_to_list(&from, &places, list, cx));
    }

    fn toggle_grouping(
        &mut self,
        _: &ToggleGroupLineBookmarks,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let grouped = !BookmarksPanelSettings::get_global(cx).group_line_bookmarks;
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings
                .bookmarks_panel
                .get_or_insert_default()
                .group_line_bookmarks = Some(grouped);
        });
    }

    fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.tree.selected else {
            return;
        };
        let state = self.tree.scroll_handle.0.borrow();
        let bounds = state.base_handle.bounds();
        let row_height = state.last_item_size.map_or(Pixels::ZERO, |size| {
            size.contents.height / self.tree.rows.len().max(1) as f32
        });
        let position = bounds.origin
            + point(
                Metrics::get(cx).tree_indent.pixels() * 2.,
                row_height * (index + 1) as f32 + state.base_handle.offset().y,
            );
        drop(state);
        self.deploy_context_menu(position, window, cx);
    }

    fn deploy_context_menu(
        &mut self,
        position: ScreenPoint<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(node) = self.tree.selected_node().cloned() else {
            return;
        };
        let focus_handle = self.focus_handle.clone();
        let panel = cx.weak_entity();
        let other_lists = self
            .marks
            .read(cx)
            .lists()
            .iter()
            .filter(|list| list.name != node.list())
            .map(|list| list.name.clone())
            .collect::<Vec<_>>();
        let has_mnemonic = self
            .tree
            .selected
            .and_then(|index| self.tree.rows.get(index))
            .is_some_and(|row| row.mnemonic.is_some());
        let has_bookmark = self.selected_target(cx).is_some();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let menu = menu.context(focus_handle);
            if let Node::List(_) = node {
                return menu
                    .action("Rename Bookmark List…", Box::new(EditDescription))
                    .action("Mark List as Default", Box::new(MarkListAsDefault))
                    .action("Sort Bookmarks by Type & Name", Box::new(SortList))
                    .action("Move Up", Box::new(MoveBookmarkUp))
                    .action("Move Down", Box::new(MoveBookmarkDown))
                    .separator()
                    .action("Create Bookmark List…", Box::new(CreateList))
                    .action("Delete Bookmark List", Box::new(RemoveSelected));
            }
            let is_line = matches!(node, Node::Line(..));
            menu.when(is_line, |menu| {
                menu.action("Rename Bookmark…", Box::new(EditDescription))
            })
            .when(has_bookmark, |menu| {
                menu.action("Change Mnemonic…", Box::new(ChooseMnemonic))
            })
            .when(has_mnemonic, |menu| {
                menu.action("Remove Mnemonic", Box::new(RemoveMnemonic))
            })
            .action("Move Up", Box::new(MoveBookmarkUp))
            .action("Move Down", Box::new(MoveBookmarkDown))
            .when(!other_lists.is_empty(), |menu| {
                menu.submenu("Move to List", move |mut menu, _, _| {
                    for name in &other_lists {
                        let panel = panel.clone();
                        let list = name.clone();
                        menu = menu.entry(name.clone(), None, move |_, cx| {
                            panel
                                .update(cx, |panel, cx| panel.move_selected_to(&list, cx))
                                .log_err();
                        });
                    }
                    menu
                })
            })
            .separator()
            .action("Delete Bookmark", Box::new(RemoveSelected))
        });
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    window.focus(&this.focus_handle, cx);
                }
                this.context_menu = None;
                cx.notify();
            });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.filter_editor.focus_handle(cx), cx);
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.tree.select_next();
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.tree.select_previous();
        cx.notify();
    }

    fn select_first(&mut self, _: &SelectFirst, _: &mut Window, cx: &mut Context<Self>) {
        self.tree.select(0);
        cx.notify();
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.tree.select(self.tree.rows.len().saturating_sub(1));
        cx.notify();
    }

    fn expand_selected(&mut self, _: &SelectChild, _: &mut Window, cx: &mut Context<Self>) {
        let Some(node) = self.tree.selected_node().cloned() else {
            return;
        };
        if matches!(node, Node::Line(..)) {
            return;
        }
        if self.tree.is_expanded(&node) {
            self.tree.select_next();
            cx.notify();
        } else {
            self.tree.toggle(node);
            self.show(cx);
        }
    }

    fn collapse_selected(&mut self, _: &SelectParent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tree.selected else {
            return;
        };
        let Some(row) = self.tree.rows.get(index) else {
            return;
        };
        let can_collapse = match &row.node {
            Node::List(_) => true,
            Node::File(..) => row.count > 0,
            Node::Line(..) => false,
        };
        if can_collapse && self.tree.is_expanded(&row.node) {
            let node = row.node.clone();
            self.tree.toggle(node);
            self.show(cx);
        } else if let Some(parent) = self.tree.parent(index) {
            self.tree.select(parent);
            cx.notify();
        }
    }

    fn dispatch_context(&self, window: &Window, cx: &App) -> KeyContext {
        let mut context = KeyContext::new_with_defaults(cx.platform_info().os);
        context.add(PANEL_KEY);
        context.add("menu");
        let is_editing = self.filter_editor.focus_handle(cx).is_focused(window)
            || self
                .editing
                .as_ref()
                .is_some_and(|editing| editing.editor.focus_handle(cx).is_focused(window));
        context.add(if is_editing { "editing" } else { "not_editing" });
        context
    }

    /// The name of a file and the folder it is in.
    fn label(&self, path: &Path, cx: &App) -> (SharedString, SharedString) {
        let project = self.project.read(cx);
        let project_path: Option<ProjectPath> = project.project_path_for_absolute_path(path, cx);
        match project_path {
            Some(project_path) => file_label(project, &project_path, cx),
            None => {
                let name = path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let folder = path
                    .parent()
                    .map(|folder| folder.display().to_string())
                    .unwrap_or_default();
                (name.into(), folder.into())
            }
        }
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.tree.rows.get(index)?;
        let selected = self.tree.selected == Some(index);
        let remove_button = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            IconButton::new((id, index), IconName::Trash)
                .shape(IconButtonShape::Square)
                .icon_size(IconSize::Small)
                .tooltip(Tooltip::text(label))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.remove_row(index, window, cx);
                }))
        };
        let item = match &row.node {
            Node::List(name) => {
                let is_default = self.list(name, cx).is_some_and(|list| list.is_default);
                tree_row(ListItem::new(("tool-window-row", index)), 0, cx)
                    .aria_label(name.clone())
                    .spacing(ListItemSpacing::Dense)
                    .toggle_state(selected)
                    .toggle(Some(self.tree.is_expanded(&row.node)))
                    .start_slot(
                        Icon::new(IconName::Bookmark)
                            .size(IconSize::Medium)
                            .color(Color::Muted),
                    )
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(Label::new(name.clone()).single_line())
                            .when(is_default, |this| {
                                this.child(
                                    Label::new("Default")
                                        .size(LabelSize::Small)
                                        .color(Color::Accent),
                                )
                            })
                            .child(
                                Label::new(row.count.to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Placeholder),
                            ),
                    )
                    .end_slot(remove_button(
                        "remove-bookmark-list",
                        "Delete Bookmark List",
                        cx,
                    ))
                    .show_end_slot_on_hover()
            }
            Node::File(_, path) => {
                let (name, directory) = self.label(path, cx);
                let name = match row.mnemonic {
                    Some(mnemonic) => format!("[{mnemonic}] {name}").into(),
                    None => name,
                };
                let expanded = self.tree.is_expanded(&row.node);
                file_row(index, name, directory, row.count, expanded, selected, cx)
                    .indent_level(2)
                    .toggle((row.count > 0).then_some(expanded))
                    .end_slot(remove_button(
                        "remove-bookmarks-in-file",
                        "Remove All in File",
                        cx,
                    ))
                    .show_end_slot_on_hover()
            }
            Node::Line(_, path, line_row) => {
                let bookmark = self.line(path, *line_row)?;
                let editor = self
                    .editing
                    .as_ref()
                    .filter(|editing| {
                        editing.buffer == bookmark.buffer && editing.anchor == bookmark.anchor
                    })
                    .map(|editing| editing.editor.clone());
                let text = match editor {
                    Some(editor) => div().flex_1().min_w_0().child(editor).into_any_element(),
                    None => {
                        let has_description = !bookmark.description.is_empty();
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .when(has_description, |this| {
                                this.child(Label::new(bookmark.description.clone()).single_line())
                            })
                            .child(
                                Label::new(bookmark.line.clone())
                                    .color(if has_description {
                                        Color::Muted
                                    } else {
                                        Color::Default
                                    })
                                    .single_line()
                                    .truncate(),
                            )
                            .into_any_element()
                    }
                };
                // Below its file the number is enough.
                let place = if row.depth > 1 {
                    (line_row + 1).to_string()
                } else {
                    format!("{}:{}", self.label(path, cx).0, line_row + 1)
                };
                let shown = if bookmark.description.is_empty() {
                    &bookmark.line
                } else {
                    &bookmark.description
                };
                tree_row(ListItem::new(("tool-window-row", index)), row.depth, cx)
                    .aria_label(format!("{place} {shown}"))
                    .toggle_state(selected)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .when_some(row.mnemonic, |this, mnemonic| {
                                this.child(
                                    div()
                                        .px_1()
                                        .border_1()
                                        .rounded_sm()
                                        .border_color(cx.theme().colors().border)
                                        .child(
                                            Label::new(mnemonic.to_string()).size(LabelSize::Small),
                                        ),
                                )
                            })
                            .child(
                                Label::new(place)
                                    .size(LabelSize::Small)
                                    .color(Color::Placeholder),
                            )
                            .child(text),
                    )
                    .end_slot(
                        h_flex()
                            .child(
                                IconButton::new(("edit-bookmark", index), IconName::Pencil)
                                    .shape(IconButtonShape::Square)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text("Edit Description"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.tree.select(index);
                                        this.edit_row(index, window, cx);
                                    })),
                            )
                            .child(remove_button("remove-bookmark", "Remove Bookmark", cx)),
                    )
                    .show_end_slot_on_hover()
            }
        };
        Some(
            item.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                // A click into the description that is being edited stays with its editor.
                if this
                    .editing
                    .as_ref()
                    .is_some_and(|editing| editing.editor.focus_handle(cx).is_focused(window))
                {
                    return;
                }
                this.tree.select(index);
                window.focus(&this.focus_handle, cx);
                this.open_row(index, event.click_count() > 1, window, cx);
                cx.notify();
            }))
            .on_secondary_mouse_down(cx.listener(
                move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.tree.select(index);
                    this.deploy_context_menu(event.position, window, cx);
                },
            ))
            .into_any_element(),
        )
    }

    fn empty_sentence(&self, cx: &App) -> &'static str {
        let store_is_empty = self.project.read(cx).bookmark_store().read(cx).is_empty();
        if !self.is_loaded && !store_is_empty {
            "Loading bookmarks…"
        } else if !self.filter_editor.read(cx).text(cx).is_empty() {
            "No bookmark matches the filter."
        } else {
            "Bookmark a line with F11 and it appears here."
        }
    }

    fn notices(&self) -> Vec<SharedString> {
        let mut notices = Vec::new();
        if let Some(error) = &self.load_error {
            notices.push(error.clone());
        }
        if self.missing_files > 0 {
            notices.push(
                format!(
                    "Bookmarked files that could not be opened: {}",
                    self.missing_files
                )
                .into(),
            );
        }
        notices
    }

    fn render_options(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let panel_id = cx.entity_id();
        let focus_handle = self.focus_handle.clone();
        PopoverMenu::new("bookmarks-options")
            .trigger_with_tooltip(
                ToolWindowHeader::button("bookmarks-options-button", IconName::Ellipsis)
                    .aria_label("Options")
                    .tab_index(0isize),
                Tooltip::text("Options"),
            )
            .anchor(gpui::Anchor::TopRight)
            .menu(move |window, cx| {
                let focus_handle = focus_handle.clone();
                Some(ContextMenu::build(window, cx, move |menu, window, cx| {
                    let is_grouped = BookmarksPanelSettings::get_global(cx).group_line_bookmarks;
                    let menu = menu
                        .toggleable_entry(
                            "Group Line Bookmarks by File",
                            is_grouped,
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                window.focus(&focus_handle, cx);
                                focus_handle.dispatch_action(&ToggleGroupLineBookmarks, window, cx);
                            },
                        )
                        .separator();
                    workspace::add_tool_window_entries(menu, panel_id, window, cx)
                }))
            })
    }
}

/// The place before or after `position` that counts.
fn neighbour<T>(
    items: &[T],
    position: usize,
    down: bool,
    counts: impl Fn(&T) -> bool,
) -> Option<usize> {
    if down {
        (position + 1..items.len()).find(|index| items.get(*index).is_some_and(&counts))
    } else {
        (0..position)
            .rev()
            .find(|index| items.get(*index).is_some_and(&counts))
    }
}

impl Render for BookmarksPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.tree.rows.is_empty() {
            empty_state(self.empty_sentence(cx)).into_any_element()
        } else {
            let list = uniform_list(
                "bookmark-rows",
                self.tree.rows.len(),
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
        let filter_is_focused = self.filter_editor.focus_handle(cx).is_focused(window);

        v_flex()
            .id("bookmarks-panel")
            .size_full()
            .overflow_hidden()
            .key_context(self.dispatch_context(window, cx))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::preview))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::edit_selected))
            .on_action(cx.listener(Self::remove_selected))
            .on_action(cx.listener(Self::choose_mnemonic))
            .on_action(cx.listener(Self::toggle_mnemonic))
            .on_action(cx.listener(Self::remove_mnemonic))
            .on_action(cx.listener(Self::create_list))
            .on_action(cx.listener(Self::mark_as_default))
            .on_action(cx.listener(Self::sort_list))
            .on_action(cx.listener(Self::move_up))
            .on_action(cx.listener(Self::move_down))
            .on_action(cx.listener(Self::toggle_grouping))
            .on_action(cx.listener(Self::open_context_menu))
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_first))
            .on_action(cx.listener(Self::select_last))
            .on_action(cx.listener(Self::expand_selected))
            .on_action(cx.listener(Self::collapse_selected))
            .child(
                ToolWindowHeader::new("bookmarks-header")
                    .title("Bookmarks")
                    .child(filter_field(&self.filter_editor, filter_is_focused, cx))
                    .action(
                        ToolWindowHeader::button("bookmarks-create-list", IconName::Plus)
                            .aria_label("Create Bookmark List")
                            .tooltip(Tooltip::text("Create Bookmark List…"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.show_list_dialog(None, window, cx)
                            })),
                    )
                    // Feather: Options and Hide, as every tool window has them.
                    .action(
                        h_flex()
                            .flex_none()
                            .gap(Metrics::get(cx).action_gap.rems())
                            .child(self.render_options(cx))
                            .child(workspace::hide_tool_window_button(cx.entity_id())),
                    ),
            )
            .children(self.notices().into_iter().map(|notice| {
                div()
                    .px(Metrics::get(cx).header_inset.rems())
                    .py_1p5()
                    .child(
                        Label::new(notice)
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
            }))
            .child(content)
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(anchored().position(*position).child(menu.clone())).with_priority(1)
            }))
    }
}

impl Focusable for BookmarksPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<PanelEvent> for BookmarksPanel {}

impl Panel for BookmarksPanel {
    fn persistent_name() -> &'static str {
        "Bookmarks Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        BookmarksPanelSettings::get_global(cx).dock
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
            settings.bookmarks_panel.get_or_insert_default().dock = Some(dock);
        });
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        let settings = BookmarksPanelSettings::get_global(cx);
        match self.position(window, cx) {
            DockPosition::Left | DockPosition::Right => settings.default_width,
            DockPosition::Bottom => settings.default_height,
        }
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        BookmarksPanelSettings::get_global(cx)
            .button
            .then_some(IconName::Bookmark)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Bookmarks")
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
            // A file that could not be opened earlier can be back.
            let store = self.project.read(cx).bookmark_store();
            store.update(cx, |store, cx| store.forget_failed_paths(cx));
            self.refresh(cx);
        } else {
            self.editing = None;
            self.context_menu = None;
            self.refresh_task = Task::ready(());
            self.debounce_task = Task::ready(());
        }
    }

    fn activation_priority(&self) -> u32 {
        8
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.bookmarks_panel.get_or_insert_default().button = Some(false);
        }))
    }
}
