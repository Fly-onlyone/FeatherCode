use std::{path::Path, sync::Arc};

use editor::{
    Editor, EditorEvent, SelectionEffects,
    actions::{MoveLeft, MoveRight},
    scroll::Autoscroll,
};
use file_icons::FileIcons;
use gpui::{
    Anchor, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, ScrollHandle, Subscription,
    TaskExt as _, WeakEntity,
};
use project::{Project, ProjectPath, WorktreeId};
use title_bar::FittingParts;
use ui::{ListItem, ListItemSpacing, Metrics, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{
    HideStatusItem, StatusItemView, Workspace,
    item::{HighlightedText, ItemEvent, ItemHandle},
};
use zed_actions::editor::{MoveDown, MoveUp};

/// A popup lists no more entries than this, so that opening one stays quick.
const POPUP_LIMIT: usize = 300;

/// What a segment keeps in a narrow window before a whole one is left out: the arrow before it
/// and a few letters of its name.
const LEAST_SEGMENT_WIDTH: Rems = rems(4.5);

/// The status bar item that shows where the cursor is: the project, the folders and the
/// file of the active item, then the symbols around the cursor.
pub struct NavigationBar {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    /// The segment that the arrows move from, while the bar has the focus.
    focused_segment: Option<usize>,
    /// The popup of each segment, by its position.
    popups: Vec<PopoverMenuHandle<NavigationPopup>>,
    segment_count: usize,
    /// The last folder before the file, where the keyboard starts.
    folder_segment: usize,
    active_item: Option<Box<dyn ItemHandle>>,
    _active_item_events: Option<Subscription>,
    _project_events: Subscription,
}

struct NavigationSegment {
    label: HighlightedText,
    kind: SegmentKind,
}

#[derive(Clone, Debug, PartialEq)]
enum SegmentKind {
    /// The worktree's root, or a folder or file inside it.
    Entry {
        path: Arc<RelPath>,
        is_file: bool,
    },
    Symbol,
}

/// `relative_path` is `None` when no file is open. An empty path means that the worktree's
/// root is itself the open file.
fn navigation_segments(
    worktree_name: SharedString,
    relative_path: Option<&RelPath>,
    symbols: Vec<HighlightedText>,
) -> Vec<NavigationSegment> {
    let file_depth = relative_path.map(|path| path.components().count());
    let mut paths = relative_path
        .unwrap_or(RelPath::empty())
        .ancestors()
        .collect::<Vec<_>>();
    paths.reverse();

    let entries = paths
        .into_iter()
        .enumerate()
        .map(|(depth, path)| NavigationSegment {
            label: HighlightedText {
                text: path
                    .file_name()
                    .map_or_else(|| worktree_name.clone(), SharedString::from),
                highlights: Vec::new(),
            },
            kind: SegmentKind::Entry {
                path: path.into_arc(),
                is_file: file_depth == Some(depth),
            },
        });
    let symbols = symbols.into_iter().map(|label| NavigationSegment {
        label,
        kind: SegmentKind::Symbol,
    });
    entries.chain(symbols).collect()
}

impl NavigationBar {
    pub fn new(workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let project = workspace.project().clone();
        let project_events = cx.subscribe(&project, |_, _, event, cx| {
            if matches!(
                event,
                project::Event::WorktreeAdded(_)
                    | project::Event::WorktreeRemoved(_)
                    | project::Event::WorktreeOrderChanged
            ) {
                cx.notify();
            }
        });
        Self {
            project,
            workspace: workspace.weak_handle(),
            focus_handle: cx.focus_handle(),
            focused_segment: None,
            popups: Vec::new(),
            segment_count: 0,
            folder_segment: 0,
            active_item: None,
            _active_item_events: None,
            _project_events: project_events,
        }
    }

    fn reveal_in_project_panel(&mut self, project_path: &ProjectPath, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| {
            let entry_id = project
                .entry_for_path(project_path, cx)
                .map(|entry| entry.id);
            if let Some(entry_id) = entry_id {
                cx.emit(project::Event::RevealInProjectPanel(entry_id));
            }
        });
    }

    /// Gives the bar the focus, on the folder that holds the file of the active tab.
    pub(crate) fn focus_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focused_segment = Some(self.folder_segment);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    fn step_segment(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(focused) = self.focused_segment else {
            return;
        };
        let last = self.segment_count.saturating_sub(1);
        self.focused_segment = Some(if forward {
            (focused + 1).min(last)
        } else {
            focused.saturating_sub(1)
        });
        cx.notify();
    }

    fn open_focused_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popup) = self
            .focused_segment
            .and_then(|focused| self.popups.get(focused))
        {
            popup.show(window, cx);
        }
    }

    /// Left and Right in a popup go to the popup of the neighbouring segment.
    fn move_popup(
        &mut self,
        from: usize,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = if forward {
            (from + 1 < self.segment_count).then_some(from + 1)
        } else {
            from.checked_sub(1)
        };
        let Some(target) = target else {
            return;
        };
        self.focused_segment = Some(target);
        window.focus(&self.focus_handle, cx);
        self.open_focused_popup(window, cx);
        cx.notify();
    }

    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focused_segment = None;
        if let Some(item) = &self.active_item {
            window.focus(&item.item_focus_handle(cx), cx);
        } else if let Some(workspace) = self.workspace.upgrade() {
            let focus_handle = workspace.read(cx).focus_handle(cx);
            window.focus(&focus_handle, cx);
        }
        cx.notify();
    }

    fn render_segment(
        &self,
        index: usize,
        segment: NavigationSegment,
        worktree_id: WorktreeId,
        revealable: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let NavigationSegment { label, kind } = segment;
        let is_focused = self.focused_segment == Some(index);
        let (button, content, tooltip) = match kind {
            SegmentKind::Entry { path, is_file } => {
                let icon = is_file
                    .then(|| FileIcons::get_icon(Path::new(label.text.as_str()), cx))
                    .flatten()
                    .map(|icon_path| {
                        Icon::from_path(icon_path)
                            .size(IconSize::Small)
                            .color(Color::Muted)
                    });
                let button = Button::new(("navigation-bar-segment", index), label.text)
                    .start_icon(icon)
                    .disabled(!revealable);
                let content = PopupContent::Entry { path, is_file };
                (button, content, if is_file { "Members" } else { "Files" })
            }
            SegmentKind::Symbol => {
                let button = Button::new(
                    ("navigation-bar-symbol", index),
                    label.text.replace('\n', " "),
                )
                .disabled(self.active_editor(cx).is_none());
                (button, PopupContent::Members, "Members")
            }
        };
        let button = button
            .label_size(Metrics::get(cx).bar_label_size())
            .color(Color::Muted)
            .tab_index(0isize)
            .truncate(true);
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        // A popup handle keeps this closure, so a closed editor must not be kept alive by it.
        let editor = self.active_editor(cx).map(|editor| editor.downgrade());
        let bar = cx.weak_entity();
        let open_path = self
            .active_item
            .as_ref()
            .and_then(|item| item.project_path(cx))
            .map(|project_path| project_path.path);
        let menu = PopoverMenu::new(("navigation-bar-popup", index))
            .when_some(self.popups.get(index).cloned(), |this, handle| {
                this.with_handle(handle)
            })
            .trigger_with_tooltip(button, Tooltip::text(tooltip))
            .anchor(Anchor::BottomLeft)
            .attach(Anchor::TopLeft)
            .menu(move |window, cx| {
                let source = PopupSource {
                    project: project.clone(),
                    workspace: workspace.clone(),
                    editor: editor.as_ref().and_then(WeakEntity::upgrade),
                    bar: bar.clone(),
                    worktree_id,
                    segment: index,
                    content: content.clone(),
                    open_path: open_path.clone(),
                };
                Some(cx.new(|cx| NavigationPopup::new(source, window, cx)))
            });
        // The button shows whether its popup is open, so the mark of the keyboard is around it.
        div()
            .min_w_0()
            .rounded_sm()
            .when(is_focused, |this| {
                this.bg(cx.theme().colors().element_selected)
            })
            .child(menu)
            .into_any_element()
    }

    fn active_editor(&self, cx: &App) -> Option<Entity<Editor>> {
        self.active_item
            .as_ref()
            .and_then(|item| item.act_as::<Editor>(cx))
    }
}

