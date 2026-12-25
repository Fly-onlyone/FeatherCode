//! Two tool windows on one side at the same time, one in the upper half and one in the lower
//! half, or one at the left and one at the right of the bottom.
//!
//! The dock's active panel stays the one that is in use, so the keys, the size, the zoom and the
//! saved layout follow it. The other one is only drawn beside it. The windows of the side that lie
//! over the editor are kept here too, and `feather_overlay` draws them.

use super::*;
use crate::feather_tool_window::{ToolWindowLayout, position_name, write_in_order};
use gpui::{AnyElement, DragMoveEvent};

#[derive(Clone)]
pub struct DraggedDockSplit(DockPosition);

impl Render for DraggedDockSplit {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

#[derive(Default)]
pub(super) struct Split {
    /// The windows on the screen beside the active one, the one that was in use last at the end:
    /// that of the other half, and those over the editor.
    others: Vec<EntityId>,
    /// The share of the upper half while the line between the two is dragged.
    dragged_ratio: Option<f32>,
}

/// Two windows with one place cannot be on the screen at the same time.
#[derive(Clone, Copy, PartialEq)]
enum Place {
    Docked { is_in_lower_half: bool },
    Undocked,
    Floating(EntityId),
    OwnWindow(EntityId),
}

fn is_in_lower_half(panel: &Arc<dyn PanelHandle>, cx: &App) -> bool {
    ToolWindowLayout::preferences(panel.panel_key(), cx).is_in_lower_half
}

fn storage_key(workspace: &Workspace, position: DockPosition) -> Option<String> {
    let workspace_id = workspace
        .database_id()
        .map(|id| i64::from(id).to_string())
        .or(workspace.session_id())?;
    Some(format!(
        "feather_tool_window_beside:{workspace_id}:{}",
        position_name(position)
    ))
}

/// The view of a tool window, with the background image behind it.
pub(super) fn panel_with_backdrop(panel: &Arc<dyn PanelHandle>, window: &Window) -> AnyElement {
    let view = crate::pane_group::feather_cached_unless_read(panel.to_any(), window);
    // The upstream agent panel fades its text out into its background colors, so it keeps them.
    if panel.persistent_name() == "AgentPanel" {
        view
    } else {
        theme::backdrop_region(theme::BackdropArea::ToolWindow, view).into_any_element()
    }
}

impl Dock {
    pub fn feather_is_shown(&self, panel_id: EntityId) -> bool {
        self.is_open && (self.is_active_panel(panel_id) || self.split.others.contains(&panel_id))
    }

    /// A tool window that is on the screen together with the active one, in the other half or over
    /// the editor.
    pub fn feather_beside_panel(&self) -> Option<&Arc<dyn PanelHandle>> {
        self.split
            .others
            .last()
            .and_then(|panel_id| self.panel_for_id(*panel_id))
    }

    /// The active one is the last.
    pub(super) fn feather_shown_entries(&self) -> impl DoubleEndedIterator<Item = &PanelEntry> {
        self.split
            .others
            .iter()
            .filter_map(|panel_id| self.feather_entry(*panel_id))
            .chain(self.active_panel_entry())
    }

    pub(super) fn feather_entry(&self, panel_id: EntityId) -> Option<&PanelEntry> {
        self.panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == panel_id)
    }

    /// The window that takes room from the editor, and not one that lies over it.
    pub(super) fn feather_docked_entry(&self) -> Option<&PanelEntry> {
        self.feather_shown_entries()
            .rfind(|entry| entry.mode.is_docked())
    }

    fn is_active_panel(&self, panel_id: EntityId) -> bool {
        self.active_panel()
            .is_some_and(|panel| panel.panel_id() == panel_id)
    }

    fn feather_place(&self, panel_id: EntityId, cx: &App) -> Option<Place> {
        let entry = self.feather_entry(panel_id)?;
        Some(match entry.mode {
            ToolWindowMode::DockPinned | ToolWindowMode::DockUnpinned => Place::Docked {
                is_in_lower_half: is_in_lower_half(&entry.panel, cx),
            },
            ToolWindowMode::Undock => Place::Undocked,
            ToolWindowMode::Float => Place::Floating(panel_id),
            ToolWindowMode::Window => Place::OwnWindow(panel_id),
        })
    }

