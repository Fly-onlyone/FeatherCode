//! Feather: starts agent sessions, puts text into them, and shows the toasts of terminal sessions.

use super::{feather_agent_terminals::AgentTerminalRequest, *};
use feather_terminal_agents::{TerminalAgent, TerminalAgentOptions};
use futures::StreamExt as _;
use std::{cell::Cell, rc::Rc};
use terminal::Terminal;
use workspace::TabPlacement;

/// How long an agent in a terminal gets to start before its task is handed back to the user.
const TERMINAL_AGENT_START_TIMEOUT: Duration = Duration::from_secs(60);
const THREAD_START_TIMEOUT: Duration = Duration::from_secs(60);
/// Between a pasted text and the key that sends it. An agent can take both for one paste otherwise.
pub(super) const SEND_DELAY: Duration = Duration::from_millis(500);
/// Until the agent says that it has the text. It can take long to say so, and a key at an empty input
/// does nothing.
pub(super) const SEND_INTERVAL: Duration = Duration::from_secs(3);
const SEND_ATTEMPTS: usize = 20;
/// Programs often ring the bell together with a notification that says more.
const REPEATED_NOTIFICATION_INTERVAL: Duration = Duration::from_secs(1);

/// The conversation of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionConversation {
    Thread(ThreadId),
    Terminal(TerminalId),
}

/// A session in a terminal, as it starts.
pub struct SessionTerminal {
    /// `None` for the agent that the user's setting starts.
    pub agent: Option<&'static TerminalAgent>,
    /// These count only for an agent that is named.
    pub options: TerminalAgentOptions,
    /// An empty title leaves the name to the terminal.
    pub title: SharedString,
    /// Goes into the agent's input as soon as it takes text. Without a task the agent waits for the
    /// user.
    pub task: String,
    /// Sends the task as well, if the agent says when it is ready.
    pub sends_task: bool,
    pub working_directory: PathBuf,
    /// Otherwise the session opens behind what the user does, and the panel keeps the session that
    /// it shows.
    pub focus: bool,
}

/// The task of a new session, until an agent in its terminal can take it.
pub(super) struct PendingTask {
    text: String,
    is_sent: bool,
}

/// What happened to text that was sent to a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextDelivery {
    Sent,
    /// The agent is busy and gets the text after its current turn.
    Queued,
    /// The text is in the input of a terminal, and the user presses Enter.
    Inserted,
}

impl AgentPanel {
    /// Whether the open project is the worktree of a session.
    pub(super) fn is_session(&self, cx: &App) -> bool {
        self.project.read(cx).visible_worktrees(cx).any(|worktree| {
            git_ui_core::feather_session_records::session_at(&worktree.read(cx).abs_path(), cx)
                .is_some()
        })
    }

