//! Recent Files, and the two columns of tool windows and files that it shares with the Switcher.

use editor::{Editor, EditorEvent};
use fuzzy_nucleo::{StringMatchCandidate, StringMatchOptions};
use gpui::{
    App, Context, DismissEvent, Div, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    Render, ScrollHandle, Stateful, Subscription, WeakEntity, Window, rems,
};
use project::ProjectPath;
use ui::{Divider, ListItem, ListItemSpacing, Metrics, prelude::*};
use util::ResultExt as _;
use workspace::{
    ModalView, Workspace, dock::Dock, item::ItemHandle, notifications::NotifyTaskExt as _,
};
use zed_actions::editor::{MoveDown, MoveUp};

use crate::{SelectLeftColumn, SelectRightColumn, ToggleRecentFiles, sources::recent_files};

pub(crate) const POPUP_WIDTH_REMS: f32 = 44.;
const TOOL_WINDOW_COLUMN_WIDTH_REMS: f32 = 15.;
const COLUMN_MAX_HEIGHT_REMS: f32 = 24.;

#[derive(Clone)]
pub(crate) enum Target {
    ToolWindow {
        dock: Entity<Dock>,
        panel_id: EntityId,
    },
    File(ProjectPath),
    Tab(Box<dyn ItemHandle>),
}

pub(crate) struct Entry {
    pub name: SharedString,
    pub detail: SharedString,
    pub icon: Option<Icon>,
    pub target: Target,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Column {
    ToolWindows,
    Files,
}

pub(crate) struct ColumnEntries {
    entries: Vec<Entry>,
    /// Indices into `entries` of those that pass the filter, in the order shown.
    visible: Vec<usize>,
    /// A position in `visible`.
    pub selected: usize,
    scroll_handle: ScrollHandle,
}

impl ColumnEntries {
    fn new(entries: Vec<Entry>) -> Self {
        Self {
            visible: (0..entries.len()).collect(),
            entries,
            selected: 0,
            scroll_handle: ScrollHandle::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.entries.get(*self.visible.get(self.selected)?)
    }

    #[cfg(test)]
    pub fn visible_names(&self) -> Vec<String> {
        self.visible
            .iter()
            .filter_map(|index| self.entries.get(*index))
            .map(|entry| entry.name.to_string())
            .collect()
    }

    fn filter(&mut self, query: &str) {
        self.visible = if query.is_empty() {
            (0..self.entries.len()).collect()
        } else {
            let candidates = self
                .entries
                .iter()
                .enumerate()
                .map(|(id, entry)| StringMatchCandidate::new(id, entry.name.clone()))
                .collect::<Vec<_>>();
            fuzzy_nucleo::match_strings(&candidates, query, StringMatchOptions::default())
                .into_iter()
                .map(|string_match| string_match.candidate_id)
                .collect()
        };
        self.select(0);
    }

    pub fn select(&mut self, position: usize) {
        self.selected = position;
        self.scroll_handle.scroll_to_item(position);
    }

    fn step(&mut self, forward: bool) {
        let count = self.visible.len();
        if count == 0 {
            return;
        }
        let step = if forward { 1 } else { count - 1 };
        self.select((self.selected + step) % count);
    }
}

pub(crate) struct TwoColumns {
    pub tool_windows: ColumnEntries,
    pub files: ColumnEntries,
    pub focused: Column,
}

impl TwoColumns {
    pub fn new(tool_windows: Vec<Entry>, files: Vec<Entry>) -> Self {
        let focused = if files.is_empty() {
            Column::ToolWindows
        } else {
            Column::Files
        };
        Self {
            tool_windows: ColumnEntries::new(tool_windows),
            files: ColumnEntries::new(files),
            focused,
        }
    }

    fn column(&self, column: Column) -> &ColumnEntries {
        match column {
            Column::ToolWindows => &self.tool_windows,
            Column::Files => &self.files,
        }
    }

    fn column_mut(&mut self, column: Column) -> &mut ColumnEntries {
        match column {
            Column::ToolWindows => &mut self.tool_windows,
            Column::Files => &mut self.files,
        }
    }

    pub fn selected_target(&self) -> Option<Target> {
        self.column(self.focused)
            .selected_entry()
            .map(|entry| entry.target.clone())
    }

    pub fn step(&mut self, forward: bool) {
        self.column_mut(self.focused).step(forward);
    }

    /// Takes the marked file out of the list, for one whose tab is closed.
    pub fn remove_selected_file(&mut self) {
        let files = &mut self.files;
        if files.selected >= files.visible.len() {
            return;
        }
        files.visible.remove(files.selected);
        files.select(files.selected.min(files.visible.len().saturating_sub(1)));
        if files.visible.is_empty() {
            self.focus_column(Column::ToolWindows);
        }
    }

