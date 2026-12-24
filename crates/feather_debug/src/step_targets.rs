//! "Smart Step Into": which call of the line to step into.

use gpui::{App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Window};
use project::debugger::session::{Session, ThreadId};
use ui::{ListItem, Modal, ModalHeader, prelude::*};
use workspace::ModalView;

pub struct StepTargetsDialog {
    session: Entity<Session>,
    thread_id: ThreadId,
    targets: Vec<dap::StepInTarget>,
    selected: usize,
    focus_handle: FocusHandle,
}

impl StepTargetsDialog {
    pub fn new(
        session: Entity<Session>,
        thread_id: ThreadId,
        targets: Vec<dap::StepInTarget>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            session,
            thread_id,
            targets,
            selected: 0,
            focus_handle: cx.focus_handle(),
        }
    }

    fn step_into(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(target_id) = self.targets.get(index).map(|target| target.id) else {
            return;
        };
        let thread_id = self.thread_id;
        self.session.update(cx, |session, cx| {
            session.step_into_target(thread_id, target_id, cx)
        });
        cx.emit(DismissEvent);
    }

    fn select_next(&mut self, _: &menu::SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.selected = (self.selected + 1) % self.targets.len().max(1);
        cx.notify();
    }

    fn select_previous(
        &mut self,
        _: &menu::SelectPrevious,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = self.targets.len().max(1);
        self.selected = (self.selected + count - 1) % count;
        cx.notify();
    }

    fn confirm(&mut self, _: &menu::Confirm, _: &mut Window, cx: &mut Context<Self>) {
        self.step_into(self.selected, cx);
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

impl EventEmitter<DismissEvent> for StepTargetsDialog {}

impl Focusable for StepTargetsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ModalView for StepTargetsDialog {}

impl Render for StepTargetsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self
            .targets
            .iter()
            .enumerate()
            .map(|(index, target)| {
                ListItem::new(("step-target", index))
                    .aria_label(target.label.clone())
                    .toggle_state(index == self.selected)
                    .on_click(cx.listener(move |this, _, _, cx| this.step_into(index, cx)))
                    .child(Label::new(target.label.clone()).single_line().truncate())
            })
            .collect::<Vec<_>>();
        v_flex()
            .key_context("FeatherSmartStepInto")
            .track_focus(&self.focus_handle)
            .w(rems(28.))
            .elevation_3(cx)
            .overflow_hidden()
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .child(
                Modal::new("smart-step-into", None)
                    .header(
                        ModalHeader::new()
                            .headline("Smart Step Into")
                            .show_dismiss_button(true),
                    )
                    .child(v_flex().pb_2().children(rows)),
            )
    }
}
