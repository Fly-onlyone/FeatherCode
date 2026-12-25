use std::rc::Rc;

use documented::Documented;
use gpui::{
    AnyElement, AnyView, ClickEvent, CursorStyle, DefiniteLength, FocusHandle, Global, Hsla,
    KeyboardClickEvent, Length, MouseButton, MouseClickEvent, MouseDownEvent, MouseUpEvent, Rems,
    Role, StyleRefinement, Toggled, relative, transparent_black,
};
use smallvec::SmallVec;

use crate::{
    DynamicSpacing, ElevationIndex, Metrics, focus_ring, focus_ring_color, hover_state_layer,
    prelude::*, pressed_state_layer, remember_press,
};

/// A trait for buttons that can be Selected. Enables setting the [`ButtonStyle`] of a button when it is selected.
pub trait SelectableButton: Toggleable {
    fn selected_style(self, style: ButtonStyle) -> Self;
}

/// A common set of traits all buttons must implement.
pub trait ButtonCommon: Clickable + Disableable {
    /// A unique element ID to identify the button.
    fn id(&self) -> &ElementId;

    /// The visual style of the button.
    ///
    /// Most commonly will be [`ButtonStyle::Subtle`], or [`ButtonStyle::Filled`]
    /// for an emphasized button.
    fn style(self, style: ButtonStyle) -> Self;

    /// The size of the button.
    ///
    /// Most buttons will use the default size.
    ///
    /// [`ButtonSize`] can also be used to help build non-button elements
    /// that are consistently sized with buttons.
    fn size(self, size: ButtonSize) -> Self;

