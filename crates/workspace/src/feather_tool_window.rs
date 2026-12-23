//! What the tool windows of a JetBrains IDE have beyond docking: Options and Hide in every header,
//! view modes, and a place on the stripes that the user chooses.

use std::sync::Arc;

use collections::HashMap;
use db::kvp::KeyValueStore;
use gpui::{
    Anchor, AnyView, App, Context, Entity, EntityId, FocusHandle, Focusable as _, Global, Task,
    Window,
};
use serde::{Deserialize, Serialize};
use ui::{ContextMenu, Metrics, PopoverMenu, ToolWindowHeader, Tooltip, prelude::*};
use util::ResultExt as _;

use crate::{
    Workspace,
    dock::{Dock, DockPosition, PanelHandle},
};

const LAYOUT_KEY: &str = "feather_tool_windows";

/// Where a tool window can be, in the words and the order of JetBrains IDEs. The last value says
/// whether it is the lower half of a side, or the right half of the bottom.
pub const TOOL_WINDOW_PLACES: [(&str, DockPosition, bool); 6] = [
    ("Left Top", DockPosition::Left, false),
    ("Left Bottom", DockPosition::Left, true),
    ("Right Top", DockPosition::Right, false),
    ("Right Bottom", DockPosition::Right, true),
    ("Bottom Left", DockPosition::Bottom, false),
    ("Bottom Right", DockPosition::Bottom, true),
];

/// What the user chose for one tool window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolWindowPreferences {
    pub is_in_lower_half: bool,
    pub is_hidden_from_stripe: bool,
    /// An unpinned tool window hides when the focus moves to another part of the window.
    pub is_unpinned: bool,
    /// The place among the buttons of its stripe.
    pub order: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ToolWindowLayout {
    windows: HashMap<String, ToolWindowPreferences>,
    shows_names: bool,
    split_ratios: HashMap<String, f32>,
}

impl Global for ToolWindowLayout {}

impl ToolWindowLayout {
    pub(crate) fn load(cx: &mut App) {
        let layout = KeyValueStore::global(cx)
            .read_kvp(LAYOUT_KEY)
            .log_err()
            .flatten()
            .and_then(|json| serde_json::from_str::<Self>(&json).log_err());
        cx.set_global(layout.unwrap_or_default());
    }

    pub fn preferences(panel_key: &str, cx: &App) -> ToolWindowPreferences {
        cx.try_global::<Self>()
            .and_then(|layout| layout.windows.get(panel_key).copied())
            .unwrap_or_default()
    }

    pub fn set(panel_key: &str, cx: &mut App, change: impl FnOnce(&mut ToolWindowPreferences)) {
        Self::update(cx, |layout| {
            change(layout.windows.entry(panel_key.to_string()).or_default())
        });
    }

    pub fn shows_names(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|layout| layout.shows_names)
    }

    pub fn toggle_names(cx: &mut App) {
        Self::update(cx, |layout| layout.shows_names = !layout.shows_names);
    }

    /// The share of the upper half, or of the left one at the bottom.
    pub(crate) fn split_ratio(position: DockPosition, cx: &App) -> f32 {
        cx.try_global::<Self>()
            .and_then(|layout| layout.split_ratios.get(position_name(position)).copied())
            .unwrap_or(0.5)
    }

    pub(crate) fn set_split_ratio(position: DockPosition, ratio: f32, cx: &mut App) {
        Self::update(cx, |layout| {
            layout
                .split_ratios
                .insert(position_name(position).to_string(), ratio);
        });
    }

    fn update(cx: &mut App, change: impl FnOnce(&mut Self)) {
        let layout = cx.default_global::<Self>();
        change(layout);
        let Some(json) = serde_json::to_string(layout).log_err() else {
            return;
        };
        write_in_order(LAYOUT_KEY.to_string(), json, cx);
    }
}

#[derive(Default)]
struct LastWrite(Option<Task<()>>);

impl Global for LastWrite {}

