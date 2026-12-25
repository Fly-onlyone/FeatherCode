use std::sync::Arc;

use gpui::{
    Anchor, Entity, EntityId, Focusable as _, Stateful, Subscription, WeakEntity, container_query,
};
use settings::{Settings as _, SettingsStore};
use ui::{
    ContextMenu, ContextMenuEntry, CountBadge, Metrics, PopoverMenu, TintColor, Tooltip,
    prelude::*, right_click_menu,
};
use util::ResultExt as _;
use workspace::{
    ToolWindowLayout, Workspace, WorkspaceSettings, add_move_to_submenu, add_view_mode_submenu,
    dock::{Dock, DockPosition, PanelHandle},
};

/// The tool windows in the order in which a JetBrains IDE lists them, until the user drags one.
/// The icon is for a window that has none itself, because it is empty or has no button.
const TOOL_WINDOWS: [(&str, IconName); 17] = [
    ("Notifications Panel", IconName::Bell),
    ("Project Panel", IconName::FileTree),
    ("Agent Sessions Panel", IconName::Thread),
    ("CommitPanel", IconName::GitCommit),
    ("Outline Panel", IconName::ListTree),
    ("Bookmarks Panel", IconName::Bookmark),
    ("Run Window", IconName::PlayOutlined),
    ("DebugPanel", IconName::Debug),
    ("TerminalPanel", IconName::TerminalAlt),
    ("Problems Panel", IconName::Warning),
    ("GitWindow", IconName::GitGraph),
    ("Find Panel", IconName::MagnifyingGlass),
    ("Todo Panel", IconName::ListTodo),
    ("Database Panel", IconName::Server),
    ("Database Results Panel", IconName::Table),
    ("HTTP Client Panel", IconName::ToolWeb),
    ("Hierarchy Panel", IconName::ListTree),
];

/// The line with the name under a button, when the buttons have names.
const NAME_HEIGHT_REMS: f32 = 1.05;

/// The Git panel has no button of its own while the Commit window has one, so it is not offered
/// among the other tool windows either.
const REPLACED_PANEL: &str = "GitPanel";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StripeSide {
    Left,
    Right,
}

/// The bar of tool window buttons at one edge of a workspace. Each has the buttons of its side, in
/// an upper and a lower half, and at its lower end those of one half of the bottom dock.
pub struct ToolWindowStripe {
    side: StripeSide,
    side_dock: Entity<Dock>,
    bottom_dock: Entity<Dock>,
    workspace: WeakEntity<Workspace>,
    /// The height that the buttons had room in when they were last drawn.
    height: Pixels,
    _subscriptions: Vec<Subscription>,
}

struct ToolWindowButton {
    panel: Arc<dyn PanelHandle>,
    icon: IconName,
    title: &'static str,
    is_open: bool,
}

/// The buttons of one stripe, and the tool windows whose button has no room on it.
struct StripeButtons {
    upper: Vec<ToolWindowButton>,
    lower: Vec<ToolWindowButton>,
    bottom: Vec<ToolWindowButton>,
    without_room: Vec<(Entity<Dock>, Arc<dyn PanelHandle>)>,
}

#[derive(Clone)]
struct DraggedToolWindow {
    panel_id: EntityId,
    title: SharedString,
    icon: IconName,
}

impl Render for DraggedToolWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(cx.theme().colors().elevated_surface_background)
            .child(Icon::new(self.icon))
            .child(Label::new(self.title.clone()))
    }
}

impl ToolWindowStripe {
    pub fn new(side: StripeSide, workspace: &Workspace, cx: &mut Context<Self>) -> Self {
        let side_dock = match side {
            StripeSide::Left => workspace.left_dock().clone(),
            StripeSide::Right => workspace.right_dock().clone(),
        };
        let bottom_dock = workspace.bottom_dock().clone();

        let subscriptions = vec![
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            cx.observe_global::<ToolWindowLayout>(|_, cx| cx.notify()),
            cx.observe(&side_dock, |_, _, cx| cx.notify()),
            cx.observe(&bottom_dock, |_, _, cx| cx.notify()),
        ];

        Self {
            side,
            side_dock,
            bottom_dock,
            workspace: workspace.weak_handle(),
            height: Pixels::MAX,
            _subscriptions: subscriptions,
        }
    }

