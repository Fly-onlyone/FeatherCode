//! Feather: sessions that an agent keeps and that were not started in Feather. The list of sessions
//! shows them as they are. The first time the user opens one, it gets an entry among the sessions of
//! Feather. The id of that entry comes from the id that the agent gave the session, so what the
//! store remembers about the session stays, and Feather knows later that it did not start it.

use std::path::PathBuf;

use acp_thread::AcpThread;
use agent_client_protocol::v2::schema as acp;
use agent_servers::CLAUDE_AGENT_ID;
use anyhow::{Context as _, Result};
use chrono::{DateTime, Utc};
use gpui::{App, SharedString};
use project::{AgentId, WorktreePaths};
use remote::RemoteConnectionOptions;
use sha2::{Digest as _, Sha256};
use workspace::PathList;

use crate::{
    SessionConversation, SessionStore, TerminalId, ThreadId,
    terminal_thread_metadata_store::{
        AgentInTerminal, TerminalThreadMetadata, TerminalThreadMetadataStore,
    },
    thread_metadata_store::{ThreadMetadata, ThreadMetadataStore},
};

/// The id of Claude Code among the agents that run in a terminal.
pub const CLAUDE_IN_TERMINAL: &str = "claude";

/// A session as its agent describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct OutsideSession {
    /// Where the store keeps what the user did with the session.
    pub conversation: SessionConversation,
    /// The agent that shows the session as a chat.
    pub agent_id: AgentId,
    /// The id that the agent gave the session.
    pub session_id: SharedString,
    pub title: Option<SharedString>,
    /// The folder the agent works in, which can be a worktree of `main_folder`.
    pub folder: PathBuf,
    pub main_folder: PathBuf,
    pub remote: Option<RemoteConnectionOptions>,
    pub branch: Option<SharedString>,
    pub created_at: Option<DateTime<Utc>>,
    pub time: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContinueAs {
    Chat,
    Terminal,
}

/// Whether the agent is Claude Code, which has the same sessions as a chat and in a terminal.
pub fn is_claude(agent: &str) -> bool {
    agent == CLAUDE_AGENT_ID || agent == CLAUDE_IN_TERMINAL
}

/// The id that a session has here when it was not started in Feather.
pub fn outside_thread_id(agent: &str, session_id: &str) -> ThreadId {
    let agent = if is_claude(agent) {
        CLAUDE_IN_TERMINAL
    } else {
        agent
    };
    let digest = Sha256::digest(format!("{agent}\n{session_id}"));
    let mut bytes = [0; 16];
    for (byte, value) in bytes.iter_mut().zip(digest) {
        *byte = value;
    }
    ThreadId::from_uuid(uuid::Builder::from_random_bytes(bytes).into_uuid())
}

/// Whether an entry of Feather is about a session that was started elsewhere.
pub fn was_started_outside(
    conversation: SessionConversation,
    agent: &str,
    session_id: &str,
) -> bool {
    let outside = outside_thread_id(agent, session_id);
    match conversation {
        SessionConversation::Thread(thread_id) => thread_id == outside,
        SessionConversation::Terminal(terminal_id) => {
            terminal_id.to_key_string() == outside.to_key_string()
        }
    }
}

/// Whether a chat goes on with a session that was started elsewhere. It can be without messages,
/// because an agent need not show the earlier ones again, and it is still no empty session.
pub(crate) fn continues_outside_session(thread_id: ThreadId, thread: &AcpThread) -> bool {
    let agent_id = thread.connection().agent_id();
    thread_id == outside_thread_id(agent_id.as_ref(), &thread.session_id().0)
}

/// Takes a session off the list for good. Its agent keeps it.
pub fn hide_outside_session(agent: &str, session_id: &str, cx: &mut App) {
    let conversation = SessionConversation::Thread(outside_thread_id(agent, session_id));
    if let Some(store) = SessionStore::try_global(cx) {
        store.update(cx, |store, cx| {
            store.update_extras(conversation, |extras| extras.hidden = true, cx);
        });
    }
}

