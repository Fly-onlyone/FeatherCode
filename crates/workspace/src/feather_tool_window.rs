//! What the tool windows of a JetBrains IDE have beyond docking: Options and Hide in every header,
//! view modes, and a place on the stripes that the user chooses.

use std::sync::Arc;

use collections::HashMap;
use db::kvp::KeyValueStore;
use gpui::{
    Along as _, Anchor, AnyView, App, Bounds, Context, Entity, EntityId, FocusHandle,
    Focusable as _, Global, Pixels, Size, Task, Window, WindowBounds, actions, point, size,
};
use serde::{Deserialize, Serialize};
use ui::{
    BASE_REM_SIZE_IN_PX, ContextMenu, ContextMenuEntry, DocumentationSide, Metrics, PopoverMenu,
    ToolWindowHeader, Tooltip, prelude::*,
};
use util::ResultExt as _;

use crate::{
    Workspace,
    dock::{Dock, DockPosition, PanelHandle},
    feather_side_windows,
};

/// The width in rems that the headers of the tool windows at the sides need.
const HEADER_WIDTH_REMS: f32 = 17.;
const LEAST_EDITOR_WIDTH_REMS: f32 = 10.;
/// Both stripes.
const STRIPES_WIDTH_REMS: f32 = 4.625;

/// The least width that a tool window at a side with the saved width `size` is drawn with. A
/// width is in pixels and stays, while the texts of its header grow with the zoom. `None` at
/// the usual font size.
pub(crate) fn least_side_width(
    size: Pixels,
    open_side_windows: usize,
    window: &Window,
) -> Option<Pixels> {
    let rem_size = window.rem_size();
    let scale = rem_size / px(BASE_REM_SIZE_IN_PX);
    if scale <= 1. {
        return None;
    }
    // The editor keeps its own least width.
    let room =
        window.viewport_size().width - rem_size * (STRIPES_WIDTH_REMS + LEAST_EDITOR_WIDTH_REMS);
    Some(
        (size * scale)
            .min(rem_size * HEADER_WIDTH_REMS)
            .min(room / open_side_windows.max(1) as f32)
            .max(Pixels::ZERO),
    )
}

const LAYOUT_KEY: &str = "feather_tool_windows";

/// One step of the "Stretch to" entries.
const STRETCH_STEP: Pixels = px(40.);

const SMALLEST_CARD: Size<Pixels> = Size {
    width: px(240.),
    height: px(120.),
};

actions!(
    workspace,
    [
        /// Gives the tool window with the focus the largest size that the window allows, or the size
        /// that it had before.
        MaximizeToolWindow
    ]
);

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

/// How a tool window shares the main window with the editor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolWindowMode {
    #[default]
    DockPinned,
    /// Hides when the focus moves to another part of the window.
    DockUnpinned,
    /// Lies over the editor at its side, and hides as an unpinned one does.
    Undock,
    /// Lies over the editor as a card with a place of its own, until it is hidden.
    Float,
    /// Has a window of its own.
    Window,
}

/// The entries of the menu "View Mode", in the words and the order of JetBrains IDEs.
const VIEW_MODES: [(&str, ToolWindowMode); 5] = [
    ("Dock Pinned", ToolWindowMode::DockPinned),
    ("Dock Unpinned", ToolWindowMode::DockUnpinned),
    ("Undock", ToolWindowMode::Undock),
    ("Float", ToolWindowMode::Float),
    ("Window", ToolWindowMode::Window),
];

impl ToolWindowMode {
    /// What the user chose, as far as this tool window can do it.
    pub fn of(panel_key: &str, cx: &App) -> Self {
        let mode = ToolWindowLayout::preferences(panel_key, cx).mode;
        if mode == Self::Window && !feather_side_windows::can_have_own_window(panel_key, cx) {
            return Self::DockPinned;
        }
        mode
    }

    /// Whether the main window draws it over the editor.
    pub fn is_over_editor(self) -> bool {
        matches!(self, Self::Undock | Self::Float)
    }

    pub fn is_docked(self) -> bool {
        matches!(self, Self::DockPinned | Self::DockUnpinned)
    }

