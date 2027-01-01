//! Feather: the Material drawing that the shared components take, with the numbers of gpui-mui.

use gpui::{App, BoxShadow, Hsla, Rgba, Styled, px};
use gpui_mui::{contrast, tokens};
use theme::ActiveTheme;

// Material's own hover, 8 % over a dark theme and 4 % over a light one, hardly shows over the
// backgrounds of the themes. `script/feather/themes/generate_themes.py` counts with these.
const HOVER_OPACITY: f32 = 0.13;
const PRESSED_OPACITY: f32 = 0.18;

/// `base` with the Material layer of a hovered control over it.
pub fn hover_state_layer(base: Hsla, cx: &App) -> Hsla {
    state_layer(base, HOVER_OPACITY, cx)
}

/// `base` with the Material layer of a pressed control over it.
pub fn pressed_state_layer(base: Hsla, cx: &App) -> Hsla {
    state_layer(base, PRESSED_OPACITY, cx)
}

fn state_layer(base: Hsla, opacity: f32, cx: &App) -> Hsla {
    composite(cx.theme().colors().text.opacity(opacity), base)
}

// `Hsla::blend` keeps the alpha of the color underneath, so a layer over a transparent or
// tinted background would be lost.
fn composite(top: Hsla, bottom: Hsla) -> Hsla {
    let top = Rgba::from(top);
    let bottom = Rgba::from(bottom);
    let bottom_weight = bottom.a * (1.0 - top.a);
    let alpha = top.a + bottom_weight;
    if alpha <= 0.0 {
        return gpui::transparent_black();
    }
    let channel = |top_channel: f32, bottom_channel: f32| {
        (top_channel * top.a + bottom_channel * bottom_weight) / alpha
    };
    Rgba {
        r: channel(top.r, bottom.r),
        g: channel(top.g, bottom.g),
        b: channel(top.b, bottom.b),
        a: alpha,
    }
    .into()
}

/// The fill of a surface that carries a status color, such as an alert or a selected segment.
// Laid over the darkest or lightest background rather than over whatever is behind it: a tint over
// an elevated surface would leave the text on it under 4.5:1.
pub fn tonal_fill(tint: Hsla, cx: &App) -> Hsla {
    cx.solid_theme().colors().background.blend(tint)
}

/// The theme background that reads best on `fill`.
pub fn color_on_fill(fill: Hsla, cx: &App) -> Hsla {
    let colors = cx.solid_theme().colors();
    // A translucent theme's backgrounds would let the fill show through.
    let opaque = |color: Hsla| Hsla { a: 1.0, ..color };
    let rgb = |color: Hsla| {
        let color = Rgba::from(color);
        [color.r, color.g, color.b]
    };
    let contrast_with_fill = |color: Hsla| contrast::ratio(rgb(color), rgb(fill));
    let editor_background = opaque(colors.editor_background);
    let background = opaque(colors.background);
    if contrast_with_fill(editor_background) >= contrast_with_fill(background) {
        editor_background
    } else {
        background
    }
}

/// The color that shows the keyboard focus on every control.
// Not `border_focused`: the default theme's is under 3:1 on its elevated surface.
pub fn focus_ring_color(cx: &App) -> Hsla {
    cx.theme().colors().text_accent
}

/// Drawn inside the element, so that no parent clips it and nothing moves.
pub fn focus_ring(cx: &App) -> BoxShadow {
    BoxShadow::new(px(0.), px(0.), focus_ring_color(cx))
        .spread_radius(px(1.))
        .inset()
}

/// The corners and the shadow of a menu or a popover.
pub fn popup_shape<E: Styled>(element: E) -> E {
    element.rounded_lg().shadow(tokens::elevation(8))
}

/// The outline of a text field without the focus.
// Not `border`: the default theme's is about 1.2:1 on every surface, and a field that shares its
// surface's fill could not be told from it.
pub fn field_border_color(cx: &App) -> Hsla {
    cx.theme().colors().text.opacity(0.65)
}

/// The box around a text field. The caller keeps its own padding and size, and the border has
/// the same width in both states, so that nothing moves when the field takes the focus.
pub fn field_shape<E: Styled>(element: E, is_focused: bool, cx: &App) -> E {
    let colors = cx.theme().colors();
    element
        .rounded_sm()
        .bg(colors.editor_background)
        .border_1()
        .border_color(if is_focused {
            focus_ring_color(cx)
        } else {
            field_border_color(cx)
        })
}

#[cfg(test)]
mod tests {
    use gpui::hsla;

    use super::*;

    #[test]
    fn a_layer_shows_over_a_transparent_background() {
        let layer = hsla(0.0, 0.0, 1.0, 0.08);
        let result = composite(layer, gpui::transparent_black());
        assert!((result.a - 0.08).abs() < 1e-3);
        assert!((result.l - 1.0).abs() < 1e-3);
    }

    #[test]
    fn a_layer_keeps_an_opaque_background_opaque() {
        let layer = hsla(0.0, 0.0, 1.0, 0.5);
        let result = composite(layer, hsla(0.0, 0.0, 0.0, 1.0));
        assert!((result.a - 1.0).abs() < 1e-3);
        assert!((result.l - 0.5).abs() < 1e-3);
    }
}
