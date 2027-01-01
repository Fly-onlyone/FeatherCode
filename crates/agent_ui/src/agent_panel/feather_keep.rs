//! Feather: sessions that go on when their window closes, although their agent is idle. The user
//! turns that on for a session, or the agent asks for it while it waits for something that Feather
//! cannot see.

use super::*;
use crate::feather_session_store::{KeepSwitched, SessionStore};
use ::feather_agent_tools::{Released, SessionKeeper};
use chrono::Local;
use feather_terminal_agents::TerminalAgent;

const KEEP_RUNNING_LABEL: &str = "Keep Running When Closed";
/// The cup that keeps one awake. A pin already means a session at the top of the list.
pub const KEEP_RUNNING_ICON: IconName = IconName::Coffee;

/// Set where a window can close without its agents. Elsewhere no session is kept.
pub struct ClosedWindowsGoOn;

impl gpui::Global for ClosedWindowsGoOn {}

/// Who keeps a session running while its agent is idle. Neither changes what the other wants.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptRunning {
    /// The switch of the user, which stays on until the user turns it off.
    pub by_user: bool,
    pub by_agent: Option<AgentKeep>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentKeep {
    /// One line.
    pub reason: String,
    /// By the clock of the computer, so that it also passes while the computer sleeps.
    pub until: DateTime<Local>,
}

impl KeptRunning {
    pub fn is_kept(&self) -> bool {
        self.by_user || self.by_agent.is_some()
    }

    /// "Kept running by you", and "Kept running by Claude Code until 18:40: waits for the message".
    pub fn texts(&self, agent: &str) -> Vec<String> {
        let by_user = self.by_user.then(|| "Kept running by you".to_string());
        let by_agent = self.by_agent.as_ref().map(|keep| {
            let AgentKeep { reason, .. } = keep;
            format!("Kept running by {agent} until {}: {reason}", keep.end())
        });
        by_user.into_iter().chain(by_agent).collect()
    }
}

impl AgentKeep {
    pub(super) fn is_over(&self) -> bool {
        self.until <= Local::now()
    }

    /// "18:40", or "Thursday at 18:40" when that is not today.
    pub fn end(&self) -> String {
        let is_today = self.until.date_naive() == Local::now().date_naive();
        let format = if is_today { "%H:%M" } else { "%A at %H:%M" };
        self.until.format(format).to_string()
    }
}

/// Whether the user can keep a session running: a chat, or an agent in a terminal that says what it
/// does. `agent` is the id of the agent.
pub fn can_keep_running(session: SessionConversation, agent: &str, cx: &App) -> bool {
    cx.has_global::<ClosedWindowsGoOn>()
        && match session {
            SessionConversation::Thread(_) => true,
            SessionConversation::Terminal(_) => {
                TerminalAgent::by_id(agent).is_some_and(TerminalAgent::reports_state)
            }
        }
}

pub(crate) fn is_kept_by_user(session: SessionConversation, cx: &App) -> bool {
    cx.has_global::<ClosedWindowsGoOn>()
        && SessionStore::try_global(cx).is_some_and(|store| store.read(cx).keeps_running(session))
}

/// Adds the switch of the user to the menu of a session.
pub(super) fn keep_menu(menu: ContextMenu, session: SessionConversation, cx: &App) -> ContextMenu {
    let is_kept = is_kept_by_user(session, cx);
    let toggle = move |_: &mut Window, cx: &mut App| {
        if let Some(store) = SessionStore::try_global(cx) {
            store.update(cx, |store, cx| {
                store.update_extras(session, |extras| extras.keeps_running = !is_kept, cx);
            });
        }
    };
    menu.item(keep_entry(is_kept).handler(toggle)).separator()
}

/// The check mark stands before the name, so the sign of a kept session comes after it.
pub fn keep_entry(is_kept: bool) -> ContextMenuEntry {
    ContextMenuEntry::new(KEEP_RUNNING_LABEL)
        .toggleable(IconPosition::Start, is_kept)
        .icon(KEEP_RUNNING_ICON)
        .icon_position(IconPosition::End)
        .icon_size(IconSize::Small)
        .icon_color(Color::Muted)
}