    fn feather_set_active(
        &self,
        panel_ids: &[EntityId],
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for panel_id in panel_ids {
            if let Some(panel) = self.panel_for_id(*panel_id) {
                panel.set_active(active, window, cx);
            }
        }
    }

    /// Called before the panel at `index` becomes the active one. Returns whether the one that
    /// was active stays on the screen.
    pub(super) fn feather_keep_beside(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(new) = self
            .panel_entries
            .get(index)
            .map(|entry| entry.panel.panel_id())
        else {
            return false;
        };
        let Some(old) = self.active_panel().map(|panel| panel.panel_id()) else {
            return false;
        };
        let shown_before = std::mem::take(&mut self.split.others);
        if !self.is_open {
            if !shown_before.is_empty() {
                self.feather_save_beside(cx);
            }
            return false;
        }
        let new_place = self.feather_place(new, cx);
        let (hidden, kept): (Vec<_>, Vec<_>) = shown_before
            .iter()
            .copied()
            .chain([old])
            .filter(|panel_id| *panel_id != new)
            .partition(|panel_id| self.feather_place(*panel_id, cx) == new_place);
        let is_old_kept = kept.contains(&old);
        self.split.others = kept;
        let hidden: Vec<_> = hidden
            .into_iter()
            .filter(|panel_id| *panel_id != old)
            .collect();
        self.feather_set_active(&hidden, false, window, cx);
        self.feather_take_size_of_side(new, window, cx);
        if self.split.others != shown_before {
            self.feather_save_beside(cx);
        }
        is_old_kept
    }

    /// Makes another window on the screen the active one. Nothing moves there.
    pub(crate) fn feather_make_active(&mut self, panel_id: EntityId, cx: &mut Context<Self>) {
        let Some(slot) = self
            .split
            .others
            .iter()
            .position(|other| *other == panel_id)
        else {
            return;
        };
        let Some(index) = self
            .panel_entries
            .iter()
            .position(|entry| entry.panel.panel_id() == panel_id)
        else {
            return;
        };
        self.split.others.remove(slot);
        if let Some(active) = self.active_panel().map(|panel| panel.panel_id()) {
            self.split.others.push(active);
        }
        self.active_panel_index = Some(index);
        self.restoration.discard_pending();
        cx.notify();
    }

