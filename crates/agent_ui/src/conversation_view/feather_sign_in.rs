//! Feather: an agent that needs longer to find out whether the user is signed in than a new chat
//! waits for it. Claude Code runs a program of its own for that, which takes a second or more.

use super::*;

impl ConversationView {
    /// `preflight_auth` waits only a moment for the answer. When it comes later, the chat is open
    /// already and looks ready for a message, which the agent would refuse.
    pub(super) fn watch_sign_in(
        &mut self,
        connection: &Rc<dyn AgentConnection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sign_in_watch = None;
        let can_sign_in = connection
            .auth_methods()
            .iter()
            .any(acp_thread::auth_methods::is_supported);
        let Some(mut status) = connection.auth_status().filter(|_| can_sign_in) else {
            return;
        };
        // An answer that was there before the chat is not news.
        if status.borrow().as_ref().is_some_and(is_answer) {
            return;
        }
        self.sign_in_watch = Some(cx.spawn_in(window, async move |this, cx| {
            if next_answer(&mut status).await != Some(acp_v2::AuthState::Unauthenticated) {
                return;
            }
            let is_shown = cx
                .update(|window, cx| {
                    let connection = this
                        .read_with(cx, |this, cx| this.connection_of_unused_chat(cx))
                        .ok()
                        .flatten()?;
                    Self::handle_auth_required(
                        this.clone(),
                        AuthRequired::new(),
                        connection,
                        None,
                        window,
                        cx,
                    );
                    Some(())
                })
                .log_err()
                .flatten()
                .is_some();
            if !is_shown {
                return;
            }
            while let Some(state) = next_answer(&mut status).await {
                if state != acp_v2::AuthState::Unauthenticated {
                    this.update_in(cx, |this, window, cx| this.signed_in_elsewhere(window, cx))
                        .log_err();
                    return;
                }
            }
        }));
    }

    /// Once a message is on its way, the agent answers it with an error of its own.
    fn connection_of_unused_chat(&self, cx: &App) -> Option<Rc<dyn AgentConnection>> {
        let connected = self.as_connected()?;
        let is_unused = connected.auth_state.is_ok()
            && self.is_session_unused(cx)
            && connected
                .active_view()
                .is_some_and(|view| !view.read(cx).is_loading_contents);
        is_unused.then(|| connected.connection.clone())
    }

    fn signed_in_elsewhere(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let waits_for_sign_in = self
            .as_connected()
            .is_some_and(|connected| !connected.auth_state.is_ok());
        if waits_for_sign_in && self.auth_task.is_none() {
            self.authentication_succeeded(window, cx);
        }
    }

    /// An agent stores nothing about a session that never got a message, so it cannot load the
    /// session that was open while the user signed in.
    pub(super) fn starts_over_after_sign_in(&self, cx: &App) -> bool {
        self.as_connected()
            .is_some_and(|connected| !connected.auth_state.is_ok())
            && self.is_session_unused(cx)
    }

    fn is_session_unused(&self, cx: &App) -> bool {
        !self.connection_key.is_native()
            && self.root_thread(cx).is_some_and(|thread| {
                let thread = thread.read(cx);
                thread.entries().is_empty()
                    && !crate::feather_outside_sessions::continues_outside_session(
                        self.thread_id,
                        thread,
                    )
                    && thread.status() == ThreadStatus::Idle
                    && !thread.has_unsettled_submissions()
            })
    }

    /// What the user has written in the chat and not sent.
    pub(super) fn unsent_content(&self, cx: &App) -> Option<AgentInitialContent> {
        let thread = self.root_thread(cx)?;
        let blocks = thread
            .read(cx)
            .draft_prompt()
            .filter(|blocks| !blocks.is_empty())?
            .to_vec();
        Some(AgentInitialContent::ContentBlock {
            blocks,
            auto_submit: false,
        })
    }
}

fn is_answer(status: &acp_v2::AuthStatusResponse) -> bool {
    matches!(
        status.state,
        acp_v2::AuthState::Authenticated
            | acp_v2::AuthState::Unauthenticated
            | acp_v2::AuthState::NotRequired
    )
}

/// `None` when the connection is gone.
async fn next_answer(
    status: &mut watch::Receiver<Option<acp_v2::AuthStatusResponse>>,
) -> Option<acp_v2::AuthState> {
    loop {
        if let Some(status) = status.recv().await.ok()?.filter(is_answer) {
            return Some(status.state);
        }
    }
}
