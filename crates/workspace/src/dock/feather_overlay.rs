//! Tool windows over the editor: undocked ones at their side and floating ones as cards. The panel
//! stays in the list of its dock and is only drawn elsewhere, so nothing that is bound to its
//! window or to its dock has to change.

use super::*;
use crate::feather_tool_window::{CardEdges, FloatingPlace, MaximizeToolWindow};
use collections::HashMap;
use gpui::{Along as _, AnyElement, Bounds, DragMoveEvent, Point, Role, Size, canvas, point, size};
use ui::ToolWindowHeader;

const SMALLEST_UNDOCKED: Pixels = px(120.);
/// The part of a corner that changes both sizes.
const CORNER_SIZE: Pixels = px(12.);

pub(super) struct Overlay {
    /// What is drawn over the editor is outside of the dock, so it needs a handle of its own that
    /// contains the focus.
    focus_handle: FocusHandle,
    /// Whether the focus was here last, and not in the dock itself or over another side.
    had_focus_last: bool,
    /// The size before "Maximize Tool Window" of each window that has the largest one now.
    maximized: HashMap<EntityId, PanelSizeState>,
    drag: Option<CardDrag>,
}

/// A card while its header or one of its edges is dragged.
struct CardDrag {
    panel_id: EntityId,
    pointer: Point<Pixels>,
    card: Bounds<Pixels>,
    place: Option<FloatingPlace>,
}

#[derive(Clone)]
struct DraggedCard {
    panel_id: EntityId,
    edges: CardEdges,
}

impl Render for DraggedCard {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl Overlay {
    pub fn new(cx: &App) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            had_focus_last: false,
            maximized: HashMap::default(),
            drag: None,
        }
    }

    pub fn subscribe(&self, window: &mut Window, cx: &mut Context<Dock>) -> [Subscription; 2] {
        [
            cx.on_focus(&self.focus_handle, window, |dock, window, cx| {
                if let Some(entry) = dock.feather_overlay_entry() {
                    entry.panel.activation_focus_handle(cx).focus(window, cx)
                }
            }),
            cx.observe_global_in::<ToolWindowLayout>(window, |dock, window, cx| {
                dock.feather_modes_changed(window, cx)
            }),
        ]
    }

    /// Two windows with one size are maximized together.
    pub fn share_maximized(&mut self, from: EntityId, to: EntityId) {
        match self.maximized.get(&from).copied() {
            Some(size_state) => self.maximized.insert(to, size_state),
            None => self.maximized.remove(&to),
        };
    }
}

/// Notes when the focus enters a window over the editor. A zoomed window and the editor stay as
/// they are, because it hides neither of them.
pub(super) fn watch_focus(dock: &Entity<Dock>, window: &mut Window, cx: &mut Context<Workspace>) {
    let focus_handle = dock.read(cx).overlay.focus_handle.clone();
    let dock = dock.downgrade();
    cx.on_focus_in(&focus_handle, window, move |workspace, window, cx| {
        let Some(focused) = dock.upgrade() else {
            return;
        };
        for dock in workspace.all_docks() {
            dock.update(cx, |dock, _| dock.overlay.had_focus_last = false);
        }
        focused.update(cx, |dock, cx| {
            dock.overlay.had_focus_last = true;
            dock.feather_follow_focus(window, cx);
        });
        // The order of the cards follows the focus.
        cx.notify();
    })
    .detach();
}

/// The room of an undocked window: its side over the editor, without the docked window below.
fn undocked_bounds(
    position: DockPosition,
    length: Pixels,
    area: Size<Pixels>,
    docked_below: Pixels,
) -> Bounds<Pixels> {
    let length = length.min(area.along(position.axis()));
    let height = (area.height - docked_below).max(SMALLEST_UNDOCKED.min(area.height));
    match position {
        DockPosition::Left => Bounds::new(Point::default(), size(length, height)),
        DockPosition::Right => {
            Bounds::new(point(area.width - length, px(0.)), size(length, height))
        }
        DockPosition::Bottom => Bounds::new(
            point(px(0.), area.height - length),
            size(area.width, length),
        ),
    }
}

impl Dock {
    fn feather_overlay_entry(&self) -> Option<&PanelEntry> {
        self.feather_shown_entries()
            .rfind(|entry| entry.mode.is_over_editor())
    }

    /// The handle that contains the focus while it is in a window over the editor.
    pub(super) fn feather_overlay_focus_handle(&self) -> Option<&FocusHandle> {
        (self.is_open && self.overlay.had_focus_last && self.feather_overlay_entry().is_some())
            .then_some(&self.overlay.focus_handle)
    }