/// Writes one of the choices of the user after the ones before it. Writes that run side by side
/// can finish in any order, and then an older choice stays.
pub(crate) fn write_in_order(key: String, value: String, cx: &mut App) {
    let store = KeyValueStore::global(cx);
    let previous = cx.default_global::<LastWrite>().0.take();
    let write = cx.background_spawn(async move {
        if let Some(previous) = previous {
            previous.await;
        }
        store.write_kvp(key, value).await.log_err();
    });
    cx.default_global::<LastWrite>().0 = Some(write);
}

pub(crate) fn position_name(position: DockPosition) -> &'static str {
    match position {
        DockPosition::Left => "left",
        DockPosition::Bottom => "bottom",
        DockPosition::Right => "right",
    }
}

impl Workspace {
    pub fn tool_window_dock(&self, panel_id: EntityId, cx: &App) -> Option<Entity<Dock>> {
        self.all_docks()
            .into_iter()
            .find(|dock| dock.read(cx).panel_for_id(panel_id).is_some())
            .cloned()
    }

    fn tool_window(
        &self,
        panel_id: EntityId,
        cx: &App,
    ) -> Option<(Entity<Dock>, Arc<dyn PanelHandle>)> {
        let dock = self.tool_window_dock(panel_id, cx)?;
        let panel = dock.read(cx).panel_for_id(panel_id)?.clone();
        Some((dock, panel))
    }

    /// Hides one tool window. The other one of a split side stays.
    pub fn hide_tool_window(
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
        let had_focus = panel.panel_focus_handle(cx).contains_focused(window, cx);
        self.save_open_dock_positions(cx);
        dock.update(cx, |dock, cx| dock.feather_hide(panel_id, window, cx));
        if had_focus {
            let focus_handle = self.fallback_focus_handle(window, cx);
            window.focus(&focus_handle, cx);
        }
        self.serialize_workspace(window, cx);
    }

