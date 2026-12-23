use crate::{Metrics, prelude::*};

#[derive(IntoElement)]
pub struct ListSeparator;

impl RenderOnce for ListSeparator {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .flex_none()
            .w_full()
            .h(Metrics::get(cx).menu_separator_height.rems())
            .child(div().h_px().w_full().bg(cx.theme().colors().border_variant))
    }
}