    fn hides_on_focus_loss(self) -> bool {
        matches!(self, Self::DockUnpinned | Self::Undock)
    }
}

/// Where a floating tool window is, as shares of the main window without its bars.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct FloatingPlace {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Default for FloatingPlace {
    fn default() -> Self {
        Self {
            x: 0.25,
            y: 0.15,
            width: 0.5,
            height: 0.6,
        }
    }
}

/// Where the window of a tool window is on the screens.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnWindowPlace {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    is_maximized: bool,
}

impl OwnWindowPlace {
    pub(crate) fn of(bounds: WindowBounds) -> Self {
        let is_maximized = !matches!(bounds, WindowBounds::Windowed(_));
        let bounds = bounds.get_bounds();
        Self {
            x: bounds.origin.x.as_f32(),
            y: bounds.origin.y.as_f32(),
            width: bounds.size.width.as_f32(),
            height: bounds.size.height.as_f32(),
            is_maximized,
        }
    }

    pub(crate) fn bounds(self) -> WindowBounds {
        let bounds = Bounds::new(
            point(px(self.x), px(self.y)),
            size(px(self.width), px(self.height)),
        );
        if self.is_maximized {
            WindowBounds::Maximized(bounds)
        } else {
            WindowBounds::Windowed(bounds)
        }
    }
}

impl FloatingPlace {
    /// None while the main window has no size, because a share of nothing is not a number.
    pub(crate) fn of(card: Bounds<Pixels>, area: Size<Pixels>) -> Option<Self> {
        if area.width <= px(0.) || area.height <= px(0.) {
            return None;
        }
        Some(Self {
            x: card.origin.x / area.width,
            y: card.origin.y / area.height,
            width: card.size.width / area.width,
            height: card.size.height / area.height,
        })
    }

    /// The card in a main window of this size. It never leaves the window.
    pub(crate) fn bounds_in(self, area: Size<Pixels>) -> Bounds<Pixels> {
        let axis = |start: f32, length: f32, smallest: Pixels, whole: Pixels| {
            let length = (whole * length).max(smallest).min(whole);
            let start = (whole * start).min(whole - length).max(px(0.));
            (start, length)
        };
        let (x, width) = axis(self.x, self.width, SMALLEST_CARD.width, area.width);
        let (y, height) = axis(self.y, self.height, SMALLEST_CARD.height, area.height);
        Bounds::new(point(x, y), size(width, height))
    }
}

/// The edges of a card that follow the pointer. All four of them move the card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CardEdges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl CardEdges {
    pub const ALL: Self = Self {
        left: true,
        right: true,
        top: true,
        bottom: true,
    };

    /// The card after its edges were dragged this far. It stays inside the area.
    pub fn drag(
        self,
        card: Bounds<Pixels>,
        distance: gpui::Point<Pixels>,
        area: Size<Pixels>,
    ) -> Bounds<Pixels> {
        let axis = |start: Pixels,
                    length: Pixels,
                    (moves_start, moves_end): (bool, bool),
                    distance: Pixels,
                    smallest: Pixels,
                    whole: Pixels| match (moves_start, moves_end) {
            (true, true) => ((start + distance).min(whole - length).max(px(0.)), length),
            (true, false) => {
                let end = start + length;
                let start = (start + distance).min(end - smallest).max(px(0.));
                (start, end - start)
            }
            (false, true) => (start, (length + distance).max(smallest).min(whole - start)),
            (false, false) => (start, length),
        };
        let (x, width) = axis(
            card.origin.x,
            card.size.width,
            (self.left, self.right),
            distance.x,
            SMALLEST_CARD.width,
            area.width,
        );
        let (y, height) = axis(
            card.origin.y,
            card.size.height,
            (self.top, self.bottom),
            distance.y,
            SMALLEST_CARD.height,
            area.height,
        );
        Bounds::new(point(x, y), size(width, height))
    }
}