    fn render_button(
        &self,
        dock: &Entity<Dock>,
        button: ToolWindowButton,
        place: (DockPosition, bool),
        (menu_anchor, menu_attach): (Anchor, Anchor),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let metrics = Metrics::get(cx);
        let shows_names = ToolWindowLayout::shows_names(cx);
        let ToolWindowButton {
            panel,
            icon,
            title,
            is_open,
        } = button;
        let panel_id = panel.panel_id();
        let dock_state = dock.read(cx);
        let is_split = is_open && dock_state.feather_beside_panel().is_some();
        let action = if is_open && !is_split {
            dock_state.toggle_action()
        } else {
            panel.toggle_action(window, cx)
        };
        let tooltip: SharedString = if is_split {
            format!("Hide {title}").into()
        } else if is_open {
            format!(
                "Close {} Tool Window",
                position_label(dock_state.position())
            )
            .into()
        } else {
            title.into()
        };
        let count = panel
            .icon_label(window, cx)
            .filter(|_| !is_open)
            .and_then(|label| label.parse::<usize>().ok());
        let name = panel.persistent_name();
        let button = {
            let dock = dock.clone();
            let workspace = self.workspace.clone();
            let menu_workspace = self.workspace.clone();
            let menu_dock = dock.clone();

            right_click_menu(name)
                .menu(move |window, cx| {
                    panel_menu(
                        panel.clone(),
                        menu_dock.clone(),
                        menu_workspace.clone(),
                        window,
                        cx,
                    )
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
                            if is_split {
                                workspace
                                    .update(cx, |workspace, cx| {
                                        workspace.hide_tool_window(panel_id, window, cx)
                                    })
                                    .log_err();
                            } else {
                                toggle_panel(&dock, panel_id, window, cx)
                            }
                        })
                        .when(!is_menu_open, |this| {
                            this.tooltip(move |_window, cx| {
                                Tooltip::for_action(tooltip.clone(), &*action, cx)
                            })
                        });

                    v_flex()
                        .items_center()
                        .child(
                            div()
                                .relative()
                                .child(button)
                                .when_some(count, |this, count| this.child(CountBadge::new(count))),
                        )
                        .when(shows_names, |this| {
                            this.child(
                                Label::new(title)
                                    .size(LabelSize::XSmall)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                        })
                })
        };
        let (position, is_in_lower_half) = place;
        div()
            .id(name)
            .debug_selector(move || format!("stripe-button-{name}"))
            .max_w_full()
            .on_drag(
                DraggedToolWindow {
                    panel_id,
                    title: title.into(),
                    icon,
                },
                |dragged, _, _, cx| cx.new(|_| dragged.clone()),
            )
            .drag_over::<DraggedToolWindow>(|style, _, _, cx| {
                style.bg(cx.theme().colors().drop_target_background)
            })
            .on_drop(
                cx.listener(move |this, dragged: &DraggedToolWindow, window, cx| {
                    this.drop_tool_window(
                        dragged,
                        position,
                        is_in_lower_half,
                        Some(panel_id),
                        window,
                        cx,
                    )
                }),
            )
            .child(button)
            .into_any_element()
    }

    /// The buttons of one half of a dock, which also take a dragged button at their end.
    fn render_group(
        &self,
        id: &'static str,
        dock: &Entity<Dock>,
        buttons: Vec<ToolWindowButton>,
        (position, is_in_lower_half): (DockPosition, bool),
        corners: (Anchor, Anchor),
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let metrics = Metrics::get(cx);
        let buttons: Vec<AnyElement> = buttons
            .into_iter()
            .map(|button| {
                self.render_button(
                    dock,
                    button,
                    (position, is_in_lower_half),
                    corners,
                    window,
                    cx,
                )
            })
            .collect();
        v_flex()
            .id(id)
            .w_full()
            .items_center()
            .gap(metrics.stripe_gap.rems())
            // An empty half has to be there to drop on.
            .when(cx.has_active_drag(), |this| {
                this.min_h(metrics.stripe_button.rems())
            })
            .drag_over::<DraggedToolWindow>(|style, _, _, cx| {
                style.bg(cx.theme().colors().drop_target_background)
            })
            .on_drop(
                cx.listener(move |this, dragged: &DraggedToolWindow, window, cx| {
                    this.drop_tool_window(dragged, position, is_in_lower_half, None, window, cx)
                }),
            )
            .children(buttons)
    }

    /// Puts a button where it was dropped: before another one, or at the end of a half.
    fn drop_tool_window(
        &mut self,
        dragged: &DraggedToolWindow,
        position: DockPosition,
        is_in_lower_half: bool,
        before: Option<EntityId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if before == Some(dragged.panel_id) {
            return;
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let Some(panel) = workspace
            .read(cx)
            .tool_window_dock(dragged.panel_id, cx)
            .and_then(|dock| dock.read(cx).panel_for_id(dragged.panel_id).cloned())
        else {
            return;
        };
        if !panel.position_is_valid(position, cx) {
            return;
        }
        let target = if position == DockPosition::Bottom {
            &self.bottom_dock
        } else {
            &self.side_dock
        };
        let mut others: Vec<(EntityId, &'static str)> =
            dock_buttons(target, is_in_lower_half, window, cx)
                .iter()
                .map(|button| (button.panel.panel_id(), button.panel.panel_key()))
                .filter(|(panel_id, _)| *panel_id != dragged.panel_id)
                .collect();
        let index = before
            .and_then(|before| others.iter().position(|(panel_id, _)| *panel_id == before))
            .unwrap_or(others.len());
        others.insert(index, (dragged.panel_id, panel.panel_key()));
        for (order, (_, panel_key)) in (0..).zip(others) {
            ToolWindowLayout::set(panel_key, cx, |preferences| preferences.order = Some(order));
        }
        workspace.update(cx, |workspace, cx| {
            workspace.move_tool_window(dragged.panel_id, position, is_in_lower_half, window, cx)
        });
    }

    /// The tool windows that have no button on a stripe.
    fn hidden_tool_windows(
        &self,
        window: &Window,
        cx: &App,
    ) -> Vec<(Entity<Dock>, Arc<dyn PanelHandle>)> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Vec::new();
        };
        let workspace = workspace.read(cx);
        [
            workspace.left_dock(),
            workspace.right_dock(),
            workspace.bottom_dock(),
        ]
        .into_iter()
        .flat_map(|dock| {
            let shown_dock = dock.read(cx);
            shown_dock
                .panels()
                .filter(|panel| {
                    !is_shown(shown_dock, panel.panel_id())
                        && !panel.shown_in_tabs(cx)
                        && panel.enabled(cx)
                        && panel.persistent_name() != REPLACED_PANEL
                        && (ToolWindowLayout::preferences(panel.panel_key(), cx)
                            .is_hidden_from_stripe
                            || panel.icon(window, cx).is_none())
                })
                .map(|panel| (dock.clone(), panel.clone()))
                .collect::<Vec<_>>()
        })
        .collect()
    }

    /// The buttons of this stripe in its height. The left one also lists the windows of the
    /// right one that have no room, as only the left one has the More button.
    fn buttons(&self, window: &Window, cx: &App) -> StripeButtons {
        let has_hidden =
            self.side == StripeSide::Left && !self.hidden_tool_windows(window, cx).is_empty();
        let right = self
            .workspace
            .upgrade()
            .filter(|_| self.side == StripeSide::Left)
            .map(|workspace| {
                let workspace = workspace.read(cx);
                stripe_buttons(
                    StripeSide::Right,
                    workspace.right_dock(),
                    workspace.bottom_dock(),
                    self.height,
                    None,
                    window,
                    cx,
                )
                .without_room
            })
            .unwrap_or_default();
        let mut buttons = stripe_buttons(
            self.side,
            &self.side_dock,
            &self.bottom_dock,
            self.height,
            (self.side == StripeSide::Left).then_some(has_hidden || !right.is_empty()),
            window,
            cx,
        );
        buttons.without_room.extend(right);
        buttons
    }

    fn render_more_button(
        &self,
        has_windows_without_room: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if self.side != StripeSide::Left
            || (!has_windows_without_room && self.hidden_tool_windows(window, cx).is_empty())
        {
            return None;
        }
        let metrics = Metrics::get(cx);
        let stripe = cx.entity().downgrade();
        Some(
            PopoverMenu::new("more-tool-windows")
                .trigger_with_tooltip(
                    IconButton::new("more-tool-windows-button", IconName::Ellipsis)
                        .square(metrics.stripe_button, metrics.stripe_icon)
                        .tab_index(0isize)
                        .aria_label("More Tool Windows"),
                    Tooltip::text("More Tool Windows"),
                )
                .anchor(Anchor::TopLeft)
                .attach(Anchor::TopRight)
                .menu(move |window, cx| {
                    let (without_room, hidden) = stripe
                        .update(cx, |stripe, cx| {
                            (
                                stripe.buttons(window, cx).without_room,
                                stripe.hidden_tool_windows(window, cx),
                            )
                        })
                        .log_err()?;
                    Some(ContextMenu::build(
                        window,
                        cx,
                        move |mut menu, window, cx| {
                            // A window that only has no room keeps its place in the layout.
                            let entries = without_room
                                .into_iter()
                                .map(|tool_window| (tool_window, false))
                                .chain(hidden.into_iter().map(|tool_window| (tool_window, true)));
                            for ((dock, panel), is_hidden) in entries {
                                let title = title_of(panel.as_ref(), window, cx);
                                let icon = icon_of(panel.as_ref(), window, cx);
                                menu = menu.item(
                                    ContextMenuEntry::new(title)
                                        .icon(icon)
                                        .icon_position(IconPosition::Start)
                                        .icon_color(Color::Muted)
                                        .handler(move |window, cx| {
                                            if is_hidden {
                                                ToolWindowLayout::set(
                                                    panel.panel_key(),
                                                    cx,
                                                    |preferences| {
                                                        preferences.is_hidden_from_stripe = false
                                                    },
                                                );
                                            }
                                            toggle_panel(&dock, panel.panel_id(), window, cx);
                                        }),
                                );
                            }
                            menu
                        },
                    ))
                }),
        )
    }
}

