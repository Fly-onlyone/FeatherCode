mod end_trial_upsell;
mod mention_crease;
mod sandbox_status_tooltip;
mod session_notice;
mod terminal_tool_header;
mod undo_reject_toast;

pub use end_trial_upsell::*;
pub use language_model_selector::{
    ModelSelectorFooter, ModelSelectorHeader, ModelSelectorListItem, ModelSelectorTooltip,
};
pub use mention_crease::*;
pub use sandbox_status_tooltip::*;
pub use session_notice::*;
pub use terminal_tool_header::*;
pub use undo_reject_toast::*;

use acp_thread::AgentDescriptionFormat;
use gpui::{App, ElementId, Hsla, SharedString};
use ui::{
    ButtonLike, IconButton, TintColor, Tooltip, hover_state_layer, prelude::*, pressed_state_layer,
};

// Feather: a card shows by its tonal fill. Its border keeps one width in every state, so that
// nothing moves, and draws only where it says something or where the theme gives cards and the
// agent panel one color.
pub(crate) fn card_outline(is_waiting_for_user: bool, is_outlined: bool, cx: &App) -> Hsla {
    let colors = cx.theme().colors();
    if is_waiting_for_user {
        cx.theme().status().warning
    } else if is_outlined || colors.editor_background == colors.panel_background {
        colors.border.opacity(0.8)
    } else {
        gpui::transparent_black()
    }
}

// Feather: the color that text fades out into. Over a background image such a fade would be a patch
// without the image, so the text ends without one there, as it does in a transparent window.
pub(crate) fn fade_color(background: Hsla, cx: &App) -> Hsla {
    if theme::backdrop_area(cx).is_some() {
        Hsla {
            a: 0.0,
            ..background
        }
    } else {
        background
    }
}

// Feather: the state layers of `ListItem`, for the rows that are drawn by hand. `base` is the
// row's own fill, which a hover style replaces.
pub(crate) fn row_states<E: StatefulInteractiveElement>(row: E, base: Hsla, cx: &App) -> E {
    let hover = hover_state_layer(base, cx);
    let pressed = pressed_state_layer(base, cx);
    row.hover(move |style| style.bg(hover))
        .active(move |style| style.bg(pressed))
}

pub(crate) fn description(
    text: impl Into<SharedString>,
    format: AgentDescriptionFormat,
) -> AnyElement {
    match format {
        AgentDescriptionFormat::PlainText => text.into().into_any_element(),
        AgentDescriptionFormat::Markdown => markdown::MarkdownLabel(text.into()).into_any_element(),
    }
}

pub(crate) fn description_tooltip(
    text: SharedString,
    format: AgentDescriptionFormat,
) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView {
    Tooltip::element(move |_, _| description(text.clone(), format))
}

pub(crate) fn fast_mode_button(id: impl Into<ElementId>, enabled: bool, cx: &App) -> IconButton {
    let (icon, color) = if enabled {
        (IconName::FastForward, Color::Accent)
    } else {
        (
            IconName::FastForwardOff,
            Color::Custom(cx.theme().colors().icon_disabled.opacity(0.8)),
        )
    };
    IconButton::new(id, icon)
        .icon_size(IconSize::Small)
        .icon_color(color)
}

pub(crate) fn thinking_effort_trigger(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    menu_open: bool,
    standalone: bool,
) -> ButtonLike {
    let (label_color, icon) = if menu_open {
        (Color::Accent, IconName::ChevronUp)
    } else {
        (Color::Muted, IconName::ChevronDown)
    };
    let label = Label::new(label).size(LabelSize::Small).color(label_color);
    let chevron = Icon::new(icon).size(IconSize::XSmall).color(Color::Muted);
    let trigger = if standalone {
        ButtonLike::new(id).child(
            h_flex()
                .gap_1()
                .child(
                    Icon::new(IconName::ThinkingMode)
                        .size(IconSize::Small)
                        .color(Color::Accent),
                )
                .child(label)
                .child(chevron),
        )
    } else {
        ButtonLike::new_rounded_right(id)
            .child(label)
            .child(chevron)
    };
    trigger.selected_style(ButtonStyle::Tinted(TintColor::Accent))
}

/// Returns the appropriate [`DocumentationSide`] for documentation asides
/// in the agent panel, based on the current dock position.
pub fn documentation_aside_side(cx: &gpui::App) -> ui::DocumentationSide {
    use agent_settings::AgentSettings;
    use settings::Settings;
    use ui::DocumentationSide;

    match AgentSettings::get_global(cx).dock {
        settings::DockPosition::Left => DocumentationSide::Right,
        settings::DockPosition::Bottom | settings::DockPosition::Right => DocumentationSide::Left,
    }
}
