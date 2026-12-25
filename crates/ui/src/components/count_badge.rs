use gpui::{FontWeight, transparent_black};

use crate::prelude::*;

/// A small, pill-shaped badge that displays a numeric count.
///
/// The count is capped at 99 and displayed as "99+" beyond that.
#[derive(IntoElement, RegisterComponent)]
pub struct CountBadge {
    count: usize,
}

impl CountBadge {
    pub fn new(count: usize) -> Self {
        Self { count }
    }
}

impl RenderOnce for CountBadge {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let label = if self.count > 99 {
            "99+".to_string()
        } else {
            self.count.to_string()
        };

        let bg = cx
            // Feather: a background image does not show through it.
            .solid_theme()
            .colors()
            .editor_background
            // Feather: light enough a tone for the count to read at 4.5:1.
            .blend(cx.theme().status().error.opacity(0.3));

        h_flex()
            .absolute()
            .top_0()
            .right_0()
            .p_px()
            .h_3p5()
            .min_w_3p5()
            .rounded_full()
            .justify_center()
            .text_center()
            // Feather: a flat Material badge with no outline. The clear border keeps the size.
            .border_1()
            .border_color(transparent_black())
            .bg(bg)
            .child(
                Label::new(label)
                    .size(LabelSize::Custom(rems_from_px(9_f32)))
                    .weight(FontWeight::MEDIUM),
            )
    }
}

impl Component for CountBadge {
    fn scope() -> ComponentScope {
        ComponentScope::Status
    }

    fn description() -> &'static str {
        "A small, pill-shaped badge that displays a numeric count."
    }

    fn preview(_window: &mut Window, cx: &mut App) -> AnyElement {
        let container = || {
            div()
                .relative()
                .size_8()
                .border_1()
                .border_color(cx.theme().colors().border)
                .bg(cx.theme().colors().background)
        };

        v_flex()
            .gap_6()
            .child(example_group_with_title(
                "Count Badge",
                vec![
                    single_example(
                        "Basic Count",
                        container().child(CountBadge::new(3)).into_any_element(),
                    ),
                    single_example(
                        "Capped Count",
                        container().child(CountBadge::new(150)).into_any_element(),
                    ),
                ],
            ))
            .into_any_element()
    }
}
