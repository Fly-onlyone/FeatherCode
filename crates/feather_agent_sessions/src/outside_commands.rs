//! Sessions that were not started in Feather, among those of Feather: how they come into the list
//! and what the tool window does with them.

use std::rc::Rc;

use agent_client_protocol::v2::schema as acp;
use agent_ui::{
    Agent, SessionConversation, SessionStore, ThreadWork,
    feather_outside_sessions::{
        CLAUDE_IN_TERMINAL, ContinueAs, OutsideSession, continue_outside_session,
        hide_outside_session, is_claude, outside_thread_id, was_started_outside,
    },
    terminal_thread_metadata_store::TerminalThreadMetadataStore,
    thread_metadata_store::ThreadMetadataStore,
};
use anyhow::Result;
use collections::{HashMap, HashSet};
use feather_terminal_agents::{TerminalAgent, claude_sessions::RunningState};
use gpui::{
    App, AsyncWindowContext, Context, Entity, PromptLevel, SharedString, Task, WeakEntity, WindowId,
};
use project::AgentId;
use util::{ResultExt as _, path_list::PathList};

use crate::{
    model::{Elsewhere, RowId, Session},
    outside_sessions::{ConnectedAgent, Running},
    session_list::SessionList,
    session_panel::AgentSessionsPanel,
};

impl SessionList {
    pub fn set_shown(
        &mut self,
        panel: &Entity<AgentSessionsPanel>,
        window: WindowId,
        is_shown: bool,
        cx: &mut Context<Self>,
    ) {
        let was_hidden = self.outside.update(cx, |outside, cx| {
            outside.set_viewer(panel, window, is_shown, cx)
        });
        if was_hidden {
            let list = cx.weak_entity();
            // An agent panel can be updating now.
            cx.defer(move |cx| {
                list.update(cx, |list, cx| list.ask_agents(cx)).log_err();
            });
        }
    }

    /// Asks the agents that run already. None is started for this.
    pub fn ask_agents(&mut self, cx: &mut Context<Self>) {
        let mut agents = Vec::new();
        for panel in self
            .panels
            .values()
            .filter_map(|observed| observed.panel.upgrade())
        {
            let connections = panel.read(cx).connection_store().read(cx);
            let remote = connections
                .project()
                .read(cx)
                .remote_connection_options(cx)
                .cloned();
            agents.extend(connections.connected_agents(cx).into_iter().map(
                |(agent_id, connection)| ConnectedAgent {
                    agent_id,
                    remote: remote.clone(),
                    connection,
                },
            ));
        }
        self.outside
            .update(cx, |outside, cx| outside.ask_agents(agents, cx));
    }

    /// Adds the sessions that Feather has no entry for, and what the agents say about the others.
    pub fn add_outside_sessions(&self, sessions: &mut Vec<Session>, cx: &App) {
        let outside = self.outside.read(cx);
        let (Some(threads), Some(terminals), Some(store)) = (
            ThreadMetadataStore::try_global(cx),
            TerminalThreadMetadataStore::try_global(cx),
            SessionStore::try_global(cx),
        ) else {
            return;
        };
        let (threads, store) = (threads.read(cx), store.read(cx));
        // Until all is there, a session of Feather would look like one of another program, and a
        // hidden one would show.
        if !outside.is_on()
            || !threads.is_loaded()
            || !terminals.read(cx).is_loaded()
            || !store.is_loaded()
        {
            return;
        }
        let is_left_out = |is_print_run: bool| is_print_run && !outside.shows_print_runs();
        let found = outside
            .found()
            .iter()
            .map(|found| (found.session.conversation, found))
            .collect::<HashMap<_, _>>();

        let mut known = HashSet::default();
        sessions.retain_mut(|session| {
            let Some(id) = session.external_id.clone() else {
                return true;
            };
            let conversation = SessionConversation::Thread(outside_thread_id(&session.agent, &id));
            if let Some(found) = found.get(&conversation) {
                // The import puts a session into the archive, where it would be missed here. One
                // that the user archived stays there. A thread that was open once has a time at
                // which it was created.
                let is_only_imported = session.archived
                    && !is_left_out(found.is_print_run)
                    && matches!(session.conversation, SessionConversation::Thread(thread_id)
                    if threads.entry(thread_id).is_some_and(|thread| {
                        thread.created_at.is_none() && thread.interacted_at.is_none()
                    }))
                    && !store.extras(conversation).terminal_archived;
                if is_only_imported {
                    return false;
                }
                session.time = session.time.max(found.session.time);
                session.elsewhere.branch = found.session.branch.clone();
                if was_started_outside(session.conversation, &session.agent, &id) {
                    session.elsewhere.session = Some(found.session.clone());
                    session.project = found.project.clone();
                }
            }
            known.insert(conversation);
            if session.remote.is_none()
                && is_claude(&session.agent)
                && !self.work.contains_key(&session.conversation)
                && let Some(running) = outside.running(&id)
            {
                // A terminal of Feather is no other program.
                let is_own_terminal = running.is_below_feather
                    && !running.is_in_background
                    && matches!(session.conversation, SessionConversation::Terminal(_));
                session.elsewhere.running = (!is_own_terminal).then_some(running.state);
                session.elsewhere.is_in_background = running.is_in_background;
            }
            true
        });

        for found in outside.found() {
            let session = &found.session;
            if known.contains(&session.conversation) {
                continue;
            }
            let extras = store.extras(session.conversation);
            // One that was opened in Feather has an entry there and stays.
            if extras.hidden || is_left_out(found.is_print_run) {
                continue;
            }
            let is_local_claude = is_claude(session.agent_id.as_ref()) && session.remote.is_none();
            let running = is_local_claude
                .then(|| outside.running(&session.session_id))
                .flatten();
            sessions.push(Session {
                conversation: session.conversation,
                project: found.project.clone(),
                folders: PathList::new(std::slice::from_ref(&session.folder)),
                remote: session.remote.clone(),
                title: extras
                    .name
                    .clone()
                    .or_else(|| session.title.clone())
                    .unwrap_or_else(|| "Untitled Session".into()),
                agent: session.agent_id.0.clone(),
                external_id: Some(session.session_id.clone()),
                time: session.time,
                archived: extras.terminal_archived,
                work: ThreadWork::Idle,
                extras,
                elsewhere: Elsewhere {
                    session: Some(session.clone()),
                    is_unopened: true,
                    running: running.map(|running| running.state),
                    is_in_background: running.is_some_and(|running| running.is_in_background),
                    branch: session.branch.clone(),
                },
            });
        }
    }
}