#[derive(Clone)]
enum PopupContent {
    /// A folder lists what is in it, a file its members.
    Entry {
        path: Arc<RelPath>,
        is_file: bool,
    },
    Members,
}

struct PopupSource {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    editor: Option<Entity<Editor>>,
    bar: WeakEntity<NavigationBar>,
    worktree_id: WorktreeId,
    segment: usize,
    content: PopupContent,
    /// The path of the file that the bar shows.
    open_path: Option<Arc<RelPath>>,
}

#[derive(Clone)]
enum PopupTarget {
    Reveal(Arc<RelPath>),
    Folder(Arc<RelPath>),
    File(Arc<RelPath>),
    Member(editor::Anchor),
}

#[derive(Clone)]
struct PopupRow {
    name: String,
    depth: usize,
    target: PopupTarget,
}

/// Whether the typed letters stand in the name in this order, as a speed search of JetBrains
/// IDEs finds them.
fn matches_filter(name: &str, filter: &str) -> bool {
    let mut letters = name.chars().flat_map(char::to_lowercase);
    filter
        .chars()
        .flat_map(char::to_lowercase)
        .all(|wanted| letters.any(|letter| letter == wanted))
}

/// The files and folders of a folder, folders first.
fn folder_rows(
    project: &Entity<Project>,
    worktree_id: WorktreeId,
    folder: &RelPath,
    cx: &App,
) -> Vec<PopupRow> {
    let Some(worktree) = project.read(cx).worktree_for_id(worktree_id, cx) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = worktree
        .read(cx)
        .child_entries(folder)
        .filter(|entry| !entry.is_ignored)
        .filter_map(|entry| {
            let name = entry.path.file_name()?.to_string();
            Some((entry.is_dir(), name, entry.path.clone()))
        })
        .collect();
    entries.sort_by_key(|(is_dir, name, _)| (!is_dir, name.to_lowercase()));
    entries
        .into_iter()
        .map(|(is_dir, name, path)| PopupRow {
            name,
            depth: 0,
            target: if is_dir {
                PopupTarget::Folder(path)
            } else {
                PopupTarget::File(path)
            },
        })
        .collect()
}

