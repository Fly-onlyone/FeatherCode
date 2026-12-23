//! Feather: what a window that closes needs to know about its threads, and does with them.

use super::*;

/// Whether a thread keeps its window alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadWork {
    /// A turn runs, or a message waits for its turn.
    Working,
    /// The agent goes on when the user permits or answers something.
    WaitingForAnswer,
    /// Nothing goes on by itself. Commands that the agent started can still run.
    Idle,
}

impl ConversationView {
    pub fn work(&self, cx: &App) -> ThreadWork {
        let Some(thread_view) = self.root_thread_view() else {
            return if self.is_loading() && self.starts_with_message {
                ThreadWork::Working
            } else {
                ThreadWork::Idle
            };
        };
        let thread_view = thread_view.read(cx);
        let thread = thread_view.thread.read(cx);
        if self.root_thread_is_waiting_for_input(cx) || thread.is_waiting_for_confirmation() {
            return ThreadWork::WaitingForAnswer;
        }

        // A queue that the user stopped sends nothing, and neither does one whose agent is gone.
        let sends_next_message = thread.status() == ThreadStatus::Idle
            && thread_view
                .message_queue
                .auto_send_candidate(false)
                .is_some();
        let sends_message = thread_view.is_loading_contents
            || sends_next_message
            || (thread.has_unsettled_submissions() && !thread.is_observation_closed());
        let is_generating = thread.status() == ThreadStatus::Generating
            || thread
                .subagents()
                .any(|subagent| subagent.read(cx).status() == ThreadStatus::Generating);
        if is_generating || sends_message {
            ThreadWork::Working
        } else {
            ThreadWork::Idle
        }
    }

    /// The name that toasts and the tray show.
    pub fn agent_name(&self, cx: &App) -> SharedString {
        self.notification_agent_name(cx)
    }

    /// The name of the session, as the list of threads shows it.
    pub fn session_title(&self, cx: &App) -> SharedString {
        self.title_override(cx).unwrap_or_else(|| self.title(cx))
    }

    /// Sends the message that waited because its text had the focus. A window without a user keeps
    /// no text focused.
    pub fn send_waiting_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(thread_view) = self.root_thread_view() else {
            return;
        };
        thread_view.update(cx, |thread_view, cx| {
            if thread_view
                .message_queue
                .auto_send_candidate(false)
                .is_some()
            {
                thread_view.send_queued_message_after_generation_stopped(false, window, cx);
            }
        });
    }

    /// Leaves the toast that says how the agent ended in the notification center, where the user
    /// finds it after the window is gone.
    pub fn keep_final_notification(&mut self) {
        if !self.notification_for_action {
            self.notification_tag = None;
            self.notification_subscriptions.clear();
        }
    }

    /// Says that the agent waits, unless a toast on the screen says so already.
    pub fn show_waiting_notification(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.notification_for_action {
            self.notify_for_action("Waiting for your answer", window, cx);
        }
    }
}
