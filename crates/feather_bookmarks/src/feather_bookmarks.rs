//! The Bookmarks tool window: the bookmarks of the project by file, with their descriptions.

mod bookmarks_panel_settings;
mod marks;
#[cfg(test)]
mod tests;

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    time::Duration,
};

use anyhow::Result;
use editor::{Editor, EditorEvent, actions::SelectAll};
use feather_shell::{
    FileTree, FocusFilter, PreviewSelectedEntry, empty_state, file_label, file_row, filter_field,
    tree_row, tree_side_padding,
};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, KeyContext, Pixels, PromptLevel, SharedString, Subscription, Task,
    WeakEntity, Window, actions, uniform_list,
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
    IconButtonShape, ListItem, Metrics, ToolWindowHeader, Tooltip, WithScrollbar, prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
    notifications::NotifyTaskExt as _,
};

use crate::{
    bookmarks_panel_settings::BookmarksPanelSettings,
    marks::{Marks, MarksChanged},
};

actions!(
    feather_bookmarks,
    [
        /// Focuses the Bookmarks tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Edits the description of the selected bookmark.
        EditDescription,
        /// Removes the selected bookmark, or all bookmarks of the selected file.
        RemoveSelected,
        /// Chooses a digit or a letter for the bookmark of the line, file or folder.
        ChooseMnemonic,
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
    })
    .detach();
}

struct BookmarkRow {
    buffer: Entity<Buffer>,
    anchor: Anchor,
    /// Counted from zero.
    row: u32,
    line: String,
    description: String,
}

struct Editing {
    buffer: Entity<Buffer>,
    anchor: Anchor,
    editor: Entity<Editor>,
    _blur: Subscription,
}

