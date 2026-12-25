//! Recent Files, and the two columns of tool windows and files that it shares with the Switcher.

use std::collections::HashSet;

use db::kvp::KeyValueStore;
use editor::{Editor, EditorEvent};
use fuzzy_nucleo::{StringMatchCandidate, StringMatchOptions};
use gpui::{
    App, Context, DismissEvent, Div, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    Render, ScrollHandle, Stateful, Subscription, Task, TaskExt as _, WeakEntity, Window, rems,
};
use project::ProjectPath;
use ui::{Checkbox, Divider, ListItem, ListItemSpacing, Metrics, prelude::*};
use util::ResultExt as _;
use workspace::{
    ModalView, SaveIntent, Workspace, dock::Dock, item::ItemHandle,
    notifications::NotifyTaskExt as _,
};
use zed_actions::editor::{MoveDown, MoveUp};

use crate::{
    PickToolWindow, RemoveRecentEntry, SelectLeftColumn, SelectRightColumn, ToggleRecentFiles,
    recent_locations::{edited_files, toggle_recent_locations},
    sources::recent_files,
};

pub(crate) const POPUP_WIDTH_REMS: f32 = 44.;
const TOOL_WINDOW_COLUMN_WIDTH_REMS: f32 = 15.;
const COLUMN_MAX_HEIGHT_REMS: f32 = 30.;
/// "Show edited only" stays as it was, over a restart too.
const EDITED_ONLY_KEY: &str = "feather_recent_files_edited_only";

#[derive(Clone)]
pub(crate) enum Target {
    ToolWindow {
        dock: Entity<Dock>,
        panel_id: EntityId,
    },
    RecentLocations,
    File(ProjectPath),
    Tab(Box<dyn ItemHandle>),
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub name: SharedString,
    pub detail: SharedString,
    pub icon: Option<Icon>,
    /// The key that picks a tool window, as IntelliJ chooses it.
    pub mnemonic: Option<char>,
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

    pub fn by_mnemonic(&self, mnemonic: char) -> Option<Target> {
        self.entries
            .iter()
            .find(|entry| entry.mnemonic == Some(mnemonic))
            .map(|entry| entry.target.clone())
    }

    /// Takes the selected entry off the list.
    pub fn remove_selected(&mut self) {
        if let Some(index) = self.visible.get(self.selected).copied() {
            self.remove(index);
        }
    }