    pub(super) fn feather_focus_docked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay.had_focus_last = false;
        self.feather_follow_focus(window, cx);
    }

    /// Makes the docked window the one whose size changes.
    pub(super) fn feather_use_docked(&mut self, cx: &mut Context<Self>) {
        if let Some(panel_id) = self
            .feather_docked_entry()
            .map(|entry| entry.panel.panel_id())
        {
            self.feather_make_active(panel_id, cx);
        }
    }

    /// Takes over the view modes, which are the same in all windows of the program.
    fn feather_modes_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut moved = Vec::new();
        for entry in &mut self.panel_entries {
            let mode = ToolWindowMode::of(entry.panel.panel_key(), cx);
            if entry.mode == mode {
                continue;
            }
            if !(entry.mode.is_docked() && mode.is_docked()) {
                moved.push(entry.panel.panel_id());
            }
            entry.mode = mode;
        }
        for panel_id in &moved {
            self.feather_end_maximize(*panel_id, window, cx);
            // The window that was changed is the one that stays on the screen.
            self.feather_make_active(*panel_id, cx);
        }
        if !moved.is_empty() {
            self.feather_settle(window, cx);
        }
        if self.is_open && (self.feather_overlay_entry().is_some() || !moved.is_empty()) {
            cx.notify();
        }
    }

    pub(crate) fn feather_is_maximized(&self, panel_id: EntityId) -> bool {
        self.overlay.maximized.contains_key(&panel_id)
    }

    /// Gives a maximized window the size it had before. Returns whether it was maximized.
    pub(crate) fn feather_end_maximize(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(size_state) = self.overlay.maximized.remove(&panel_id) else {
            return false;
        };
        self.feather_set_size(panel_id, size_state, window, cx);
        true
    }

    /// The size is not saved, so the next start has the one before.
    fn feather_maximize(
        &mut self,
        panel_id: EntityId,
        largest: PanelSizeState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(size_state) = self.feather_entry(panel_id).map(|entry| entry.size_state) else {
            return;
        };
        self.overlay.maximized.insert(panel_id, size_state);
        self.feather_set_size(panel_id, largest, window, cx);
    }

    fn feather_set_size(
        &mut self,
        panel_id: EntityId,
        size_state: PanelSizeState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .panel_entries
            .iter_mut()
            .find(|entry| entry.panel.panel_id() == panel_id)
        else {
            return;
        };
        entry.size_state = size_state;
        entry.panel.size_state_changed(window, cx);
        self.feather_sync_sizes(window, cx);
        cx.notify();
    }

    /// Called when the user changes the size of the active window. Returns whether that was all,
    /// because the window does not take its room from the editor.
    pub(super) fn feather_resize_overlay(
        &mut self,
        length: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entry) = self.active_panel_entry() else {
            return false;
        };
        let panel_id = entry.panel.panel_id();
        let panel_key = entry.panel.panel_key();
        let mode = entry.mode;
        let size_state = PanelSizeState {
            size: length.map(|length| length.max(SMALLEST_UNDOCKED).round()),
            ..entry.size_state
        };
        if mode != ToolWindowMode::Float {
            self.overlay.maximized.remove(&panel_id);
        }
        match mode {
            ToolWindowMode::DockPinned | ToolWindowMode::DockUnpinned => {
                if self.should_resize_all_panels(cx) {
                    self.overlay.maximized.clear();
                }
                false
            }
            ToolWindowMode::Undock => {
                self.feather_set_size(panel_id, size_state, window, cx);
                let workspace = self.workspace.clone();
                cx.defer(move |cx| {
                    if let Some(workspace) = workspace.upgrade() {
                        workspace.update(cx, |workspace, cx| {
                            workspace.persist_panel_size_state(panel_key, size_state, cx);
                        });
                    }
                });
                true
            }
            ToolWindowMode::Float | ToolWindowMode::Window => true,
        }
    }

    pub(super) fn feather_toggle_maximized(
        &mut self,
        _: &MaximizeToolWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.feather_follow_focus(window, cx);
        let Some(panel_id) = self.active_panel().map(|panel| panel.panel_id()) else {
            return;
        };
        let workspace = self.workspace.clone();
        // The workspace updates this dock.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_maximized_tool_window(panel_id, window, cx)
                })
                .log_err();
        });
    }

    fn feather_drag_card(
        &mut self,
        dragged: &DraggedCard,
        pointer: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mode) = self.feather_entry(dragged.panel_id).map(|entry| entry.mode) else {
            return;
        };
        let Some(area) = self
            .workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).bounds)
        else {
            return;
        };
        if mode == ToolWindowMode::Undock {
            let length = match self.position {
                DockPosition::Left => pointer.x - area.left(),
                DockPosition::Right => area.right() - pointer.x,
                DockPosition::Bottom => area.bottom() - pointer.y,
            };
            let length = length.min(area.size.along(self.position.axis()));
            self.feather_make_active(dragged.panel_id, cx);
            self.resize_panel_sizes(Some(length), None, window, cx);
            return;
        }
        if let Some(drag) = &mut self.overlay.drag
            && drag.panel_id == dragged.panel_id
        {
            let distance = pointer - drag.pointer;
            let card = dragged.edges.drag(drag.card, distance, area.size);
            drag.place = FloatingPlace::of(card, area.size);
            cx.notify();
        }
    }

    /// Hides an undocked window for a click in the editor. The focus does not move when the editor
    /// had it already, as after a tool window that opened by itself.
    fn feather_click_beside_card(
        &mut self,
        panel_id: EntityId,
        card: Bounds<Pixels>,
        pointer: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let Some(area) = workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).bounds)
        else {
            return;
        };
        let card_with_its_edge =
            Bounds::new(area.origin + card.origin, card.size).dilate(RESIZE_HANDLE_SIZE);
        if !area.contains(&pointer) || card_with_its_edge.contains(&pointer) {
            return;
        }
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.hide_unpinned_tool_window(panel_id, window, cx)
                })
                .log_err();
        });
    }

    fn feather_end_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.overlay.drag.take() else {
            return;
        };
        if let Some(place) = drag.place
            && let Some(panel) = self.panel_for_id(drag.panel_id)
        {
            ToolWindowLayout::set(panel.panel_key(), cx, |preferences| {
                preferences.floating_place = Some(place)
            });
        }
        cx.notify();
    }

    fn feather_drag_listener(
        &self,
        card: Bounds<Pixels>,
        cx: &Context<Self>,
    ) -> impl Fn(&DraggedCard, Point<Pixels>, &mut Window, &mut App) -> Entity<DraggedCard>
    + 'static
    + use<> {
        let dock = cx.weak_entity();
        move |dragged, _, window, cx| {
            cx.stop_propagation();
            let pointer = window.mouse_position();
            dock.update(cx, |dock, _| {
                dock.overlay.drag = Some(CardDrag {
                    panel_id: dragged.panel_id,
                    pointer,
                    card,
                    place: None,
                })
            })
            .log_err();
            cx.new(|_| dragged.clone())
        }
    }

    /// The part of the border that changes the size when it is dragged. It hangs over both sides
    /// of the line, so that it does not cover a scroll bar.
    fn feather_card_edge(
        &self,
        panel_id: EntityId,
        name: &'static str,
        edges: CardEdges,
        card: Bounds<Pixels>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_corner = (edges.left || edges.right) && (edges.top || edges.bottom);
        let thickness = if is_corner {
            CORNER_SIZE
        } else {
            RESIZE_HANDLE_SIZE
        };
        let outside = -thickness / 2.;
        div()
            .id((name, panel_id))
            .debug_selector(|| name.to_string())
            .absolute()
            .when(edges.left, |this| this.left(outside))
            .when(edges.right, |this| this.right(outside))
            .when(edges.top, |this| this.top(outside))
            .when(edges.bottom, |this| this.bottom(outside))
            .map(|this| {
                if is_corner {
                    this.size(thickness)
                } else if edges.left || edges.right {
                    this.top_0().bottom_0().w(thickness)
                } else {
                    this.left_0().right_0().h(thickness)
                }
            })
            .map(|this| {
                if is_corner {
                    if edges.left == edges.top {
                        this.cursor_nwse_resize()
                    } else {
                        this.cursor_nesw_resize()
                    }
                } else if edges.left || edges.right {
                    this.cursor_col_resize()
                } else {
                    this.cursor_row_resize()
                }
            })
            .on_drag(
                DraggedCard { panel_id, edges },
                self.feather_drag_listener(card, cx),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .occlude()
    }

    fn feather_card(
        &self,
        entry: &PanelEntry,
        area: Size<Pixels>,
        docked_below: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let panel = &entry.panel;
        let panel_id = panel.panel_id();
        let is_maximized = self.feather_is_maximized(panel_id);
        let is_floating = entry.mode == ToolWindowMode::Float;
        let card = if is_floating {
            if is_maximized {
                Bounds::new(Point::default(), area)
            } else {
                self.overlay
                    .drag
                    .as_ref()
                    .filter(|drag| drag.panel_id == panel_id)
                    .and_then(|drag| drag.place)
                    .or_else(|| ToolWindowLayout::preferences(panel.panel_key(), cx).floating_place)
                    .unwrap_or_default()
                    .bounds_in(area)
            }
        } else {
            let length = if is_maximized {
                area.along(self.position.axis())
            } else {
                entry
                    .size_state
                    .size
                    .unwrap_or_else(|| panel.default_size(window, cx))
            };
            undocked_bounds(self.position, length, area, docked_below)
        };

        let edge = |name, edges| self.feather_card_edge(panel_id, name, edges, card, cx);
        let none = CardEdges::default();
        let edges = if !is_floating {
            vec![match self.position {
                DockPosition::Left => edge(
                    "card-right",
                    CardEdges {
                        right: true,
                        ..none
                    },
                ),
                DockPosition::Right => edge("card-left", CardEdges { left: true, ..none }),
                DockPosition::Bottom => edge("card-top", CardEdges { top: true, ..none }),
            }]
        } else if is_maximized {
            Vec::new()
        } else {
            [
                ("card-left", true, false, false, false),
                ("card-right", false, true, false, false),
                ("card-top", false, false, true, false),
                ("card-bottom", false, false, false, true),
                ("card-top-left", true, false, true, false),
                ("card-top-right", false, true, true, false),
                ("card-bottom-left", true, false, false, true),
                ("card-bottom-right", false, true, false, true),
            ]
            .into_iter()
            .map(|(name, left, right, top, bottom)| {
                edge(
                    name,
                    CardEdges {
                        left,
                        right,
                        top,
                        bottom,
                    },
                )
            })
            .collect()
        };

        let colors = cx.theme().colors();
        let title = panel
            .icon_tooltip(window, cx)
            .unwrap_or_else(|| panel.persistent_name());
        div()
            .id(("tool-window-card", panel_id))
            .debug_selector(|| format!("card-{}", panel.persistent_name()))
            .role(Role::Complementary)
            .aria_label(title)
            .absolute()
            .left(card.left())
            .top(card.top())
            .w(card.size.width)
            .h(card.size.height)
            .occlude()
            .capture_any_mouse_down(
                cx.listener(move |dock, _, _, cx| dock.feather_make_active(panel_id, cx)),
            )
            .bg(colors.panel_background)
            .border_color(colors.border)
            .shadow_lg()
            .map(|this| {
                if is_floating {
                    // The inset keeps the square corners of the panel inside the round ones.
                    this.border_1().rounded_md().p(px(2.))
                } else {
                    match self.position {
                        DockPosition::Left => this.border_r_1(),
                        DockPosition::Right => this.border_l_1(),
                        DockPosition::Bottom => this.border_t_1(),
                    }
                }
            })
            .when(!is_floating, |this| {
                this.on_mouse_down_out(cx.listener(
                    move |dock, event: &MouseDownEvent, window, cx| {
                        dock.feather_click_beside_card(panel_id, card, event.position, window, cx)
                    },
                ))
            })
            // Under the header of the panel: a field in it keeps the mouse for itself, a button
            // still gets its click, and all that is free moves the card.
            .when(is_floating && !is_maximized, |this| {
                this.child(
                    div()
                        .id("tool-window-card-header")
                        .absolute()
                        .top_0()
                        .left_0()
                        .w_full()
                        .h(ToolWindowHeader::height(cx))
                        .on_drag(
                            DraggedCard {
                                panel_id,
                                edges: CardEdges::ALL,
                            },
                            self.feather_drag_listener(card, cx),
                        ),
                )
            })
            .child(
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(super::feather_split::panel_with_backdrop(panel, window)),
            )
            .children(edges)
            .into_any_element()
    }

    /// The windows of this side that lie over the editor. The element has no size of its own, so
    /// it never takes the mouse from the editor.
    fn feather_render_overlay(
        &self,
        area: Size<Pixels>,
        docked_below: Pixels,
        zoomed: Option<EntityId>,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        if !self.is_open {
            return None;
        }
        let mut entries: Vec<_> = self
            .feather_shown_entries()
            .filter(|entry| entry.mode.is_over_editor() && Some(entry.panel.panel_id()) != zoomed)
            .collect();
        if entries.is_empty() {
            return None;
        }
        entries.sort_by_key(|entry| entry.mode == ToolWindowMode::Float);
        let cards: Vec<_> = entries
            .into_iter()
            .map(|entry| self.feather_card(entry, area, docked_below, window, cx))
            .collect();
        Some(
            div()
                .id(match self.position {
                    DockPosition::Left => "left-tool-windows-over-editor",
                    DockPosition::Bottom => "bottom-tool-windows-over-editor",
                    DockPosition::Right => "right-tool-windows-over-editor",
                })
                .key_context(Self::dispatch_context(cx))
                .track_focus(&self.overlay.focus_handle)
                .on_action(cx.listener(Self::feather_toggle_maximized))
                .absolute()
                .top_0()
                .left_0()
                .size_0()
                .on_drag_move(cx.listener(
                    |dock, event: &DragMoveEvent<DraggedCard>, window, cx| {
                        let dragged = event.drag(cx).clone();
                        dock.feather_drag_card(&dragged, event.event.position, window, cx);
                    },
                ))
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|dock, _, _, cx| dock.feather_end_drag(cx)),
                )
                .children(cards)
                .into_any_element(),
        )
    }
}

