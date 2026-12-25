//! The Switcher: Recent Files limited to the open tabs, held open by the modifier keys.

use std::{cmp::Reverse, collections::HashSet};

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Modifiers,
    ModifiersChangedEvent, Render, TaskExt as _, WeakEntity, Window, rems,
};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{ModalView, SaveIntent, Workspace, item::ItemHandle};

use crate::{
    PickToolWindow, RemoveRecentEntry, SelectLeftColumn, SelectRightColumn, ToggleSwitcher,
    ToggleSwitcherReverse,
    recent_files::{
        Column, Entry, POPUP_WIDTH_REMS, Target, TwoColumns, in_window_with_tabs, open_target,
        tool_window_entries,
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
        .register_action(|workspace, _: &ToggleSwitcher, window, cx| {
            Switcher::toggle_deferred(workspace, true, window, cx);
        })
        .register_action(|workspace, _: &ToggleSwitcherReverse, window, cx| {
            Switcher::toggle_deferred(workspace, false, window, cx);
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
            mnemonic: None,
            target: Target::Tab(item),
        })
        .collect()
}

/// A file open in several panes is one entry, so all of its tabs close. Unsaved changes are
/// asked about.
fn close_tabs_of(
    workspace: &mut Workspace,
    item: &dyn ItemHandle,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let item_id = item.item_id();
    let project_path = item.project_path(cx);
    for pane in workspace.panes().to_vec() {
        let items = pane
            .read(cx)
            .items()
            .filter(|other| {
                other.item_id() == item_id
                    || (project_path.is_some() && other.project_path(cx) == project_path)
            })
            .map(|other| other.item_id())
            .collect::<Vec<_>>();
        for item_id in items {
            pane.update(cx, |pane, cx| {
                pane.close_item_by_id(item_id, SaveIntent::Close, window, cx)
            })
            .detach_and_log_err(cx);
        }
    }
}

impl Switcher {
    /// Deferred because of `tool_window_entries`.
    fn toggle_deferred(
        workspace: &mut Workspace,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        in_window_with_tabs(workspace, window, cx, move |workspace, window, cx| {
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

    /// Delete and Backspace close what is selected, a tab or a tool window.
    fn remove_entry(&mut self, _: &RemoveRecentEntry, window: &mut Window, cx: &mut Context<Self>) {
        match self.columns.selected_target() {
            Some(Target::Tab(item)) => {
                // Closing can ask about unsaved changes. The question takes the focus from the
                // popup, and after "Cancel" the tab is still there.
                if item.is_dirty(cx) {
                    cx.emit(DismissEvent);
                } else {
                    self.columns.files.remove_selected();
                }
                let workspace = self.workspace.clone();
                window.defer(cx, move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            close_tabs_of(workspace, &*item, window, cx)
                        })
                        .log_err();
                });
            }
            Some(Target::ToolWindow { dock, panel_id }) => {
                let workspace = self.workspace.clone();
                window.defer(cx, move |window, cx| {
                    // The dock of a side window is in the main window.
                    let is_closed = workspace.update(cx, |workspace, cx| {
                        workspace.ask_main_window(
                            window,
                            cx,
                            |_| false,
                            |_, window, cx| {
                                dock.update(cx, |dock, cx| {
                                    let shown = dock
                                        .active_panel()
                                        .is_some_and(|panel| panel.panel_id() == panel_id);
                                    if shown && dock.is_open() {
                                        dock.set_open(false, window, cx);
                                    }
                                });
                            },
                        )
                    });
                    is_closed.log_err();
                });
            }
            _ => {}
        }
        cx.notify();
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

impl Render for Switcher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let columns = self.columns.render(Self::click, window, cx);
        v_flex()
            .key_context("FeatherSwitcher")
            .track_focus(&self.focus_handle)
            .w(rems(POPUP_WIDTH_REMS))
            .max_w(modal_max_width(window))
            .elevation_3(cx)
            .on_modifiers_changed(cx.listener(Self::handle_modifiers_changed))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::remove_entry))
            .on_action(cx.listener(Self::pick_tool_window))
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectLeftColumn, _, cx| {
                this.focus_column(Column::ToolWindows, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectRightColumn, _, cx| {
                this.focus_column(Column::Files, cx)
            }))
            .child(columns)
    }
}
