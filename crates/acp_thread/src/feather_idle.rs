use gpui::App;
use terminal::TaskStatus;

use crate::{AcpThread, ElicitationStatus, ThreadStatus};

impl AcpThread {
    /// Whether something goes on for which the process of the agent has to stay: a turn, a question
    /// to the user, a job that the agent has planned, or a terminal that it asked for. Commands that the agent runs itself are
    /// not known here, see `AcpThread::running_commands`.
    pub fn needs_agent_process(&self, cx: &App) -> bool {
        self.status() != ThreadStatus::Idle
            || self.has_unsettled_submissions()
            || !self.permission_requests.is_empty()
            || !self.scheduled_jobs().is_empty()
            || self.background_work().is_some_and(|work| !work.is_empty())
            || self
                .elicitations
                .elicitations()
                .iter()
                .any(|elicitation| matches!(elicitation.status, ElicitationStatus::Pending { .. }))
            || self.terminals.values().any(|terminal| {
                terminal
                    .read(cx)
                    .inner()
                    .read(cx)
                    .task()
                    .is_some_and(|task| task.status == TaskStatus::Running)
            })
    }
}