    pub fn move_tool_window(
        &mut self,
        panel_id: EntityId,
        position: DockPosition,
        is_in_lower_half: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dock, panel)) = self.tool_window(panel_id, cx) else {
            return;
        };
        if !panel.position_is_valid(position, cx) {
            return;
        }
        ToolWindowLayout::set(panel.panel_key(), cx, |preferences| {
            preferences.is_in_lower_half = is_in_lower_half
        });
        if dock.read(cx).position() == position {
            dock.update(cx, |dock, cx| {
                // The window that was moved is the one that stays on the screen.
                dock.feather_make_active(panel_id, cx);
                dock.feather_halves_changed(window, cx);
            });
        } else {
            panel.set_position(position, window, cx);
        }
        cx.notify();
    }

    /// Makes a side wider or narrower, or the bottom higher or lower.
    fn stretch_tool_window(
        &mut self,
        panel_id: EntityId,
        grows: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(dock) = self.tool_window_dock(panel_id, cx) else {
            return;
        };
        let step = if grows { px(40.) } else { px(-40.) };
        let dock = dock.read(cx);
        let Some(size) = self.dock_size(dock, window, cx) else {
            return;
        };
        let position = dock.position();
        self.resize_dock(position, size + step, window, cx);
        self.serialize_workspace(window, cx);
    }

    /// Hides an unpinned tool window after the focus has moved to another part of the window. A
    /// menu or a dialog only borrows the focus, so those do not count.
    pub(crate) fn hide_unpinned_tool_window(
        &mut self,
        panel_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dock, panel)) = self.tool_window(panel_id, cx) else {
            return;
        };
        if !dock.read(cx).feather_is_shown(panel_id)
            || !ToolWindowLayout::preferences(panel.panel_key(), cx).is_unpinned
            || panel.panel_focus_handle(cx).contains_focused(window, cx)
        {
            return;
        }
        let is_in_the_editor = self
            .panes()
            .iter()
            .any(|pane| pane.focus_handle(cx).contains_focused(window, cx));
        let is_in_another_window = self.all_docks().into_iter().any(|dock| {
            let dock = dock.read(cx);
            dock.panels().any(|other| {
                other.panel_id() != panel_id
                    && dock.feather_is_shown(other.panel_id())
                    && other.panel_focus_handle(cx).contains_focused(window, cx)
            })
        });
        if is_in_the_editor || is_in_another_window {
            self.hide_tool_window(panel_id, window, cx);
        }
    }

    /// The focus can reach the editor from a menu or a dialog, long after it left the tool
    /// window.
    pub(crate) fn hide_unpinned_tool_windows(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown: Vec<EntityId> = self
            .all_docks()
            .into_iter()
            .flat_map(|dock| {
                let dock = dock.read(cx);
                dock.panels()
                    .map(|panel| panel.panel_id())
                    .filter(|panel_id| dock.feather_is_shown(*panel_id))
                    .collect::<Vec<_>>()
            })
            .collect();
        for panel_id in shown {
            self.hide_unpinned_tool_window(panel_id, window, cx);
        }
    }

    /// Feather's welcome screen takes the place of everything below the title bar while no project
    /// and no tab is open.
    pub fn set_welcome_screen(
        &mut self,
        screen: AnyView,
        focus_handle: FocusHandle,
        cx: &mut Context<Self>,
    ) {
        self.feather_welcome = Some((screen, focus_handle));
        cx.notify();
    }

    pub fn welcome_screen(&self) -> Option<AnyView> {
        self.feather_welcome
            .as_ref()
            .map(|(screen, _)| screen.clone())
    }

    pub fn shows_welcome_screen(&self, cx: &App) -> bool {
        let project = self.project.read(cx);
        self.feather_welcome.is_some()
            && project.is_local()
            && project.visible_worktrees(cx).next().is_none()
            && self.panes.iter().all(|pane| pane.read(cx).items_len() == 0)
            // A tool window that the user opened brings the workspace back.
            && !self.all_docks().iter().any(|dock| dock.read(cx).is_open())
    }

    pub(crate) fn render_welcome_screen(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.shows_welcome_screen(cx) {
            return None;
        }
        let (screen, focus_handle) = self.feather_welcome.clone()?;
        // The editor is not drawn, so the keys would go nowhere while it has the focus.
        if window.focused(cx).is_none()
            || self
                .active_pane
                .focus_handle(cx)
                .contains_focused(window, cx)
        {
            window.defer(cx, move |window, cx| window.focus(&focus_handle, cx));
        }
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let colors = cx.theme().colors();
        let (background, text) = (colors.background, colors.text);
        Some(
            v_flex()
                .size_full()
                .overflow_hidden()
                .font(ui_font)
                .text_color(text)
                .bg(background)
                .when_some(self.titlebar_item.clone(), |this, item| {
                    this.child(div().w_full().flex_none().child(item))
                })
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .child(screen)
                        .children(self.render_notifications(window, cx)),
                )
                .child(self.toast_layer.clone())
                .into_any_element(),
        )
    }
}

fn update_workspace(
    window: &mut Window,
    cx: &mut App,
    update: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    if let Some(workspace) = Workspace::for_window(window, cx) {
        workspace.update(cx, |workspace, cx| update(workspace, window, cx));
    }
}

fn find_tool_window(
    panel_id: EntityId,
    window: &Window,
    cx: &App,
) -> Option<(Entity<Dock>, Arc<dyn PanelHandle>)> {
    Workspace::for_window(window, cx)?
        .read(cx)
        .tool_window(panel_id, cx)
}

/// The submenu that docks a tool window pinned or unpinned.
pub fn add_view_mode_submenu(
    menu: ContextMenu,
    panel_id: EntityId,
    window: &Window,
    cx: &App,
) -> ContextMenu {
    let Some((_, panel)) = find_tool_window(panel_id, window, cx) else {
        return menu;
    };
    let panel_key = panel.panel_key();
    menu.submenu("View Mode", move |mut menu, _, cx| {
        let is_unpinned = ToolWindowLayout::preferences(panel_key, cx).is_unpinned;
        for (label, unpinned) in [("Dock Pinned", false), ("Dock Unpinned", true)] {
            menu = menu.toggleable_entry(
                label,
                is_unpinned == unpinned,
                IconPosition::Start,
                None,
                move |_, cx| {
                    ToolWindowLayout::set(panel_key, cx, |preferences| {
                        preferences.is_unpinned = unpinned
                    })
                },
            );
        }
        menu
    })
}

