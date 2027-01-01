//! Feather: the sessions of a window that closes, or that was closed while they work.

use super::{
    feather_keep::{KeptRunning, is_kept_by_user},
    *,
};
use crate::{ScheduledJob, ThreadWork};
use acp_thread::RunningCommand;
use agent_servers::TerminalCommands;

/// A thread that is loaded in the panel, or an agent in one of its terminals that says what it does.
#[derive(Clone)]
pub struct PanelSession {
    pub conversation: SessionConversation,
    pub agent: SharedString,
    pub title: SharedString,
    pub work: ThreadWork,
    /// What the agent will do by itself later. They run only while its process runs.
    pub jobs: Vec<ScheduledJob>,
    /// The agent has not said yet whether it has jobs.
    pub may_have_jobs: bool,
    pub kept: KeptRunning,
    pub(super) source: PanelSessionSource,
}

#[derive(Clone)]
pub(super) enum PanelSessionSource {
    Thread {
        view: Entity<ConversationView>,
        /// `None` until the agent has started.
        thread: Option<Entity<AcpThread>>,
    },
    Terminal {
        commands: TerminalCommands,
        shell_process_id: Option<u32>,
    },
}

impl PanelSession {
    pub fn view(&self) -> Option<&Entity<ConversationView>> {
        match &self.source {
            PanelSessionSource::Thread { view, .. } => Some(view),
            PanelSessionSource::Terminal { .. } => None,
        }
    }

    pub fn thread(&self) -> Option<&Entity<AcpThread>> {
        match &self.source {
            PanelSessionSource::Thread { thread, .. } => thread.as_ref(),
            PanelSessionSource::Terminal { .. } => None,
        }
    }

    /// Starts the process of a chat that the user keeps again when it has ended for being idle:
    /// without it, nothing can reach the agent. `None` for every other session.
    pub fn wake_when_kept(&self, cx: &App) -> Option<Task<Result<()>>> {
        let thread = self.thread()?;
        is_kept_by_user(self.conversation, cx).then(|| thread.read(cx).wake_agent_process(cx))
    }

    /// The commands that the agent started and that still run.
    pub fn running_commands(&self, cx: &App) -> Task<Vec<RunningCommand>> {
        match &self.source {
            PanelSessionSource::Thread { thread, .. } => match thread {
                Some(thread) => thread.read(cx).running_commands(cx),
                None => Task::ready(Vec::new()),
            },
            PanelSessionSource::Terminal {
                commands,
                shell_process_id,
            } => commands.running(*shell_process_id, cx),
        }
    }

    /// Those of `running_commands` that no other session can have started.
    pub fn own_commands(&self, cx: &App) -> Task<Vec<RunningCommand>> {
        match self.thread() {
            Some(thread) => Task::ready(thread.read(cx).commands_in_terminals(cx)),
            None => self.running_commands(cx),
        }
    }

    // The view of a thread reads its panel, so the panel must not be updating here.

    /// Sends the message that waited because its text had the focus.
    pub fn send_waiting_message(&self, window: &mut Window, cx: &mut App) {
        if let Some(view) = self.view() {
            view.update(cx, |view, cx| view.send_waiting_message(window, cx));
        }
    }

    /// Says that the agent waits, unless a toast on the screen says so already.
    pub fn show_waits(&self, panel: &Entity<AgentPanel>, window: &mut Window, cx: &mut App) {
        if let Some(view) = self.view() {
            view.update(cx, |view, cx| view.show_waiting_notification(window, cx));
        } else if let SessionConversation::Terminal(terminal_id) = self.conversation {
            panel.update(cx, |panel, cx| {
                panel.show_agent_waits(terminal_id, window, cx);
            });
        }
    }

    /// Leaves the toast that says how the agent ended in the notification center, where the user
    /// finds it after the window is gone.
    pub fn keep_final_notification(&self, panel: &Entity<AgentPanel>, cx: &mut App) {
        if let Some(view) = self.view() {
            view.update(cx, |view, _| view.keep_final_notification());
        } else if let SessionConversation::Terminal(terminal_id) = self.conversation {
            panel.update(cx, |panel, _| {
                panel.keep_final_agent_notification(terminal_id);
            });
        }
    }
}

impl AgentPanel {
    pub fn loaded_sessions(&self, cx: &App) -> Vec<PanelSession> {
        let mut sessions = Vec::<PanelSession>::new();
        for view in self.conversation_views() {
            if sessions.iter().any(|session| session.view() == Some(&view)) {
                continue;
            }
            let conversation = view.read(cx);
            let session = SessionConversation::Thread(conversation.thread_id);
            // Nothing goes on when the agent did not start, or has ended for being idle.
            let has_agent = match conversation.root_thread(cx) {
                Some(thread) => thread.read(cx).runs_agent_process(),
                None => conversation.is_loading(),
            };
            sessions.push(PanelSession {
                conversation: session,
                agent: conversation.agent_name(cx),
                title: conversation.session_title(cx),
                work: conversation.work(cx),
                jobs: conversation
                    .root_thread(cx)
                    .map_or_else(Vec::new, |thread| thread.read(cx).scheduled_jobs()),
                may_have_jobs: false,
                kept: KeptRunning {
                    by_user: has_agent && is_kept_by_user(session, cx),
                    by_agent: None,
                },
                source: PanelSessionSource::Thread {
                    thread: conversation.root_thread(cx),
                    view: view.clone(),
                },
            });
        }
        sessions.extend(self.agent_sessions(cx));
        sessions
    }