    pub fn focus_column(&mut self, column: Column) {
        if !self.column(column).is_empty() {
            self.focused = column;
        }
    }

    pub fn filter(&mut self, query: &str) {
        self.tool_windows.filter(query);
        self.files.filter(query);
        if self.column(self.focused).is_empty() {
            self.focus_column(match self.focused {
                Column::ToolWindows => Column::Files,
                Column::Files => Column::ToolWindows,
            });
        }
    }

    pub fn render<V: 'static>(
        &self,
        on_click: fn(&mut V, Column, usize, &mut Window, &mut Context<V>),
        cx: &Context<V>,
    ) -> Div {
        h_flex()
            .w_full()
            .items_start()
            .child(
                self.render_column(Column::ToolWindows, on_click, cx)
                    .w(rems(TOOL_WINDOW_COLUMN_WIDTH_REMS))
                    .flex_none()
                    .border_r_1()
                    .border_color(cx.theme().colors().border_variant),
            )
            .child(
                self.render_column(Column::Files, on_click, cx)
                    .flex_1()
                    .min_w_0(),
            )
    }

    fn render_column<V: 'static>(
        &self,
        column: Column,
        on_click: fn(&mut V, Column, usize, &mut Window, &mut Context<V>),
        cx: &Context<V>,
    ) -> Stateful<Div> {
        let (id, empty_text) = match column {
            Column::ToolWindows => ("feather-tool-windows", "No tool windows"),
            Column::Files => ("feather-files", "No files"),
        };
        let metrics = Metrics::get(cx);
        let entries = self.column(column);
        let rows = entries
            .visible
            .iter()
            .enumerate()
            .filter_map(|(position, index)| {
                let entry = entries.entries.get(*index)?;
                Some(
                    ListItem::new((id, position))
                        .inset(true)
                        .spacing(ListItemSpacing::Sparse)
                        .toggle_state(self.focused == column && position == entries.selected)
                        .start_slot::<Icon>(entry.icon.clone().map(|icon| icon.color(Color::Muted)))
                        .child(
                            h_flex()
                                .gap_2()
                                .overflow_hidden()
                                .child(Label::new(entry.name.clone()).single_line())
                                .child(
                                    Label::new(entry.detail.clone())
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                        )
                        .on_click(cx.listener(move |view, _, window, cx| {
                            on_click(view, column, position, window, cx)
                        })),
                )
            })
            .collect::<Vec<_>>();
        let empty_label = rows.is_empty().then(|| {
            div()
                .px(metrics.popup_inset.doubled().rems())
                .child(Label::new(empty_text).color(Color::Muted))
        });

        v_flex()
            .id(id)
            .py(metrics.popup_inset.rems())
            .max_h(rems(COLUMN_MAX_HEIGHT_REMS))
            .overflow_y_scroll()
            .track_scroll(&entries.scroll_handle)
            .children(rows)
            .children(empty_label)
    }
}

/// Must not run while the workspace is being updated, as in an action handler of the workspace:
/// a panel may read the workspace to describe itself, as the terminal does, and that panics.
pub(crate) fn tool_window_entries(workspace: &Workspace, window: &Window, cx: &App) -> Vec<Entry> {
    workspace
        .all_docks()
        .into_iter()
        .flat_map(|dock| {
            dock.read(cx)
                .panels()
                .filter(|panel| panel.enabled(cx) && !panel.shown_in_tabs(cx))
                .filter_map(|panel| {
                    Some(Entry {
                        name: panel.icon_tooltip(window, cx)?.into(),
                        detail: SharedString::default(),
                        icon: Some(Icon::new(panel.icon(window, cx)?)),
                        target: Target::ToolWindow {
                            dock: dock.clone(),
                            panel_id: panel.panel_id(),
                        },
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Opens what was picked. The popup must be dismissed before this is called.
pub(crate) fn open_target(
    target: Target,
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    match target {
        Target::ToolWindow { dock, panel_id } => {
            // Deferred so that the popup has given the focus back before the panel takes it.
            window.defer(cx, move |window, cx| {
                show_tool_window(&dock, panel_id, window, cx)
            });
        }
        Target::File(project_path) => {
            let weak_workspace = workspace.clone();
            workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .open_path(project_path, None, true, window, cx)
                        .detach_and_notify_err(weak_workspace, window, cx);
                })
                .log_err();
        }
        Target::Tab(item) => {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.activate_item(item.as_ref(), true, true, window, cx);
                })
                .log_err();
        }
    }
}

/// Shows and focuses a panel the way its tool window button does, except that a panel which is
/// already shown stays open.
fn show_tool_window(dock: &Entity<Dock>, panel_id: EntityId, window: &mut Window, cx: &mut App) {
    let (focus_handle, action) = {
        let dock = dock.read(cx);
        let Some(panel) = dock.panel_for_id(panel_id) else {
            return;
        };
        let is_shown = dock.is_open()
            && dock
                .active_panel()
                .is_some_and(|active_panel| active_panel.panel_id() == panel_id);
        if is_shown {
            (panel.activation_focus_handle(cx), None)
        } else {
            // A zoomed panel isn't rendered inside its dock, so the dock's own handle would be
            // outside the frame and the action dropped.
            let focus_handle = dock
                .zoomed_panel(window, cx)
                .map(|zoomed_panel| zoomed_panel.panel_focus_handle(cx))
                .unwrap_or_else(|| dock.focus_handle(cx));
            (focus_handle, Some(panel.toggle_action(window, cx)))
        }
    };
    window.focus(&focus_handle, cx);
    if let Some(action) = action {
        window.dispatch_action(action, cx);
    }
}

pub(crate) struct RecentFiles {
    workspace: WeakEntity<Workspace>,
    pub columns: TwoColumns,
    query_editor: Entity<Editor>,
    _query_subscription: Subscription,
}

impl ModalView for RecentFiles {}

impl EventEmitter<DismissEvent> for RecentFiles {}

impl Focusable for RecentFiles {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.query_editor.focus_handle(cx)
    }
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|_, _: &ToggleRecentFiles, window, cx| {
        let workspace = cx.entity();
        // Deferred because of `tool_window_entries`.
        window.defer(cx, move |window, cx| {
            RecentFiles::toggle(&workspace, window, cx)
        });
    });
}

impl RecentFiles {
    fn toggle(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
        let can_open = workspace.update(cx, |workspace, cx| {
            if workspace.active_modal::<Self>(cx).is_some() {
                workspace.hide_modal(window, cx);
                return false;
            }
            !workspace.has_active_modal(window, cx) || workspace.hide_modal(window, cx)
        });
        if !can_open {
            return;
        }

        let tool_windows = tool_window_entries(workspace.read(cx), window, cx);
        let files = recent_files(workspace.read(cx), cx)
            .into_iter()
            .map(|file| Entry {
                icon: Some(file.icon(cx)),
                name: file.name,
                detail: file.directory,
                target: Target::File(file.project_path),
            })
            .collect();
        let weak_workspace = workspace.downgrade();

        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, move |window, cx| {
                let query_editor = cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_placeholder_text("Search recent files and tool windows", window, cx);
                    editor
                });
                let query_subscription = cx.subscribe(
                    &query_editor,
                    |this: &mut RecentFiles, query_editor, event: &EditorEvent, cx| {
                        if matches!(event, EditorEvent::BufferEdited) {
                            let query = query_editor.read(cx).text(cx);
                            this.columns.filter(&query);
                            cx.notify();
                        }
                    },
                );
                RecentFiles {
                    workspace: weak_workspace,
                    columns: TwoColumns::new(tool_windows, files),
                    query_editor,
                    _query_subscription: query_subscription,
                }
            });
        });
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected(window, cx);
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.columns.selected_target() else {
            return;
        };
        cx.emit(DismissEvent);
        open_target(target, &self.workspace, window, cx);
    }

    fn click(
        &mut self,
        column: Column,
        position: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.columns.focused = column;
        self.columns.column_mut(column).select(position);
        self.open_selected(window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.columns.step(forward);
        cx.notify();
    }

    fn focus_column(&mut self, column: Column, cx: &mut Context<Self>) {
        self.columns.focus_column(column);
        cx.notify();
    }
}

impl Render for RecentFiles {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("FeatherRecentFiles")
            .w(rems(POPUP_WIDTH_REMS))
            .elevation_3(cx)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.step(false, cx)))
            // A single-line editor passes these on, and keymaps bind the arrows to them.
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeftColumn, _, cx| {
                this.focus_column(Column::ToolWindows, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectRightColumn, _, cx| {
                this.focus_column(Column::Files, cx)
            }))
            .child(
                h_flex()
                    .h_9()
                    .px(Metrics::get(cx).popup_inset.doubled().rems())
                    .child(div().flex_1().child(self.query_editor.clone())),
            )
            .child(Divider::horizontal())
            .child(self.columns.render(Self::click, cx))
    }
}