/// The submenu with the places that a tool window supports.
pub fn add_move_to_submenu(
    menu: ContextMenu,
    panel_id: EntityId,
    window: &Window,
    cx: &App,
) -> ContextMenu {
    let Some((dock, panel)) = find_tool_window(panel_id, window, cx) else {
        return menu;
    };
    let dock = dock.downgrade();
    menu.submenu("Move to", move |mut menu, _, cx| {
        let Some(current) = dock.upgrade().map(|dock| dock.read(cx).position()) else {
            return menu;
        };
        let is_in_lower_half =
            ToolWindowLayout::preferences(panel.panel_key(), cx).is_in_lower_half;
        for (label, position, lower) in TOOL_WINDOW_PLACES {
            if !panel.position_is_valid(position, cx) {
                continue;
            }
            menu = menu.toggleable_entry(
                label,
                position == current && lower == is_in_lower_half,
                IconPosition::Start,
                None,
                move |window, cx| {
                    update_workspace(window, cx, |workspace, window, cx| {
                        workspace.move_tool_window(panel_id, position, lower, window, cx)
                    })
                },
            );
        }
        menu
    })
}

fn add_resize_submenu(
    menu: ContextMenu,
    panel_id: EntityId,
    window: &Window,
    cx: &App,
) -> ContextMenu {
    let Some((dock, _)) = find_tool_window(panel_id, window, cx) else {
        return menu;
    };
    // The label and whether that direction makes the tool window larger.
    let entries = match dock.read(cx).position() {
        DockPosition::Left => [("Stretch to Left", false), ("Stretch to Right", true)],
        DockPosition::Right => [("Stretch to Left", true), ("Stretch to Right", false)],
        DockPosition::Bottom => [("Stretch to Top", true), ("Stretch to Bottom", false)],
    };
    menu.submenu("Resize", move |mut menu, _, _| {
        for (label, grows) in entries {
            menu = menu.entry(label, None, move |window, cx| {
                update_workspace(window, cx, |workspace, window, cx| {
                    workspace.stretch_tool_window(panel_id, grows, window, cx)
                })
            });
        }
        menu
    })
}

/// The entries that the Options menu of every tool window ends with.
pub fn add_tool_window_entries(
    menu: ContextMenu,
    panel_id: EntityId,
    window: &Window,
    cx: &App,
) -> ContextMenu {
    let menu = add_view_mode_submenu(menu, panel_id, window, cx);
    let menu = add_move_to_submenu(menu, panel_id, window, cx);
    add_resize_submenu(menu, panel_id, window, cx).entry("Hide", None, move |window, cx| {
        update_workspace(window, cx, |workspace, window, cx| {
            workspace.hide_tool_window(panel_id, window, cx)
        })
    })
}

/// The Hide button of a tool window header.
pub fn hide_tool_window_button(panel_id: EntityId) -> IconButton {
    ToolWindowHeader::button("tool-window-hide", IconName::Dash)
        .aria_label("Hide")
        .tab_index(0isize)
        .tooltip(Tooltip::text("Hide"))
        .on_click(move |_, window, cx| {
            update_workspace(window, cx, |workspace, window, cx| {
                workspace.hide_tool_window(panel_id, window, cx)
            })
        })
}

/// Options and Hide, at the end of the header of a tool window that has no menu of its own.
pub fn tool_window_actions(panel_id: EntityId, cx: &App) -> impl IntoElement + use<> {
    h_flex()
        .flex_none()
        .gap(Metrics::get(cx).action_gap.rems())
        .child(
            PopoverMenu::new(("tool-window-options", panel_id))
                .trigger_with_tooltip(
                    ToolWindowHeader::button("tool-window-options-button", IconName::Ellipsis)
                        .aria_label("Options")
                        .tab_index(0isize),
                    Tooltip::text("Options"),
                )
                .anchor(Anchor::TopRight)
                .menu(move |window, cx| {
                    Some(ContextMenu::build(window, cx, move |menu, window, cx| {
                        add_tool_window_entries(menu, panel_id, window, cx)
                    }))
                }),
        )
        .child(hide_tool_window_button(panel_id))
}

#[cfg(test)]
mod tests;