pub struct BookmarksPanel {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    filter_editor: Entity<Editor>,
    tree: FileTree<ProjectPath>,
    files: BTreeMap<ProjectPath, Vec<BookmarkRow>>,
    marks: Entity<Marks>,
    /// The files and folders that are bookmarked themselves, with their absolute paths.
    marked_paths: HashMap<ProjectPath, std::path::PathBuf>,
    /// The bookmarked files that could not be opened.
    missing_files: usize,
    is_loaded: bool,
    load_error: Option<SharedString>,
    active: bool,
    editing: Option<Editing>,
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
                editor.set_placeholder_text("Filter bookmarks", window, cx);
                editor
            });
            let bookmark_store = project.read(cx).bookmark_store();
            let marks = Marks::of(&project, cx);
            let subscriptions = vec![
                cx.subscribe(&marks, |this: &mut Self, _, _: &MarksChanged, cx| {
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
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            ];

            Self {
                project,
                workspace: workspace_handle,
                focus_handle: cx.focus_handle(),
                filter_editor,
                tree: FileTree::default(),
                files: BTreeMap::new(),
                marks,
                marked_paths: HashMap::new(),
                missing_files: 0,
                is_loaded: false,
                load_error: None,
                active: false,
                editing: None,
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
        let mut files: BTreeMap<ProjectPath, Vec<BookmarkRow>> = BTreeMap::new();
        let mut buffers = Vec::new();
        let mut shown_paths = HashSet::new();
        for ProjectBookmark { buffer, anchor, .. } in bookmarks {
            let Some(file) = buffer.read(cx).file() else {
                continue;
            };
            let path = ProjectPath {
                worktree_id: file.worktree_id(cx),
                path: file.path().clone(),
            };
            shown_paths.extend(BookmarkStore::abs_path_from_buffer(&buffer, cx));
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
            files.entry(path).or_default().push(BookmarkRow {
                buffer,
                anchor,
                row,
                line,
                description,
            });
        }
        for rows in files.values_mut() {
            rows.sort_by_key(|bookmark| bookmark.row);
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
        let project = self.project.read(cx);
        let marked_paths = self
            .marks
            .read(cx)
            .paths(cx)
            .into_iter()
            .filter_map(|mark| {
                let path = project.project_path_for_absolute_path(&mark.path, cx)?;
                Some((path, mark.path))
            })
            .collect::<HashMap<_, _>>();
        for path in marked_paths.keys() {
            files.entry(path.clone()).or_default();
        }
        self.marked_paths = marked_paths;
        self.files = files;
        self.is_loaded = true;
        self.load_error = None;
        self.show(cx);
    }

    /// Rebuilds the rows from the bookmarks and the filter.
    fn show(&mut self, cx: &mut Context<Self>) {
        let query = self.filter_editor.read(cx).text(cx).to_lowercase();
        let files: Vec<_> = self
            .files
            .iter()
            .filter_map(|(path, bookmarks)| {
                let path_matches = path.path.as_unix_str().to_lowercase().contains(&query);
                let items = bookmarks
                    .iter()
                    .enumerate()
                    .filter(|(_, bookmark)| {
                        query.is_empty()
                            || path_matches
                            || bookmark.line.to_lowercase().contains(&query)
                            || bookmark.description.to_lowercase().contains(&query)
                    })
                    .map(|(index, _)| index)
                    .collect::<Vec<_>>();
                let listed =
                    !items.is_empty() || (self.marked_paths.contains_key(path) && path_matches);
                listed.then(|| (path.clone(), items))
            })
            .collect();
        self.tree.set_files(files);
        cx.notify();
    }

    fn bookmark(&self, index: usize) -> Option<&BookmarkRow> {
        let (path, item) = self.tree.row(index)?;
        self.files.get(path)?.get(item?)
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
        let Some((path, item)) = self.tree.row(index) else {
            return;
        };
        if item.is_none() {
            let path = path.clone();
            let marked = self.marked_paths.get(&path).cloned();
            let has_lines = self.files.get(&path).is_some_and(|rows| !rows.is_empty());
            match marked {
                Some(marked) if !has_lines => {
                    if focus_editor {
                        let workspace = self.workspace.clone();
                        window.defer(cx, move |window, cx| {
                            workspace
                                .update(cx, |workspace, cx| {
                                    marks::go_to(workspace, marked, None, window, cx)
                                })
                                .log_err();
                        });
                    }
                }
                _ => self.tree.toggle(&path),
            }
            cx.notify();
            return;
        }
        let Some(bookmark) = self.bookmark(index) else {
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

    fn edit_description(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(bookmark) = self.bookmark(index) else {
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

    /// Removes the bookmark of a row, or after a question every bookmark of a file.
    fn remove_row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((path, item)) = self.tree.row(index) else {
            return;
        };
        let Some(bookmarks) = self.files.get(path) else {
            return;
        };
        let marked = self.marked_paths.get(path).cloned();
        if item.is_none()
            && bookmarks.is_empty()
            && let Some(marked) = marked.clone()
        {
            self.marks.update(cx, |marks, cx| {
                marks.remove(&marks::MarkTarget::Path(marked), cx)
            });
            return;
        }
        if let Some(item) = item {
            if let Some(bookmark) = bookmarks.get(item) {
                let target = (bookmark.buffer.clone(), bookmark.anchor);
                self.remove_bookmarks(vec![target], cx);
            }
            return;
        }

        let targets = bookmarks
            .iter()
            .map(|bookmark| (bookmark.buffer.clone(), bookmark.anchor))
            .collect::<Vec<_>>();
        let (name, _) = file_label(self.project.read(cx), path, cx);
        let question = format!("Remove all {} bookmarks in {name}?", targets.len());
        let answer = window.prompt(
            PromptLevel::Warning,
            &question,
            None,
            &["Remove All", "Cancel"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| {
                    this.remove_bookmarks(targets, cx);
                    if let Some(marked) = marked {
                        this.marks.update(cx, |marks, cx| {
                            marks.remove(&marks::MarkTarget::Path(marked), cx)
                        });
                    }
                })
                .log_err();
            }
        })
        .detach();
    }

    fn remove_bookmarks(&mut self, targets: Vec<(Entity<Buffer>, Anchor)>, cx: &mut Context<Self>) {
        let store = self.project.read(cx).bookmark_store();
        store.update(cx, |store, cx| {
            for (buffer, anchor) in targets {
                // Toggling a line without a bookmark would add one.
                if store.find_bookmark(&buffer, anchor, cx).is_some() {
                    store.toggle_bookmark(buffer, anchor, String::new(), cx);
                }
            }
        });
    }

    /// The selected row, or else the first bookmark.
    fn row_to_open(&self) -> Option<usize> {
        self.tree.selected().or_else(|| {
            (0..self.tree.len()).find(|index| matches!(self.tree.row(*index), Some((_, Some(_)))))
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
        if let Some(index) = self.tree.selected() {
            self.edit_description(index, window, cx);
        }
    }

    fn remove_selected(&mut self, _: &RemoveSelected, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.tree.selected() {
            self.remove_row(index, window, cx);
        }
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
        self.tree.select_first();
        cx.notify();
    }

    fn select_last(&mut self, _: &SelectLast, _: &mut Window, cx: &mut Context<Self>) {
        self.tree.select_last();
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
        let is_editing = self.filter_editor.focus_handle(cx).is_focused(window)
            || self
                .editing
                .as_ref()
                .is_some_and(|editing| editing.editor.focus_handle(cx).is_focused(window));
        context.add(if is_editing { "editing" } else { "not_editing" });
        context
    }

    fn render_row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (path, item) = self.tree.row(index)?;
        let selected = self.tree.selected() == Some(index);
        let bookmarks = self.files.get(path)?;
        let row = match item {
            None => {
                let (name, directory) = file_label(self.project.read(cx), path, cx);
                let mnemonic = self
                    .marked_paths
                    .get(path)
                    .and_then(|marked| self.marks.read(cx).mnemonic_at(marked, None, cx));
                let name = match mnemonic {
                    Some(mnemonic) => format!("[{mnemonic}] {name}").into(),
                    None => name,
                };
                file_row(
                    index,
                    name,
                    directory,
                    bookmarks.len(),
                    self.tree.is_expanded(path),
                    selected,
                    cx,
                )
                .end_slot(
                    IconButton::new(("remove-bookmarks-in-file", index), IconName::Trash)
                        .shape(IconButtonShape::Square)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text("Remove All in File"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.remove_row(index, window, cx);
                        })),
                )
                .show_end_slot_on_hover()
            }
            Some(item) => {
                let bookmark = bookmarks.get(item)?;
                let mnemonic =
                    BookmarkStore::abs_path_from_buffer(&bookmark.buffer, cx).and_then(|marked| {
                        self.marks
                            .read(cx)
                            .mnemonic_at(&marked, Some(bookmark.row), cx)
                    });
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
                tree_row(ListItem::new(("tool-window-row", index)), 1, cx)
                    .toggle_state(selected)
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .when_some(mnemonic, |this, mnemonic| {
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
                                Label::new((bookmark.row + 1).to_string())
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
                                        this.edit_description(index, window, cx);
                                    })),
                            )
                            .child(
                                IconButton::new(("remove-bookmark", index), IconName::Trash)
                                    .shape(IconButtonShape::Square)
                                    .icon_size(IconSize::Small)
                                    .tooltip(Tooltip::text("Remove Bookmark"))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.remove_row(index, window, cx);
                                    })),
                            ),
                    )
                    .show_end_slot_on_hover()
            }
        };
        Some(
            row.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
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
}

impl Render for BookmarksPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if self.tree.is_empty() {
            empty_state(self.empty_sentence(cx)).into_any_element()
        } else {
            let list = uniform_list(
                "bookmark-rows",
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
                    // Feather: Options and Hide, as every tool window has them.
                    .action(workspace::tool_window_actions(cx.entity_id(), cx)),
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
