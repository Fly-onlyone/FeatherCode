//! The popup of "Quick Evaluate": the value of an expression at the caret.

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window,
};
use project::Project;
use ui::prelude::*;

use crate::{DebugTarget, ValueTree};

pub struct QuickEvaluatePopup {
    expression: SharedString,
    result: Entity<ValueTree>,
    focus_handle: FocusHandle,
    _evaluation: Task<()>,
    _focus_out: Subscription,
}

impl QuickEvaluatePopup {
    pub fn new(
        project: Entity<Project>,
        target: DebugTarget,
        expression: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let result = cx.new(|cx| ValueTree::new(target.session.clone(), cx));
        let focus_handle = cx.focus_handle();
        let focus_out = cx.on_focus_out(&focus_handle, window, |_, _, _, cx| {
            cx.emit(DismissEvent);
        });
        let evaluation = match target.current_frame_id(&project, cx) {
            Some(frame_id) => {
                result.update(cx, |result, cx| result.set_waiting(cx));
                let response = target.session.update(cx, |session, cx| {
                    session.evaluate_for_result(
                        expression.clone(),
                        dap::EvaluateArgumentsContext::Repl,
                        Some(frame_id),
                        cx,
                    )
                });
                let result = result.downgrade();
                let name = expression.clone();
                cx.spawn(async move |_, cx| {
                    let response = response.await;
                    // The popup may be gone meanwhile.
                    result
                        .update(cx, |result, cx| match response {
                            Ok(response) => result.set_value(name, response, cx),
                            Err(error) => result.set_error(format!("{error:#}"), cx),
                        })
                        .ok();
                })
            }
            None => {
                result.update(cx, |result, cx| {
                    result.set_error(
                        "Expressions are evaluated while the program is paused.".into(),
                        cx,
                    )
                });
                Task::ready(())
            }
        };
        Self {
            expression: expression.into(),
            result,
            focus_handle,
            _evaluation: evaluation,
            _focus_out: focus_out,
        }
    }

    pub fn result(&self) -> &Entity<ValueTree> {
        &self.result
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for QuickEvaluatePopup {}

impl Focusable for QuickEvaluatePopup {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.result.focus_handle(cx)
    }
}

impl Render for QuickEvaluatePopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .id("quick-evaluate")
            .key_context("FeatherQuickEvaluate")
            .track_focus(&self.focus_handle)
            .occlude()
            .elevation_2(cx)
            .w(rems(28.))
            .py_2()
            .gap_1()
            .on_action(cx.listener(Self::cancel))
            .child(
                div().px_2().child(
                    Label::new(self.expression.clone())
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .single_line()
                        .truncate(),
                ),
            )
            .child(self.result.clone())
    }
}