/// The symbols of the file in the editor, indented by their depth.
fn member_rows(editor: &Entity<Editor>, cx: &App) -> Vec<PopupRow> {
    let outline = editor.read(cx).buffer().read(cx).snapshot(cx).outline(None);
    let items = outline.map(|outline| outline.items).unwrap_or_default();
    items
        .into_iter()
        .map(|item| PopupRow {
            name: item.text.to_string(),
            depth: item.depth,
            target: PopupTarget::Member(item.selection_range.start),
        })
        .collect()
}

/// The list below a segment. Typing filters it.
struct NavigationPopup {
    source: PopupSource,
    filter: Entity<Editor>,
    /// The folder that is listed, which Right and Left change.
    folder: Option<Arc<RelPath>>,
    rows: Vec<PopupRow>,
    selected: usize,
    scroll_handle: ScrollHandle,
    _filter_subscription: Subscription,
}

impl EventEmitter<DismissEvent> for NavigationPopup {}

impl Focusable for NavigationPopup {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl NavigationPopup {
    fn new(source: PopupSource, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Type to filter", window, cx);
            editor
        });
        let filter_subscription = cx.subscribe(&filter, |this, _, event: &EditorEvent, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.select_first(cx);
            }
        });
        let folder = match &source.content {
            PopupContent::Entry {
                path,
                is_file: false,
            } => Some(path.clone()),
            _ => None,
        };
        let mut popup = Self {
            source,
            filter,
            folder,
            rows: Vec::new(),
            selected: 0,
            scroll_handle: ScrollHandle::new(),
            _filter_subscription: filter_subscription,
        };
        popup.load(cx);
        popup.select_first(cx);
        popup
    }

    fn load(&mut self, cx: &App) {
        let reveal = match &self.source.content {
            PopupContent::Entry { path, .. } => Some(PopupRow {
                name: "Reveal in Project Panel".to_string(),
                depth: 0,
                target: PopupTarget::Reveal(self.folder.clone().unwrap_or_else(|| path.clone())),
            }),
            PopupContent::Members => None,
        };
        let entries = match (&self.folder, &self.source.editor) {
            (Some(folder), _) => {
                folder_rows(&self.source.project, self.source.worktree_id, folder, cx)
            }
            (None, Some(editor)) => member_rows(editor, cx),
            (None, None) => Vec::new(),
        };
        self.rows = reveal.into_iter().chain(entries).collect();
    }

    fn query(&self, cx: &App) -> String {
        self.filter.read(cx).text(cx)
    }

    /// The rows that pass the filter.
    fn visible(&self, cx: &App) -> Vec<&PopupRow> {
        let query = self.query(cx);
        self.rows
            .iter()
            .filter(|row| {
                query.is_empty()
                    || !matches!(row.target, PopupTarget::Reveal(_))
                        && matches_filter(&row.name, &query)
            })
            .take(POPUP_LIMIT)
            .collect()
    }

    /// The first entry, not the command above the entries.
    fn select_first(&mut self, cx: &mut Context<Self>) {
        let visible = self.visible(cx);
        let selected = visible
            .iter()
            .position(|row| !matches!(row.target, PopupTarget::Reveal(_)))
            .unwrap_or(0);
        self.selected = selected;
        self.scroll_handle.scroll_to_item(selected);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.visible(cx).len();
        if count == 0 {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        self.selected = (self.selected + step) % count;
        self.scroll_handle.scroll_to_item(self.selected);
        cx.notify();
    }

    fn selected_target(&self, cx: &App) -> Option<PopupTarget> {
        self.visible(cx)
            .get(self.selected)
            .map(|row| row.target.clone())
    }

    fn show_folder(&mut self, folder: Arc<RelPath>, window: &mut Window, cx: &mut Context<Self>) {
        self.folder = Some(folder);
        self.load(cx);
        self.filter
            .update(cx, |filter, cx| filter.set_text("", window, cx));
        self.select_first(cx);
    }

    /// The folder that the popup was opened for.
    fn base_folder(&self) -> Option<&Arc<RelPath>> {
        match &self.source.content {
            PopupContent::Entry {
                path,
                is_file: false,
            } => Some(path),
            _ => None,
        }
    }

    fn go_to_segment(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let bar = self.source.bar.clone();
        let segment = self.source.segment;
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| {
            bar.update(cx, |bar, cx| bar.move_popup(segment, forward, window, cx))
                .log_err();
        });
    }

    fn go_left(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parent = self
            .folder
            .as_ref()
            .filter(|folder| Some(*folder) != self.base_folder())
            .and_then(|folder| {
                folder
                    .parent()
                    .map(|parent| (Arc::<RelPath>::from(parent), folder.clone()))
            });
        let Some((parent, child)) = parent else {
            self.go_to_segment(false, window, cx);
            return;
        };
        self.show_folder(parent, window, cx);
        // The folder that was left stays marked.
        let left = self
            .visible(cx)
            .iter()
            .position(|row| matches!(&row.target, PopupTarget::Folder(path) if *path == child));
        if let Some(position) = left {
            self.selected = position;
            self.scroll_handle.scroll_to_item(position);
        }
    }

    fn go_right(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected_target(cx) {
            Some(PopupTarget::Folder(folder)) => {
                // A folder of the open file has a segment of its own: the list goes there,
                // and the mark with it.
                let has_segment = self.folder.as_ref() == self.base_folder()
                    && self
                        .source
                        .open_path
                        .as_ref()
                        .is_some_and(|open_path| open_path.starts_with(&folder));
                if has_segment {
                    self.go_to_segment(true, window, cx);
                } else {
                    self.show_folder(folder, window, cx);
                }
            }
            _ => self.go_to_segment(true, window, cx),
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected_target(cx) else {
            return;
        };
        let worktree_id = self.source.worktree_id;
        match target {
            PopupTarget::Folder(folder) => {
                self.show_folder(folder, window, cx);
                return;
            }
            PopupTarget::Reveal(path) => {
                let project_path = ProjectPath { worktree_id, path };
                self.source
                    .bar
                    .update(cx, |bar, cx| bar.reveal_in_project_panel(&project_path, cx))
                    .log_err();
            }
            PopupTarget::File(path) => {
                let project_path = ProjectPath { worktree_id, path };
                self.source
                    .workspace
                    .update(cx, |workspace, cx| {
                        workspace
                            .open_path(project_path, None, true, window, cx)
                            .detach_and_log_err(cx);
                    })
                    .log_err();
            }
            PopupTarget::Member(start) => {
                if let Some(editor) = self.source.editor.clone() {
                    // After the popup has given the focus back.
                    window.defer(cx, move |window, cx| {
                        editor.update(cx, |editor, cx| {
                            editor.change_selections(
                                SelectionEffects::scroll(Autoscroll::center()).unfold(),
                                window,
                                cx,
                                |selections| selections.select_anchor_ranges([start..start]),
                            );
                            window.focus(&editor.focus_handle(cx), cx);
                        });
                    });
                }
            }
        }
        cx.emit(DismissEvent);
    }
}

