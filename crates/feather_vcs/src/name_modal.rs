//! A dialog that asks for one name.

use editor::{
    Editor, EditorEvent,
    actions::{Backtab, Tab},
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, IntoElement, Render,
    SharedString, Subscription, Window,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use ui::{Metrics, field_shape, prelude::*};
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
        let focus_handle = self.editor.focus_handle(cx);
        let is_focused = focus_handle.is_focused(window);
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("FeatherNameModal")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Enter on a button presses that button and nothing else.
                if this.editor.focus_handle(cx).is_focused(window) {
                    this.confirm(&Confirm, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|_, _: &SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &SelectPrevious, window, cx| window.focus_prev(cx)))
            // Captured, as the field would otherwise take Tab for indentation.
            .capture_action(cx.listener(|_, _: &Tab, window, cx| {
                cx.stop_propagation();
                window.focus_next(cx);
            }))
            .capture_action(cx.listener(|_, _: &Backtab, window, cx| {
                cx.stop_propagation();
                window.focus_prev(cx);
            }))
            .elevation_3(cx)
            .w(rems(28.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall))
            .child(
                v_flex()
                    .gap(metrics.dialog_label_gap.rems())
                    .child(
                        Label::new("Name")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        field_shape(v_flex().justify_center(), is_focused, cx)
                            // An editor is no tab stop by itself.
                            .track_focus(&focus_handle.tab_index(0).tab_stop(true))
                            .min_h(metrics.control_height.rems())
                            .px(metrics.control_inset.rems())
                            .child(self.editor.clone()),
                    ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("confirm", self.button.clone())
                            .for_dialog()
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