    fn remove(&mut self, index: usize) {
        if index >= self.entries.len() {
            return;
        }
        self.entries.remove(index);
        self.visible.retain(|visible| *visible != index);
        for visible in &mut self.visible {
            if *visible > index {
                *visible -= 1;
            }
        }
        self.select(self.selected.min(self.visible.len().saturating_sub(1)));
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

    pub fn focus_column(&mut self, column: Column) {
        if !self.column(column).is_empty() {
            self.focused = column;
        }
    }

    pub fn set_files(&mut self, files: Vec<Entry>, query: &str) {
        self.files = ColumnEntries::new(files);
        self.filter(query);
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
        window: &Window,
        cx: &Context<V>,
    ) -> Div {
        // Inside a small window, with room for what the popup has over the columns.
        let rem_size = window.rem_size();
        let max_height =
            (rem_size * COLUMN_MAX_HEIGHT_REMS).min(modal_room_height(window) - rem_size * 3.);
        h_flex()
            .w_full()
            .items_start()
            .child(
                self.render_column(Column::ToolWindows, on_click, cx)
                    .max_h(max_height)
                    .w(rems(TOOL_WINDOW_COLUMN_WIDTH_REMS))
                    .flex_none()
                    .border_r_1()
                    .border_color(cx.theme().colors().border_variant),
            )
            .child(
                self.render_column(Column::Files, on_click, cx)
                    .max_h(max_height)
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
                        .aria_label(entry.name.clone())
                        .inset(true)
                        .spacing(ListItemSpacing::Sparse)
                        .toggle_state(self.focused == column && position == entries.selected)
                        .start_slot::<Icon>(entry.icon.clone().map(|icon| icon.color(Color::Muted)))
                        .when_some(entry.mnemonic, |this, mnemonic| {
                            this.end_slot(
                                Label::new(mnemonic.to_string())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                        })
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
            .overflow_y_scroll()
            .track_scroll(&entries.scroll_handle)
            .children(rows)
            .children(empty_label)
    }
}

/// Must not run while the workspace is being updated, as in an action handler of the workspace:
/// a panel may read the workspace to describe itself, as the terminal does, and that panics.
pub(crate) fn tool_window_entries(workspace: &Workspace, window: &Window, cx: &App) -> Vec<Entry> {
    // A side window has those of its main window.
    let main = workspace.main_workspace();
    let workspace = main.as_ref().map_or(workspace, |main| main.read(cx));
    let mut entries = Vec::new();
    for dock in workspace.all_docks() {
        for panel in dock.read(cx).panels() {
            if !panel.enabled(cx) || panel.shown_in_tabs(cx) {
                continue;
            }
            let (Some(name), Some(icon)) = (panel.icon_tooltip(window, cx), panel.icon(window, cx))
            else {
                continue;
            };
            let action = panel.toggle_action(window, cx);
            // Alt+3 and others are bound in the editor only. The number is that of the shortcut
            // wherever the focus is, so the whole keymap is asked. The last binding wins.
            let keymap = cx.key_bindings();
            let digit = keymap
                .borrow()
                .bindings_for_action(&*action)
                .filter_map(|binding| match binding.keystrokes() {
                    [keystroke] if keystroke.modifiers().alt => {
                        let mut characters = keystroke.inner().key.chars();
                        characters
                            .next()
                            .filter(|key| key.is_ascii_digit() && characters.next().is_none())
                    }
                    _ => None,
                })
                .next_back();
            entries.push(Entry {
                name: name.into(),
                detail: SharedString::default(),
                icon: Some(Icon::new(icon)),
                mnemonic: digit,
                target: Target::ToolWindow {
                    dock: dock.clone(),
                    panel_id: panel.panel_id(),
                },
            });
        }
    }
    assign_mnemonics(&mut entries);
    entries
}

/// Gives each entry without a digit of its own the first free capital of its name, and else the
/// first free letter. A digit is that of the Alt shortcut of a tool window only.
pub(crate) fn assign_mnemonics(entries: &mut [Entry]) {
    let mut taken = entries
        .iter()
        .filter_map(|entry| entry.mnemonic)
        .collect::<HashSet<_>>();
    for entry in entries.iter_mut().filter(|entry| entry.mnemonic.is_none()) {
        let mnemonic = entry
            .name
            .chars()
            .filter(char::is_ascii_uppercase)
            .chain('A'..='Z')
            .find(|key| !taken.contains(key));
        entry.mnemonic = mnemonic;
        taken.extend(mnemonic);
    }
}

fn file_entries(workspace: &Workspace, cx: &App) -> Vec<Entry> {
    recent_files(workspace, cx)
        .into_iter()
        .map(|file| Entry {
            icon: Some(file.icon(cx)),
            name: file.name,
            detail: file.directory,
            mnemonic: None,
            target: Target::File(file.project_path),
        })
        .collect()
}

/// Closes the tabs of a file in all panes, and once they are gone takes it out of the history.
/// Answers `false` when the user kept one of them.
fn remove_recent_file(
    workspace: &Entity<Workspace>,
    project_path: ProjectPath,
    window: &mut Window,
    cx: &mut App,
) -> Task<anyhow::Result<bool>> {
    let closing = workspace.update(cx, |workspace, cx| {
        let mut closing = Vec::new();
        for pane in workspace.panes().to_vec() {
            let items = pane
                .read(cx)
                .items()
                .filter(|item| item.project_path(cx).as_ref() == Some(&project_path))
                .map(|item| item.item_id())
                .collect::<Vec<_>>();
            for item_id in items {
                closing.push(pane.update(cx, |pane, cx| {
                    pane.close_item_by_id(item_id, SaveIntent::Close, window, cx)
                }));
            }
        }
        closing
    });
    let workspace = workspace.downgrade();
    window.spawn(cx, async move |cx| {
        for task in closing {
            task.await?;
        }
        workspace.update_in(cx, |workspace, window, cx| {
            // A file whose changes the user wanted to keep open stays in the list.
            let still_open = workspace
                .items(cx)
                .any(|item| item.project_path(cx).as_ref() == Some(&project_path));
            if !still_open {
                workspace.forget_recent_path(&project_path, window, cx);
            }
            !still_open
        })
    })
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
            let workspace = workspace.clone();
            // Deferred so that the popup has given the focus back before the panel takes it.
            window.defer(cx, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_in_main_window(window, cx, move |_, window, cx| {
                            window.defer(cx, move |window, cx| {
                                show_tool_window(&dock, panel_id, window, cx)
                            });
                        });
                    })
                    .log_err();
            });
        }
        Target::RecentLocations => {
            let weak_workspace = workspace.clone();
            window.defer(cx, move |window, cx| {
                weak_workspace
                    .update(cx, |workspace, cx| {
                        toggle_recent_locations(workspace, window, cx)
                    })
                    .log_err();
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
    // One with a window of its own comes to the front there.
    dock.update(cx, |_, cx| cx.notify());
    if let Some(action) = action {
        window.dispatch_action(action, cx);
    }
}

pub(crate) struct RecentFiles {
    workspace: WeakEntity<Workspace>,
    pub columns: TwoColumns,
    /// All recent files, of which "Show edited only" leaves some out.
    all_files: Vec<Entry>,
    pub edited_only: bool,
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

/// The files that are listed, of all the recent ones.
fn shown_files(files: &[Entry], edited_only: bool, cx: &App) -> Vec<Entry> {
    if !edited_only {
        return files.to_vec();
    }
    let edited = edited_files(cx);
    files
        .iter()
        .filter(|entry| matches!(&entry.target, Target::File(path) if edited.contains(path)))
        .cloned()
        .collect()
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &ToggleRecentFiles, window, cx| {
        in_window_with_tabs(workspace, window, cx, |workspace, window, cx| {
            RecentFiles::toggle(&workspace, window, cx)
        });
    });
}

/// Opens a popup about the tabs, in the main window when this one has only a tool window. Deferred
/// because of `tool_window_entries`.
pub(crate) fn in_window_with_tabs(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    open: impl FnOnce(Entity<Workspace>, &mut Window, &mut App) + 'static,
) {
    let open = move |_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
        let workspace = cx.entity();
        window.defer(cx, move |window, cx| open(workspace, window, cx));
    };
    if workspace.own_tool_window().is_some() {
        workspace.show_in_main_window(window, cx, open);
    } else {
        open(workspace, window, cx);
    }
}

impl RecentFiles {
    fn toggle(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
        let can_open = workspace.update(cx, |workspace, cx| {
            // The chord a second time shows the edited files only, and back.
            if let Some(recent_files) = workspace.active_modal::<Self>(cx) {
                recent_files.update(cx, |recent_files, cx| recent_files.toggle_edited_only(cx));
                return false;
            }
            !workspace.has_active_modal(window, cx) || workspace.hide_modal(window, cx)
        });
        if !can_open {
            return;
        }

        let mut tool_windows = tool_window_entries(workspace.read(cx), window, cx);
        tool_windows.push(Entry {
            name: "Recent Locations".into(),
            detail: SharedString::default(),
            icon: Some(Icon::new(IconName::Code)),
            mnemonic: None,
            target: Target::RecentLocations,
        });
        let files = file_entries(workspace.read(cx), cx);
        let weak_workspace = workspace.downgrade();
        let edited_only = KeyValueStore::global(cx)
            .read_kvp(EDITED_ONLY_KEY)
            .log_err()
            .flatten()
            .is_some_and(|value| value == "1");
        let shown = shown_files(&files, edited_only, cx);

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
                    all_files: files,
                    columns: TwoColumns::new(tool_windows, shown),
                    edited_only,
                    query_editor,
                    _query_subscription: query_subscription,
                }
            });
        });
    }

    fn toggle_edited_only(&mut self, cx: &mut Context<Self>) {
        self.edited_only = !self.edited_only;
        let store = KeyValueStore::global(cx);
        let value = if self.edited_only { "1" } else { "0" };
        db::write_and_log(cx, move || async move {
            store
                .write_kvp(EDITED_ONLY_KEY.to_string(), value.to_string())
                .await
        });
        let files = shown_files(&self.all_files, self.edited_only, cx);
        let query = self.query_editor.read(cx).text(cx);
        self.columns.set_files(files, &query);
        cx.notify();
    }

    fn remove_entry(&mut self, _: &RemoveRecentEntry, window: &mut Window, cx: &mut Context<Self>) {
        if self.columns.focused != Column::Files {
            return;
        }
        let Some(Target::File(project_path)) = self.columns.selected_target() else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let removed = cx
                .update(|window, cx| {
                    remove_recent_file(&workspace, project_path.clone(), window, cx)
                })?
                .await?;
            this.update_in(cx, |this, window, cx| {
                if removed {
                    this.drop_file(&project_path);
                }
                // A question about unsaved changes takes the focus to the editor.
                window.focus(&this.query_editor.focus_handle(cx), cx);
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn drop_file(&mut self, project_path: &ProjectPath) {
        let is_it =
            |entry: &Entry| matches!(&entry.target, Target::File(path) if path == project_path);
        self.all_files.retain(|entry| !is_it(entry));
        if let Some(index) = self.columns.files.entries.iter().position(is_it) {
            self.columns.files.remove(index);
        }
    }

    fn pick_tool_window(
        &mut self,
        action: &PickToolWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = action.0.chars().next().and_then(|key| {
            self.columns
                .tool_windows
                .by_mnemonic(key.to_ascii_uppercase())
        });
        if let Some(target) = target {
            cx.emit(DismissEvent);
            open_target(target, &self.workspace, window, cx);
        }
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let columns = self.columns.render(Self::click, window, cx);
        v_flex()
            .key_context("FeatherRecentFiles")
            .debug_selector(|| "recent-files".into())
            .w(rems(POPUP_WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::remove_entry))
            .on_action(cx.listener(Self::pick_tool_window))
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
                    .gap_2()
                    .child(div().flex_1().child(self.query_editor.clone()))
                    .child(
                        Checkbox::new("feather-edited-files", self.edited_only.into())
                            .label("Show edited only")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_edited_only(cx))),
                    ),
            )
            .child(Divider::horizontal())
            .child(columns)
    }
}
