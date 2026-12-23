//! The field that filters the shown page.
//!
//! The IDE's text fields are editors, which would make this small program many times larger. A
//! search needs less: text that is typed, composed or pasted at its end, and taken away again.

use std::ops::Range;

use gpui::{
    Bounds, ElementInputHandler, EntityInputHandler, FocusHandle, Focusable, KeyDownEvent, Pixels,
    Point, Role, UTF16Selection, canvas,
};
use ui::{Metrics, field_shape, prelude::*};

pub(super) struct SearchField {
    focus_handle: FocusHandle,
    text: String,
    /// The byte at which the text starts that an input method still composes.
    composing_from: Option<usize>,
}

impl SearchField {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
            text: String::new(),
            composing_from: None,
        }
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    fn utf16_offset(&self, byte: usize) -> usize {
        self.text
            .get(..byte)
            .unwrap_or(&self.text)
            .encode_utf16()
            .count()
    }

    fn byte_offset(&self, utf16_offset: usize) -> usize {
        let mut units = 0;
        for (byte, character) in self.text.char_indices() {
            if units >= utf16_offset {
                return byte;
            }
            units += character.len_utf16();
        }
        self.text.len()
    }

    fn byte_range(&self, range: Range<usize>) -> Range<usize> {
        let start = self.byte_offset(range.start);
        start..self.byte_offset(range.end).max(start)
    }

    /// Returns the byte at which the new text starts. Without a range, the text that is being
    /// composed is replaced, or else the new text is added at the end.
    fn replace(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        cx: &mut Context<Self>,
    ) -> usize {
        let end = self.text.len();
        let range = match range {
            Some(range) => self.byte_range(range),
            None => self.composing_from.unwrap_or(end)..end,
        };
        let start = range.start;
        let new_text = new_text
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>();
        self.text.replace_range(range, &new_text);
        cx.notify();
        start
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        match keystroke.key.as_str() {
            "backspace" => {
                if keystroke.modifiers.control {
                    self.text.clear();
                } else {
                    self.text.pop();
                }
                cx.notify();
            }
            "v" if keystroke.modifiers.control => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.replace(None, &text, cx);
                }
            }
            _ => return,
        }
        self.composing_from = None;
        cx.stop_propagation();
    }
}

impl Focusable for SearchField {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EntityInputHandler for SearchField {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.byte_range(range);
        *adjusted_range = Some(self.utf16_offset(range.start)..self.utf16_offset(range.end));
        self.text.get(range).map(ToString::to_string)
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.utf16_offset(self.text.len());
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        let start = self.composing_from?;
        Some(self.utf16_offset(start)..self.utf16_offset(self.text.len()))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.composing_from = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.replace(range, text, cx);
        self.composing_from = None;
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = self.replace(range, new_text, cx);
        self.composing_from = (!new_text.is_empty()).then_some(start);
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The list of an input method opens at the field.
        Some(element_bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for SearchField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let is_focused = self.focus_handle.is_focused(window);
        let field = cx.entity();
        let focus_handle = self.focus_handle.clone();
        let caret = is_focused.then(|| {
            div()
                .flex_none()
                .w(px(1.))
                .h(rems_from_px(16_f32))
                .bg(cx.theme().colors().text)
        });
        let text = if self.text.is_empty() {
            h_flex()
                .min_w_0()
                .children(caret)
                .child(Label::new("Search").color(Color::Muted))
        } else {
            h_flex()
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .child(Label::new(self.text.clone()).single_line().truncate_start()),
                )
                .children(caret)
        };

        field_shape(h_flex(), is_focused, cx)
            .id("search-field")
            .relative()
            .w_full()
            .h(metrics.control_height.rems())
            .px(metrics.control_inset.rems())
            .gap_1()
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .role(Role::SearchInput)
            .aria_label("Search")
            .aria_value(self.text.clone())
            .on_key_down(cx.listener(Self::key_down))
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(text)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| {
                        window.handle_input(
                            &focus_handle,
                            ElementInputHandler::new(bounds, field),
                            cx,
                        );
                    },
                )
                .absolute()
                .size_full(),
            )
    }
}