/// What the user chose for one tool window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(from = "SavedPreferences")]
pub struct ToolWindowPreferences {
    pub is_in_lower_half: bool,
    pub is_hidden_from_stripe: bool,
    pub mode: ToolWindowMode,
    /// Where it floats. None until the user moved it.
    pub floating_place: Option<FloatingPlace>,
    /// Where its own window was last.
    pub own_window: Option<OwnWindowPlace>,
    /// The place among the buttons of its stripe.
    pub order: Option<u32>,
}

/// The preferences as this version and older ones write them.
#[derive(Default, Deserialize)]
#[serde(default)]
struct SavedPreferences {
    is_in_lower_half: bool,
    is_hidden_from_stripe: bool,
    /// From the time before there was a `mode`.
    is_unpinned: bool,
    mode: Option<String>,
    floating_place: Option<FloatingPlace>,
    own_window: Option<OwnWindowPlace>,
    order: Option<u32>,
}

impl From<SavedPreferences> for ToolWindowPreferences {
    fn from(saved: SavedPreferences) -> Self {
        let mode = match saved.mode.as_deref() {
            Some("dock_unpinned") => ToolWindowMode::DockUnpinned,
            Some("undock") => ToolWindowMode::Undock,
            Some("float") => ToolWindowMode::Float,
            Some("window") => ToolWindowMode::Window,
            None if saved.is_unpinned => ToolWindowMode::DockUnpinned,
            // The mode of a later version must not cost the choices for all other tool windows.
            Some(_) | None => ToolWindowMode::DockPinned,
        };
        Self {
            is_in_lower_half: saved.is_in_lower_half,
            is_hidden_from_stripe: saved.is_hidden_from_stripe,
            mode,
            floating_place: saved.floating_place,
            own_window: saved.own_window,
            order: saved.order,
        }
    }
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