    /// Shows a session of this project. Returns false when it no longer exists.
    pub fn show_session(
        &mut self,
        conversation: SessionConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.load_session(conversation, true, window, cx)
    }

    /// Makes a session of this project the one that the panel shows, and starts its agent when it
    /// does not run. Returns false when the session no longer exists.
    pub(super) fn load_session(
        &mut self,
        conversation: SessionConversation,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let terminal_id = match conversation {
            SessionConversation::Thread(thread_id) => {
                return self.show_thread(thread_id, focus, window, cx);
            }
            SessionConversation::Terminal(terminal_id) => terminal_id,
        };
        if self.has_terminal(terminal_id) {
            self.activate_terminal(terminal_id, focus, window, cx);
            return true;
        }
        if self.pending_terminal_spawn == Some(terminal_id) || self.starts_agent(terminal_id) {
            if focus {
                self.request_tab(conversation, true, window, cx);
            }
            return true;
        }
        let saved = TerminalThreadMetadataStore::try_global(cx)
            .and_then(|store| store.read(cx).entry(terminal_id).cloned());
        let Some(mut metadata) = saved else {
            return false;
        };
        // The caller can be updating the workspace, which would be asked for the folder.
        if metadata.working_directory.is_none() {
            metadata.working_directory = self.project.read(cx).first_project_directory(cx);
        }
        self.restore_terminal(
            metadata,
            focus,
            AgentThreadSource::AgentPanel,
            None,
            window,
            cx,
        );
        true
    }

    /// Stops the turn of a session. The agent of a terminal ends, and its conversation can be
    /// continued from the list of threads.
    pub fn stop_session(
        &mut self,
        conversation: SessionConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match conversation {
            SessionConversation::Thread(thread_id) => {
                self.cancel_thread(&thread_id, cx);
            }
            SessionConversation::Terminal(terminal_id) => {
                self.remove_terminals(&[terminal_id], window, cx);
            }
        }
    }

    /// The terminals whose work ends with their window: all but those whose agent says what it does,
    /// those that the user keeps running, and those that have only joined a session. Such an agent
    /// goes on without the window, or is done.
    pub fn terminals_without_reports(&self, cx: &App) -> Vec<Entity<TerminalView>> {
        self.terminals
            .iter()
            .filter(|(terminal_id, _)| {
                !self.is_agent_session(**terminal_id, cx)
                    && self.work_of_joined_session(**terminal_id).is_none()
            })
            .map(|(_, terminal)| terminal.view.clone())
            .collect()
    }

    /// Ends the terminals of the panel with their window, except those of `kept` and of agents that
    /// work or wait. The list of threads keeps them all, as it does when Feather exits.
    pub fn end_terminals(
        &mut self,
        kept: &[SessionConversation],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pending_terminal_spawn = None;
        let ended = self
            .terminals
            .keys()
            .copied()
            .filter(|terminal_id| {
                !kept.contains(&SessionConversation::Terminal(*terminal_id))
                    && !self.agent_is_busy(*terminal_id)
            })
            .collect::<Vec<_>>();
        self.remove_terminals(&ended, window, cx);
        self.forget_unopened_agents(cx);
        let terminals = &self.terminals;
        self.pending_terminal_tasks
            .retain(|terminal_id, _| terminals.contains_key(terminal_id));
    }

    fn remove_terminals(
        &mut self,
        terminal_ids: &[TerminalId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown_terminal = self.active_terminal_id();
        for terminal_id in terminal_ids {
            self.persist_terminal_metadata(*terminal_id, cx);
            self.dismiss_terminal_notifications(*terminal_id, cx);
            self.terminals.remove(terminal_id);
            self.forget_agent(*terminal_id, cx);
        }
        if shown_terminal.is_some_and(|terminal_id| terminal_ids.contains(&terminal_id)) {
            self.base_view = BaseView::Uninitialized;
            self.refresh_base_view_subscriptions(window, cx);
        }
        cx.emit(AgentPanelEvent::EntryChanged);
        cx.notify();
    }

    /// For a window that is shown again: a panel whose terminal ended starts as a new one does.
    pub fn window_shown_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if workspace::session_tabs_enabled(cx) {
            self.continue_shown_sessions(window, cx);
        } else if self.is_active {
            self.ensure_thread_initialized(window, cx);
        }
    }
}