impl ToolWindowStripe {
    /// The buttons that have room in `height`.
    fn render_buttons(
        &mut self,
        height: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.height = height;
        let buttons = self.buttons(window, cx);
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
        let side_position = match self.side {
            StripeSide::Left => DockPosition::Left,
            StripeSide::Right => DockPosition::Right,
        };
        let upper = self.render_group(
            "stripe-upper",
            &self.side_dock,
            buttons.upper,
            (side_position, false),
            top_corners,
            window,
            cx,
        );
        let lower_is_empty = buttons.lower.is_empty();
        let lower = self.render_group(
            "stripe-lower",
            &self.side_dock,
            buttons.lower,
            (side_position, true),
            top_corners,
            window,
            cx,
        );
        let bottom = self.render_group(
            "stripe-bottom",
            &self.bottom_dock,
            buttons.bottom,
            (DockPosition::Bottom, self.side == StripeSide::Right),
            bottom_corners,
            window,
            cx,
        );
        let more = self.render_more_button(!buttons.without_room.is_empty(), window, cx);

        let metrics = Metrics::get(cx);
        v_flex()
            .size_full()
            .py(metrics.stripe_gap.halved().rems())
            .items_center()
            .justify_between()
            .child(
                v_flex()
                    .w_full()
                    .items_center()
                    .gap(metrics.stripe_gap.rems())
                    .child(upper)
                    // The line between the two halves of a side.
                    .when(!lower_is_empty || cx.has_active_drag(), |this| {
                        this.child(div().w_1_2().h_px().bg(cx.theme().colors().border))
                    })
                    .child(lower)
                    .children(more),
            )
            .child(bottom)
    }
}