    pub(crate) fn tool_window(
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
        if self.own_tool_window().is_some() {
            self.hide_own_tool_window(window, cx);
            return;
        }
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
        // A maximized window would take its size to the other side.
        dock.update(cx, |dock, cx| {
            dock.feather_make_active(panel_id, cx);
            dock.feather_end_maximize(panel_id, window, cx);
        });
        ToolWindowLayout::set(panel.panel_key(), cx, |preferences| {
            preferences.is_in_lower_half = is_in_lower_half
        });
        if dock.read(cx).position() == position {
            dock.update(cx, |dock, cx| {
                // The window that was moved is the one that stays on the screen.
                dock.feather_make_active(panel_id, cx);
                dock.feather_settle(window, cx);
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
        let Some((dock, panel)) = self.tool_window(panel_id, cx) else {
            return;
        };
        let step = if grows { STRETCH_STEP } else { -STRETCH_STEP };
        let mode = ToolWindowMode::of(panel.panel_key(), cx);
        // The size of a side is that of the window in use there.
        dock.update(cx, |dock, cx| dock.feather_make_active(panel_id, cx));
        let position = dock.read(cx).position();
        if mode.is_docked() {
            let Some(size) = self.dock_size(dock.read(cx), window, cx) else {
                return;
            };
            self.resize_dock(position, size + step, window, cx);
        } else {
            let Some(size) = dock.read(cx).stored_panel_size(panel.as_ref(), window, cx) else {
                return;
            };
            let largest = self.bounds.size.along(position.axis());
            let size = (size.min(largest) + step).min(largest);
            dock.update(cx, |dock, cx| {
                dock.resize_panel_sizes(Some(size), None, window, cx)
            });
        }
        self.serialize_workspace(window, cx);
    }

    /// Moves the right and the lower edge of a floating tool window.
    fn stretch_floating_tool_window(
        &mut self,
        panel_id: EntityId,
        distance: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dock, panel)) = self.tool_window(panel_id, cx) else {
            return;
        };
        dock.update(cx, |dock, cx| {
            dock.feather_end_maximize(panel_id, window, cx);
        });
        let area = self.bounds.size;
        let edges = CardEdges {
            right: true,
            bottom: true,
            ..CardEdges::default()
        };
        ToolWindowLayout::set(panel.panel_key(), cx, |preferences| {
            let card = preferences
                .floating_place
                .unwrap_or_default()
                .bounds_in(area);
            if let Some(place) = FloatingPlace::of(edges.drag(card, distance, area), area) {
                preferences.floating_place = Some(place);
            }
        });
        cx.notify();
    }

    /// Hides an unpinned or undocked tool window after the focus has moved to another part of the
    /// window. A menu or a dialog only borrows the focus, so those do not count.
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
            || !ToolWindowLayout::preferences(panel.panel_key(), cx)
                .mode
                .hides_on_focus_loss()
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
                        .child(theme::backdrop_region(
                            theme::BackdropArea::Welcome,
                            div().size_full().child(screen),
                        ))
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

/// Gives the focus to a tool window that is on the screen. The menu it is called from would give it
/// back to the editor, and a tool window that hides on focus loss would be gone at once.
fn focus_shown_tool_window(panel_id: EntityId, window: &mut Window, cx: &mut App) {
    window.defer(cx, move |window, cx| {
        let Some((dock, panel)) = find_tool_window(panel_id, window, cx) else {
            return;
        };
        if dock.read(cx).feather_is_shown(panel_id) {
            window.focus(&panel.activation_focus_handle(cx), cx);
        }
    });
}

/// The submenu that docks a tool window or lays it over the editor.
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
        let current = ToolWindowMode::of(panel_key, cx);
        for (label, mode) in VIEW_MODES {
            if mode == ToolWindowMode::Window
                && !feather_side_windows::can_have_own_window(panel_key, cx)
            {
                menu = menu.item(
                    ContextMenuEntry::new(label)
                        .disabled(true)
                        .documentation_aside(DocumentationSide::Right, |_| {
                            Label::new("This tool window works only in the main window.")
                                .into_any_element()
                        }),
                );
                continue;
            }
            menu = menu.toggleable_entry(
                label,
                mode == current,
                IconPosition::Start,
                None,
                move |window, cx| {
                    ToolWindowLayout::set(panel_key, cx, |preferences| preferences.mode = mode);
                    focus_shown_tool_window(panel_id, window, cx);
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
    let Some((dock, panel)) = find_tool_window(panel_id, window, cx) else {
        return menu;
    };
    let mode = ToolWindowMode::of(panel.panel_key(), cx);
    let dock = dock.read(cx);
    let maximize_label = if dock.feather_is_maximized(panel_id) {
        "Restore Tool Window Size"
    } else {
        "Maximize Tool Window"
    };
    let add_maximize_entry = move |menu: ContextMenu| {
        menu.separator().entry(
            maximize_label,
            Some(Box::new(MaximizeToolWindow)),
            move |window, cx| {
                update_workspace(window, cx, |workspace, window, cx| {
                    workspace.toggle_maximized_tool_window(panel_id, window, cx)
                })
            },
        )
    };
    if mode == ToolWindowMode::Float {
        return menu.submenu("Resize", move |mut menu, _, _| {
            for (label, x, y) in [
                ("Stretch to Left", -STRETCH_STEP, px(0.)),
                ("Stretch to Right", STRETCH_STEP, px(0.)),
                ("Stretch to Top", px(0.), -STRETCH_STEP),
                ("Stretch to Bottom", px(0.), STRETCH_STEP),
            ] {
                menu = menu.entry(label, None, move |window, cx| {
                    update_workspace(window, cx, |workspace, window, cx| {
                        workspace.stretch_floating_tool_window(panel_id, point(x, y), window, cx)
                    })
                });
            }
            add_maximize_entry(menu)
        });
    }
    // The label and whether that direction makes the tool window larger.
    let entries = match dock.position() {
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
        add_maximize_entry(menu)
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
    let has_own_window = Workspace::for_window(window, cx)
        .is_some_and(|workspace| workspace.read(cx).own_tool_window().is_some());
    // The rest is about the main window.
    let menu = if has_own_window {
        menu
    } else {
        let menu = add_move_to_submenu(menu, panel_id, window, cx);
        add_resize_submenu(menu, panel_id, window, cx)
    };
    menu.entry("Hide", None, move |window, cx| {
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
