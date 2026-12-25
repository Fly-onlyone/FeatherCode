//! Shows a long text: the whole value of a cell, or the SQL of the changes in a grid.

use editor::Editor;
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Render, Window,
};
use language::language_settings::SoftWrap;
use menu::{Cancel, SecondaryConfirm};
use ui::{KeyBinding, Metrics, field_shape, prelude::*};
use workspace::{DismissDecision, ModalView, Workspace};

type OnSave = Box<dyn FnOnce(String, &mut Window, &mut App)>;

pub struct ValueDialog {
    title: SharedString,
    /// As the database has it.
    text: String,
    note: Option<SharedString>,
    editor: Entity<Editor>,
    is_json: bool,
    is_formatted: bool,
    on_save: Option<OnSave>,
    was_warned: bool,
}

pub struct ShownValue {
    pub title: SharedString,
    pub text: String,
    pub note: Option<SharedString>,
    pub is_json: bool,
    /// `None` for a value that can only be read.
    pub on_save: Option<OnSave>,
}

impl ValueDialog {
    pub fn open(
        workspace: &mut Workspace,
        value: ShownValue,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        workspace.toggle_modal(window, cx, |window, cx| {
            let ShownValue {
                title,
                text,
                mut note,
                is_json,
                mut on_save,
            } = value;
            if on_save.is_some() && has_mixed_line_ends(&text) {
                on_save = None;
                note = Some(
                    "This value has line ends of different kinds, which an editor would change. Use a statement to change it."
                        .into(),
                );
            }
            let editor = cx.new(|cx| {
                let mut editor = Editor::multi_line(window, cx);
                editor.set_show_gutter(false, cx);
                editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
                editor.set_text(text.as_str(), window, cx);
                editor.set_read_only(on_save.is_none());
                editor
            });
            Self {
                title,
                text,
                note,
                editor,
                is_json,
                is_formatted: false,
                on_save,
                was_warned: false,
            }
        });
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn is_changed(&self, cx: &App) -> bool {
        self.on_save.is_some()
            && !self.is_formatted
            && self.editor.read(cx).text(cx) != self.text.replace("\r\n", "\n")
    }

    fn save(&mut self, _: &SecondaryConfirm, window: &mut Window, cx: &mut Context<Self>) {
        // The formatted text is only for reading.
        if self.is_formatted {
            self.toggle_formatted(window, cx);
        }
        let mut text = self.editor.read(cx).text(cx);
        if self.text.contains("\r\n") {
            text = text.replace('\n', "\r\n");
        }
        self.was_warned = true;
        if let Some(on_save) = self.on_save.take() {
            on_save(text, window, cx);
        }
        cx.emit(DismissEvent);
    }

    fn toggle_formatted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let is_editable = self.on_save.is_some();
        if self.is_formatted {
            self.is_formatted = false;
        } else {
            let current = self.editor.read(cx).text(cx);
            let formatted = formatted_json(&current);
            let Some(formatted) = formatted else {
                self.note = Some("This is not valid JSON, so it is shown as it is.".into());
                cx.notify();
                return;
            };
            // What the user typed so far comes back with the next press.
            if is_editable {
                self.text = if self.text.contains("\r\n") {
                    current.replace('\n', "\r\n")
                } else {
                    current
                };
            }
            self.is_formatted = true;
            self.editor.update(cx, |editor, cx| {
                editor.set_read_only(false);
                editor.set_text(formatted, window, cx);
                editor.set_read_only(true);
            });
            cx.notify();
            return;
        }
        let text = self.text.clone();
        self.editor.update(cx, |editor, cx| {
            editor.set_read_only(false);
            editor.set_text(text, window, cx);
            editor.set_read_only(!is_editable);
        });
        cx.notify();
    }

    #[cfg(test)]
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }
}