impl Render for NavigationPopup {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let visible: Vec<PopupRow> = self.visible(cx).into_iter().cloned().collect();
        let is_empty = visible
            .iter()
            .all(|row| matches!(row.target, PopupTarget::Reveal(_)));
        let selected = self.selected;
        let rows = visible.into_iter().enumerate().map(|(position, row)| {
            let icon = match &row.target {
                PopupTarget::Folder(_) => Some(Icon::new(IconName::Folder)),
                PopupTarget::File(path) => path
                    .file_name()
                    .and_then(|name| FileIcons::get_icon(Path::new(name), cx))
                    .map(Icon::from_path),
                PopupTarget::Reveal(_) | PopupTarget::Member(_) => None,
            };
            ListItem::new(("navigation-popup-row", position))
                .aria_label(row.name.clone())
                .inset(true)
                .spacing(ListItemSpacing::Dense)
                .toggle_state(position == selected)
                .start_slot::<Icon>(icon.map(|icon| icon.size(IconSize::Small).color(Color::Muted)))
                .child(
                    div()
                        .pl(rems(row.depth as f32))
                        .child(Label::new(row.name).single_line()),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.selected = position;
                    this.confirm(window, cx);
                }))
        });
        v_flex()
            .key_context("FeatherNavigationPopup menu")
            .w(rems(20.))
            .elevation_2(cx)
            .py_1()
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.step(false, cx)))
            // A single-line editor passes these on, and keymaps bind the arrows to them.
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(false, cx)))
            // With something typed, Left and Right move in the text.
            .capture_action(cx.listener(|this, _: &MoveLeft, window, cx| {
                if this.query(cx).is_empty() {
                    cx.stop_propagation();
                    this.go_left(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, window, cx| {
                if this.query(cx).is_empty() {
                    cx.stop_propagation();
                    this.go_right(window, cx);
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .child(div().px_2().pb_1().child(self.filter.clone()))
            .child(
                v_flex()
                    .id("navigation-popup-rows")
                    .max_h(rems(20.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(rows),
            )
            .when(is_empty, |this| {
                this.child(
                    div()
                        .px_2()
                        .child(Label::new("Nothing found").color(Color::Muted)),
                )
            })
    }
}

impl Render for NavigationBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.project.read(cx);
        let project_path = self
            .active_item
            .as_ref()
            .and_then(|item| item.project_path(cx));
        let worktree = match &project_path {
            Some(project_path) => project.worktree_for_id(project_path.worktree_id, cx),
            None => project.visible_worktrees(cx).next(),
        };
        let Some(worktree) = worktree else {
            return div().into_any_element();
        };

        // An editor's first breadcrumb is the file's path, which the bar builds itself.
        let symbols = project_path
            .as_ref()
            .and(self.active_item.as_ref())
            .and_then(|item| item.breadcrumbs(cx))
            .map(|(breadcrumbs, _)| breadcrumbs.into_iter().skip(1).collect::<Vec<_>>())
            .unwrap_or_default();

        let worktree = worktree.read(cx);
        let worktree_id = worktree.id();
        let revealable = worktree.is_visible();
        let segments = navigation_segments(
            SharedString::from(worktree.root_name_str()),
            project_path
                .as_ref()
                .map(|project_path| project_path.path.as_ref()),
            symbols,
        );

        // The last folder before the file, which is the root when the file lies in it.
        self.folder_segment = segments
            .iter()
            .rposition(|segment| matches!(segment.kind, SegmentKind::Entry { is_file: false, .. }))
            .unwrap_or(0);
        self.segment_count = segments.len();
        self.popups.resize_with(segments.len(), Default::default);
        if !self.focus_handle.contains_focused(window, cx)
            && !self.popups.iter().any(|popup| popup.is_deployed())
        {
            self.focused_segment = None;
        }

        let children: Vec<_> = segments
            .into_iter()
            .enumerate()
            .map(|(index, segment)| {
                h_flex()
                    .w_full()
                    .debug_selector(move || format!("navigation-bar-part-{index}"))
                    .when(index > 0, |this| {
                        this.child(
                            div().flex_none().child(
                                Icon::new(IconName::ChevronRight)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            ),
                        )
                    })
                    .child(self.render_segment(index, segment, worktree_id, revealable, cx))
            })
            .collect();

        h_flex()
            .key_context("FeatherNavigationBar menu")
            .track_focus(&self.focus_handle)
            .on_action(
                cx.listener(|this, _: &menu::SelectParent, _, cx| this.step_segment(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectChild, _, cx| this.step_segment(true, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                this.open_focused_popup(window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                this.open_focused_popup(window, cx)
            }))
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| this.leave(window, cx)))
            .min_w_0()
            .overflow_x_hidden()
            .whitespace_nowrap()
            .child(FittingParts::new(children, LEAST_SEGMENT_WIDTH).keeping(self.focused_segment))
            .into_any_element()
    }
}

impl StatusItemView for NavigationBar {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_item = active_pane_item.map(|item| item.boxed_clone());
        self._active_item_events = active_pane_item.map(|item| {
            let this = cx.entity().downgrade();
            item.subscribe_to_item_events(
                window,
                cx,
                Box::new(move |event, _, cx| {
                    if let ItemEvent::UpdateBreadcrumbs = event {
                        this.update(cx, |_, cx| cx.notify()).log_err();
                    }
                }),
            )
        });
        cx.notify();
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }

    fn gives_way(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::{cell::RefCell, rc::Rc};
    use util::path;

    fn entry(path: &str, is_file: bool) -> SegmentKind {
        SegmentKind::Entry {
            path: RelPath::from_unix_str(path).unwrap().into_arc(),
            is_file,
        }
    }

    fn symbol(text: &str) -> HighlightedText {
        HighlightedText {
            text: SharedString::from(text),
            highlights: Vec::new(),
        }
    }

    fn summarize(segments: Vec<NavigationSegment>) -> Vec<(String, SegmentKind)> {
        segments
            .into_iter()
            .map(|segment| (segment.label.text.to_string(), segment.kind))
            .collect()
    }

    fn nested_file_entries() -> Vec<(String, SegmentKind)> {
        vec![
            ("feather".to_string(), entry("", false)),
            ("crates".to_string(), entry("crates", false)),
            ("workspace".to_string(), entry("crates/workspace", false)),
            ("src".to_string(), entry("crates/workspace/src", false)),
            (
                "dock.rs".to_string(),
                entry("crates/workspace/src/dock.rs", true),
            ),
        ]
    }

    #[gpui::test]
    fn test_segments_of_a_nested_file(_cx: &mut TestAppContext) {
        let path = RelPath::from_unix_str("crates/workspace/src/dock.rs").unwrap();

        let segments = navigation_segments("feather".into(), Some(path), Vec::new());

        assert_eq!(summarize(segments), nested_file_entries());
    }

    #[gpui::test]
    fn test_segments_of_a_nested_file_with_symbols(_cx: &mut TestAppContext) {
        let path = RelPath::from_unix_str("crates/workspace/src/dock.rs").unwrap();

        let segments = navigation_segments(
            "feather".into(),
            Some(path),
            vec![symbol("impl Dock"), symbol("fn panels")],
        );

        let mut expected = nested_file_entries();
        expected.push(("impl Dock".to_string(), SegmentKind::Symbol));
        expected.push(("fn panels".to_string(), SegmentKind::Symbol));
        assert_eq!(summarize(segments), expected);
    }

    #[gpui::test]
    fn test_segments_without_a_folder_below_the_root(_cx: &mut TestAppContext) {
        let no_file = navigation_segments("feather".into(), None, Vec::new());
        assert_eq!(
            summarize(no_file),
            vec![("feather".to_string(), entry("", false))]
        );

        let file_as_root = navigation_segments("notes.md".into(), Some(RelPath::empty()), vec![]);
        assert_eq!(
            summarize(file_as_root),
            vec![("notes.md".to_string(), entry("", true))]
        );
    }

    #[gpui::test]
    async fn test_reveal_asks_the_project_panel_for_the_entry(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_file(path!("/notes.md"), Vec::new()).await;
        let project = Project::test(fs, [Path::new(path!("/notes.md"))], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let navigation_bar = workspace.update(cx, |workspace, cx| {
            cx.new(|cx| NavigationBar::new(workspace, cx))
        });
        let revealed = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|_, cx| {
            let revealed = revealed.clone();
            cx.subscribe(&project, move |_, event, _| {
                if let project::Event::RevealInProjectPanel(entry_id) = event {
                    revealed.borrow_mut().push(*entry_id);
                }
            })
        });
        let (project_path, entry_id) = project.read_with(cx, |project, cx| {
            let worktree = project.visible_worktrees(cx).next().unwrap();
            let worktree = worktree.read(cx);
            let project_path = ProjectPath {
                worktree_id: worktree.id(),
                path: RelPath::empty().into_arc(),
            };
            (project_path, worktree.root_entry().unwrap().id)
        });

        navigation_bar.update(cx, |navigation_bar, cx| {
            navigation_bar.reveal_in_project_panel(&project_path, cx)
        });

        assert_eq!(*revealed.borrow(), vec![entry_id]);
    }

    #[gpui::test]
    async fn test_a_long_name_is_shortened_in_a_narrow_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let root = path!("/a-project-with-a-name-that-is-much-longer-than-a-narrow-window");
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(root, serde_json::json!({})).await;
        let project = Project::test(fs, [Path::new(root)], cx).await;
        let (multi_workspace, cx) = cx
            .add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        workspace.update_in(cx, |workspace, window, cx| {
            let navigation_bar = cx.new(|cx| NavigationBar::new(workspace, cx));
            workspace.status_bar().update(cx, |status_bar, cx| {
                status_bar.add_left_item(navigation_bar, window, cx)
            });
        });
        cx.simulate_resize(gpui::size(px(1200.), px(600.)));
        cx.run_until_parked();
        let whole = cx
            .debug_bounds("navigation-bar-part-0")
            .expect("the project");

        cx.simulate_resize(gpui::size(px(250.), px(600.)));
        cx.run_until_parked();
        let narrow = cx
            .debug_bounds("navigation-bar-part-0")
            .expect("the project");
        assert!(narrow.size.width < whole.size.width, "{narrow:?}");
        assert!(narrow.right() <= px(250.), "{narrow:?}");
    }

    #[gpui::test]
    fn test_the_letters_of_a_filter_stand_in_order(_cx: &mut TestAppContext) {
        assert!(matches_filter("workspace.rs", ""));
        assert!(matches_filter("WorkSpace.rs", "wsp"));
        assert!(!matches_filter("workspace.rs", "psw"));
    }

    #[gpui::test]
    async fn test_a_popup_filters_and_walks_folders(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/project"),
            serde_json::json!({
                "source": { "main.rs": "", "model.rs": "" },
                "notes.md": "",
                "readme.md": "",
            }),
        )
        .await;
        let project = Project::test(fs, [path!("/project").as_ref()], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            workspace::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let worktree_id = project.read_with(cx, |project, cx| {
            project.visible_worktrees(cx).next().unwrap().read(cx).id()
        });
        let popup = workspace.update_in(cx, |_, window, cx| {
            let source = PopupSource {
                project: project.clone(),
                workspace: cx.weak_entity(),
                editor: None,
                bar: WeakEntity::new_invalid(),
                worktree_id,
                segment: 0,
                content: PopupContent::Entry {
                    path: RelPath::empty().into_arc(),
                    is_file: false,
                },
                open_path: None,
            };
            cx.new(|cx| NavigationPopup::new(source, window, cx))
        });
        let names = |popup: &NavigationPopup, cx: &App| {
            popup
                .visible(cx)
                .iter()
                .map(|row| row.name.clone())
                .collect::<Vec<_>>()
        };

        popup.update_in(cx, |popup, window, cx| {
            assert_eq!(
                names(popup, cx),
                ["Reveal in Project Panel", "source", "notes.md", "readme.md"]
            );
            // The folder is marked first; Right lists it and Left comes back to it.
            popup.go_right(window, cx);
            assert_eq!(
                names(popup, cx),
                ["Reveal in Project Panel", "main.rs", "model.rs"]
            );
            popup.go_left(window, cx);
            assert_eq!(popup.selected, 1);

            popup
                .filter
                .update(cx, |filter, cx| filter.set_text("md", window, cx));
        });
        cx.run_until_parked();
        popup.update(cx, |popup, cx| {
            assert_eq!(names(popup, cx), ["notes.md", "readme.md"]);
            assert_eq!(popup.selected, 0);
            popup.step(true, cx);
            assert_eq!(popup.selected, 1);
        });
    }
}