pub(crate) fn show_outside_sessions_again(threads: &[ThreadMetadata], cx: &mut App) {
    let Some(store) = SessionStore::try_global(cx) else {
        return;
    };
    store.update(cx, |store, cx| {
        for thread in threads {
            let conversation = SessionConversation::Thread(thread.thread_id);
            if store.extras(conversation).hidden {
                store.update_extras(conversation, |extras| extras.hidden = false, cx);
            }
        }
    });
}

/// Gives the session its entry among the sessions of Feather, in the form in which the user wants to
/// go on with it. An entry in the other form is replaced, because one session is there once.
pub fn continue_outside_session(
    session: &OutsideSession,
    form: ContinueAs,
    cx: &mut App,
) -> Result<SessionConversation> {
    const NO_LIST: &str = "The list of saved sessions is missing.";
    let threads = ThreadMetadataStore::try_global(cx).context(NO_LIST)?;
    let terminals = TerminalThreadMetadataStore::try_global(cx).context(NO_LIST)?;

    let outside_id = outside_thread_id(session.agent_id.as_ref(), &session.session_id);
    let outside = SessionConversation::Thread(outside_id);
    let session_id = acp::SessionId::new(session.session_id.to_string());
    let saved_thread = threads.read(cx).entry_by_session(&session_id).cloned();
    let terminal_id = TerminalId::from_key_string(&outside_id.to_key_string())?;
    let saved_terminal = terminals.read(cx).entry(terminal_id).cloned();
    let has_conversation = |terminal: &TerminalThreadMetadata| {
        terminal
            .agent
            .as_ref()
            .and_then(|agent| agent.conversation.as_ref())
            == Some(&session.session_id)
    };
    // The agent of that terminal began another conversation, which keeps the entry.
    let is_terminal_taken = saved_terminal
        .as_ref()
        .is_some_and(|terminal| !has_conversation(terminal));
    let saved_terminal = saved_terminal.filter(has_conversation);

    let store = SessionStore::try_global(cx);
    let extras = |conversation: SessionConversation, cx: &App| {
        store
            .as_ref()
            .map(|store| store.read(cx).extras(conversation))
            .unwrap_or_default()
    };
    let name = extras(outside, cx)
        .name
        .or_else(|| saved_thread.as_ref()?.title_override.clone())
        .or_else(|| saved_terminal.as_ref()?.custom_title.clone());
    let worktree_paths = WorktreePaths::from_path_lists(
        PathList::new(&[&session.main_folder]),
        PathList::new(&[&session.folder]),
    )?;
    let previous = match (&saved_terminal, &saved_thread) {
        (Some(terminal), _) => SessionConversation::Terminal(terminal.terminal_id),
        (None, Some(thread)) => SessionConversation::Thread(thread.thread_id),
        (None, None) => outside,
    };

    let conversation = match form {
        ContinueAs::Chat => SessionConversation::Thread(outside_id),
        ContinueAs::Terminal if is_terminal_taken => {
            SessionConversation::Terminal(TerminalId::new())
        }
        ContinueAs::Terminal => SessionConversation::Terminal(terminal_id),
    };
    if let Some(thread) = saved_thread
        && conversation != SessionConversation::Thread(thread.thread_id)
    {
        threads.update(cx, |threads, cx| threads.delete(thread.thread_id, cx));
    }
    if let Some(terminal) = saved_terminal
        && conversation != SessionConversation::Terminal(terminal.terminal_id)
    {
        terminals.update(cx, |terminals, cx| {
            terminals.delete(terminal.terminal_id, cx)
        });
    }
    match conversation {
        SessionConversation::Thread(thread_id) => {
            let metadata = ThreadMetadata {
                thread_id,
                session_id: Some(session_id),
                agent_id: session.agent_id.clone(),
                title: session.title.clone(),
                title_override: name,
                updated_at: session.time,
                created_at: session.created_at,
                interacted_at: None,
                worktree_paths,
                remote_connection: session.remote.clone(),
                archived: false,
            };
            threads.update(cx, |threads, cx| threads.save(metadata, cx));
        }
        SessionConversation::Terminal(terminal_id) => {
            let metadata = TerminalThreadMetadata {
                terminal_id,
                title: session.title.clone().unwrap_or_default(),
                custom_title: name,
                created_at: session.created_at.unwrap_or(session.time),
                worktree_paths,
                remote_connection: session.remote.clone(),
                working_directory: Some(session.folder.clone()),
                agent: Some(AgentInTerminal {
                    id: CLAUDE_IN_TERMINAL.into(),
                    conversation: Some(session.session_id.clone()),
                }),
            };
            terminals.update(cx, |terminals, cx| terminals.save(metadata, cx));
        }
    }

    if let Some(store) = &store {
        store.update(cx, |store, cx| {
            let kept = store.extras(previous);
            store.update_extras(
                outside,
                |extras| {
                    extras.name = None;
                    extras.terminal_archived = false;
                    extras.hidden = false;
                },
                cx,
            );
            if previous != conversation {
                store.update_extras(
                    conversation,
                    |extras| {
                        extras.pinned_at = kept.pinned_at;
                        extras.group = kept.group;
                        extras.unread = kept.unread;
                        extras.start_commits = kept.start_commits.clone();
                        extras.lines = kept.lines;
                    },
                    cx,
                );
            }
        });
    }
    Ok(conversation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::init_test;
    use gpui::TestAppContext;

    fn session(id: &str) -> OutsideSession {
        let folder = PathBuf::from(util::path!("/code/shop"));
        OutsideSession {
            conversation: SessionConversation::Thread(outside_thread_id(CLAUDE_AGENT_ID, id)),
            agent_id: AgentId::new(CLAUDE_AGENT_ID),
            session_id: id.to_string().into(),
            title: Some("Fix the cart".into()),
            main_folder: folder.clone(),
            folder,
            remote: None,
            branch: None,
            created_at: None,
            time: Utc::now(),
        }
    }

    fn init(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            ThreadMetadataStore::init_global(cx);
            SessionStore::init_global(cx);
        });
        cx.run_until_parked();
    }

    #[test]
    fn test_the_id_is_the_same_as_a_chat_and_in_a_terminal() {
        let chat = outside_thread_id(CLAUDE_AGENT_ID, "one");
        assert_eq!(chat, outside_thread_id(CLAUDE_IN_TERMINAL, "one"));
        assert_ne!(chat, outside_thread_id(CLAUDE_AGENT_ID, "two"));
        assert_ne!(chat, outside_thread_id("codex-acp", "one"));
        assert!(was_started_outside(
            SessionConversation::Thread(chat),
            CLAUDE_IN_TERMINAL,
            "one"
        ));
        assert!(!was_started_outside(
            SessionConversation::Thread(ThreadId::new()),
            CLAUDE_IN_TERMINAL,
            "one"
        ));
    }

    #[gpui::test]
    async fn test_a_session_has_one_entry_in_the_form_that_was_chosen_last(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let session = session("one");
        cx.update(|cx| {
            SessionStore::global(cx).update(cx, |store, cx| {
                store.update_extras(
                    session.conversation,
                    |extras| {
                        extras.pinned_at = Some(Utc::now());
                        extras.name = Some("My cart".into());
                    },
                    cx,
                );
            });
            let entries = |cx: &App| {
                (
                    ThreadMetadataStore::global(cx).read(cx).entries().count(),
                    TerminalThreadMetadataStore::global(cx)
                        .read(cx)
                        .entries()
                        .count(),
                )
            };
            let pinned = |conversation, cx: &App| {
                let store = SessionStore::global(cx);
                store.read(cx).extras(conversation).pinned_at.is_some()
            };

            let chat = continue_outside_session(&session, ContinueAs::Chat, cx).unwrap();
            assert_eq!(chat, session.conversation);
            assert_eq!(entries(cx), (1, 0));
            assert!(pinned(chat, cx));

            let terminal = continue_outside_session(&session, ContinueAs::Terminal, cx).unwrap();
            assert_eq!(entries(cx), (0, 1));
            assert!(pinned(terminal, cx));
            assert!(was_started_outside(terminal, CLAUDE_IN_TERMINAL, "one"));
            let SessionConversation::Terminal(terminal_id) = terminal else {
                panic!("expected a terminal");
            };
            let store = TerminalThreadMetadataStore::global(cx);
            let metadata = store.read(cx).entry(terminal_id).cloned().unwrap();
            assert_eq!(metadata.custom_title, Some("My cart".into()));
            assert_eq!(metadata.working_directory, Some(session.folder.clone()));
            let agent = metadata.agent.unwrap();
            assert_eq!(agent.id, CLAUDE_IN_TERMINAL);
            assert_eq!(agent.conversation, Some("one".into()));

            continue_outside_session(&session, ContinueAs::Chat, cx).unwrap();
            assert_eq!(entries(cx), (1, 0));
            let store = ThreadMetadataStore::global(cx);
            let titles = store.read(cx).entries().map(ThreadMetadata::display_title);
            assert_eq!(titles.collect::<Vec<_>>(), ["My cart"]);
        });
    }

    #[gpui::test]
    async fn test_a_terminal_with_a_new_conversation_keeps_its_entry(cx: &mut TestAppContext) {
        init(cx);
        let session = session("one");
        cx.update(|cx| {
            let first = continue_outside_session(&session, ContinueAs::Terminal, cx).unwrap();
            let SessionConversation::Terminal(terminal_id) = first else {
                panic!("expected a terminal");
            };
            let terminals = TerminalThreadMetadataStore::global(cx);
            terminals.update(cx, |terminals, cx| {
                let mut metadata = terminals.entry(terminal_id).cloned().unwrap();
                metadata.agent = Some(AgentInTerminal {
                    id: CLAUDE_IN_TERMINAL.into(),
                    conversation: Some("after-clear".into()),
                });
                terminals.save(metadata, cx);
            });

            let second = continue_outside_session(&session, ContinueAs::Terminal, cx).unwrap();
            assert_ne!(first, second);
            assert_eq!(terminals.read(cx).entries().count(), 2);
        });
    }

    #[gpui::test]
    async fn test_an_import_makes_place_for_the_session_itself(cx: &mut TestAppContext) {
        init(cx);
        let session = session("one");
        cx.update(|cx| {
            let imported = ThreadMetadata {
                thread_id: ThreadId::new(),
                session_id: Some(acp::SessionId::new("one")),
                agent_id: session.agent_id.clone(),
                title: Some("Fix the cart".into()),
                title_override: Some("Renamed in the archive".into()),
                updated_at: session.time,
                created_at: None,
                interacted_at: None,
                worktree_paths: WorktreePaths::default(),
                remote_connection: None,
                archived: true,
            };
            let threads = ThreadMetadataStore::global(cx);
            threads.update(cx, |threads, cx| threads.save(imported, cx));

            continue_outside_session(&session, ContinueAs::Chat, cx).unwrap();
            let entries = threads.read(cx).entries().cloned().collect::<Vec<_>>();
            assert_eq!(entries.len(), 1);
            assert!(!entries[0].archived);
            assert_eq!(entries[0].display_title(), "Renamed in the archive");
            assert_eq!(
                SessionConversation::Thread(entries[0].thread_id),
                session.conversation
            );
        });
    }

    #[gpui::test]
    async fn test_what_was_hidden_is_shown_again_after_an_import(cx: &mut TestAppContext) {
        init(cx);
        let session = session("one");
        cx.update(|cx| {
            let is_hidden = |cx: &App| {
                let store = SessionStore::global(cx);
                store.read(cx).extras(session.conversation).hidden
            };
            hide_outside_session(CLAUDE_IN_TERMINAL, "one", cx);
            assert!(is_hidden(cx));
            continue_outside_session(&session, ContinueAs::Chat, cx).unwrap();
            hide_outside_session(CLAUDE_AGENT_ID, "one", cx);
            let threads = ThreadMetadataStore::global(cx);
            let entries = threads.read(cx).entries().cloned().collect::<Vec<_>>();
            show_outside_sessions_again(&entries, cx);
            assert!(!is_hidden(cx));
        });
    }
}