/// Whether the session was not started in Feather, so that Feather does not delete it.
pub(crate) fn began_elsewhere(session: &Session) -> bool {
    session.elsewhere.is_unopened
        || session
            .external_id
            .as_ref()
            .is_some_and(|id| was_started_outside(session.conversation, &session.agent, id))
}

/// Under which name an agent keeps a session.
pub(crate) struct Origin {
    agent: SharedString,
    session_id: SharedString,
    pub is_elsewhere: bool,
}

impl Origin {
    /// Keeps the session off the list from now on.
    pub fn hide(&self, cx: &mut App) {
        // An import can have put it into the archive.
        if let Some(threads) = ThreadMetadataStore::try_global(cx) {
            threads.update(cx, |threads, cx| {
                let session_id = acp::SessionId::new(self.session_id.to_string());
                let imported = threads
                    .entry_by_session(&session_id)
                    .map(|thread| thread.thread_id);
                if let Some(thread_id) = imported {
                    threads.delete(thread_id, cx);
                }
            });
        }
        hide_outside_session(&self.agent, &self.session_id, cx);
    }
}

/// What has to happen before a session opens.
pub(crate) struct OutsideOpening {
    /// The entry that the session gets first.
    entry: Option<(Rc<OutsideSession>, ContinueAs)>,
    /// How the session goes on here.
    form: Option<ContinueAs>,
    /// The user has chosen the form, and not Feather.
    is_form_chosen: bool,
    running: Task<Option<Running>>,
    agent: SharedString,
}

impl OutsideOpening {
    /// Asks when another program has the session open. `None` when the user does not want it then.
    pub async fn continue_as(
        mut self,
        conversation: SessionConversation,
        panel: WeakEntity<AgentSessionsPanel>,
        cx: &mut AsyncWindowContext,
    ) -> Result<Option<SessionConversation>> {
        let mut running = self.running.await;
        if running.is_some_and(|running| running.is_in_background) {
            // A chat would be a second writer, and a terminal joins the one that there is.
            if let Some((_, form)) = &mut self.entry
                && !self.is_form_chosen
            {
                *form = ContinueAs::Terminal;
                self.form = Some(ContinueAs::Terminal);
            }
            if self.form == Some(ContinueAs::Terminal) {
                running = None;
            }
        }
        if let Some(running) = running {
            let agent = &self.agent;
            let does = match running.state {
                RunningState::Working => format!("{agent} works in it there."),
                RunningState::Waiting => format!("{agent} waits for you there."),
                RunningState::Idle | RunningState::Unknown => {
                    format!("{agent} still has it open there.")
                }
            };
            let detail = format!(
                "{does} When two programs write to one session, messages can get lost. Close it \
                 there first, or go on there."
            );
            let answer = cx.prompt(
                PromptLevel::Warning,
                "This session is open in another program. Open it here too?",
                Some(&detail),
                &["Open Anyway", "Cancel"],
            );
            if answer.await != Ok(0) {
                return Ok(None);
            }
        }
        let Some((session, form)) = self.entry else {
            return Ok(Some(conversation));
        };
        let entry = cx.update(|_, cx| continue_outside_session(&session, form, cx))??;
        panel
            .update(cx, |panel, cx| {
                panel.list.update(cx, |list, cx| list.rebuild(cx));
                if panel.selected == Some(RowId::Session(conversation)) {
                    panel.selected = Some(RowId::Session(entry));
                }
                panel.rebuild_rows(cx);
            })
            .log_err();
        Ok(Some(entry))
    }
}

