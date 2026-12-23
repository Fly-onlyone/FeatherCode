use std::sync::Arc;

use gpui::{Anchor, Entity, EntityId, Focusable as _, Subscription, WeakEntity};
use settings::{Settings as _, SettingsStore};
use ui::{ContextMenu, CountBadge, Metrics, TintColor, Tooltip, prelude::*, right_click_menu};
use workspace::{
    Workspace, WorkspaceSettings,
    dock::{Dock, DockPosition, PanelHandle},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripeSide {
    Left,
    Right,
}

/// The bar of tool window buttons at one edge of a workspace. The left one also holds the
/// buttons of the bottom dock, at its lower end.
pub struct ToolWindowStripe {
    side: StripeSide,
    top_dock: Entity<Dock>,
    bottom_dock: Option<Entity<Dock>>,
    workspace: WeakEntity<Workspace>,
    _subscriptions: Vec<Subscription>,
}

struct ToolWindowButton {
    panel: Arc<dyn PanelHandle>,
    icon: IconName,
    title: &'static str,
    is_open: bool,
}

impl ToolWindowStripe {
    pub fn new(side: StripeSide, workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let (top_dock, bottom_dock) = match side {
            StripeSide::Left => (
                workspace.left_dock().clone(),
                Some(workspace.bottom_dock().clone()),
            ),
            StripeSide::Right => (workspace.right_dock().clone(), None),
        };

        let mut subscriptions = vec![cx.observe_global::<SettingsStore>(|_, cx| cx.notify())];
        for dock in std::iter::once(&top_dock).chain(&bottom_dock) {
            subscriptions.push(cx.observe(dock, |_, _, cx| cx.notify()));
        }

        Self {
            side,
            top_dock,
            bottom_dock,
            workspace: workspace.weak_handle(),
            _subscriptions: subscriptions,
        }
    }

    fn render_buttons(
        &self,
        dock: &Entity<Dock>,
        (menu_anchor, menu_attach): (Anchor, Anchor),
        window: &Window,
        cx: &App,
    ) -> Div {
        let metrics = Metrics::get(cx);
        v_flex()
            .items_center()
            .gap(metrics.stripe_gap.rems())
            .children(dock_buttons(dock, window, cx).into_iter().map(|button| {
                let ToolWindowButton {
                    panel,
                    icon,
                    title,
                    is_open,
                } = button;
                let dock_state = dock.read(cx);
                let action = click_action(dock_state, panel.as_ref(), window, cx);
                let tooltip: SharedString = if is_open {
                    format!("Close {} Dock", position_label(dock_state.position())).into()
                } else {
                    title.into()
                };
                let count = panel
                    .icon_label(window, cx)
                    .filter(|_| !is_open)
                    .and_then(|label| label.parse::<usize>().ok());
                let name = panel.persistent_name();
                let panel_id = panel.panel_id();
                let dock = dock.clone();
                let workspace = self.workspace.clone();

                right_click_menu(name)
                    .menu({
                        let dock = dock.clone();
                        move |window, cx| {
                            panel_menu(panel.clone(), dock.clone(), workspace.clone(), window, cx)
                        }
                    })
                    .anchor(menu_anchor)
                    .attach(menu_attach)
                    .trigger(move |is_menu_open, _window, _cx| {
                        // The open state is part of the ID so that a cached tooltip is
                        // dropped when the panel is toggled from the keyboard.
                        let button = IconButton::new((name, is_open as u64), icon)
                            .square(metrics.stripe_button, metrics.stripe_icon)
                            .toggle_state(is_open)
                            // A tonal fill marks the open tool window.
                            .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                            .tab_index(0isize)
                            .aria_label(title)
                            .on_click(move |_, window, cx| {
                                toggle_panel(&dock, panel_id, window, cx)
                            })
                            .when(!is_menu_open, |this| {
                                this.tooltip(move |_window, cx| {
                                    Tooltip::for_action(tooltip.clone(), &*action, cx)
                                })
                            });

                        div()
                            .relative()
                            .child(button)
                            .when_some(count, |this, count| this.child(CountBadge::new(count)))
                    })
            }))
    }
}

impl Render for ToolWindowStripe {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !WorkspaceSettings::get_global(cx).tool_window_stripes {
            return div();
        }

        let (top_corners, bottom_corners) = match self.side {
            StripeSide::Left => (
                (Anchor::TopLeft, Anchor::TopRight),
                (Anchor::BottomLeft, Anchor::BottomRight),
            ),
            StripeSide::Right => (
                (Anchor::TopRight, Anchor::TopLeft),
                (Anchor::BottomRight, Anchor::BottomLeft),
            ),
        };
        let top = self.render_buttons(&self.top_dock, top_corners, window, cx);
        let bottom = self
            .bottom_dock
            .as_ref()
            .map(|dock| self.render_buttons(dock, bottom_corners, window, cx));

        let metrics = Metrics::get(cx);
        v_flex()
            .flex_none()
            .w(metrics.stripe_width.rems())
            .py(metrics.stripe_gap.halved().rems())
            .items_center()
            .justify_between()
            .overflow_hidden()
            .bg(cx.theme().colors().status_bar_background)
            .border_color(cx.theme().colors().border)
            .map(|this| match self.side {
                StripeSide::Left => this.border_r_1(),
                StripeSide::Right => this.border_l_1(),
            })
            .child(top)
            .children(bottom)
    }
}

