//! A dialog that asks for one name.

use editor::{Editor, EditorEvent};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Subscription, Window,
};
use menu::{Cancel, Confirm};
use ui::{field_shape, prelude::*};
use workspace::{ModalView, Workspace};

type OnConfirm = Box<dyn FnOnce(String, &mut Window, &mut App)>;

pub struct NameModal {
    title: SharedString,
    button: SharedString,
    editor: Entity<Editor>,
    on_confirm: Option<OnConfirm>,
    _subscription: Subscription,
}

impl NameModal {
    pub fn open(
        workspace: &mut Workspace,
        title: impl Into<SharedString>,
        button: impl Into<SharedString>,
        text: &str,
        on_confirm: impl FnOnce(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let title = title.into();
        let button = button.into();
        workspace.toggle_modal(window, cx, |window, cx| {
            let editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_text(text, window, cx);
                editor.select_all(&editor::actions::SelectAll, window, cx);
                editor
            });
            let subscription = cx.subscribe(&editor, |_, _, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    cx.notify();
                }
            });
            Self {
                title,
                button,
                editor,
                on_confirm: Some(Box::new(on_confirm)),
                _subscription: subscription,
            }
        });
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.editor.read(cx).text(cx).trim().to_string();
        if name.is_empty() {
            return;
        }
        cx.emit(DismissEvent);
        if let Some(on_confirm) = self.on_confirm.take() {
            on_confirm(name, window, cx);
        }
    }
}

impl EventEmitter<DismissEvent> for NameModal {}
impl ModalView for NameModal {}

impl Focusable for NameModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for NameModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.editor.read(cx).text(cx).trim().is_empty();
        let is_focused = self.editor.focus_handle(cx).is_focused(window);
        v_flex()
            .key_context("FeatherNameModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .elevation_3(cx)
            .w(rems(28.))
            .p_3()
            .gap_3()
            .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall))
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        Label::new("Name")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        field_shape(div().px_2().py_1(), is_focused, cx).child(self.editor.clone()),
                    ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_1()
                    .child(
                        Button::new("cancel", "Cancel")
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("confirm", self.button.clone())
                            .style(ButtonStyle::Filled)
                            .disabled(is_empty)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&Confirm, window, cx)
                            })),
                    ),
            )
    }
}
