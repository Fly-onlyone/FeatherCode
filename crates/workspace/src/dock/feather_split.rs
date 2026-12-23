//! Two tool windows on one side at the same time, one in the upper half and one in the lower
//! half, or one at the left and one at the right of the bottom.
//!
//! The dock's active panel stays the one that is in use, so the keys, the size, the zoom and the
//! saved layout follow it. The other one is only drawn beside it.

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
    /// The window of the other half that shows beside the active one.
    beside: Option<EntityId>,
    /// The share of the upper half while the line between the two is dragged.
    dragged_ratio: Option<f32>,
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

impl Dock {
    pub fn feather_is_shown(&self, panel_id: EntityId) -> bool {
        self.is_open && (self.is_active_panel(panel_id) || self.split.beside == Some(panel_id))
    }

    /// The tool window that is drawn beside the active one.
    pub fn feather_beside_panel(&self) -> Option<&Arc<dyn PanelHandle>> {
        self.split
            .beside
            .and_then(|panel_id| self.panel_for_id(panel_id))
    }

    fn is_active_panel(&self, panel_id: EntityId) -> bool {
        self.active_panel()
            .is_some_and(|panel| panel.panel_id() == panel_id)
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
            .map(|entry| entry.panel.clone())
        else {
            return false;
        };
        let Some(old) = self.active_panel().cloned() else {
            return false;
        };
        if !self.is_open {
            if self.split.beside.take().is_some() {
                self.feather_save_beside(cx);
            }
            return false;
        }
        if is_in_lower_half(&old, cx) == is_in_lower_half(&new, cx) {
            if self.split.beside == Some(new.panel_id()) {
                self.split.beside = None;
                self.feather_save_beside(cx);
            }
            return false;
        }
        if let Some(previous) = self.split.beside.take()
            && previous != new.panel_id()
            && let Some(panel) = self.panel_for_id(previous).cloned()
        {
            panel.set_active(false, window, cx);
        }
        self.split.beside = Some(old.panel_id());
        self.feather_share_size(old.panel_id(), new.panel_id(), window, cx);
        self.feather_save_beside(cx);
        true
    }

    /// Makes the window beside the active one the active one. Nothing moves on the screen.
    pub(crate) fn feather_make_active(&mut self, panel_id: EntityId, cx: &mut Context<Self>) {
        if self.split.beside != Some(panel_id) {
            return;
        }
        let Some(index) = self
            .panel_entries
            .iter()
            .position(|entry| entry.panel.panel_id() == panel_id)
        else {
            return;
        };
        self.split.beside = self.active_panel().map(|panel| panel.panel_id());
        self.active_panel_index = Some(index);
        self.restoration.discard_pending();
        cx.notify();
    }

    pub(crate) fn feather_follow_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.feather_beside_panel() else {
            return;
        };
        if panel.panel_focus_handle(cx).contains_focused(window, cx) {
            let panel_id = panel.panel_id();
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
        let Some(beside) = self.split.beside else {
            if self.is_active_panel(panel_id) {
                self.set_open(false, window, cx);
            }
            return;
        };
        if beside != panel_id {
            if !self.is_active_panel(panel_id) {
                return;
            }
            self.feather_make_active(beside, cx);
        }
        self.split.beside = None;
        if let Some(panel) = self.panel_for_id(panel_id).cloned() {
            panel.set_active(false, window, cx);
        }
        self.feather_save_beside(cx);
        cx.notify();
    }

    /// Hides the tool window with the focus. The other one of a split side stays.
    pub(crate) fn feather_hide_focused(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.feather_follow_focus(window, cx);
        match self.active_panel().map(|panel| panel.panel_id()) {
            Some(panel_id) => self.feather_hide(panel_id, window, cx),
            None => self.set_open(false, window, cx),
        }
    }