pub(super) fn follow_switch(cx: &mut Context<AgentPanel>) {
    if let Some(store) = SessionStore::try_global(cx) {
        cx.subscribe(&store, |panel, _, event: &KeepSwitched, cx| {
            match (event.session, event.is_on) {
                (SessionConversation::Thread(thread_id), true) => {
                    panel.wake_kept_chat(thread_id, cx);
                }
                (SessionConversation::Terminal(terminal_id), false) => {
                    panel.keep_of_silent_agent_ended(terminal_id, cx);
                }
                _ => {}
            }
        })
        .detach();
    }
}

impl AgentPanel {
    /// The process of a chat can have ended for being idle, and nothing could reach its agent.
    fn wake_kept_chat(&mut self, thread_id: ThreadId, cx: &mut Context<Self>) {
        let Some(view) = self.conversation_view_for_id(&thread_id, cx).cloned() else {
            return;
        };
        let Some(thread) = view.read(cx).root_thread(cx) else {
            return;
        };
        let waking = thread.read(cx).wake_agent_process(cx);
        cx.spawn(async move |this, cx| {
            let result = waking.await;
            // The panel is gone, and its chats with it.
            this.update(cx, |this, cx| {
                if let Err(error) = result {
                    let title = view.read(cx).session_title(cx);
                    this.show_terminal_message(
                        format!("“{title}” cannot go on without its window. {error:#}"),
                        cx,
                    );
                }
                cx.emit(AgentPanelEvent::EntryChanged);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn is_in_closed_window(&self, cx: &App) -> bool {
        workspace::feather_hidden_windows::hidden_windows(cx)
            .iter()
            .filter_map(|window| window.read(cx).log_err())
            .flat_map(|multi_workspace| multi_workspace.workspaces())
            .any(|workspace| workspace.entity_id() == self.workspace.entity_id())
    }

    pub(super) fn has_keep_entry(&self, session: SessionConversation, cx: &App) -> bool {
        let agent = match session {
            SessionConversation::Thread(_) => None,
            // It goes on without Feather already.
            SessionConversation::Terminal(terminal_id)
                if self.work_of_joined_session(terminal_id).is_some() =>
            {
                return false;
            }
            SessionConversation::Terminal(terminal_id) => self.terminal_agent(terminal_id),
        };
        can_keep_running(session, agent.map_or("", |agent| agent.id), cx)
    }

    /// How the agent of a terminal keeps its own session running, and no other one.
    pub fn session_keeper(
        &self,
        terminal_id: TerminalId,
        cx: &Context<Self>,
    ) -> Rc<dyn SessionKeeper> {
        Rc::new(TerminalKeeper {
            panel: cx.weak_entity(),
            terminal_id,
        })
    }
}

struct TerminalKeeper {
    panel: WeakEntity<AgentPanel>,
    terminal_id: TerminalId,
}

const SESSION_IS_GONE: &str = "This session has ended.";

impl SessionKeeper for TerminalKeeper {
    fn keep(&self, reason: String, until: DateTime<Local>, cx: &mut App) -> Result<()> {
        self.panel
            .update(cx, |panel, cx| {
                panel.keep_for_agent(self.terminal_id, AgentKeep { reason, until }, cx)
            })
            .context(SESSION_IS_GONE)?
    }

    fn release(&self, cx: &mut App) -> Result<Released> {
        self.panel
            .update(cx, |panel, cx| Released {
                was_kept: panel.end_keep_of_agent(self.terminal_id, cx),
                is_kept_by_user: is_kept_by_user(
                    SessionConversation::Terminal(self.terminal_id),
                    cx,
                ),
            })
            .context(SESSION_IS_GONE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;

    #[test]
    fn test_the_texts_say_who_keeps_a_session_and_until_when() {
        assert!(!KeptRunning::default().is_kept());
        assert!(KeptRunning::default().texts("Claude Code").is_empty());

        // Two days later is another day, whatever time it is now.
        let until = Local::now() + TimeDelta::days(2);
        let kept = KeptRunning {
            by_user: true,
            by_agent: Some(AgentKeep {
                reason: "waits for a message".into(),
                until,
            }),
        };
        assert!(kept.is_kept());
        assert_eq!(
            kept.texts("Claude Code"),
            [
                "Kept running by you".to_string(),
                format!(
                    "Kept running by Claude Code until {}: waits for a message",
                    until.format("%A at %H:%M")
                ),
            ]
        );
    }
}
