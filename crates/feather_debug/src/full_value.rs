//! A long value in full.

use editor::Editor;
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Window,
};
use ui::{Modal, ModalFooter, ModalHeader, prelude::*};
use workspace::ModalView;

pub struct FullValueDialog {
    name: SharedString,
    value: Entity<Editor>,
}

impl FullValueDialog {
    pub fn new(
        name: SharedString,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let value = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 24, window, cx);
            editor.set_text(value, window, cx);
            editor.set_read_only(true);
            editor.set_soft_wrap_mode(language::language_settings::SoftWrap::EditorWidth, cx);
            editor
        });
        Self { name, value }
    }

    pub fn text(&self, cx: &App) -> String {
        self.value.read(cx).text(cx)
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for FullValueDialog {}

impl Focusable for FullValueDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.value.focus_handle(cx)
    }
}

impl ModalView for FullValueDialog {}

impl Render for FullValueDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().colors().border;
        v_flex()
            .key_context("FeatherFullValue")
            .w(rems(40.))
            .max_w(ui::modal_max_width(window))
            .max_h(ui::modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::cancel))
            .child(
                Modal::new("full-value", None)
                    .header(
                        ModalHeader::new()
                            .headline(self.name.clone())
                            .show_dismiss_button(true),
                    )
                    .child(
                        div()
                            .mx_3()
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(border)
                            .child(self.value.clone()),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("full-value-copy", "Copy")
                                        .for_dialog()
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                this.text(cx),
                                            ));
                                        })),
                                )
                                .child(
                                    Button::new("full-value-close", "Close")
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(DismissEvent);
                                        })),
                                ),
                        ),
                    ),
            )
    }
}