fn dock_buttons(dock: &Entity<Dock>, window: &Window, cx: &App) -> Vec<ToolWindowButton> {
    if !WorkspaceSettings::get_global(cx).tool_window_stripes {
        return Vec::new();
    }

    let dock = dock.read(cx);
    dock.panels()
        .filter(|panel| !panel.shown_in_tabs(cx))
        .filter_map(|panel| {
            let icon = panel.icon(window, cx)?;
            let Some(title) = panel.icon_tooltip(window, cx) else {
                log::error!(
                    "can't render a tool window button without an icon tooltip: {}",
                    panel.persistent_name()
                );
                return None;
            };
            Some(ToolWindowButton {
                panel: panel.clone(),
                icon,
                title,
                is_open: is_shown(dock, panel.panel_id()),
            })
        })
        .collect()
}

fn is_shown(dock: &Dock, panel_id: EntityId) -> bool {
    dock.is_open()
        && dock
            .active_panel()
            .is_some_and(|active_panel| active_panel.panel_id() == panel_id)
}

fn click_action(
    dock: &Dock,
    panel: &dyn PanelHandle,
    window: &Window,
    cx: &App,
) -> Box<dyn gpui::Action> {
    if is_shown(dock, panel.panel_id()) {
        dock.toggle_action()
    } else {
        panel.toggle_action(window, cx)
    }
}

/// Does what a click on the panel's status bar button does.
fn toggle_panel(dock: &Entity<Dock>, panel_id: EntityId, window: &mut Window, cx: &mut App) {
    let (focus_handle, action) = {
        let dock = dock.read(cx);
        let Some(panel) = dock.panel_for_id(panel_id) else {
            return;
        };
        // A zoomed panel isn't rendered inside its dock, so the dock's own handle would be
        // outside the frame and the action dropped.
        let focus_handle = dock
            .zoomed_panel(window, cx)
            .map(|zoomed_panel| zoomed_panel.panel_focus_handle(cx))
            .unwrap_or_else(|| dock.focus_handle(cx));
        (focus_handle, click_action(dock, panel.as_ref(), window, cx))
    };
    window.focus(&focus_handle, cx);
    window.dispatch_action(action, cx);
}

fn position_label(position: DockPosition) -> &'static str {
    match position {
        DockPosition::Left => "Left",
        DockPosition::Bottom => "Bottom",
        DockPosition::Right => "Right",
    }
}

fn panel_menu(
    panel: Arc<dyn PanelHandle>,
    dock: Entity<Dock>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let current_position = dock.read(cx).position();
    let supports_flexible = panel.supports_flexible_size(cx);
    let currently_flexible = panel.has_flexible_size(window, cx);
    let hide_button_setting = panel.hide_button_setting(cx);

    ContextMenu::build(window, cx, move |mut menu, _window, cx| {
        let mut has_position_entries = false;
        for position in [
            DockPosition::Left,
            DockPosition::Right,
            DockPosition::Bottom,
        ] {
            if panel.position_is_valid(position, cx) {
                let is_current = position == current_position;
                let panel = panel.clone();
                menu = menu.toggleable_entry(
                    format!("Dock {}", position_label(position)),
                    is_current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        if !is_current {
                            panel.set_position(position, window, cx);
                        }
                    },
                );
                has_position_entries = true;
            }
        }
        if supports_flexible {
            if has_position_entries {
                menu = menu.separator();
            }
            for (label, flexible) in [("Flex Width", true), ("Fixed Width", false)] {
                let panel = panel.clone();
                let dock = dock.clone();
                let workspace = workspace.clone();
                menu = menu.toggleable_entry(
                    label,
                    currently_flexible == flexible,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        if currently_flexible == flexible {
                            return;
                        }
                        if let Some(workspace) = workspace.upgrade() {
                            workspace.update(cx, |workspace, cx| {
                                workspace.toggle_dock_panel_flexible_size(
                                    &dock,
                                    panel.as_ref(),
                                    window,
                                    cx,
                                );
                            });
                        }
                    },
                );
            }
        }
        if let Some(hide_button_setting) = hide_button_setting {
            menu = workspace::add_hide_button_entry(menu.separator(), hide_button_setting);
        }
        menu
    })
}

#[cfg(test)]
mod tests;
