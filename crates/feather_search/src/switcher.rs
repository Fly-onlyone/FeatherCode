//! The Switcher: Recent Files limited to the open tabs, held open by the modifier keys.

use std::{cmp::Reverse, collections::HashSet};

use gpui::{
    App, Context, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle, Focusable, Modifiers,
    ModifiersChangedEvent, Render, TaskExt as _, WeakEntity, Window, rems,
};
use ui::prelude::*;
use workspace::{ModalView, SaveIntent, Workspace, item::ItemHandle};

use crate::{
    CloseSelected, SelectLeftColumn, SelectRightColumn, ToggleSwitcher, ToggleSwitcherReverse,
    recent_files::{
        Column, Entry, POPUP_WIDTH_REMS, Target, TwoColumns, open_target, tool_window_entries,
    },
};

pub(crate) struct Switcher {
    workspace: WeakEntity<Workspace>,
    pub columns: TwoColumns,
    /// The modifiers held when the popup opened; releasing them opens the selection.
    held_modifiers: Option<Modifiers>,
    focus_handle: FocusHandle,
}

impl ModalView for Switcher {}

impl EventEmitter<DismissEvent> for Switcher {}

impl Focusable for Switcher {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|_, _: &ToggleSwitcher, window, cx| {
            Switcher::toggle_deferred(true, window, cx);
        })
        .register_action(|_, _: &ToggleSwitcherReverse, window, cx| {
            Switcher::toggle_deferred(false, window, cx);
        });
}

/// The open tabs, most recently used first. The one on screen comes last.
fn open_tabs(workspace: &Workspace, window: &Window, cx: &App) -> Vec<Entry> {
    let history = workspace.recently_activated_items(cx);
    let active_item = workspace.active_item(cx);
    let active_item_id = active_item.as_ref().map(|item| item.item_id());
    let active_path = active_item.and_then(|item| item.project_path(cx));

    let mut items: Vec<Box<dyn ItemHandle>> = workspace
        .panes()
        .iter()
        .flat_map(|pane| {
            pane.read(cx)
                .items()
                .map(|item| item.boxed_clone())
                .collect::<Vec<_>>()
        })
        .collect();
    items.sort_by_key(|item| {
        let is_active = Some(item.item_id()) == active_item_id
            || (active_path.is_some() && item.project_path(cx) == active_path);
        (is_active, Reverse(history.get(&item.item_id()).copied()))
    });
    // A file open in several panes is listed once.
    let mut listed_paths = HashSet::new();
    items.retain(|item| {
        item.project_path(cx)
            .is_none_or(|path| listed_paths.insert(path))
    });

    let path_style = workspace.path_style(cx);
    items
        .into_iter()
        .map(|item| Entry {
            name: item.tab_content_text(0, cx),
            detail: item
                .project_path(cx)
                .and_then(|project_path| {
                    let directory = project_path.path.parent()?;
                    Some(SharedString::from(
                        directory.display(path_style).into_owned(),
                    ))
                })
                .unwrap_or_default(),
            icon: item.tab_icon(window, cx),
            target: Target::Tab(item),
        })
        .collect()
}

impl Switcher {
    /// Deferred because of `tool_window_entries`.
    fn toggle_deferred(forward: bool, window: &mut Window, cx: &mut Context<Workspace>) {
        let workspace = cx.entity();
        window.defer(cx, move |window, cx| {
            Self::toggle(&workspace, forward, window, cx)
        });
    }

    fn toggle(workspace: &Entity<Workspace>, forward: bool, window: &mut Window, cx: &mut App) {
        let can_open = workspace.update(cx, |workspace, cx| {
            if let Some(switcher) = workspace.active_modal::<Self>(cx) {
                switcher.update(cx, |switcher, cx| switcher.step(forward, cx));
                return false;
            }
            !workspace.has_active_modal(window, cx) || workspace.hide_modal(window, cx)
        });
        if !can_open {
            return;
        }

        // Shift only picks the direction, so letting go of it must not close the popup.
        let mut modifiers = window.modifiers();
        modifiers.shift = false;
        let held_modifiers = modifiers.modified().then_some(modifiers);

        let mut columns = TwoColumns::new(
            tool_window_entries(workspace.read(cx), window, cx),
            open_tabs(workspace.read(cx), window, cx),
        );
        if !forward {
            // The last entry is the tab on screen.
            let oldest = columns.files.len().saturating_sub(2);
            columns.files.select(oldest);
        }
        let weak_workspace = workspace.downgrade();

        workspace.update(cx, |workspace, cx| {
            workspace.toggle_modal(window, cx, move |_window, cx| Switcher {
                workspace: weak_workspace,
                columns,
                held_modifiers,
                focus_handle: cx.focus_handle(),
            });
        });
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        self.columns.step(forward);
        cx.notify();
    }

    fn focus_column(&mut self, column: Column, cx: &mut Context<Self>) {
        self.columns.focus_column(column);
        cx.notify();
    }

    fn handle_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(held_modifiers) = self.held_modifiers else {
            return;
        };
        if !held_modifiers.is_subset_of(event) {
            self.held_modifiers = None;
            if self.columns.selected_target().is_some() {
                self.open_selected(window, cx);
            } else {
                cx.emit(DismissEvent);
            }
        }
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.open_selected(window, cx);
    }

    fn close_selected(&mut self, _: &CloseSelected, window: &mut Window, cx: &mut Context<Self>) {
        if self.columns.focused != Column::Files {
            return;
        }
        let Some(Target::Tab(item)) = self.columns.selected_target() else {
            return;
        };
        if item.is_dirty(cx) {
            // The question about the unsaved text needs the focus.
            cx.emit(DismissEvent);
        } else {
            self.columns.remove_selected_file();
            cx.notify();
        }
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            if let Some(workspace) = workspace.upgrade() {
                close_tabs_of(&workspace, item.as_ref(), window, cx);
            }
        });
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
        match column {
            Column::ToolWindows => self.columns.tool_windows.select(position),
            Column::Files => self.columns.files.select(position),
        }
        self.open_selected(window, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

/// Closes the tab of the item in every pane that has its file.
fn close_tabs_of(
    workspace: &Entity<Workspace>,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let path = item.project_path(cx);
    let panes = workspace.read(cx).panes().to_vec();
    for pane in panes {
        let item_ids: Vec<EntityId> = pane
            .read(cx)
            .items()
            .filter(|other| {
                other.item_id() == item.item_id()
                    || path.is_some() && other.project_path(cx) == path
            })
            .map(|other| other.item_id())
            .collect();
        for item_id in item_ids {
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(item_id, SaveIntent::Close, window, cx)
            })
            .detach_and_log_err(cx);
        }
    }
}

impl Render for Switcher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("FeatherSwitcher")
            .track_focus(&self.focus_handle)
            .w(rems(POPUP_WIDTH_REMS))
            .elevation_3(cx)
            .on_modifiers_changed(cx.listener(Self::handle_modifiers_changed))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::close_selected))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeftColumn, _, cx| {
                this.focus_column(Column::ToolWindows, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectRightColumn, _, cx| {
                this.focus_column(Column::Files, cx)
            }))
            .child(self.columns.render(Self::click, cx))
    }
}