impl AgentSessionsPanel {
    pub(crate) fn is_unopened(&self, conversation: SessionConversation, cx: &App) -> bool {
        self.list
            .read(cx)
            .session(conversation)
            .is_some_and(|session| session.elsewhere.is_unopened)
    }

    fn has_chat_with(&self, agent_id: &AgentId, cx: &App) -> bool {
        self.project
            .read(cx)
            .agent_server_store()
            .read(cx)
            .external_agents()
            .any(|known| known == agent_id)
    }

    /// The forms in which a session that was not started in Feather can go on, the usual one first.
    pub(crate) fn forms_of(&self, session: &Session, cx: &App) -> Vec<ContinueAs> {
        let Some(outside) = &session.elsewhere.session else {
            return Vec::new();
        };
        if !is_claude(outside.agent_id.as_ref()) || outside.remote.is_some() {
            return vec![ContinueAs::Chat];
        }
        if self.has_chat_with(&outside.agent_id, cx) {
            vec![ContinueAs::Chat, ContinueAs::Terminal]
        } else {
            vec![ContinueAs::Terminal]
        }
    }

    /// The agent in a terminal that a session which was never opened would go on with.
    pub(crate) fn terminal_agent_of(
        &self,
        session: &Session,
        cx: &App,
    ) -> Option<&'static TerminalAgent> {
        if session.elsewhere.is_unopened
            && self.forms_of(session, cx).first() == Some(&ContinueAs::Terminal)
        {
            TerminalAgent::by_id(CLAUDE_IN_TERMINAL)
        } else {
            None
        }
    }

    pub(crate) fn prepare_outside(
        &self,
        session: &Session,
        form: Option<ContinueAs>,
        is_loaded: bool,
        cx: &App,
    ) -> OutsideOpening {
        let current_form = match session.conversation {
            _ if session.elsewhere.is_unopened => None,
            SessionConversation::Thread(_) => Some(ContinueAs::Chat),
            SessionConversation::Terminal(_) => Some(ContinueAs::Terminal),
        };
        let is_form_chosen = form.is_some();
        let form = form
            .or(current_form)
            .or_else(|| self.forms_of(session, cx).first().copied());
        let entry = session
            .elsewhere
            .session
            .clone()
            .zip(form)
            .filter(|(_, form)| !is_loaded && Some(*form) != current_form);
        let running = match &session.external_id {
            Some(id) if !is_loaded && session.remote.is_none() && is_claude(&session.agent) => self
                .list
                .read(cx)
                .outside
                .read(cx)
                .check_running(id.clone(), cx),
            _ => Task::ready(None),
        };
        OutsideOpening {
            entry,
            form,
            is_form_chosen,
            running,
            agent: self.agent_of(session, cx).1,
        }
    }

    /// `None` for a session that its agent does not keep under an id.
    pub(crate) fn origin_of(&self, conversation: SessionConversation, cx: &App) -> Option<Origin> {
        let session = self.list.read(cx).session(conversation)?;
        let session_id = session.external_id.clone()?;
        if Agent::from(AgentId::new(session.agent.clone())).is_native() {
            return None;
        }
        Some(Origin {
            is_elsewhere: began_elsewhere(session),
            agent: session.agent.clone(),
            session_id,
        })
    }

    /// Remembers who put a session into the archive: the user, and not the import.
    pub(crate) fn note_archived(
        &mut self,
        targets: &[SessionConversation],
        archive: bool,
        cx: &mut Context<Self>,
    ) {
        let archived = targets
            .iter()
            .filter(|conversation| matches!(conversation, SessionConversation::Thread(_)))
            .filter_map(|conversation| self.origin_of(*conversation, cx))
            .map(|origin| outside_thread_id(&origin.agent, &origin.session_id))
            .map(SessionConversation::Thread)
            .collect::<Vec<_>>();
        if let Some(store) = SessionStore::try_global(cx) {
            store.update(cx, |store, cx| {
                for conversation in archived {
                    store.update_extras(
                        conversation,
                        |extras| extras.terminal_archived = archive,
                        cx,
                    );
                }
            });
        }
    }

    pub(crate) fn set_shows_outside(&mut self, shows: bool, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings.agent.get_or_insert_default().show_outside_sessions = Some(shows);
        });
    }

    pub(crate) fn set_shows_print_runs(&mut self, shows: bool, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            let agent = settings.agent.get_or_insert_default();
            agent.show_claude_print_sessions = Some(shows);
        });
    }
}