impl Render for ToolWindowStripe {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !WorkspaceSettings::get_global(cx).tool_window_stripes {
            return div();
        }
        let metrics = Metrics::get(cx);
        let width = if ToolWindowLayout::shows_names(cx) {
            metrics.stripe_width.doubled()
        } else {
            metrics.stripe_width
        };
        let stripe = cx.entity();
        v_flex()
            .flex_none()
            .w(width.rems())
            .overflow_hidden()
            .bg(cx.theme().colors().status_bar_background)
            .border_color(cx.theme().colors().border)
            .map(|this| match self.side {
                StripeSide::Left => this.border_r_1(),
                StripeSide::Right => this.border_l_1(),
            })
            // Which buttons have room is known once the window is laid out.
            .child(
                container_query(move |size, window, cx| {
                    stripe.update(cx, |stripe, cx| {
                        stripe.render_buttons(size.height, window, cx)
                    })
                })
                .flex_1()
                .min_h_0(),
            )
    }
}

fn default_rank(name: &str) -> usize {
    TOOL_WINDOWS
        .iter()
        .position(|(listed, _)| *listed == name)
        .unwrap_or(TOOL_WINDOWS.len())
}

fn icon_of(panel: &dyn PanelHandle, window: &Window, cx: &App) -> IconName {
    panel.icon(window, cx).unwrap_or_else(|| {
        TOOL_WINDOWS
            .iter()
            .find(|(listed, _)| *listed == panel.persistent_name())
            .map_or(IconName::Blocks, |(_, icon)| *icon)
    })
}

