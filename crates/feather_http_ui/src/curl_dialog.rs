//! "Convert cURL to HTTP Request": a command is typed or pasted, and becomes a request.

use crate::{active_document, curl, new_request, show_lost_options};
use editor::Editor;
use feather_http::curl_to_request;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Render, WeakEntity, Window,
};
use menu::{Cancel, Confirm};
use ui::{Metrics, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

pub struct CurlDialog {
    command: Entity<Editor>,
    workspace: WeakEntity<Workspace>,
    error: Option<SharedString>,
}

impl CurlDialog {
    pub fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        let clipboard = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| curl::is_command(text))
            .unwrap_or_default();
        let weak_workspace = cx.weak_entity();
        workspace.toggle_modal(window, cx, |window, cx| Self {
            command: cx.new(|cx| {
                let mut editor = Editor::auto_height(4, 14, window, cx);
                editor.set_placeholder_text("curl https://example.com", window, cx);
                editor.set_text(clipboard, window, cx);
                editor
            }),
            workspace: weak_workspace,
            error: None,
        });
    }

    #[cfg(test)]
    pub fn set_command(&mut self, command: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.command
            .update(cx, |editor, cx| editor.set_text(command, window, cx));
    }

    #[cfg(test)]
    pub fn command(&self, cx: &App) -> String {
        self.command.read(cx).text(cx)
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let command = self.command.read(cx).text(cx);
        let command = command.trim();
        let converted = if curl::is_command(command) {
            curl_to_request(command).map_err(|error| error.to_string())
        } else {
            Err("A cURL command starts with \"curl\" and has an address.".to_string())
        };
        let converted = match converted {
            Ok(converted) => converted,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        // The command stays above the request, as in JetBrains IDEs.
        let mut request: String = command.lines().map(|line| format!("# {line}\n")).collect();
        request.push_str(&converted.request);
        cx.emit(DismissEvent);
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let target = active_document(workspace, cx)
                        .filter(|(_, editor)| !editor.read(cx).read_only(cx));
                    match target {
                        Some((document, editor)) => {
                            new_request::insert_request(&document, &editor, &request, window, cx)
                        }
                        None => feather_templates::open_new_scratch(
                            workspace, "http", request, window, cx,
                        ),
                    }
                    show_lost_options(workspace, &converted.notes, cx);
                })
                .log_err();
        });
    }
}

impl EventEmitter<DismissEvent> for CurlDialog {}
impl ModalView for CurlDialog {}

impl Focusable for CurlDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.command.focus_handle(cx)
    }
}

impl Render for CurlDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("HttpCurlDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(|_: &menu::SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &menu::SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(40.))
            .max_w(modal_max_width(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(Headline::new("Convert cURL to HTTP Request").size(HeadlineSize::XSmall))
            .child(
                div()
                    .w_full()
                    .p_2()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .rounded_md()
                    .child(self.command.clone()),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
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
                        Button::new("convert", "Convert")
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
