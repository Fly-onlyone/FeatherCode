use agent_client_protocol::v2::schema as acp_v2;
use anyhow::Result;
use gpui::{App, Global, Task};
use terminal::TaskStatus;

use crate::{AcpThread, ElicitationStatus, ThreadStatus};

/// Says whether the user keeps a session running. Set by the crate that saves it.
pub struct KeptByUser(pub fn(&acp_v2::SessionId, &App) -> bool);

impl Global for KeptByUser {}

impl AcpThread {
    /// Whether something can reach the agent of this session now, without a message of the user.
    pub fn runs_agent_process(&self) -> bool {
        self.connection().runs_session(self.session_id())
    }

    /// Starts the process again when it has ended for being idle.
    pub fn wake_agent_process(&self, cx: &App) -> Task<Result<()>> {
        self.connection().wake_session(self.session_id(), cx)
    }

    /// Whether something goes on for which the process of the agent has to stay: a turn, a question
    /// to the user, a job that the agent has planned, or a terminal that it asked for. The user can
    /// also want it to stay. Commands that the agent runs itself are not known here, see
    /// `AcpThread::running_commands`.
    pub fn needs_agent_process(&self, cx: &App) -> bool {
        self.status() != ThreadStatus::Idle
            || self.has_unsettled_submissions()
            || !self.permission_requests.is_empty()
            || !self.scheduled_jobs().is_empty()
            || cx
                .try_global::<KeptByUser>()
                .is_some_and(|is_kept| is_kept.0(self.session_id(), cx))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentConnection as _, StubAgentConnection};
    use gpui::TestAppContext;
    use project::{FakeFs, Project};
    use settings::SettingsStore;
    use std::{path::Path, rc::Rc};
    use util::path_list::PathList;

    struct Kept(Vec<acp_v2::SessionId>);

    impl Global for Kept {}

    #[gpui::test]
    async fn the_agent_of_a_session_that_the_user_keeps_does_not_end(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut settings = SettingsStore::test(cx);
            settings.register_setting::<feature_flags::FeatureFlagsSettings>();
            cx.set_global(settings);
        });
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        let connection = StubAgentConnection::new();
        let thread = cx
            .update(|cx| {
                Rc::new(connection).new_session(project, PathList::new(&[Path::new("/test")]), cx)
            })
            .await
            .unwrap();
        let needs_process =
            |cx: &TestAppContext| thread.read_with(cx, |thread, cx| thread.needs_agent_process(cx));
        assert!(!needs_process(cx));

        cx.update(|cx| {
            cx.set_global(Kept(Vec::new()));
            cx.set_global(KeptByUser(|session, cx| {
                cx.global::<Kept>().0.contains(session)
            }));
        });
        assert!(!needs_process(cx));
        let session = thread.read_with(cx, |thread, _| thread.session_id().clone());
        cx.update(|cx| cx.set_global(Kept(vec![session])));
        assert!(needs_process(cx));
        cx.update(|cx| cx.set_global(Kept(Vec::new())));
        assert!(!needs_process(cx));
    }
}