fn dock_buttons(
    dock: &Entity<Dock>,
    is_in_lower_half: bool,
    window: &Window,
    cx: &App,
) -> Vec<ToolWindowButton> {
    if !WorkspaceSettings::get_global(cx).tool_window_stripes {
        return Vec::new();
    }

    let dock = dock.read(cx);
    let mut buttons: Vec<_> = dock
        .panels()
        .filter(|panel| !panel.shown_in_tabs(cx))
        .filter_map(|panel| {
            // An open window always has a button, so that a click can close it.
            let is_open = is_shown(dock, panel.panel_id());
            let preferences = ToolWindowLayout::preferences(panel.panel_key(), cx);
            if (preferences.is_hidden_from_stripe && !is_open)
                || preferences.is_in_lower_half != is_in_lower_half
            {
                return None;
            }
            let icon = if is_open {
                icon_of(panel.as_ref(), window, cx)
            } else {
                panel.icon(window, cx)?
            };
            let title = panel
                .icon_tooltip(window, cx)
                .or_else(|| is_open.then(|| panel.persistent_name()));
            let Some(title) = title else {
                log::error!(
                    "can't render a tool window button without an icon tooltip: {}",
                    panel.persistent_name()
                );
                return None;
            };
            let button = ToolWindowButton {
                panel: panel.clone(),
                icon,
                title,
                is_open,
            };
            // A button that was dragged keeps its place, and the others follow in the usual order.
            let place = match preferences.order {
                Some(order) => (0, order as usize),
                None => (1, default_rank(panel.persistent_name())),
            };
            Some((place, button))
        })
        .collect();
    buttons.sort_by_key(|(place, _)| *place);
    buttons.into_iter().map(|(_, button)| button).collect()
}

