//! What a request asks while it is on its way.

use futures::channel::oneshot;
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PromptLevel, Render, Window,
};
use menu::{Cancel, Confirm};
use std::path::Path;
use ui::{Metrics, prelude::*};
use ui_input::InputField;
use workspace::{ModalView, Workspace};

pub async fn allow_write(path: &Path, cx: &mut AsyncWindowContext) -> bool {
    let answer = cx.prompt(
        PromptLevel::Warning,
        &format!("Write the response to {}?", path.display()),
        Some("This place is outside the project, or Git uses it. The server decides what the file will contain."),
        &["Write", "Cancel"],
    );
    answer.await == Ok(0)
}

/// The address comes from an environment file, so only a web page is opened.
pub fn open_browser(url: &str, cx: &mut AsyncWindowContext) -> Result<(), String> {
    let is_web_page = ["https://", "http://"].iter().any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    });
    if !is_web_page {
        return Err("the sign-in address is not a web page".to_string());
    }
    cx.update(|_, cx| cx.open_url(url))
        .map_err(|_| "the window is closed".to_string())
}

/// Asks for the passphrase of a client certificate. The session keeps it in memory.
pub struct PassphrasePrompt {
    certificate: SharedString,
    input: Entity<InputField>,
    answer: Option<oneshot::Sender<String>>,
}

impl PassphrasePrompt {
    /// The answer never comes when the user closes the question.
    pub fn open(
        workspace: &mut Workspace,
        certificate: &Path,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> oneshot::Receiver<String> {
        let (answer, receiver) = oneshot::channel();
        let certificate = certificate
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        workspace.toggle_modal(window, cx, |window, cx| Self {
            certificate: certificate.into(),
            input: cx.new(|cx| {
                InputField::new(window, cx, "Passphrase")
                    .label("Passphrase")
                    .masked(true)
                    .tab_index(0)
            }),
            answer: Some(answer),
        });
        receiver
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        let passphrase = self.input.read(cx).text(cx);
        if let Some(answer) = self.answer.take() {
            // The request was cancelled in the meantime when this fails.
            answer.send(passphrase).ok();
        }
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for PassphrasePrompt {}
impl ModalView for PassphrasePrompt {}

impl Focusable for PassphrasePrompt {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl Render for PassphrasePrompt {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("HttpPassphrasePrompt")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(28.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(
                Headline::new(format!(
                    "The client certificate “{}” needs its passphrase.",
                    self.certificate
                ))
                .size(HeadlineSize::XSmall),
            )
            .child(self.input.clone())
            .child(
                Label::new("It is kept in memory until the project is closed.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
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
                        Button::new("send", "Send")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&Confirm, window, cx)
                            })),
                    ),
            )
    }
}