    /// Two windows of one half cannot both be shown.
    pub(crate) fn feather_halves_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(beside) = self.feather_beside_panel().cloned()
            && let Some(active) = self.active_panel()
            && is_in_lower_half(&beside, cx) == is_in_lower_half(active, cx)
        {
            self.split.beside = None;
            beside.set_active(false, window, cx);
            self.feather_save_beside(cx);
        }
        cx.notify();
    }

    pub(super) fn feather_set_beside_active(
        &self,
        active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(panel) = self.feather_beside_panel() {
            panel.set_active(active, window, cx);
        }
    }

    pub(super) fn feather_before_remove(&mut self, panel_id: EntityId, cx: &mut Context<Self>) {
        let Some(beside) = self.split.beside else {
            return;
        };
        if beside == panel_id {
            self.split.beside = None;
        } else if self.is_active_panel(panel_id) {
            self.feather_make_active(beside, cx);
            self.split.beside = None;
        } else {
            return;
        }
        self.feather_save_beside(cx);
    }

    /// The width of a side and the height of the bottom do not depend on which half is in use.
    fn feather_share_size(
        &mut self,
        from: EntityId,
        to: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(size_state) = self
            .panel_entries
            .iter()
            .find(|entry| entry.panel.panel_id() == from)
            .map(|entry| {
                let mut size_state = entry.size_state;
                if size_state.size.is_none() {
                    size_state.size = Some(entry.panel.default_size(window, cx));
                }
                size_state
            })
        else {
            return;
        };
        for entry in &mut self.panel_entries {
            if entry.panel.panel_id() == to {
                entry.size_state = size_state;
            }
        }
    }

    pub(super) fn feather_sync_sizes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(beside) = self.split.beside
            && let Some(active) = self.active_panel().map(|panel| panel.panel_id())
        {
            self.feather_share_size(active, beside, window, cx);
        }
    }

    /// Remembers for this project which two windows share the side. Both are kept, because the
    /// focus decides which of them is the active one at the next start.
    fn feather_save_beside(&self, cx: &mut Context<Self>) {
        let dock = cx.entity().downgrade();
        // The workspace is being updated while the dock changes, and the window that takes over
        // is not the active one yet.
        cx.defer(move |cx| {
            let Some(dock) = dock.upgrade() else {
                return;
            };
            let dock = dock.read(cx);
            let panel_keys = match (dock.feather_beside_panel(), dock.active_panel()) {
                (Some(beside), Some(active)) => {
                    format!("{}\n{}", beside.panel_key(), active.panel_key())
                }
                _ => String::new(),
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
        self.split.beside = None;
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
        if !self.is_open || self.split.beside.is_some() {
            return;
        }
        let Some(active) = self.active_panel().cloned() else {
            return;
        };
        let Some(panel) = panel_keys
            .lines()
            .find_map(|panel_key| {
                self.panels().find(|panel| {
                    panel.panel_key() == panel_key
                        && panel.panel_id() != active.panel_id()
                        && !panel.shown_in_tabs(cx)
                        && is_in_lower_half(panel, cx) != is_in_lower_half(&active, cx)
                })
            })
            .cloned()
        else {
            return;
        };
        self.split.beside = Some(panel.panel_id());
        self.feather_share_size(active.panel_id(), panel.panel_id(), window, cx);
        panel.set_active(true, window, cx);
        cx.notify();
    }

    /// What the dock draws: the active panel, or both halves with the line between them.
    pub(super) fn feather_content(
        &self,
        active: &Arc<dyn PanelHandle>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let view = |panel: &Arc<dyn PanelHandle>| {
            panel
                .to_any()
                .cached(StyleRefinement::default().v_flex().size_full())
        };
        let Some(beside) = self.feather_beside_panel() else {
            return view(active).into_any_element();
        };
        let (upper, lower) = if is_in_lower_half(active, cx) {
            (beside, active)
        } else {
            (active, beside)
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

    /// Hides an unpinned tool window when the focus leaves it.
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