    /// Starts a thread with the task as its first message and shows it.
    pub fn start_session_thread(
        &mut self,
        agent: Agent,
        title: SharedString,
        task: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> SessionConversation {
        let thread_id = self.create_thread_with_options(
            CreateThreadOptions {
                title: Some(title),
                initial_content: Some(AgentInitialContent::ContentBlock {
                    blocks: text_blocks(task),
                    auto_submit: true,
                }),
                agent: Some(agent.clone()),
                model: None,
                work_dirs: None,
            },
            AgentThreadSource::AgentPanel,
            window,
            cx,
        );
        self.load_agent_thread(
            agent,
            thread_id,
            None,
            None,
            true,
            AgentThreadSource::AgentPanel,
            window,
            cx,
        );
        SessionConversation::Thread(thread_id)
    }

    /// Starts a terminal for an agent that runs in one.
    pub fn start_session_terminal(
        &mut self,
        session: SessionTerminal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<SessionConversation> {
        anyhow::ensure!(
            self.supports_terminal(cx),
            "This project cannot run a terminal."
        );
        let SessionTerminal {
            agent,
            options,
            title,
            task,
            sends_task,
            working_directory,
            focus,
        } = session;
        let terminal_id = TerminalId::new();
        let has_task = !task.is_empty();
        let sends_task =
            has_task && sends_task && agent.is_some_and(TerminalAgent::says_when_ready);
        let prompt = sends_task.then(|| task.clone());
        if has_task {
            let task = PendingTask {
                text: task,
                is_sent: sends_task,
            };
            self.pending_terminal_tasks.insert(terminal_id, task);
        }
        let title = (!title.is_empty()).then_some(title);
        let initial_title = match (&title, agent) {
            (None, Some(agent)) => Some(agent.name.into()),
            _ => None,
        };

        match agent {
            Some(agent) => self.open_agent_terminal(
                AgentTerminalRequest {
                    terminal_id,
                    agent,
                    conversation: None,
                    options,
                    working_directory: Some(working_directory),
                    custom_title: title,
                    initial_title,
                    created_at: None,
                    prompt,
                    select: focus,
                    focus,
                    source: AgentThreadSource::AgentPanel,
                },
                window,
                cx,
            ),
            None => self.place_terminal(
                terminal_id,
                Some(working_directory),
                title,
                None,
                None,
                focus,
                focus,
                AgentThreadSource::AgentPanel,
                window,
                cx,
            )?,
        }

        let conversation = SessionConversation::Terminal(terminal_id);
        if !focus {
            self.request_tab(conversation, TabPlacement::Behind, window, cx);
        }
        // Nobody has to be told about a task that is sent as soon as the user answered the agent's
        // questions about the folder.
        if !has_task || sends_task {
            return Ok(conversation);
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(TERMINAL_AGENT_START_TIMEOUT)
                .await;
            let message = match agent {
                Some(agent) => format!(
                    "{} was not ready in time, so the task was not put into it.",
                    agent.name
                ),
                None => {
                    "No agent started in the terminal, so the task was not put into it.".to_string()
                }
            };
            this.update(cx, |this, cx| this.give_task_back(terminal_id, message, cx))
                .log_err();
        })
        .detach();
        Ok(conversation)
    }

    /// Opens a terminal, and shows it if it is selected.
    pub(super) fn place_terminal(
        &mut self,
        terminal_id: TerminalId,
        working_directory: Option<PathBuf>,
        custom_title: Option<SharedString>,
        initial_title: Option<SharedString>,
        created_at: Option<DateTime<Utc>>,
        select: bool,
        focus: bool,
        source: AgentThreadSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        #[cfg(any(test, feature = "test-support"))]
        self.insert_display_only_terminal(
            terminal_id,
            working_directory,
            custom_title,
            initial_title,
            created_at,
            select,
            focus,
            true,
            source,
            window,
            cx,
        )?;
        #[cfg(not(any(test, feature = "test-support")))]
        self.spawn_terminal(
            terminal_id,
            working_directory,
            custom_title,
            initial_title,
            created_at,
            select,
            focus,
            true,
            source,
            window,
            cx,
        );
        Ok(())
    }

    /// Nothing is typed into a shell on a guess, so without an agent the user gets the task back.
    fn give_task_back(&mut self, terminal_id: TerminalId, message: String, cx: &mut Context<Self>) {
        let Some(task) = self.pending_terminal_tasks.remove(&terminal_id) else {
            return;
        };
        if !self.terminals.contains_key(&terminal_id) {
            return;
        }
        let toast = StatusToast::new(message, cx, |toast, _| {
            toast
                .icon(
                    Icon::new(IconName::Info)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .auto_dismiss(false)
                .dismiss_button(true)
                .action("Copy Task", move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(task.text.clone()));
                })
        });
        self.workspace
            .update(cx, |workspace, cx| workspace.toggle_status_toast(toast, cx))
            .log_err();
    }

    /// Called when a terminal has new output.
    pub(super) fn terminal_progressed(
        &mut self,
        terminal_id: TerminalId,
        terminal: &Entity<Terminal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.agent_progressed(terminal_id, terminal, window, cx);
        let Some(agent_terminal) = self.terminals.get_mut(&terminal_id) else {
            return;
        };
        let has_exited = terminal.read(cx).has_exited();
        if agent_terminal.has_exited != has_exited {
            agent_terminal.has_exited = has_exited;
            cx.emit(AgentPanelEvent::EntryChanged);
        }

        self.hand_over_task(terminal_id, terminal, window, cx);
    }

