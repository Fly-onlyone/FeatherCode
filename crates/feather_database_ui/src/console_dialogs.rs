//! The values of the parameters of a statement, and the statements that ran before.

use crate::one_line;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Render, ScrollHandle,
    Subscription, Window,
};
use menu::{Cancel, Confirm, SecondaryConfirm, SelectNext, SelectPrevious};
use ui::{ListItem, ListItemSpacing, Metrics, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// How much of a statement a line of the history shows.
const SHOWN_LENGTH: usize = 120;

type OnRun = Box<dyn FnOnce(Vec<(String, String)>, &mut Window, &mut App)>;

pub struct ParameterDialog {
    fields: Vec<(String, Entity<InputField>)>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    on_run: Option<OnRun>,
    /// What the button that takes the values says.
    verb: &'static str,
}

impl ParameterDialog {
    /// Asks for the value of each name. `parameters` holds the names with their last values.
    pub fn open(
        workspace: &mut Workspace,
        parameters: Vec<(String, String)>,
        verb: &'static str,
        on_run: impl FnOnce(Vec<(String, String)>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        workspace.toggle_modal(window, cx, |window, cx| {
            let fields = parameters
                .into_iter()
                .map(|(name, value)| {
                    let input = cx.new(|cx| {
                        let input = InputField::new(window, cx, "NULL, a number or a text")
                            .label(name.clone())
                            .tab_index(0);
                        input.set_text(&value, window, cx);
                        input
                    });
                    (name, input)
                })
                .collect();
            Self {
                fields,
                focus_handle: cx.focus_handle(),
                scroll_handle: ScrollHandle::new(),
                on_run: Some(Box::new(on_run)),
                verb,
            }
        });
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let values = self
            .fields
            .iter()
            .map(|(name, input)| (name.clone(), input.read(cx).text(cx)))
            .collect();
        if let Some(on_run) = self.on_run.take() {
            // The modal is still the focus, which the run moves on.
            window.defer(cx, move |window, cx| on_run(values, window, cx));
        }
        cx.emit(DismissEvent);
    }

    #[cfg(test)]
    pub fn answer(&mut self, values: &[&str], window: &mut Window, cx: &mut Context<Self>) {
        for ((_, input), value) in self.fields.iter().zip(values) {
            input.read(cx).editor().clone().set_text(value, window, cx);
        }
        self.run(window, cx);
    }
}

impl EventEmitter<DismissEvent> for ParameterDialog {}
impl ModalView for ParameterDialog {}

impl Focusable for ParameterDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.fields.first() {
            Some((_, input)) => input.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl Render for ParameterDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("DatabaseParameterDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.run(window, cx)))
            .on_action(cx.listener(|this, _: &SecondaryConfirm, window, cx| this.run(window, cx)))
            .on_action(|_: &SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(30.))
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(Headline::new("Parameters").size(HeadlineSize::XSmall))
            .child(
                Label::new(
                    "NULL, TRUE, FALSE and numbers go in as they are, everything else as a string.",
                )
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
            .child(
                v_flex()
                    .id("parameter-fields")
                    .gap_2()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(self.fields.iter().map(|(_, input)| input.clone())),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel-parameters", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("run-with-parameters", self.verb)
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| this.run(window, cx))),
                    ),
            )
    }
}

type OnChoose = Box<dyn FnOnce(String, &mut Window, &mut App)>;

pub struct HistoryDialog {
    /// The newest first.
    statements: Vec<String>,
    search: Entity<InputField>,
    selected: usize,
    scroll_handle: ScrollHandle,
    on_choose: Option<OnChoose>,
    _subscription: Subscription,
}

impl HistoryDialog {
    pub fn open(
        workspace: &mut Workspace,
        statements: Vec<String>,
        on_choose: impl FnOnce(String, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        workspace.toggle_modal(window, cx, |window, cx| {
            let search =
                cx.new(|cx| InputField::new(window, cx, "Search the statements").tab_index(0));
            let dialog = cx.weak_entity();
            let subscription = search.read(cx).editor().clone().subscribe(
                Box::new(move |event, _, cx| {
                    if event == ErasedEditorEvent::BufferEdited {
                        dialog
                            .update(cx, |this: &mut Self, cx| {
                                this.selected = 0;
                                cx.notify();
                            })
                            .log_err();
                    }
                }),
                window,
                cx,
            );
            Self {
                statements,
                search,
                selected: 0,
                scroll_handle: ScrollHandle::new(),
                on_choose: Some(Box::new(on_choose)),
                _subscription: subscription,
            }
        });
    }

    fn matches(&self, cx: &App) -> Vec<&String> {
        let wanted = self.search.read(cx).text(cx).to_lowercase();
        self.statements
            .iter()
            .filter(|statement| statement.to_lowercase().contains(&wanted))
            .collect()
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let last = self.matches(cx).len().saturating_sub(1);
        self.selected = if forward {
            (self.selected + 1).min(last)
        } else {
            self.selected.saturating_sub(1)
        };
        self.scroll_handle.scroll_to_item(self.selected);
        cx.notify();
    }

    fn choose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(statement) = self
            .matches(cx)
            .get(self.selected)
            .map(|text| (*text).clone())
        else {
            return;
        };
        if let Some(on_choose) = self.on_choose.take() {
            window.defer(cx, move |window, cx| on_choose(statement, window, cx));
        }
        cx.emit(DismissEvent);
    }

    #[cfg(test)]
    pub fn statements(&self) -> &[String] {
        &self.statements
    }
}

impl EventEmitter<DismissEvent> for HistoryDialog {}
impl ModalView for HistoryDialog {}

impl Focusable for HistoryDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.focus_handle(cx)
    }
}

impl Render for HistoryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let matches = self.matches(cx);
        let preview = matches
            .get(self.selected)
            .map(|statement| SharedString::from((*statement).clone()));
        let is_empty = matches.is_empty();
        let lines: Vec<(usize, SharedString)> = matches
            .iter()
            .enumerate()
            .map(|(index, statement)| (index, one_line(statement, SHOWN_LENGTH).into()))
            .collect();
        v_flex()
            .key_context("DatabaseHistoryDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.choose(window, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .elevation_3(cx)
            .w(rems(48.))
            .max_w(modal_max_width(window))
            .h(rems(32.))
            .max_h(modal_max_height(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_2()
            .child(Headline::new("Query History").size(HeadlineSize::XSmall))
            .child(self.search.clone())
            .child(
                v_flex()
                    .id("history-statements")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .when(is_empty, |this| {
                        this.child(
                            Label::new("No statement of this data source is kept.")
                                .color(Color::Muted),
                        )
                    })
                    .children(lines.into_iter().map(|(index, line)| {
                        ListItem::new(("history-statement", index))
                            .aria_label(line.clone())
                            .spacing(ListItemSpacing::Dense)
                            .toggle_state(index == self.selected)
                            .child(Label::new(line).buffer_font(cx).single_line().truncate())
                            .on_click(cx.listener(
                                move |this, event: &gpui::ClickEvent, window, cx| {
                                    this.selected = index;
                                    if event.click_count() > 1 {
                                        this.choose(window, cx);
                                    }
                                    cx.notify();
                                },
                            ))
                    })),
            )
            .child(
                v_flex()
                    .id("history-preview")
                    .h(rems(9.))
                    .flex_none()
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .children(
                        preview.map(|text| Label::new(text).size(LabelSize::Small).buffer_font(cx)),
                    ),
            )
    }
}
