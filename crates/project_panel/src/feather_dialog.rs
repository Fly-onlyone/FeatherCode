//! The dialog of Move and Copy.

use editor::actions::{Backtab, Tab};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, SharedString,
    Window,
};
use ui::{Checkbox, Metrics, Modal, ModalFooter, ModalHeader, Section, prelude::*};
use ui_input::InputField;
use workspace::ModalView;

const DIALOG_WIDTH_REMS: f32 = 32.;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TransferAnswer {
    /// The new name, where the dialog asks for one.
    pub name: Option<String>,
    pub directory: String,
    pub search_references: bool,
    pub do_not_ask: bool,
}

pub(crate) struct TransferOptions {
    pub title: SharedString,
    pub message: SharedString,
    pub confirm_label: SharedString,
    /// The name to start with, for the copy of a single file.
    pub name: Option<String>,
    pub directory: String,
    /// Whether "Search for references" is offered.
    pub offers_references: bool,
    /// Whether "Do not ask again" is offered.
    pub offers_do_not_ask: bool,
}

/// Does what the dialog was confirmed for. An error keeps the dialog open and is shown in it.
type OnConfirm = Box<dyn FnMut(TransferAnswer, &mut Window, &mut App) -> Result<(), String>>;

struct CheckOption {
    is_on: bool,
    focus_handle: FocusHandle,
}

pub(crate) struct TransferDialog {
    title: SharedString,
    message: SharedString,
    confirm_label: SharedString,
    name: Option<Entity<InputField>>,
    directory: Entity<InputField>,
    search_references: Option<CheckOption>,
    do_not_ask: Option<CheckOption>,
    cancel_focus_handle: FocusHandle,
    confirm_focus_handle: FocusHandle,
    pub error: Option<SharedString>,
    on_confirm: OnConfirm,
}

impl ModalView for TransferDialog {}

impl EventEmitter<DismissEvent> for TransferDialog {}

impl Focusable for TransferDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name
            .as_ref()
            .unwrap_or(&self.directory)
            .focus_handle(cx)
    }
}

fn input(label: &'static str, text: &str, window: &mut Window, cx: &mut App) -> Entity<InputField> {
    cx.new(|cx| {
        let input = InputField::new(window, cx, label).label(label);
        input.set_text(text, window, cx);
        input
    })
}

impl TransferDialog {
    pub fn new(
        options: TransferOptions,
        on_confirm: impl FnMut(TransferAnswer, &mut Window, &mut App) -> Result<(), String> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let option = |is_on: bool, cx: &mut Context<Self>| CheckOption {
            is_on,
            focus_handle: cx.focus_handle(),
        };
        Self {
            name: options
                .name
                .map(|name| input("New name:", &name, window, cx)),
            directory: input("To directory:", &options.directory, window, cx),
            search_references: options.offers_references.then(|| option(true, cx)),
            do_not_ask: options.offers_do_not_ask.then(|| option(false, cx)),
            title: options.title,
            message: options.message,
            confirm_label: options.confirm_label,
            cancel_focus_handle: cx.focus_handle(),
            confirm_focus_handle: cx.focus_handle(),
            error: None,
            on_confirm: Box::new(on_confirm),
        }
    }

    fn answer(&self, cx: &App) -> TransferAnswer {
        TransferAnswer {
            name: self.name.as_ref().map(|name| name.read(cx).text(cx)),
            directory: self.directory.read(cx).text(cx),
            search_references: self
                .search_references
                .as_ref()
                .is_some_and(|option| option.is_on),
            do_not_ask: self.do_not_ask.as_ref().is_some_and(|option| option.is_on),
        }
    }

    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = self.answer(cx);
        match (self.on_confirm)(answer, window, cx) {
            Ok(()) => cx.emit(DismissEvent),
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    fn on_menu_confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        // Enter does what the focused control does, and confirms from everywhere else.
        if self.cancel_focus_handle.is_focused(window) {
            cx.emit(DismissEvent);
            return;
        }
        for option in [&mut self.search_references, &mut self.do_not_ask]
            .into_iter()
            .flatten()
        {
            if option.focus_handle.is_focused(window) {
                option.is_on = !option.is_on;
                cx.notify();
                return;
            }
        }
        self.confirm(window, cx);
    }

    #[cfg(test)]
    pub fn set_values(
        &mut self,
        name: Option<&str>,
        directory: &str,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let (Some(field), Some(name)) = (&self.name, name) {
            field.update(cx, |field, cx| field.set_text(name, window, cx));
        }
        self.directory
            .update(cx, |field, cx| field.set_text(directory, window, cx));
    }
}

impl Render for TransferDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let checkbox = |id: &'static str,
                        label: &'static str,
                        option: &CheckOption,
                        set: fn(&mut Self) -> &mut Option<CheckOption>,
                        cx: &mut Context<Self>| {
            div()
                .id(id)
                .track_focus(&option.focus_handle)
                .tab_index(0isize)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(option) = set(this) {
                        option.is_on = !option.is_on;
                        cx.notify();
                    }
                }))
                .child(Checkbox::new((id, 0usize), option.is_on.into()).label(label))
        };
        let content = v_flex()
            .gap_3()
            .child(Label::new(self.message.clone()))
            .children(self.name.clone())
            .child(self.directory.clone())
            .children(self.search_references.as_ref().map(|option| {
                checkbox(
                    "search-for-references",
                    "Search for references",
                    option,
                    |this| &mut this.search_references,
                    cx,
                )
            }))
            .children(self.do_not_ask.as_ref().map(|option| {
                checkbox(
                    "do-not-ask-again",
                    "Do not ask again",
                    option,
                    |this| &mut this.do_not_ask,
                    cx,
                )
            }))
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            );
        v_flex()
            .key_context("FeatherProjectDialog")
            .w(rems(DIALOG_WIDTH_REMS))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(Self::on_menu_confirm))
            .on_action(cx.listener(|_, _: &menu::SelectNext, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &menu::SelectPrevious, window, cx| window.focus_prev(cx)))
            // Captured, as a field would otherwise take Tab for indentation.
            .capture_action(cx.listener(|_, _: &Tab, window, cx| {
                cx.stop_propagation();
                window.focus_next(cx);
            }))
            .capture_action(cx.listener(|_, _: &Backtab, window, cx| {
                cx.stop_propagation();
                window.focus_prev(cx);
            }))
            .child(
                Modal::new("feather-transfer", None)
                    .header(
                        ModalHeader::new()
                            .headline(self.title.clone())
                            .show_dismiss_button(true),
                    )
                    .section(Section::new().child(content))
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap(Metrics::get(cx).dialog_button_gap.rems())
                                .child(
                                    Button::new("transfer-cancel", "Cancel")
                                        .for_dialog()
                                        .track_focus(&self.cancel_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                                )
                                .child(
                                    Button::new("transfer-confirm", self.confirm_label.clone())
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .track_focus(&self.confirm_focus_handle)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.confirm(window, cx)
                                        })),
                                ),
                        ),
                    ),
            )
    }
}