    /// Puts the task of a new session into the input of the agent as soon as it takes text.
    pub(super) fn hand_over_task(
        &mut self,
        terminal_id: TerminalId,
        terminal: &Entity<Terminal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pending_terminal_tasks.contains_key(&terminal_id) {
            return;
        }
        let runs_agent = self.takes_text(terminal_id).unwrap_or_else(|| {
            self.terminals
                .get(&terminal_id)
                .is_some_and(|terminal| terminal.last_observed_program.is_some())
        });
        if !runs_agent || !terminal.read(cx).accepts_bracketed_paste() {
            return;
        }
        if self.may_ask_about_reports(terminal_id) {
            let message = "The agent asks first whether it may tell Feather what it does. Answer \
                           it, and then paste the task.";
            self.give_task_back(terminal_id, message.to_string(), cx);
            return;
        }
        if let Some(task) = self.pending_terminal_tasks.remove(&terminal_id) {
            terminal.update(cx, |terminal, _| {
                terminal.insert_without_running(&task.text)
            });
            if task.is_sent {
                self.send_typed_task(terminal_id, &task.text, window, cx);
            }
        }
    }

    /// Presses Enter until the agent does not wait for a task any more, or the user has been there,
    /// who can press it and can have typed something else.
    fn send_typed_task(
        &self,
        terminal_id: TerminalId,
        task: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A command of the agent itself is no task, so the agent goes on saying that it is ready.
        // It can have opened a menu, where the next key would choose something.
        let is_command = task.trim_start().starts_with(['/', '!', '#']);
        let attempts = if is_command { 1 } else { SEND_ATTEMPTS };
        let Some(focus_handle) = self
            .terminals
            .get(&terminal_id)
            .map(|terminal| terminal.view.focus_handle(cx))
        else {
            return;
        };
        // The user can come and go again between two attempts.
        let user_was_there = Rc::new(Cell::new(focus_handle.contains_focused(window, cx)));
        let visits = cx.on_focus_in(&focus_handle, window, {
            let user_was_there = user_was_there.clone();
            move |_, _, _| user_was_there.set(true)
        });
        cx.spawn_in(window, async move |this, cx| {
            let _visits = visits;
            let mut delay = SEND_DELAY;
            for attempt in 0..attempts {
                cx.background_executor().timer(delay).await;
                delay = SEND_INTERVAL;
                if attempt > 0 && user_was_there.get() {
                    return;
                }
                let goes_on = this.update(cx, |this, cx| {
                    let is_waiting =
                        this.agent_state(terminal_id) == Some(TerminalAgentState::Ready);
                    let Some(terminal) = this.terminals.get(&terminal_id) else {
                        return false;
                    };
                    if !is_waiting {
                        return false;
                    }
                    let terminal = terminal.view.read(cx).terminal().clone();
                    terminal.update(cx, |terminal, _| terminal.input(b"\r".as_slice()));
                    true
                });
                // The panel is gone, and its terminals with it.
                if !goes_on.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
    }

    /// Sends text to a conversation, as if the user had typed it there. Without a conversation it
    /// goes to the open one, or to a new thread.
    pub fn send_to_conversation(
        &mut self,
        conversation: Option<SessionConversation>,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<TextDelivery>> {
        match conversation {
            Some(SessionConversation::Terminal(terminal_id)) => {
                return Task::ready(self.insert_into_terminal(terminal_id, &text, window, cx));
            }
            Some(SessionConversation::Thread(thread_id)) => {
                if self.show_thread(thread_id, true, window, cx) {
                    return self.send_to_shown_thread(text, window, cx);
                }
            }
            None => {
                if let Some(terminal_id) = self.active_terminal_id() {
                    return Task::ready(self.insert_into_terminal(terminal_id, &text, window, cx));
                }
                if self.active_conversation_view().is_some() && !self.active_thread_is_draft(cx) {
                    return self.send_to_shown_thread(text, window, cx);
                }
            }
        }

        self.external_thread(
            None,
            None,
            None,
            None,
            Some(AgentInitialContent::ContentBlock {
                blocks: text_blocks(text),
                auto_submit: true,
            }),
            true,
            AgentThreadSource::GitPanel,
            window,
            cx,
        );
        Task::ready(Ok(TextDelivery::Sent))
    }

    fn insert_into_terminal(
        &mut self,
        terminal_id: TerminalId,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<TextDelivery> {
        let terminal = self
            .terminals
            .get(&terminal_id)
            .map(|terminal| terminal.view.read(cx).terminal().clone())
            .filter(|terminal| !terminal.read(cx).has_exited())
            .context(
                "The terminal of this session has ended. Open it from the list of threads and \
                 send again.",
            )?;
        self.activate_terminal(terminal_id, true, window, cx);
        terminal.update(cx, |terminal, _| terminal.insert_without_running(text));
        Ok(TextDelivery::Inserted)
    }

    /// Shows a thread, loading it when needed. Returns false when the thread no longer exists.
    pub(super) fn show_thread(
        &mut self,
        thread_id: ThreadId,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active_thread_id(cx) == Some(thread_id) {
            if focus {
                self.request_tab(SessionConversation::Thread(thread_id), true, window, cx);
            }
            return true;
        }
        let saved = ThreadMetadataStore::try_global(cx).and_then(|store| {
            let metadata = store.read(cx).entry(thread_id)?;
            (!metadata.archived).then(|| {
                (
                    Agent::from(metadata.agent_id.clone()),
                    metadata.folder_paths().clone(),
                    metadata.title(),
                )
            })
        });
        let (agent, work_dirs, title) = match saved {
            Some((agent, work_dirs, title)) => (agent, Some(work_dirs), title),
            // A thread that has just started may not be saved yet.
            None if self.thread_in_memory(thread_id, cx).is_some() => {
                (self.selected_agent.clone(), None, None)
            }
            None => return false,
        };
        self.load_agent_thread(
            agent,
            thread_id,
            work_dirs,
            title,
            focus,
            AgentThreadSource::GitPanel,
            window,
            cx,
        );
        self.active_thread_id(cx) == Some(thread_id)
    }

    fn send_to_shown_thread(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<TextDelivery>> {
        let Some(conversation_view) = self.active_conversation_view().cloned() else {
            return Task::ready(Err(anyhow!("No thread is open.")));
        };
        cx.spawn_in(window, async move |_, cx| {
            let thread_view = wait_for_thread(conversation_view, cx).await?;
            thread_view.update_in(cx, |view, window, cx| {
                cx.emit(AcpThreadViewEvent::Interacted);
                let is_busy = view.is_loading_contents
                    || view.thread.read(cx).status() == acp_thread::ThreadStatus::Generating;
                if is_busy {
                    view.add_to_queue(text_blocks(text), Vec::new(), window, cx);
                    TextDelivery::Queued
                } else {
                    view.message_queue.resume();
                    view.send_content(
                        Task::ready(Ok(Some((text_blocks(text), Vec::new())))),
                        false,
                        window,
                        cx,
                    );
                    TextDelivery::Sent
                }
            })
        })
    }

    /// Whether a notification adds nothing to the one shown a moment ago.
    pub(super) fn repeats_notification(
        &mut self,
        terminal_id: TerminalId,
        message: Option<&SharedString>,
        cx: &App,
    ) -> bool {
        let now = cx.background_executor().now();
        let Some(terminal) = self.terminals.get_mut(&terminal_id) else {
            return true;
        };
        let is_recent = terminal
            .last_notification_at
            .is_some_and(|last| now.duration_since(last) < REPEATED_NOTIFICATION_INTERVAL);
        if is_recent && message.is_none() {
            return true;
        }
        terminal.last_notification_at = Some(now);
        false
    }

    /// The second line of a terminal's toast: the agent, what it says, and the project.
    pub(super) fn terminal_notification_body(
        &self,
        terminal_id: TerminalId,
        message: Option<SharedString>,
        project_name: Option<String>,
    ) -> SharedString {
        let program = self
            .agent_name(terminal_id)
            .map(str::to_string)
            .or_else(|| {
                self.terminals
                    .get(&terminal_id)?
                    .last_observed_program
                    .clone()
            });
        // A bell says only that it rang.
        let message = message.map_or_else(|| "Rang the bell".to_string(), |text| text.to_string());
        [program, Some(message), project_name]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
            .into()
    }
}

pub(super) fn session_menu(menu: ContextMenu) -> ContextMenu {
    use zed_actions::feather_sessions::{BringSessionBack, RemoveSession, ReviewSession};

    menu.header("Session")
        .action("Review Changes", Box::new(ReviewSession))
        .action("Bring Changes Back…", Box::new(BringSessionBack))
        .action("Remove Worktree…", Box::new(RemoveSession))
        .separator()
}

fn text_blocks(text: String) -> Vec<acp_v2::ContentBlock> {
    vec![acp_v2::ContentBlock::Text(acp_v2::TextContent::new(text))]
}

async fn wait_for_thread(
    conversation_view: Entity<ConversationView>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<ThreadView>> {
    let (changed_tx, mut changed_rx) = futures::channel::mpsc::unbounded();
    let _subscription = cx.update(|_, cx| {
        cx.observe(&conversation_view, move |_, _| {
            // The receiver is gone once the thread is there.
            changed_tx.unbounded_send(()).ok();
        })
    })?;
    let mut timeout = cx.background_executor().timer(THREAD_START_TIMEOUT).fuse();
    loop {
        let (thread_view, has_failed) = conversation_view.read_with(cx, |view, _| {
            (
                view.root_thread_view(),
                !view.is_loading() && view.as_connected().is_none(),
            )
        });
        if let Some(thread_view) = thread_view {
            return Ok(thread_view);
        }
        anyhow::ensure!(
            !has_failed,
            "The agent of this session did not start. Reload it in the agent panel and send again."
        );
        futures::select_biased! {
            changed = changed_rx.next() => {
                changed.context("The thread was closed.")?;
            }
            _ = timeout => {
                anyhow::bail!(
                    "The agent of this session is not ready. Check the agent panel and send again."
                );
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use acp_thread::StubAgentConnection;
    use agent_client_protocol::v1::schema as acp_v1;
    use gpui::{TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use serde_json::json;
    use settings::NotifyWhenAgentWaiting;
    use workspace::MultiWorkspace;

    use super::*;
    use crate::test_support::{
        init_test, open_thread_with_connection, register_test_sidebar, send_message,
    };

    pub(in crate::agent_panel) async fn setup(
        cx: &mut TestAppContext,
    ) -> (Entity<AgentPanel>, VisualTestContext) {
        init_test(cx);
        cx.update(|cx| {
            // Without it the test platform shows no toast.
            cx.set_app_identity("feathercode.test", "Feather");
            agent::ThreadStore::init_global(cx);
            crate::thread_metadata_store::ThreadMetadataStore::init_global(cx);
            crate::terminal_thread_metadata_store::TerminalThreadMetadataStore::init_global(cx);
            language_model::LanguageModelRegistry::test(cx);
            AgentSettings::override_global(
                AgentSettings {
                    notify_when_agent_waiting: NotifyWhenAgentWaiting::Always,
                    ..AgentSettings::get_global(cx).clone()
                },
                cx,
            );
        });
        let fs = FakeFs::new(cx.executor());
        cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
        fs.insert_tree("/project", json!({ "file.txt": "" })).await;
        let project = Project::test(fs, [std::path::Path::new("/project")], cx).await;
        let multi_workspace =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = multi_workspace
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut cx = VisualTestContext::from_window(multi_workspace.into(), cx);
        register_test_sidebar(true, &mut cx);
        let panel = workspace.update_in(&mut cx, |workspace, window, cx| {
            let panel = cx.new(|cx| AgentPanel::new(workspace, window, cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.focus_panel::<AgentPanel>(window, cx);
            panel
        });
        cx.run_until_parked();
        (panel, cx)
    }

    pub(in crate::agent_panel) fn terminal(
        panel: &Entity<AgentPanel>,
        terminal_id: TerminalId,
        cx: &mut VisualTestContext,
    ) -> Entity<Terminal> {
        panel.read_with(cx, |panel, cx| {
            panel.terminals[&terminal_id]
                .view
                .read(cx)
                .terminal()
                .clone()
        })
    }

    fn user_messages(panel: &Entity<AgentPanel>, cx: &mut VisualTestContext) -> Vec<String> {
        panel.read_with(cx, |panel, cx| {
            panel
                .active_agent_thread(cx)
                .unwrap()
                .read(cx)
                .entries()
                .iter()
                .filter(|entry| matches!(entry, acp_thread::AgentThreadEntry::UserMessage(_)))
                .map(|entry| entry.to_markdown(cx))
                .collect()
        })
    }

    #[gpui::test]
    async fn test_text_goes_to_an_idle_thread_at_once_and_waits_for_a_busy_one(
        cx: &mut TestAppContext,
    ) {
        let (panel, mut cx) = setup(cx).await;
        let cx = &mut cx;
        let connection = StubAgentConnection::new();
        open_thread_with_connection(&panel, connection.clone(), cx);
        send_message(&panel, cx);
        let (thread_id, session_id) = panel.read_with(cx, |panel, cx| {
            (
                panel.active_thread_id(cx).unwrap(),
                panel
                    .active_agent_thread(cx)
                    .unwrap()
                    .read(cx)
                    .session_id()
                    .clone(),
            )
        });
        let conversation = Some(SessionConversation::Thread(thread_id));

        let delivery = panel.update_in(cx, |panel, window, cx| {
            panel.send_to_conversation(conversation, "While busy".into(), window, cx)
        });
        assert_eq!(delivery.await.unwrap(), TextDelivery::Queued);
        assert_eq!(user_messages(&panel, cx).len(), 1);

        connection.end_turn(session_id.clone(), acp_v1::StopReason::EndTurn);
        cx.run_until_parked();
        assert!(user_messages(&panel, cx)[1].contains("While busy"));

        connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
        cx.run_until_parked();
        let delivery = panel.update_in(cx, |panel, window, cx| {
            panel.send_to_conversation(conversation, "While idle".into(), window, cx)
        });
        assert_eq!(delivery.await.unwrap(), TextDelivery::Sent);
        cx.run_until_parked();
        assert!(user_messages(&panel, cx)[2].contains("While idle"));
    }

    #[gpui::test]
    async fn test_a_toast_is_left_out_only_for_the_thread_on_screen(cx: &mut TestAppContext) {
        let (panel, mut cx) = setup(cx).await;
        let cx = &mut cx;
        let multi_workspace = cx.update(|window, _| window.root::<MultiWorkspace>().flatten());
        multi_workspace
            .unwrap()
            .update(cx, |multi_workspace, cx| multi_workspace.open_sidebar(cx));
        let connection = StubAgentConnection::new();
        open_thread_with_connection(&panel, connection.clone(), cx);
        let thread_view = panel.read_with(cx, |panel, cx| panel.active_thread_view(cx).unwrap());

        let run_turn = |cx: &mut VisualTestContext| {
            let (message_editor, session_id) = thread_view.read_with(cx, |view, cx| {
                (
                    view.message_editor.clone(),
                    view.thread.read(cx).session_id().clone(),
                )
            });
            message_editor.update_in(cx, |editor, window, cx| {
                editor.set_text("Go on", window, cx);
            });
            thread_view.update_in(cx, |view, window, cx| view.send(window, cx));
            cx.run_until_parked();
            connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
            cx.run_until_parked();
        };

        // Two turns in front, each with a toast that takes the place of the one before.
        for _ in 0..2 {
            run_turn(cx);
            assert_eq!(cx.delivered_system_notifications().len(), 1);
        }

        cx.update(|_, cx| {
            AgentSettings::override_global(
                AgentSettings {
                    notify_when_agent_waiting: NotifyWhenAgentWaiting::WhenHidden,
                    ..AgentSettings::get_global(cx).clone()
                },
                cx,
            );
        });
        run_turn(cx);
        assert!(cx.delivered_system_notifications().is_empty());

        cx.deactivate_window();
        run_turn(cx);
        assert_eq!(cx.delivered_system_notifications().len(), 1);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert!(cx.delivered_system_notifications().is_empty());

        // The list is open and the window is active, but another thread is on screen.
        open_thread_with_connection(&panel, StubAgentConnection::new(), cx);
        run_turn(cx);
        assert_eq!(cx.delivered_system_notifications().len(), 1);
    }

    #[gpui::test]
    async fn test_text_for_a_terminal_is_not_run(cx: &mut TestAppContext) {
        let (panel, mut cx) = setup(cx).await;
        let cx = &mut cx;
        let terminal_id = panel
            .update_in(cx, |panel, window, cx| {
                panel.insert_test_terminal("Agent", true, window, cx)
            })
            .unwrap();
        let terminal = terminal(&panel, terminal_id, cx);
        terminal.update(cx, |terminal, _| terminal.take_input_log());

        let delivery = panel.update_in(cx, |panel, window, cx| {
            panel.send_to_conversation(
                Some(SessionConversation::Terminal(terminal_id)),
                "one\ntwo".into(),
                window,
                cx,
            )
        });
        assert_eq!(delivery.await.unwrap(), TextDelivery::Inserted);
        terminal.update(cx, |terminal, _| {
            assert_eq!(terminal.take_input_log(), [b"one two".to_vec()]);
        });
    }

    #[gpui::test]
    async fn test_a_closed_terminal_is_named_as_the_reason(cx: &mut TestAppContext) {
        let (panel, mut cx) = setup(cx).await;
        let cx = &mut cx;
        let delivery = panel.update_in(cx, |panel, window, cx| {
            panel.send_to_conversation(
                Some(SessionConversation::Terminal(TerminalId::new())),
                "text".into(),
                window,
                cx,
            )
        });
        let error = delivery.await.unwrap_err();
        assert!(error.to_string().contains("has ended"));
    }

    #[gpui::test]
    async fn test_the_task_waits_for_an_agent_in_the_terminal(cx: &mut TestAppContext) {
        let (panel, mut cx) = setup(cx).await;
        let cx = &mut cx;
        let conversation = panel
            .update_in(cx, |panel, window, cx| {
                panel.start_session_terminal(
                    SessionTerminal {
                        agent: None,
                        options: TerminalAgentOptions::default(),
                        title: "Fix it".into(),
                        task: "Fix the bug".into(),
                        sends_task: false,
                        working_directory: PathBuf::from("/project"),
                        focus: true,
                    },
                    window,
                    cx,
                )
            })
            .unwrap();
        let SessionConversation::Terminal(terminal_id) = conversation else {
            panic!("expected a terminal");
        };
        cx.run_until_parked();
        let terminal = terminal(&panel, terminal_id, cx);
        terminal.update(cx, |terminal, _| terminal.take_input_log());

        // A shell takes pasted text too, and must not get the task.
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"\x1b[?2004h$ ", cx)
        });
        cx.run_until_parked();
        terminal.update(cx, |terminal, _| {
            assert!(terminal.take_input_log().is_empty());
        });

        panel.update_in(cx, |panel, window, cx| {
            let agent_terminal = panel.terminals.get_mut(&terminal_id).unwrap();
            agent_terminal.last_observed_program = Some("codex".into());
            panel.terminal_progressed(terminal_id, &terminal, window, cx);
            panel.terminal_progressed(terminal_id, &terminal, window, cx);
        });
        terminal.update(cx, |terminal, _| {
            assert_eq!(
                terminal.take_input_log(),
                [b"\x1b[200~Fix the bug\x1b[201~".to_vec()]
            );
        });
    }

    #[gpui::test]
    async fn test_a_later_terminal_notification_replaces_the_toast(cx: &mut TestAppContext) {
        let (panel, mut cx) = setup(cx).await;
        let cx = &mut cx;
        let hidden = panel
            .update_in(cx, |panel, window, cx| {
                panel.insert_test_terminal("Hidden", true, window, cx)
            })
            .unwrap();
        panel
            .update_in(cx, |panel, window, cx| {
                panel.insert_test_terminal("Shown", true, window, cx)
            })
            .unwrap();
        cx.run_until_parked();
        let terminal = terminal(&panel, hidden, cx);

        for message in ["Needs a decision", "Done"] {
            terminal.update(cx, |_, cx| {
                cx.emit(TerminalEvent::Notification(message.into()));
                // The bell that comes with it says less and must not win.
                cx.emit(TerminalEvent::Bell);
            });
            cx.run_until_parked();
            let toasts = cx.delivered_system_notifications();
            assert_eq!(toasts.len(), 1);
            assert!(toasts[0].body.contains(message), "{}", toasts[0].body);
            assert!(toasts[0].title.contains("Hidden"));
        }

        cx.executor()
            .advance_clock(REPEATED_NOTIFICATION_INTERVAL * 2);
        terminal.update(cx, |_, cx| cx.emit(TerminalEvent::Bell));
        cx.run_until_parked();
        let toasts = cx.delivered_system_notifications();
        assert_eq!(toasts.len(), 1);
        assert!(toasts[0].body.contains("Rang the bell"));
    }
}
