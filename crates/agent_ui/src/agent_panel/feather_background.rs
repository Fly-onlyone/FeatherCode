//! Feather: the sessions of a window that closes, or that was closed while they work.

use super::*;
use crate::ThreadWork;

/// A thread that is loaded in the panel.
#[derive(Clone)]
pub struct PanelSession {
    pub thread_id: ThreadId,
    pub agent: SharedString,
    pub title: SharedString,
    pub work: ThreadWork,
    pub view: Entity<ConversationView>,
    /// `None` until the agent has started.
    pub thread: Option<Entity<AcpThread>>,
}

impl AgentPanel {
    pub fn loaded_sessions(&self, cx: &App) -> Vec<PanelSession> {
        let mut sessions = Vec::<PanelSession>::new();
        for view in self.conversation_views() {
            if sessions.iter().any(|session| session.view == view) {
                continue;
            }
            let conversation = view.read(cx);
            sessions.push(PanelSession {
                thread_id: conversation.thread_id,
                agent: conversation.agent_name(cx),
                title: conversation.session_title(cx),
                work: conversation.work(cx),
                thread: conversation.root_thread(cx),
                view: view.clone(),
            });
        }
        sessions
    }

    /// Shows a session of this project. Returns false when it no longer exists.
    pub fn show_session(
        &mut self,
        thread_id: ThreadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.show_thread(thread_id, window, cx)
    }

    pub fn terminal_views(&self) -> Vec<Entity<TerminalView>> {
        self.terminals
            .values()
            .map(|terminal| terminal.view.clone())
            .collect()
    }

    /// Ends the terminals of the panel with their window. The list of threads keeps them, as it
    /// does when Feather exits.
    pub fn end_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_terminal_spawn = None;
        self.pending_terminal_tasks.clear();
        if self.terminals.is_empty() {
            return;
        }
        self.persist_all_terminal_metadata(cx);
        self.dismiss_all_terminal_notifications(cx);
        let shows_terminal = self.active_terminal_id().is_some();
        self.terminals.clear();
        if shows_terminal {
            self.base_view = BaseView::Uninitialized;
            self.refresh_base_view_subscriptions(window, cx);
        }
        cx.emit(AgentPanelEvent::EntryChanged);
        cx.notify();
    }

    /// For a window that is shown again: a panel whose terminal ended starts as a new one does.
    pub fn window_shown_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_active {
            self.ensure_thread_initialized(window, cx);
        }
    }
}