impl Workspace {
    /// The tool windows over the editor, the one with the focus on top.
    pub(crate) fn render_tool_window_overlays(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let area = self.bounds.size;
        let mut docks = self.all_docks();
        docks.sort_by_key(|dock| dock.read(cx).overlay.had_focus_last);
        let zoomed = self
            .zoomed
            .as_ref()
            .and_then(|view| view.upgrade())
            .map(|view| view.entity_id());
        let docked_below = self
            .bottom_dock
            .read(cx)
            .stored_active_panel_size(window, cx)
            .unwrap_or_default();
        let overlays: Vec<_> = docks
            .into_iter()
            .filter_map(|dock| {
                dock.update(cx, |dock, cx| {
                    dock.feather_render_overlay(area, docked_below, zoomed, window, cx)
                })
            })
            .collect();
        if overlays.is_empty() {
            return Vec::new();
        }

        // The size of the window is only known once it is drawn. After a change, and in the first
        // frame, the cards have to be drawn again.
        let workspace = cx.weak_entity();
        let size_check = canvas(
            move |bounds, window, cx| {
                if bounds.size != area {
                    window.defer(cx, move |_, cx| {
                        workspace.update(cx, |_, cx| cx.notify()).log_err();
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        // The lines between the docks and the editor are deferred, so a card that is not would let
        // them take the mouse through it. What is deferred covers dialogs and messages, though.
        let is_under_a_message = self.modal_layer.read(cx).has_active_modal()
            || self.toast_layer.read(cx).has_toast()
            || !self.notifications.is_empty();
        std::iter::once(size_check.into_any_element())
            .chain(overlays.into_iter().map(|overlay| {
                if is_under_a_message {
                    overlay
                } else {
                    deferred(overlay).into_any_element()
                }
            }))
            .collect()
    }

    /// Gives a tool window the largest size that the window allows, or the one before again.
    pub fn toggle_maximized_tool_window(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dock, panel)) = self.tool_window(panel_id, cx) else {
            return;
        };
        if !dock.read(cx).feather_is_shown(panel_id) {
            return;
        }
        let was_maximized = dock.update(cx, |dock, cx| {
            // The size of a side is that of the window in use there.
            dock.feather_make_active(panel_id, cx);
            dock.feather_end_maximize(panel_id, window, cx)
        });
        if was_maximized {
            return;
        }
        let (position, mut largest, is_docked) = {
            let dock = dock.read(cx);
            let Some(entry) = dock.feather_entry(panel_id) else {
                return;
            };
            (dock.position, entry.size_state, entry.mode.is_docked())
        };
        // A window over the editor is drawn at its largest without a new size.
        if is_docked {
            let opposite = match position {
                DockPosition::Left => Some(&self.right_dock),
                DockPosition::Right => Some(&self.left_dock),
                DockPosition::Bottom => None,
            }
            .and_then(|dock| dock.read(cx).stored_active_panel_size(window, cx))
            .unwrap_or_default();
            let whole = self.bounds.size.along(position.axis());
            let length = (whole - opposite.max(RESIZE_HANDLE_SIZE)).max(RESIZE_HANDLE_SIZE);
            if panel_uses_flexible_width(position, panel.as_ref(), window, cx) {
                largest.flex = self.dock_flex_for_size(position, length, window, cx);
            } else {
                largest.size = Some(length);
            }
        }
        dock.update(cx, |dock, cx| {
            dock.feather_maximize(panel_id, largest, window, cx)
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests;