    /// The tooltip that shows when a user hovers over the button.
    ///
    /// Nearly all interactable elements should have a tooltip. Some example
    /// exceptions might a scroll bar, or a slider.
    fn tooltip(self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self;

    fn tab_index(self, tab_index: impl Into<isize>) -> Self;

    fn layer(self, elevation: ElevationIndex) -> Self;

    fn track_focus(self, focus_handle: &FocusHandle) -> Self;
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum IconPosition {
    #[default]
    Start,
    End,
}

#[derive(Default, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
pub enum KeybindingPosition {
    Start,
    #[default]
    End,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum TintColor {
    #[default]
    Accent,
    Error,
    Warning,
    Success,
}

impl TintColor {
    fn button_like_style(self, cx: &mut App) -> ButtonLikeStyles {
        match self {
            TintColor::Accent => ButtonLikeStyles {
                background: cx.theme().status().info_background,
                border_color: cx.theme().status().info_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
            TintColor::Error => ButtonLikeStyles {
                background: cx.theme().status().error_background,
                border_color: cx.theme().status().error_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
            TintColor::Warning => ButtonLikeStyles {
                background: cx.theme().status().warning_background,
                border_color: cx.theme().status().warning_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
            TintColor::Success => ButtonLikeStyles {
                background: cx.theme().status().success_background,
                border_color: cx.theme().status().success_border,
                label_color: cx.theme().colors().text,
                icon_color: cx.theme().colors().text,
            },
        }
    }
}

impl From<TintColor> for Color {
    fn from(tint: TintColor) -> Self {
        match tint {
            TintColor::Accent => Color::Accent,
            TintColor::Error => Color::Error,
            TintColor::Warning => Color::Warning,
            TintColor::Success => Color::Success,
        }
    }
}

// Used to go from ButtonStyle -> Color through tint colors.
impl From<ButtonStyle> for Color {
    fn from(style: ButtonStyle) -> Self {
        match style {
            ButtonStyle::Tinted(tint) => tint.into(),
            _ => Color::Default,
        }
    }
}

/// The visual appearance of a button.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy, Default)]
pub enum ButtonStyle {
    /// A filled button with a solid background color. Provides emphasis versus
    /// the more common subtle button.
    Filled,

    /// Used to emphasize a button in some way, like a selected state, or a semantic
    /// coloring like an error or success button.
    Tinted(TintColor),

    /// Usually used as a secondary action that should have more emphasis than
    /// a fully transparent button.
    Outlined,

    /// A more de-emphasized version of the outlined button.
    OutlinedGhost,

    /// Like [`ButtonStyle::Outlined`], but with a caller-provided border color.
    OutlinedCustom(Hsla),

    /// The default button style, used for most buttons. Has a transparent background,
    /// but has a background color to indicate states like hover and active.
    #[default]
    Subtle,

    /// Used for buttons that only change foreground color on hover and active states.
    ///
    /// TODO: Better docs for this.
    Transparent,
}

/// Rounding for a button that may have straight edges.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
pub(crate) struct ButtonLikeRounding {
    /// Top-left corner rounding
    pub top_left: bool,
    /// Top-right corner rounding
    pub top_right: bool,
    /// Bottom-right corner rounding
    pub bottom_right: bool,
    /// Bottom-left corner rounding
    pub bottom_left: bool,
}

impl ButtonLikeRounding {
    pub const ALL: Self = Self {
        top_left: true,
        top_right: true,
        bottom_right: true,
        bottom_left: true,
    };
    pub const LEFT: Self = Self {
        top_left: true,
        top_right: false,
        bottom_right: false,
        bottom_left: true,
    };
    pub const RIGHT: Self = Self {
        top_left: false,
        top_right: true,
        bottom_right: true,
        bottom_left: false,
    };
}

#[derive(Debug, Clone)]
pub(crate) struct ButtonLikeStyles {
    pub background: Hsla,
    pub border_color: Hsla,
    #[allow(unused)]
    pub label_color: Hsla,
    #[allow(unused)]
    pub icon_color: Hsla,
}

fn element_bg_from_elevation(elevation: Option<ElevationIndex>, cx: &mut App) -> Hsla {
    match elevation {
        Some(ElevationIndex::Background) => cx.theme().colors().element_background,
        Some(ElevationIndex::ElevatedSurface) => cx.theme().colors().elevated_surface_background,
        Some(ElevationIndex::Surface) => cx.theme().colors().surface_background,
        Some(ElevationIndex::ModalSurface) => cx.theme().colors().background,
        _ => cx.theme().colors().element_background,
    }
}

impl ButtonStyle {
    pub(crate) fn enabled(
        self,
        elevation: Option<ElevationIndex>,
        cx: &mut App,
    ) -> ButtonLikeStyles {
        match self {
            ButtonStyle::Filled => ButtonLikeStyles {
                background: element_bg_from_elevation(elevation, cx),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Tinted(tint) => tint.button_like_style(cx),
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: element_bg_from_elevation(elevation, cx),
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: transparent_black(),
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(border_color) => ButtonLikeStyles {
                background: transparent_black(),
                border_color,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_background,
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
        }
    }

    pub(crate) fn hovered(
        self,
        elevation: Option<ElevationIndex>,
        cx: &mut App,
    ) -> ButtonLikeStyles {
        match self {
            // Feather: every fill below is a Material state layer over the resting color.
            ButtonStyle::Filled => ButtonLikeStyles {
                background: hover_state_layer(element_bg_from_elevation(elevation, cx), cx),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Tinted(tint) => {
                let mut styles = tint.button_like_style(cx);
                let theme = cx.theme();
                styles.background = theme.darken(styles.background, 0.05, 0.2);
                styles
            }
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: hover_state_layer(element_bg_from_elevation(elevation, cx), cx),
                border_color: cx.theme().colors().border,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: hover_state_layer(transparent_black(), cx),
                border_color: cx.theme().colors().border,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(border_color) => ButtonLikeStyles {
                background: hover_state_layer(transparent_black(), cx),
                border_color,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: hover_state_layer(cx.theme().colors().ghost_element_background, cx),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                // TODO: These are not great
                label_color: Color::Muted.color(cx),
                // TODO: These are not great
                icon_color: Color::Muted.color(cx),
            },
        }
    }

    pub(crate) fn active(
        self,
        elevation: Option<ElevationIndex>,
        cx: &mut App,
    ) -> ButtonLikeStyles {
        match self {
            ButtonStyle::Filled => ButtonLikeStyles {
                background: pressed_state_layer(element_bg_from_elevation(elevation, cx), cx),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Tinted(tint) => tint.button_like_style(cx),
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: pressed_state_layer(cx.theme().colors().ghost_element_background, cx),
                border_color: transparent_black(),
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: pressed_state_layer(element_bg_from_elevation(elevation, cx), cx),
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: pressed_state_layer(transparent_black(), cx),
                border_color: cx.theme().colors().border_variant,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(border_color) => ButtonLikeStyles {
                background: pressed_state_layer(transparent_black(), cx),
                border_color,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                // TODO: These are not great
                label_color: Color::Muted.color(cx),
                // TODO: These are not great
                icon_color: Color::Muted.color(cx),
            },
        }
    }

    #[allow(unused)]
    pub(crate) fn focused(self, window: &mut Window, cx: &mut App) -> ButtonLikeStyles {
        match self {
            ButtonStyle::Filled => ButtonLikeStyles {
                background: cx.theme().colors().element_background,
                border_color: cx.theme().colors().border_focused,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Tinted(tint) => tint.button_like_style(cx),
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_background,
                border_color: cx.theme().colors().border_focused,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_background,
                border_color: cx.theme().colors().border,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: transparent_black(),
                border_color: cx.theme().colors().border,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(border_color) => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_background,
                border_color,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: cx.theme().colors().border_focused,
                label_color: Color::Accent.color(cx),
                icon_color: Color::Accent.color(cx),
            },
        }
    }

    #[allow(unused)]
    pub(crate) fn disabled(
        self,
        elevation: Option<ElevationIndex>,
        window: &mut Window,
        cx: &mut App,
    ) -> ButtonLikeStyles {
        match self {
            ButtonStyle::Filled => ButtonLikeStyles {
                background: cx.theme().colors().element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
            ButtonStyle::Tinted(tint) => tint.button_like_style(cx),
            ButtonStyle::Subtle => ButtonLikeStyles {
                background: cx.theme().colors().ghost_element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
            ButtonStyle::Outlined => ButtonLikeStyles {
                background: cx.theme().colors().element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedGhost => ButtonLikeStyles {
                background: transparent_black(),
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::OutlinedCustom(_) => ButtonLikeStyles {
                background: cx.theme().colors().element_disabled,
                border_color: cx.theme().colors().border_disabled,
                label_color: Color::Default.color(cx),
                icon_color: Color::Default.color(cx),
            },
            ButtonStyle::Transparent => ButtonLikeStyles {
                background: transparent_black(),
                border_color: transparent_black(),
                label_color: Color::Disabled.color(cx),
                icon_color: Color::Disabled.color(cx),
            },
        }
    }
}

/// The height of a button.
///
/// Can also be used to size non-button elements to align with [`Button`]s.
#[derive(Default, PartialEq, Clone, Copy)]
pub enum ButtonSize {
    Large,
    Medium,
    #[default]
    Default,
    Compact,
    None,
}

impl ButtonSize {
    pub fn rems(self) -> Rems {
        match self {
            ButtonSize::Large => rems_from_px(32_f32),
            ButtonSize::Medium => rems_from_px(28_f32),
            ButtonSize::Default => rems_from_px(22_f32),
            // Feather: 18 is less than the line of its text.
            ButtonSize::Compact => rems_from_px(20_f32),
            ButtonSize::None => rems_from_px(16_f32),
        }
    }

    /// Feather: the height at the current density. A medium button is as high as a text field.
    pub(super) fn height(self, cx: &App) -> Rems {
        match self {
            ButtonSize::Medium => Metrics::get(cx).control_height.rems(),
            size => size.rems(),
        }
    }
}

/// A button-like element that can be used to create a custom button when
/// prebuilt buttons are not sufficient. Use this sparingly, as it is
/// unconstrained and may make the UI feel less consistent.
///
/// This is also used to build the prebuilt buttons.
#[derive(IntoElement, Documented, RegisterComponent)]
pub struct ButtonLike {
    pub(super) base: Div,
    id: ElementId,
    pub(super) style: ButtonStyle,
    pub(super) disabled: bool,
    pub(super) selected: bool,
    pub(super) selected_style: Option<ButtonStyle>,
    pub(super) background: Option<Hsla>,
    pub(super) hover_background: Option<Hsla>,
    pub(super) active_background: Option<Hsla>,
    pub(super) width: Option<DefiniteLength>,
    pub(super) height: Option<Length>,
    pub(super) layer: Option<ElevationIndex>,
    tab_index: Option<isize>,
    pub(super) size: ButtonSize,
    // Feather: at least as wide as a button of a JetBrains dialog.
    pub(super) is_dialog_button: bool,
    rounding: Option<ButtonLikeRounding>,
    pub(super) aria_label: Option<SharedString>,
    aria_description: Option<SharedString>,
    pub(super) aria_value: Option<SharedString>,
    pub(super) aria_keyshortcuts: Option<SharedString>,
    pub(super) aria_role: Option<Role>,
    aria_expanded: Option<bool>,
    toggled: Option<bool>,
    tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView>>,
    hoverable_tooltip: Option<Box<dyn Fn(&mut Window, &mut App) -> AnyView>>,
    cursor_style: CursorStyle,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    on_right_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
    a11y_actions: Vec<(
        gpui::accesskit::Action,
        Box<dyn FnMut(Option<&gpui::accesskit::ActionData>, &mut Window, &mut App) + 'static>,
    )>,
    children: SmallVec<[AnyElement; 2]>,
    focus_handle: Option<FocusHandle>,
}

impl ButtonLike {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            base: div(),
            id: id.into(),
            style: ButtonStyle::default(),
            disabled: false,
            selected: false,
            selected_style: None,
            background: None,
            hover_background: None,
            active_background: None,
            width: None,
            height: None,
            size: ButtonSize::Default,
            is_dialog_button: false,
            rounding: Some(ButtonLikeRounding::ALL),
            aria_label: None,
            aria_description: None,
            aria_value: None,
            aria_keyshortcuts: None,
            aria_role: None,
            aria_expanded: None,
            toggled: None,
            tooltip: None,
            hoverable_tooltip: None,
            children: SmallVec::new(),
            cursor_style: CursorStyle::PointingHand,
            on_click: None,
            on_right_click: None,
            a11y_actions: Vec::new(),
            layer: None,
            tab_index: None,
            focus_handle: None,
        }
    }

    pub fn new_rounded_left(id: impl Into<ElementId>) -> Self {
        Self::new(id).rounding(ButtonLikeRounding::LEFT)
    }

    pub fn new_rounded_right(id: impl Into<ElementId>) -> Self {
        Self::new(id).rounding(ButtonLikeRounding::RIGHT)
    }

    pub fn new_rounded_all(id: impl Into<ElementId>) -> Self {
        Self::new(id).rounding(ButtonLikeRounding::ALL)
    }

    pub fn opacity(mut self, opacity: f32) -> Self {
        self.base = self.base.opacity(opacity);
        self
    }

    pub fn height(mut self, height: DefiniteLength) -> Self {
        self.height = Some(height.into());
        self
    }

    pub fn auto_height(mut self) -> Self {
        self.height = Some(Length::Auto);
        self
    }

    pub(crate) fn rounding(mut self, rounding: impl Into<Option<ButtonLikeRounding>>) -> Self {
        self.rounding = rounding.into();
        self
    }

    pub fn on_right_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_right_click = Some(Box::new(handler));
        self
    }

    pub fn hoverable_tooltip(
        mut self,
        tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.hoverable_tooltip = Some(Box::new(tooltip));
        self
    }

    /// Sets the label announced by assistive technology for this button.
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }

    /// Sets the keyboard shortcut announced by assistive technology for this
    /// button. Use a human-friendly display string (the accelerator shown to
    /// sighted users), e.g. `"Ctrl+S"` - see
    /// [`KeyBinding::keyboard_shortcut_text`](crate::KeyBinding::keyboard_shortcut_text).
    /// [`Button`](crate::Button) sets this automatically from its displayed
    /// keybinding.
    pub fn aria_keyshortcuts(mut self, keyshortcuts: impl Into<SharedString>) -> Self {
        self.aria_keyshortcuts = Some(keyshortcuts.into());
        self
    }

    /// Sets the supplementary description announced by assistive technology
    /// after the button's name, role, and value.
    pub fn aria_description(mut self, description: impl Into<SharedString>) -> Self {
        self.aria_description = Some(description.into());
        self
    }

    /// Sets the current value reported to assistive technology. Use this when
    /// the button represents a control with a value, such as a combobox
    /// trigger whose value is the current selection.
    pub fn aria_value(mut self, value: impl Into<SharedString>) -> Self {
        self.aria_value = Some(value.into());
        self
    }

    /// Overrides the role reported to assistive technology.
    /// Defaults to [`Role::Button`].
    pub fn aria_role(mut self, role: Role) -> Self {
        self.aria_role = Some(role);
        self
    }

    /// Sets the expanded state reported to assistive technology, for buttons
    /// that control a popup (e.g. dropdown or disclosure triggers).
    pub fn aria_expanded(mut self, expanded: bool) -> Self {
        self.aria_expanded = Some(expanded);
        self
    }

    /// Registers a handler for an accessibility action (e.g.
    /// [`accesskit::Action::Expand`]) dispatched by assistive technology to
    /// this button. Also advertises the action to assistive technology.
    pub fn on_a11y_action(
        mut self,
        action: gpui::accesskit::Action,
        listener: impl FnMut(Option<&gpui::accesskit::ActionData>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.a11y_actions.push((action, Box::new(listener)));
        self
    }
}

impl Disableable for ButtonLike {
    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl Toggleable for ButtonLike {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self.toggled = Some(selected);
        self
    }
}

impl SelectableButton for ButtonLike {
    fn selected_style(mut self, style: ButtonStyle) -> Self {
        self.selected_style = Some(style);
        self
    }
}

impl Clickable for ButtonLike {
    #[inline(always)]
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn cursor_style(mut self, cursor_style: CursorStyle) -> Self {
        self.cursor_style = cursor_style;
        self
    }
}

impl FixedWidth for ButtonLike {
    fn width(mut self, width: impl Into<DefiniteLength>) -> Self {
        self.width = Some(width.into());
        self
    }

    fn full_width(mut self) -> Self {
        self.width = Some(relative(1.));
        self
    }
}

impl ButtonCommon for ButtonLike {
    fn id(&self) -> &ElementId {
        &self.id
    }

    fn style(mut self, style: ButtonStyle) -> Self {
        self.style = style;
        self
    }

    fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self
    }

    #[inline(always)]
    fn tooltip(mut self, tooltip: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(tooltip));
        self
    }

    fn tab_index(mut self, tab_index: impl Into<isize>) -> Self {
        self.tab_index = Some(tab_index.into());
        self
    }

    fn layer(mut self, elevation: ElevationIndex) -> Self {
        self.layer = Some(elevation);
        self
    }

    fn track_focus(mut self, focus_handle: &gpui::FocusHandle) -> Self {
        self.focus_handle = Some(focus_handle.clone());
        self
    }
}

impl VisibleOnHover for ButtonLike {
    fn visible_on_hover(mut self, group_name: impl Into<SharedString>) -> Self {
        self.base = self.base.visible_on_hover(group_name);
        self
    }
}

impl ParentElement for ButtonLike {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements)
    }
}

/// Feather: whether the click of a button runs, or an action that it dispatched.
#[derive(Default)]
struct ButtonClick(bool);

impl Global for ButtonClick {}

fn click(
    on_click: &dyn Fn(&ClickEvent, &mut Window, &mut App),
    event: &ClickEvent,
    window: &mut Window,
    cx: &mut App,
) {
    cx.default_global::<ButtonClick>().0 = true;
    on_click(event, window, cx);
    // Actions are dispatched with `defer` as well, so those of this click run before.
    cx.defer(|cx| cx.default_global::<ButtonClick>().0 = false);
}

impl RenderOnce for ButtonLike {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let can_have_focus = self.tab_index.is_some() || self.focus_handle.is_some();
        let style = self
            .selected_style
            .filter(|_| self.selected)
            .unwrap_or(self.style);

        let has_visible_edge = self.width.is_none()
            && !matches!(self.style, ButtonStyle::Subtle | ButtonStyle::Transparent);
        let is_outlined = matches!(
            self.style,
            ButtonStyle::Outlined | ButtonStyle::OutlinedGhost | ButtonStyle::OutlinedCustom(_)
        );

        let metrics = Metrics::get(cx);
        let enabled_style = style.enabled(self.layer, cx);
        let active_background = self
            .active_background
            .unwrap_or_else(|| style.active(self.layer, cx).background);

        self.base
            .h_flex()
            .id(self.id.clone())
            .role(self.aria_role.unwrap_or(Role::Button))
            .when_some(self.aria_label, |this, label| this.aria_label(label))
            .when_some(self.aria_keyshortcuts, |this, keyshortcuts| {
                this.aria_keyshortcuts(keyshortcuts)
            })
            .when_some(self.aria_description, |this, description| {
                this.aria_description(description)
            })
            .when_some(self.aria_value, |this, value| this.aria_value(value))
            .when_some(self.aria_expanded, |this, expanded| {
                this.aria_expanded(expanded)
            })
            .when_some(self.toggled, |this, toggled| {
                this.aria_toggled(if toggled {
                    Toggled::True
                } else {
                    Toggled::False
                })
            })
            .when_some(self.tab_index, |this, tab_index| {
                // Keep an already-focused button registered so disabling it does not
                // move focus outside the view.
                this.tab_index(tab_index).tab_stop(!self.disabled)
            })
            .when_some(self.focus_handle, |this, focus_handle| {
                this.track_focus(&focus_handle)
            })
            .font_ui(cx)
            .group("")
            .flex_none()
            .h(self.height.unwrap_or(self.size.height(cx).into()))
            .when_some(self.width, |this, width| {
                this.w(width).justify_center().text_center()
            })
            .when(self.is_dialog_button, |this| {
                this.min_w(metrics.button_width.rems()).justify_center()
            })
            .when(is_outlined, |this| this.border_1())
            .when_some(self.rounding, |this, rounding| {
                this.when(rounding.top_left, |this| this.rounded_tl_sm())
                    .when(rounding.top_right, |this| this.rounded_tr_sm())
                    .when(rounding.bottom_right, |this| this.rounded_br_sm())
                    .when(rounding.bottom_left, |this| this.rounded_bl_sm())
            })
            .gap(DynamicSpacing::Base04.rems(cx))
            .map(|this| match self.size {
                // Feather: the text of a button whose edge is visible needs room to it.
                ButtonSize::Compact if has_visible_edge => this.px(rems_from_px(6_f32)),
                ButtonSize::Large | ButtonSize::Medium
                    if has_visible_edge || self.is_dialog_button =>
                {
                    this.px(metrics.button_inset.rems())
                }
                ButtonSize::Default if has_visible_edge => this.px(DynamicSpacing::Base12.rems(cx)),
                ButtonSize::Large | ButtonSize::Medium => this.px(DynamicSpacing::Base08.rems(cx)),
                ButtonSize::Default | ButtonSize::Compact => {
                    this.px(DynamicSpacing::Base04.rems(cx))
                }
                ButtonSize::None => this.px_px(),
            })
            .border_color(enabled_style.border_color)
            .bg(self.background.unwrap_or(enabled_style.background))
            .when(self.disabled, |this| {
                if self.cursor_style == CursorStyle::PointingHand {
                    this.cursor_not_allowed()
                } else {
                    this.cursor(self.cursor_style)
                }
            })
            .when(!self.disabled, |this| {
                let hovered_style = style.hovered(self.layer, cx);
                let hover_background = self.hover_background.unwrap_or(hovered_style.background);
                let focus_color = |refinement: StyleRefinement| refinement.bg(hover_background);

                this.cursor(self.cursor_style)
                    .hover(focus_color)
                    .map(|this| {
                        if is_outlined {
                            // Feather: the same color as the ring of the other styles.
                            this.focus_visible(|s| s.border_color(focus_ring_color(cx)))
                        } else {
                            // Feather: a ring as well, because the state layer alone is too
                            // faint to show where the focus is.
                            let ring = focus_ring(cx);
                            this.focus_visible(move |refinement| {
                                refinement.bg(hover_background).shadow(vec![ring])
                            })
                        }
                    })
                    .active(|active| active.bg(active_background))
            })
            .when_some(
                self.on_right_click.filter(|_| !self.disabled),
                |this, on_right_click| {
                    this.on_mouse_down(MouseButton::Right, |_event, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_mouse_up(
                        MouseButton::Right,
                        move |event, window, cx| {
                            cx.stop_propagation();
                            let click_event = ClickEvent::Mouse(MouseClickEvent {
                                down: MouseDownEvent {
                                    button: MouseButton::Right,
                                    position: event.position,
                                    modifiers: event.modifiers,
                                    click_count: 1,
                                    first_mouse: false,
                                },
                                up: MouseUpEvent {
                                    button: MouseButton::Right,
                                    position: event.position,
                                    modifiers: event.modifiers,
                                    click_count: 1,
                                },
                            });
                            (on_right_click)(&click_event, window, cx)
                        },
                    )
                },
            )
            .when_some(
                self.on_click.filter(|_| !self.disabled),
                |this, on_click| {
                    let on_click: Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)> = on_click.into();
                    this.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                        // Feather: a dialog that answers Enter would take it from the button that
                        // has the focus, and do on Cancel what OK does. A click that dispatches
                        // this action itself means it for the dialog.
                        .when(can_have_focus, |this| {
                            let on_click = on_click.clone();
                            this.on_action(move |_: &menu::Confirm, window, cx| {
                                if cx.try_global::<ButtonClick>().is_some_and(|click| click.0) {
                                    cx.propagate();
                                    return;
                                }
                                let event = ClickEvent::Keyboard(KeyboardClickEvent::default());
                                click(on_click.as_ref(), &event, window, cx);
                            })
                        })
                        .on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            click(on_click.as_ref(), event, window, cx)
                        })
                },
            )
            // Feather: see `remember_press`.
            .when(
                self.tooltip.is_some() || self.hoverable_tooltip.is_some(),
                |this| {
                    this.capture_any_mouse_down(|event, window, cx| {
                        remember_press(event.position, window, cx)
                    })
                },
            )
            .when_some(self.tooltip, |this, tooltip| {
                this.tooltip(move |window, cx| tooltip(window, cx))
            })
            .when_some(self.hoverable_tooltip, |this, tooltip| {
                this.hoverable_tooltip(move |window, cx| tooltip(window, cx))
            })
            .map(|mut this| {
                for (action, listener) in self.a11y_actions {
                    this = this.on_a11y_action(action, listener);
                }
                this
            })
            .children(self.children)
    }
}

impl Component for ButtonLike {
    fn scope() -> ComponentScope {
        ComponentScope::Input
    }

    fn sort_name() -> &'static str {
        // ButtonLike should be at the bottom of the button list
        "ButtonZ"
    }

    fn description() -> &'static str {
        ButtonLike::DOCS
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        v_flex()
            .gap_6()
            .children(vec![
                example_group(vec![
                    single_example(
                        "Default",
                        ButtonLike::new("default")
                            .child(Label::new("Default"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Filled",
                        ButtonLike::new("filled")
                            .style(ButtonStyle::Filled)
                            .child(Label::new("Filled"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Subtle",
                        ButtonLike::new("outline")
                            .style(ButtonStyle::Subtle)
                            .child(Label::new("Subtle"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Tinted",
                        ButtonLike::new("tinted_accent_style")
                            .style(ButtonStyle::Tinted(TintColor::Accent))
                            .child(Label::new("Accent"))
                            .into_any_element(),
                    ),
                    single_example(
                        "Transparent",
                        ButtonLike::new("transparent")
                            .style(ButtonStyle::Transparent)
                            .child(Label::new("Transparent"))
                            .into_any_element(),
                    ),
                ]),
                example_group_with_title(
                    "Button Group Constructors",
                    vec![
                        single_example(
                            "Left Rounded",
                            ButtonLike::new_rounded_left("left_rounded")
                                .child(Label::new("Left Rounded"))
                                .style(ButtonStyle::Filled)
                                .into_any_element(),
                        ),
                        single_example(
                            "Right Rounded",
                            ButtonLike::new_rounded_right("right_rounded")
                                .child(Label::new("Right Rounded"))
                                .style(ButtonStyle::Filled)
                                .into_any_element(),
                        ),
                        single_example(
                            "Button Group",
                            h_flex()
                                .gap_px()
                                .child(
                                    ButtonLike::new_rounded_left("bg_left")
                                        .child(Label::new("Left"))
                                        .style(ButtonStyle::Filled),
                                )
                                .child(
                                    ButtonLike::new_rounded_right("bg_right")
                                        .child(Label::new("Right"))
                                        .style(ButtonStyle::Filled),
                                )
                                .into_any_element(),
                        ),
                    ],
                ),
            ])
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{KeyBinding, KeyUpEvent, Keystroke, TestAppContext};

    use super::*;
    use crate::Button;

    struct Dialog {
        ok: FocusHandle,
        cancel: FocusHandle,
        done: Vec<&'static str>,
    }

    impl Render for Dialog {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .on_action(cx.listener(|this, _: &menu::Confirm, _, _| this.done.push("confirm")))
                .child(
                    Button::new("cancel", "Cancel")
                        .track_focus(&self.cancel)
                        .on_click(cx.listener(|this, _, _, _| this.done.push("cancel"))),
                )
                .child(
                    Button::new("ok", "OK")
                        .track_focus(&self.ok)
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(menu::Confirm), cx)
                        }),
                )
        }
    }

    #[gpui::test]
    fn enter_presses_the_button_that_has_the_focus(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            cx.bind_keys([KeyBinding::new("enter", menu::Confirm, None)]);
        });
        let (dialog, cx) = cx.add_window_view(|_, cx| Dialog {
            ok: cx.focus_handle(),
            cancel: cx.focus_handle(),
            done: Vec::new(),
        });

        for key in ["enter", "space"] {
            dialog.update_in(cx, |dialog, window, cx| {
                dialog.done.clear();
                window.focus(&dialog.ok, cx);
            });
            cx.run_until_parked();
            cx.simulate_keystrokes(key);
            cx.simulate_event(KeyUpEvent {
                keystroke: Keystroke::parse(key).unwrap(),
            });
            assert_eq!(
                dialog.read_with(cx, |dialog, _| dialog.done.clone()),
                ["confirm"]
            );
        }

        dialog.update_in(cx, |dialog, window, cx| {
            dialog.done.clear();
            window.focus(&dialog.cancel, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        assert_eq!(
            dialog.read_with(cx, |dialog, _| dialog.done.clone()),
            ["cancel"]
        );
    }
}