    pub(crate) fn feather_follow_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.split.others.iter().copied().find(|panel_id| {
            self.panel_for_id(*panel_id)
                .is_some_and(|panel| panel.panel_focus_handle(cx).contains_focused(window, cx))
        });
        if let Some(panel_id) = focused {
            self.feather_make_active(panel_id, cx);
        }
    }

    /// Hides one tool window. The dock closes when it was the only one.
    pub(crate) fn feather_hide(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_active_panel(panel_id) {
            let Some(next) = self.split.others.last().copied() else {
                self.set_open(false, window, cx);
                return;
            };
            self.feather_make_active(next, cx);
        }
        let Some(slot) = self
            .split
            .others
            .iter()
            .position(|other| *other == panel_id)
        else {
            return;
        };
        self.split.others.remove(slot);
        self.feather_set_active(&[panel_id], false, window, cx);
        self.feather_save_beside(cx);
        cx.notify();
    }

    /// Hides the tool window with the focus. The other ones of the side stay.
    pub(crate) fn feather_hide_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.feather_follow_focus(window, cx);
        match self.active_panel().map(|panel| panel.panel_id()) {
            Some(panel_id) => self.feather_hide(panel_id, window, cx),
            None => self.set_open(false, window, cx),
        }
    }

    /// Hides what has the place of another window after a half or a view mode has changed. The one
    /// that was in use last stays.
    pub(crate) fn feather_settle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut places = Vec::new();
        let mut hidden = Vec::new();
        let active = self.active_panel().map(|panel| panel.panel_id());
        for panel_id in active
            .into_iter()
            .chain(self.split.others.iter().rev().copied())
        {
            let place = self.feather_place(panel_id, cx);
            if places.contains(&place) {
                hidden.push(panel_id);
            } else {
                places.push(place);
            }
        }
        if !hidden.is_empty() {
            self.split
                .others
                .retain(|panel_id| !hidden.contains(panel_id));
            self.feather_set_active(&hidden, false, window, cx);
            self.feather_save_beside(cx);
        }
        self.feather_sync_sizes(window, cx);
        cx.notify();
    }

    pub(super) fn feather_set_beside_active(
        &self,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.feather_set_active(&self.split.others, active, window, cx);
    }

    pub(super) fn feather_before_remove(&mut self, panel_id: EntityId, cx: &mut Context<Self>) {
        if self.is_active_panel(panel_id)
            && let Some(next) = self.split.others.last().copied()
        {
            self.feather_make_active(next, cx);
        }
        if let Some(slot) = self
            .split
            .others
            .iter()
            .position(|other| *other == panel_id)
        {
            self.split.others.remove(slot);
            self.feather_save_beside(cx);
        }
    }

    /// A closed dock opens with what it showed last. It must not when it only opens for a window
    /// that comes from another side.
    pub(super) fn feather_forget_shown(&mut self) {
        if !self.is_open {
            self.split.others.clear();
            self.active_panel_index = None;
        }
    }

    /// The width of a side and the height of the bottom do not depend on which half is in use.
    fn feather_share_size(
        &mut self,
        from: EntityId,
        to: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(size_state) = self.feather_entry(from).map(|entry| {
            let mut size_state = entry.size_state;
            if size_state.size.is_none() {
                size_state.size = Some(entry.panel.default_size(window, cx));
            }
            size_state
        }) else {
            return;
        };
        for entry in &mut self.panel_entries {
            if entry.panel.panel_id() == to {
                entry.size_state = size_state;
            }
        }
        self.overlay.share_maximized(from, to);
    }

    /// Gives a docked window that is about to show the size of the one in the other half.
    fn feather_take_size_of_side(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_docked = |panel_id: EntityId| {
            self.feather_entry(panel_id)
                .is_some_and(|entry| entry.mode.is_docked())
        };
        if !is_docked(panel_id) {
            return;
        }
        let from = self
            .split
            .others
            .iter()
            .copied()
            .find(|other| *other != panel_id && is_docked(*other));
        if let Some(from) = from {
            self.feather_share_size(from, panel_id, window, cx);
        }
    }

    pub(super) fn feather_sync_sizes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let docked: Vec<_> = self
            .feather_shown_entries()
            .rev()
            .filter(|entry| entry.mode.is_docked())
            .map(|entry| entry.panel.panel_id())
            .collect();
        if let [from, others @ ..] = docked.as_slice() {
            for to in others {
                self.feather_share_size(*from, *to, window, cx);
            }
        }
    }

    /// Remembers for this project what is on the screen at this side. The active one is among it,
    /// because the focus decides which of them that is at the next start.
    fn feather_save_beside(&self, cx: &mut Context<Self>) {
        let dock = cx.entity().downgrade();
        // The workspace is being updated while the dock changes, and the window that takes over
        // is not the active one yet.
        cx.defer(move |cx| {
            let Some(dock) = dock.upgrade() else {
                return;
            };
            let dock = dock.read(cx);
            let panel_keys = if dock.split.others.is_empty() {
                String::new()
            } else {
                dock.feather_shown_entries()
                    .map(|entry| entry.panel.panel_key())
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let Some(workspace) = dock.workspace.upgrade() else {
                return;
            };
            let Some(key) = storage_key(workspace.read(cx), dock.position) else {
                return;
            };
            write_in_order(key, panel_keys, cx);
        });
    }

    /// Takes the split apart and reads it back, as the next start of the program does.
    #[cfg(any(test, feature = "test-support"))]
    pub fn feather_restore_split_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.split.others.clear();
        self.feather_restore_beside(window, cx);
    }

    pub(super) fn feather_restore_beside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let position = self.position;
        let dock = cx.entity().downgrade();
        window.defer(cx, move |window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let Some(key) = storage_key(workspace.read(cx), position) else {
                return;
            };
            let Some(panel_keys) = KeyValueStore::global(cx).read_kvp(&key).log_err().flatten()
            else {
                return;
            };
            dock.update(cx, |dock, cx| {
                dock.feather_show_beside(&panel_keys, window, cx)
            })
            .log_err();
        });
    }

    fn feather_show_beside(
        &mut self,
        panel_keys: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_open || self.active_panel_index.is_none() {
            return;
        }
        for panel_key in panel_keys.lines() {
            let Some(panel) = self
                .panels()
                .find(|panel| panel.panel_key() == panel_key && !panel.shown_in_tabs(cx))
                .cloned()
            else {
                continue;
            };
            let panel_id = panel.panel_id();
            let place = self.feather_place(panel_id, cx);
            let is_taken = self
                .feather_shown_entries()
                .any(|entry| self.feather_place(entry.panel.panel_id(), cx) == place);
            if is_taken {
                continue;
            }
            self.split.others.push(panel_id);
            panel.set_active(true, window, cx);
        }
        self.feather_sync_sizes(window, cx);
        cx.notify();
    }

    /// What the dock draws: the docked window, or both halves with the line between them.
    pub(super) fn feather_content(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let view = |panel: &Arc<dyn PanelHandle>| panel_with_backdrop(panel, window);
        let mut docked: Vec<_> = self
            .feather_shown_entries()
            .filter(|entry| entry.mode.is_docked())
            .map(|entry| &entry.panel)
            .collect();
        docked.sort_by_key(|panel| is_in_lower_half(panel, cx));
        let (upper, lower) = match docked.as_slice() {
            [upper, lower, ..] => (*upper, *lower),
            [only] => return view(only),
            [] => return gpui::Empty.into_any_element(),
        };
        let position = self.position;
        let is_at_the_bottom = position == DockPosition::Bottom;
        let ratio = self
            .split
            .dragged_ratio
            .unwrap_or_else(|| ToolWindowLayout::split_ratio(position, cx));
        let half = |panel: &Arc<dyn PanelHandle>| {
            let panel_id = panel.panel_id();
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .capture_any_mouse_down(
                    cx.listener(move |dock, _, _, cx| dock.feather_make_active(panel_id, cx)),
                )
                .child(view(panel))
        };
        let upper = half(upper).flex_none().map(|this| {
            if is_at_the_bottom {
                this.h_full().w(relative(ratio))
            } else {
                this.w_full().h(relative(ratio))
            }
        });
        let lower = half(lower).flex_1();
        let line = div()
            .id("dock-split-handle")
            .flex_none()
            .border_color(cx.theme().colors().border)
            .map(|this| {
                if is_at_the_bottom {
                    this.h_full().w(px(4.)).border_l_1().cursor_col_resize()
                } else {
                    this.w_full().h(px(4.)).border_t_1().cursor_row_resize()
                }
            })
            .on_drag(DraggedDockSplit(position), |dragged, _, _, cx| {
                cx.stop_propagation();
                cx.new(|_| dragged.clone())
            });
        div()
            .id("dock-split")
            .size_full()
            .flex()
            .map(|this| {
                if is_at_the_bottom {
                    this.flex_row()
                } else {
                    this.flex_col()
                }
            })
            .on_drag_move(cx.listener(
                move |dock, event: &DragMoveEvent<DraggedDockSplit>, _, cx| {
                    if event.drag(cx).0 != dock.position {
                        return;
                    }
                    let bounds = event.bounds;
                    let pointer = event.event.position;
                    let ratio = if is_at_the_bottom {
                        (pointer.x - bounds.left()) / bounds.size.width
                    } else {
                        (pointer.y - bounds.top()) / bounds.size.height
                    };
                    dock.split.dragged_ratio = Some(ratio.clamp(0.2, 0.8));
                    cx.notify();
                },
            ))
            .on_drop(cx.listener(|dock, _: &DraggedDockSplit, _, cx| {
                if let Some(ratio) = dock.split.dragged_ratio.take() {
                    ToolWindowLayout::set_split_ratio(dock.position, ratio, cx);
                }
            }))
            .child(upper)
            .child(line)
            .child(lower)
            .into_any_element()
    }

    /// Hides an unpinned or undocked tool window when the focus leaves it.
    pub(super) fn feather_watch_focus(
        &self,
        focus_handle: &FocusHandle,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.on_focus_out(focus_handle, window, move |dock, _, window, cx| {
            let workspace = dock.workspace.clone();
            // The new focus is known once the listeners have run.
            window.defer(cx, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.hide_unpinned_tool_window(panel_id, window, cx)
                    })
                    .log_err();
            });
        })
        .detach();
    }
}
