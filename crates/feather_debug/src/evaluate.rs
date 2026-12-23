//! The "Evaluate Expression" window.

use std::sync::Arc;

use editor::Editor;
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global, SharedString,
    Subscription, Task, Window,
};
use language::Language;
use project::Project;
use ui::{Modal, ModalFooter, ModalHeader, prelude::*};
use workspace::ModalView;

use crate::{DebugTarget, NextExpression, PreviousExpression, ValueTree, value_tree::ValueShown};

const HISTORY_LIMIT: usize = 50;

/// What was evaluated since the start of the program, the newest first.
#[derive(Default)]
struct EvaluationHistory(Vec<SharedString>);

impl Global for EvaluationHistory {}

fn remember(expression: SharedString, cx: &mut App) {
    let history = &mut cx.default_global::<EvaluationHistory>().0;
    history.retain(|other| *other != expression);
    history.insert(0, expression);
    history.truncate(HISTORY_LIMIT);
}

fn history(cx: &App) -> &[SharedString] {
    cx.try_global::<EvaluationHistory>()
        .map(|history| history.0.as_slice())
        .unwrap_or_default()
}

pub struct EvaluateDialog {
    project: Entity<Project>,
    target: DebugTarget,
    expression: Entity<Editor>,
    result: Entity<ValueTree>,
    /// Where in the history the field stands. `None` for what the user typed.
    history_position: Option<usize>,
    _evaluation: Task<()>,
    _result_subscription: Subscription,
}

impl EvaluateDialog {
    pub fn new(
        project: Entity<Project>,
        target: DebugTarget,
        initial_expression: String,
        language: Option<Arc<Language>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let expression = cx.new(|cx| {
            let mut editor = Editor::auto_height(1, 8, window, cx);
            editor.set_placeholder_text("Expression", window, cx);
            if let Some(buffer) = editor.buffer().read(cx).as_singleton() {
                buffer.update(cx, |buffer, cx| buffer.set_language(language, cx));
            }
            editor.set_text(initial_expression.clone(), window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor
        });
        let result = cx.new(|cx| ValueTree::new(target.session.clone(), cx));
        let result_subscription = cx.subscribe(&result, |_, _, _: &ValueShown, cx| cx.notify());
        let mut this = Self {
            project,
            target,
            expression,
            result,
            history_position: None,
            _evaluation: Task::ready(()),
            _result_subscription: result_subscription,
        };
        // What was selected is evaluated at once.
        if !initial_expression.trim().is_empty() {
            this.evaluate(cx);
        }
        this
    }

    pub fn expression(&self) -> &Entity<Editor> {
        &self.expression
    }

    pub fn result(&self) -> &Entity<ValueTree> {
        &self.result
    }

    pub fn evaluate(&mut self, cx: &mut Context<Self>) {
        let expression = self.expression.read(cx).text(cx).trim().to_string();
        if expression.is_empty() {
            return;
        }
        let Some(frame_id) = self.target.current_frame_id(&self.project, cx) else {
            self.result.update(cx, |result, cx| {
                result.set_error(
                    "Expressions are evaluated while the program is paused.".into(),
                    cx,
                )
            });
            return;
        };
        remember(expression.clone().into(), cx);
        self.history_position = None;
        self.result.update(cx, |result, cx| result.set_waiting(cx));
        let response = self.target.session.update(cx, |session, cx| {
            session.evaluate_for_result(
                expression.clone(),
                dap::EvaluateArgumentsContext::Repl,
                Some(frame_id),
                cx,
            )
        });
        let result = self.result.downgrade();
        self._evaluation = cx.spawn(async move |_, cx| {
            let response = response.await;
            // The window may have been closed meanwhile.
            result
                .update(cx, |result, cx| match response {
                    Ok(response) => result.set_value(expression, response, cx),
                    Err(error) => result.set_error(format!("{error:#}"), cx),
                })
                .ok();
        });
        cx.notify();
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        // Enter on a row of the result opens it instead.
        self.evaluate(cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn show_history_entry(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(expression) = history(cx).get(index).cloned() else {
            return;
        };
        self.history_position = Some(index);
        self.expression.update(cx, |editor, cx| {
            editor.set_text(expression.to_string(), window, cx)
        });
        cx.notify();
    }

    fn previous_expression(
        &mut self,
        _: &PreviousExpression,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = match self.history_position {
            Some(position) => position + 1,
            // The newest one is often what the field holds already.
            None => {
                let text = self.expression.read(cx).text(cx);
                usize::from(
                    history(cx)
                        .first()
                        .is_some_and(|first| first.as_ref() == text.trim()),
                )
            }
        };
        self.show_history_entry(index, window, cx);
    }

    fn next_expression(&mut self, _: &NextExpression, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(position) = self.history_position
            && position > 0
        {
            self.show_history_entry(position - 1, window, cx);
        }
    }

    fn render_history(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let entries = history(cx).to_vec();
        if entries.is_empty() {
            return None;
        }
        let entries = entries.into_iter().enumerate().map(|(index, expression)| {
            Button::new(("history", index), expression)
                .label_size(LabelSize::Small)
                .full_width()
                .tab_index(0isize)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.show_history_entry(index, window, cx);
                    this.evaluate(cx);
                }))
        });
        Some(
            v_flex()
                .gap_1()
                .child(
                    Label::new("History")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .child(
                    v_flex()
                        .id("evaluation-history")
                        .max_h(rems(6.))
                        .overflow_y_scroll()
                        .children(entries),
                ),
        )
    }
}

impl EventEmitter<DismissEvent> for EvaluateDialog {}

impl Focusable for EvaluateDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.expression.focus_handle(cx)
    }
}

impl ModalView for EvaluateDialog {}

impl Render for EvaluateDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let border = cx.theme().colors().border;
        let field_background = cx.theme().colors().editor_background;
        v_flex()
            .key_context("FeatherEvaluate")
            .w(rems(36.))
            .max_w(ui::vw(0.96, window))
            .max_h(ui::modal_max_height(window))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::previous_expression))
            .on_action(cx.listener(Self::next_expression))
            .child(
                Modal::new("evaluate-expression", None)
                    .header(
                        ModalHeader::new()
                            .headline("Evaluate Expression")
                            .show_dismiss_button(true),
                    )
                    .child(
                        v_flex()
                            .px_3()
                            .gap_2()
                            .child(
                                div()
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(border)
                                    .bg(field_background)
                                    .on_action(cx.listener(Self::confirm))
                                    .child(self.expression.clone()),
                            )
                            .child(
                                Label::new("Result")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(self.result.clone())
                            .children(self.render_history(cx)),
                    )
                    .footer(
                        ModalFooter::new().end_slot(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("evaluate-close", "Close")
                                        .for_dialog()
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(DismissEvent);
                                        })),
                                )
                                .child(
                                    Button::new("evaluate-run", "Evaluate")
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .tab_index(0isize)
                                        .on_click(cx.listener(|this, _, _, cx| this.evaluate(cx))),
                                ),
                        ),
                    ),
            )
    }
}
