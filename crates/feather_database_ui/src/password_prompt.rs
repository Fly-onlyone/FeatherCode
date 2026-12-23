//! Asks for the password of a data source when a connection needs one.

use feather_database::Password;
use futures::channel::oneshot;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, Window,
};
use menu::{Cancel, Confirm};
use ui::{Metrics, SwitchField, ToggleState, prelude::*};
use ui_input::InputField;
use workspace::{ModalView, Workspace};

pub struct PasswordAnswer {
    pub password: Password,
    pub remembers: bool,
}

pub struct PasswordPrompt {
    source_name: SharedString,
    user: String,
    message: Option<SharedString>,
    input: Entity<InputField>,
    remembers: bool,
    answer: Option<oneshot::Sender<PasswordAnswer>>,
}

impl PasswordPrompt {
    /// The answer never comes when the user closes the question.
    pub fn open(
        workspace: &mut Workspace,
        source_name: SharedString,
        user: String,
        message: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> oneshot::Receiver<PasswordAnswer> {
        let (answer, receiver) = oneshot::channel();
        workspace.toggle_modal(window, cx, |window, cx| Self {
            source_name,
            user,
            message,
            input: cx.new(|cx| {
                InputField::new(window, cx, "Password")
                    .label("Password")
                    .masked(true)
                    .tab_index(0)
            }),
            remembers: false,
            answer: Some(answer),
        });
        receiver
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let password = Password::new(self.input.read(cx).text(cx));
        if let Some(answer) = self.answer.take() {
            // The connection was cancelled in the meantime when this fails.
            answer
                .send(PasswordAnswer {
                    password,
                    remembers: self.remembers,
                })
                .ok();
        }
        cx.emit(DismissEvent);
    }

    #[cfg(test)]
    pub fn answer(
        &mut self,
        password: &str,
        remembers: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.input
            .read(cx)
            .editor()
            .clone()
            .set_text(password, window, cx);
        self.remembers = remembers;
        self.confirm(&Confirm, window, cx);
    }
}

impl EventEmitter<DismissEvent> for PasswordPrompt {}
impl ModalView for PasswordPrompt {}

impl Focusable for PasswordPrompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for PasswordPrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let question = if self.user.is_empty() {
            format!("“{}” needs a password.", self.source_name)
        } else {
            format!(
                "“{}” needs the password of {}.",
                self.source_name, self.user
            )
        };
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("DatabasePasswordPrompt")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(28.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(Headline::new(question).size(HeadlineSize::XSmall))
            .children(self.message.clone().map(|message| {
                Label::new(message)
                    .size(LabelSize::Small)
                    .color(Color::Error)
            }))
            .child(self.input.clone())
            .child(
                SwitchField::new(
                    "remember-password",
                    Some("Remember the password on this computer"),
                    Some(
                        "It is kept in the credential store of the system, never in a file of the project."
                            .into(),
                    ),
                    self.remembers,
                    cx.listener(|this, state: &ToggleState, _, cx| {
                        this.remembers = *state == ToggleState::Selected;
                        cx.notify();
                    }),
                )
                .tab_index(0),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel", "Cancel").for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("connect", "Connect").for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&Confirm, window, cx)
                            })),
                    ),
            )
    }
}