/// Moves lines and spaces only. Numbers and the order of the keys stay as they are.
fn formatted_json(text: &str) -> Option<String> {
    serde_json::from_str::<serde::de::IgnoredAny>(text).ok()?;
    let mut formatted = String::with_capacity(text.len() * 2);
    let mut depth = 0_usize;
    let mut is_in_string = false;
    let mut is_escaped = false;
    let mut characters = text.chars().peekable();
    let new_line = |formatted: &mut String, depth: usize| {
        formatted.push('\n');
        formatted.extend(std::iter::repeat_n("  ", depth));
    };
    while let Some(character) = characters.next() {
        if is_in_string {
            formatted.push(character);
            if is_escaped {
                is_escaped = false;
            } else if character == '\\' {
                is_escaped = true;
            } else if character == '"' {
                is_in_string = false;
            }
            continue;
        }
        match character {
            '"' => {
                is_in_string = true;
                formatted.push(character);
            }
            '{' | '[' => {
                formatted.push(character);
                while characters
                    .next_if(|next| next.is_ascii_whitespace())
                    .is_some()
                {}
                if let Some(end) = characters.next_if(|next| matches!(next, '}' | ']')) {
                    formatted.push(end);
                } else {
                    depth += 1;
                    new_line(&mut formatted, depth);
                }
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                new_line(&mut formatted, depth);
                formatted.push(character);
            }
            ',' => {
                formatted.push(character);
                new_line(&mut formatted, depth);
            }
            ':' => formatted.push_str(": "),
            character if character.is_ascii_whitespace() => {}
            character => formatted.push(character),
        }
    }
    Some(formatted)
}

fn has_mixed_line_ends(text: &str) -> bool {
    text.contains('\r') && text.replace("\r\n", "").contains(['\r', '\n'])
}

impl EventEmitter<DismissEvent> for ValueDialog {}

impl ModalView for ValueDialog {
    fn on_before_dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> DismissDecision {
        if self.was_warned || !self.is_changed(cx) {
            return DismissDecision::Dismiss(true);
        }
        self.was_warned = true;
        self.note = Some("The value is not saved. Cancel again to drop it.".into());
        cx.notify();
        DismissDecision::Pending
    }
}

impl Focusable for ValueDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for ValueDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.editor.focus_handle(cx).is_focused(window);
        let is_editable = self.on_save.is_some();
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("DatabaseValueDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::save))
            .elevation_3(cx)
            .w(rems(48.))
            .max_w(modal_max_width(window))
            .h(rems(32.))
            .max_h(modal_max_height(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_2()
            .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall))
            .children(self.note.clone().map(|note| {
                Label::new(note)
                    .size(LabelSize::Small)
                    .color(Color::Warning)
            }))
            .child(
                field_shape(div(), is_focused, cx)
                    .flex_1()
                    .min_h_0()
                    .p_1p5()
                    .child(self.editor.clone()),
            )
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap(metrics.dialog_button_gap.rems())
                            .child(
                                Button::new("copy-value", "Copy")
                                    .for_dialog()
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let text = this.editor.read(cx).text(cx);
                                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                                    })),
                            )
                            .when(self.is_json, |this| {
                                this.child(
                                    Button::new("format-json", "Format JSON")
                                        .for_dialog()
                                        .toggle_state(self.is_formatted)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.toggle_formatted(window, cx)
                                        })),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap(metrics.dialog_button_gap.rems())
                            .child(
                                Button::new(
                                    "close-value",
                                    if is_editable { "Cancel" } else { "Close" },
                                )
                                .for_dialog()
                                .tab_index(0isize)
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                            )
                            .when(is_editable, |this| {
                                this.child(
                                    Button::new("save-value", "Take Over")
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .tab_index(0isize)
                                        .key_binding(KeyBinding::for_action(&SecondaryConfirm, cx))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.save(&SecondaryConfirm, window, cx)
                                        })),
                                )
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatting_changes_no_number_and_no_text() {
        assert_eq!(
            formatted_json(r#"{"b":1.50,"a":[ ],"c":["x, {y}\"",12345678901234567890]}"#)
                .as_deref(),
            Some(
                "{\n  \"b\": 1.50,\n  \"a\": [],\n  \"c\": [\n    \"x, {y}\\\"\",\n    12345678901234567890\n  ]\n}"
            )
        );
        assert_eq!(formatted_json("{no"), None);
    }

    #[test]
    fn mixed_line_ends_are_found() {
        assert!(!has_mixed_line_ends("a\nb"));
        assert!(!has_mixed_line_ends("a\r\nb"));
        assert!(has_mixed_line_ends("a\r\nb\nc"));
        assert!(has_mixed_line_ends("a\rb"));
    }
}