/// Shares the buttons of the stripe of `side` out over its `height`. An open window keeps its
/// button, so that a click can close it. The others give way from the end of the longer of the
/// two groups, the one at the top and the one at the bottom.
///
/// `more_button` is `None` for a stripe without one, and says otherwise whether it is there
/// also when every button has room.
fn stripe_buttons(
    side: StripeSide,
    side_dock: &Entity<Dock>,
    bottom_dock: &Entity<Dock>,
    height: Pixels,
    more_button: Option<bool>,
    window: &Window,
    cx: &App,
) -> StripeButtons {
    let mut buttons = StripeButtons {
        upper: dock_buttons(side_dock, false, window, cx),
        lower: dock_buttons(side_dock, true, window, cx),
        bottom: dock_buttons(bottom_dock, side == StripeSide::Right, window, cx),
        without_room: Vec::new(),
    };

    let metrics = Metrics::get(cx);
    let rem_size = window.rem_size();
    let gap = metrics.stripe_gap.rems().to_pixels(rem_size);
    let mut button_height = metrics.stripe_button.rems().to_pixels(rem_size);
    if ToolWindowLayout::shows_names(cx) {
        button_height += rem_size * NAME_HEIGHT_REMS;
    }
    // The line between the two halves of a side.
    let separator = if buttons.lower.is_empty() {
        Pixels::ZERO
    } else {
        gap + px(1.)
    };
    // Half a gap lies over the first and under the last button.
    let room = ((height - separator) / (button_height + gap))
        .floor()
        .max(0.) as usize;

    let count = buttons.upper.len() + buttons.lower.len() + buttons.bottom.len();
    if count + usize::from(more_button == Some(true)) <= room {
        return buttons;
    }
    let kept = room.saturating_sub(usize::from(more_button.is_some()));
    for _ in kept..count {
        let top_count = buttons.upper.len() + buttons.lower.len();
        let is_bottom_longer = buttons.bottom.len() >= top_count;
        let removed = [is_bottom_longer, !is_bottom_longer]
            .into_iter()
            .find_map(|from_bottom| {
                let (dock, groups) = if from_bottom {
                    (bottom_dock, vec![&mut buttons.bottom])
                } else {
                    (side_dock, vec![&mut buttons.lower, &mut buttons.upper])
                };
                groups.into_iter().find_map(|group| {
                    let index = group.iter().rposition(|button| !button.is_open)?;
                    Some((dock.clone(), group.remove(index).panel))
                })
            });
        let Some(removed) = removed else {
            break;
        };
        buttons.without_room.push(removed);
    }
    // In the order of the stripe.
    buttons.without_room.reverse();
    buttons
}

fn is_shown(dock: &Dock, panel_id: EntityId) -> bool {
    dock.feather_is_shown(panel_id)
}

fn title_of(panel: &dyn PanelHandle, window: &Window, cx: &App) -> SharedString {
    panel
        .icon_tooltip(window, cx)
        .unwrap_or_else(|| panel.persistent_name().trim_end_matches("Panel").trim_end())
        .into()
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
        let action = if is_shown(dock, panel_id) {
            dock.toggle_action()
        } else {
            panel.toggle_action(window, cx)
        };
        (focus_handle, action)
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
    let panel_id = panel.panel_id();
    let panel_key = panel.panel_key();
    let supports_flexible = panel.supports_flexible_size(cx);
    let currently_flexible = panel.has_flexible_size(window, cx);

    ContextMenu::build(window, cx, move |menu, window, cx| {
        let hide_workspace = workspace.clone();
        let menu = menu.entry("Hide", None, move |window, cx| {
            ToolWindowLayout::set(panel_key, cx, |preferences| {
                preferences.is_hidden_from_stripe = true
            });
            hide_workspace
                .update(cx, |workspace, cx| {
                    workspace.hide_tool_window(panel_id, window, cx)
                })
                .log_err();
        });
        let menu = add_move_to_submenu(menu, panel_id, window, cx);
        let menu = menu.toggleable_entry(
            "Show Tool Window Names",
            ToolWindowLayout::shows_names(cx),
            IconPosition::Start,
            None,
            |_, cx| ToolWindowLayout::toggle_names(cx),
        );
        let mut menu = add_view_mode_submenu(menu.separator(), panel_id, window, cx);
        if supports_flexible {
            menu = menu.separator();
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
        menu
    })
}

#[cfg(test)]
mod tests;
