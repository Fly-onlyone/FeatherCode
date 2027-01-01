//! Ends the process of an agent that was idle for long, to free its memory. The connection starts
//! it again when it is needed, see `feather_process`.

use super::AcpConnection;
use acp_thread::{AgentConnection as _, ElicitationStatus};
use collections::HashSet;
use gpui::{App, AsyncApp};
use settings::{RegisterSetting, Settings};
use std::{rc::Rc, time::Duration};

const CHECK_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
struct IdleAgentSettings {
    process_minutes: u64,
}

impl Settings for IdleAgentSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self {
            process_minutes: content
                .agent
                .as_ref()
                .and_then(|agent| agent.idle_process_minutes)
                .unwrap_or(10),
        }
    }
}

fn idle_limit(cx: &App) -> Option<Duration> {
    let minutes = IdleAgentSettings::try_get(cx)?.process_minutes;
    (minutes > 0).then(|| Duration::from_secs(minutes.saturating_mul(60)))
}

impl AcpConnection {
    pub(super) fn end_process_when_idle(self: &Rc<Self>, cx: &mut AsyncApp) {
        let connection = Rc::downgrade(self);
        let executor = cx.background_executor().clone();
        let task = cx.spawn(async move |cx| {
            let mut last_busy = executor.now();
            let mut had_commands = false;
            let mut wait = CHECK_INTERVAL;
            loop {
                executor.timer(wait).await;
                wait = CHECK_INTERVAL;
                let Some(connection) = connection.upgrade() else {
                    return;
                };
                let Some(process) = &connection.process else {
                    return;
                };
                let now = executor.now();
                let limit = cx.update(|cx| {
                    if connection.can_end_process(cx) {
                        idle_limit(cx)
                    } else {
                        last_busy = now;
                        None
                    }
                });
                let (Some(limit), Some(quiet_since)) = (limit, process.quiet_since()) else {
                    continue;
                };

                // The end of a command leaves no trace, so after one was seen each check looks.
                if had_commands {
                    last_busy = now;
                }
                let idle_since = quiet_since.max(last_busy);
                let remaining = limit.saturating_sub(now.saturating_duration_since(idle_since));
                if !remaining.is_zero() && !had_commands {
                    wait = remaining.min(CHECK_INTERVAL);
                    continue;
                }
                let commands = cx.update(|cx| connection.running_commands(cx)).await;
                had_commands = !commands.is_empty();
                if !remaining.is_zero() || had_commands {
                    last_busy = executor.now();
                    continue;
                }

                let sessions = cx.update(|cx| {
                    connection
                        .can_end_process(cx)
                        .then(|| connection.root_session_ids())
                });
                if let Some(sessions) = sessions {
                    process.end(quiet_since, sessions);
                }
            }
        });
        *self.idle_task.borrow_mut() = Some(task);
    }

    /// The sessions of subagents come back with the session that started them.
    fn root_session_ids(&self) -> HashSet<String> {
        self.sessions
            .borrow()
            .iter()
            .filter(|(_, session)| session.subagent_root.is_none())
            .map(|(id, _)| id.to_string())
            .collect()
    }

    fn can_end_process(&self, cx: &App) -> bool {
        let Some(process) = &self.process else {
            return false;
        };
        let asks_something = self
            .request_elicitations
            .read(cx)
            .elicitations()
            .iter()
            .any(|elicitation| matches!(elicitation.status, ElicitationStatus::Pending { .. }));
        if asks_something || !self.pending_sessions.borrow().is_empty() {
            return false;
        }
        let threads = self
            .sessions
            .borrow()
            .values()
            .filter_map(|session| session.thread.upgrade())
            .collect::<Vec<_>>();
        if threads
            .iter()
            .any(|thread| thread.read(cx).needs_agent_process(cx))
        {
            return false;
        }
        let sessions = self.root_session_ids();
        process.can_open_again(sessions.iter().map(String::as_str))
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use super::{super::*, *};
    use crate::acp::feather_process::{CommandSource, Launch, LaunchedProcess, start};
    use futures::{SinkExt as _, StreamExt as _, channel::oneshot};
    use gpui::BackgroundExecutor;
    use serde_json::{Value, json};
    use std::{
        io,
        process::ExitStatus,
        sync::{Mutex, MutexGuard, PoisonError},
    };

    /// Between the end of a turn and the next, which the agent begins itself.
    pub const PAUSE_OF_AGENT: Duration = Duration::from_secs(1);

    /// An agent with one session, whose process can end and start again.
    #[derive(Clone)]
    pub struct FakeIdleAgent {
        state: Arc<Mutex<FakeState>>,
        commands: Arc<Mutex<Vec<RunningCommand>>>,
    }

    struct FakeState {
        resumes: bool,
        loads: bool,
        offers_options: bool,
        start_error: Option<&'static str>,
        started: usize,
        ended: usize,
        /// The requests and notifications of the client to all processes.
        received: Vec<(String, Value)>,
        prompts: Vec<String>,
    }

    /// What a process forgets when it ends.
    struct FakeSettings {
        knows_session: bool,
        /// Whether the agent begins a turn itself after this one.
        goes_on: bool,
        mode: String,
        effort: String,
    }

    impl FakeSettings {
        fn options(&self) -> Value {
            json!([{
                "id": "effort",
                "name": "Effort",
                "type": "select",
                "currentValue": self.effort,
                "options": [
                    { "value": "low", "name": "Low" },
                    { "value": "high", "name": "High" },
                ],
            }])
        }

        fn session(&self, offers_options: bool) -> Value {
            json!({
                "sessionId": "session-1",
                "modes": {
                    "currentModeId": self.mode,
                    "availableModes": [
                        { "id": "ask", "name": "Ask" },
                        { "id": "code", "name": "Code" },
                    ],
                },
                "configOptions": offers_options.then(|| self.options()),
            })
        }
    }

    fn text_update(kind: &str, text: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "session-1",
                "update": {
                    "sessionUpdate": kind,
                    "content": { "type": "text", "text": text },
                },
            },
        })
    }

    fn state_update(state: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "method": "_claude/sdkMessage",
            "params": {
                "sessionId": "session-1",
                "message": {
                    "type": "system",
                    "subtype": "session_state_changed",
                    "state": state,
                },
            },
        })
    }

    /// A tool of Claude Code that ran, as its adapter reports it.
    fn tool_calls(id: &str, tool: &str, input: Value, answer: Value) -> [Value; 2] {
        [
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "name": tool,
                "title": tool,
                "status": "pending",
                "rawInput": input,
                "_meta": { "claudeCode": { "toolName": tool } },
            }),
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": "completed",
                "_meta": { "claudeCode": { "toolName": tool, "toolResponse": answer } },
            }),
        ]
        .map(|update| {
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": { "sessionId": "session-1", "update": update },
            })
        })
    }

    impl FakeIdleAgent {
        pub fn new(resumes: bool, loads: bool) -> Self {
            Self {
                state: Arc::new(Mutex::new(FakeState {
                    resumes,
                    loads,
                    offers_options: true,
                    start_error: None,
                    started: 0,
                    ended: 0,
                    received: Vec::new(),
                    prompts: Vec::new(),
                })),
                commands: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// An agent with options hides its modes from the user, because the mode is an option then.
        pub fn without_options(self) -> Self {
            self.state().offers_options = false;
            self
        }

        fn state(&self) -> MutexGuard<'_, FakeState> {
            self.state.lock().unwrap_or_else(PoisonError::into_inner)
        }

        pub fn started(&self) -> usize {
            self.state().started
        }

        pub fn ended(&self) -> usize {
            self.state().ended
        }

        pub fn take_received(&self) -> Vec<(String, Value)> {
            std::mem::take(&mut self.state().received)
        }

        /// The messages that arrived, whichever process got them.
        pub fn prompts(&self) -> Vec<String> {
            self.state().prompts.clone()
        }

        pub fn fail_starts(&self, error: Option<&'static str>) {
            self.state().start_error = error;
        }

        pub fn set_running_commands(&self, names: &[&'static str]) {
            *self.commands.lock().unwrap_or_else(PoisonError::into_inner) = names
                .iter()
                .enumerate()
                .map(|(index, name)| RunningCommand {
                    process_id: index as u32 + 1,
                    name: (*name).into(),
                })
                .collect();
        }

        pub async fn connect_to(
            &self,
            project: &Entity<Project>,
            cx: &mut AsyncApp,
        ) -> Result<Rc<AcpConnection>> {
            let agent_server_store =
                project.read_with(cx, |project, _| project.agent_server_store().downgrade());
            let process = start(
                self.launch(cx.background_executor().clone()),
                CommandSource::Fixed(self.commands.clone()),
                AcpDebugLog::default(),
                cx,
            )
            .await?;
            let command = AgentServerCommand {
                path: "fake-agent".into(),
                args: Vec::new(),
                env: None,
            };
            let connection = AcpConnection::over_process(
                AgentId::new("Test"),
                command,
                process,
                agent_server_store,
                None,
                HashMap::default(),
                cx,
            )
            .await?;
            let connection = Rc::new(connection);
            connection.end_process_when_idle(cx);
            Ok(connection)
        }

        fn launch(&self, executor: BackgroundExecutor) -> Launch {
            let agent = self.clone();
            Box::new(move || {
                {
                    let mut state = agent.state();
                    if let Some(error) = state.start_error {
                        anyhow::bail!(error);
                    }
                    state.started += 1;
                }
                let (outgoing, mut lines) = mpsc::unbounded::<String>();
                let (answers, incoming) = mpsc::unbounded::<io::Result<String>>();
                let (exit, exited) = oneshot::channel::<Result<ExitStatus>>();
                let agent = agent.clone();
                let timers = executor.clone();
                executor
                    .spawn(async move {
                        let mut settings = FakeSettings {
                            knows_session: false,
                            goes_on: false,
                            mode: "ask".into(),
                            effort: "low".into(),
                        };
                        while let Some(line) = lines.next().await {
                            for answer in agent.answer(&line, &mut settings) {
                                answers.unbounded_send(Ok(answer.to_string())).ok();
                            }
                            if std::mem::take(&mut settings.goes_on) {
                                timers.timer(PAUSE_OF_AGENT).await;
                                for message in [
                                    state_update("running"),
                                    text_update("agent_message_chunk", "Going on"),
                                ] {
                                    answers.unbounded_send(Ok(message.to_string())).ok();
                                }
                            }
                        }
                        agent.state().ended += 1;
                        exit.send(Ok(ExitStatus::default())).ok();
                    })
                    .detach();
                Ok(LaunchedProcess {
                    child: None,
                    exit: async move { exited.await? }.boxed(),
                    incoming: incoming.boxed(),
                    outgoing: Box::pin(outgoing.sink_map_err(io::Error::other)),
                    stderr: futures::future::ready(Ok(())).boxed(),
                })
            })
        }

        fn answer(&self, line: &str, settings: &mut FakeSettings) -> Vec<Value> {
            let message: Value = serde_json::from_str(line).expect("the client writes JSON");
            let Some(method) = message["method"].as_str() else {
                return Vec::new();
            };
            let parameters = &message["params"];
            let mut state = self.state();
            state.received.push((method.into(), parameters.clone()));
            if message.get("id").is_none() {
                return Vec::new();
            }
            let respond =
                |result: Value| json!({ "jsonrpc": "2.0", "id": message["id"], "result": result });
            let refuse = |text: &str| {
                json!({
                    "jsonrpc": "2.0",
                    "id": message["id"],
                    "error": { "code": -32002, "message": text },
                })
            };

            let opens = matches!(method, "session/new" | "session/load" | "session/resume");
            if matches!(method, "session/load" | "session/resume") && state.prompts.is_empty() {
                return vec![refuse("Nothing is stored about this session")];
            }
            if !opens && method.starts_with("session/") && !settings.knows_session {
                return vec![refuse("Unknown session")];
            }
            match method {
                "initialize" => {
                    let mut session = json!({ "close": {} });
                    if state.resumes {
                        session["resume"] = json!({});
                    }
                    vec![respond(json!({
                        "protocolVersion": 1,
                        "agentCapabilities": {
                            "loadSession": state.loads,
                            "sessionCapabilities": session,
                        },
                        "authMethods": [],
                    }))]
                }
                "session/new" | "session/resume" => {
                    settings.knows_session = true;
                    vec![respond(settings.session(state.offers_options))]
                }
                "session/load" => {
                    settings.knows_session = true;
                    let mut answers = Vec::new();
                    for prompt in &state.prompts {
                        answers.push(text_update("user_message_chunk", prompt));
                        answers.push(text_update(
                            "agent_message_chunk",
                            &format!("Answer to {prompt}"),
                        ));
                    }
                    answers.push(respond(settings.session(state.offers_options)));
                    answers
                }
                "session/set_mode" => {
                    settings.mode = parameters["modeId"].as_str().expect("a mode").into();
                    vec![respond(json!({}))]
                }
                "session/set_config_option" => {
                    settings.effort = parameters["value"].as_str().expect("a value").into();
                    vec![respond(json!({ "configOptions": settings.options() }))]
                }
                "session/prompt" => {
                    let prompt = parameters["prompt"][0]["text"]
                        .as_str()
                        .expect("a text")
                        .to_owned();
                    state.prompts.push(prompt.clone());
                    // A turn that takes forever.
                    if prompt == "wait" {
                        return Vec::new();
                    }
                    let mut answers = Vec::new();
                    match prompt.as_str() {
                        "plan" => answers.extend(tool_calls(
                            "create",
                            "CronCreate",
                            json!({ "cron": "23 * * * *", "prompt": "Check the build" }),
                            json!({ "id": "1a2b3c4d", "recurring": true }),
                        )),
                        "cancel the plan" => answers.extend(tool_calls(
                            "delete",
                            "CronDelete",
                            json!({ "id": "1a2b3c4d" }),
                            json!({ "id": "1a2b3c4d" }),
                        )),
                        _ => {}
                    }
                    answers.push(text_update(
                        "agent_message_chunk",
                        &format!("Answer to {prompt}"),
                    ));
                    answers.push(respond(json!({ "stopReason": "end_turn" })));
                    answers.push(state_update("idle"));
                    settings.goes_on = prompt == "go on by yourself";
                    answers
                }
                _ => vec![respond(json!({}))],
            }
        }
    }

    impl crate::AgentServer for FakeIdleAgent {
        fn logo(&self) -> ui::IconName {
            ui::IconName::Terminal
        }

        fn agent_id(&self) -> AgentId {
            AgentId::new("Test")
        }

        fn connect(
            &self,
            _delegate: crate::AgentServerDelegate,
            project: Entity<Project>,
            cx: &mut App,
        ) -> Task<Result<Rc<dyn AgentConnection>>> {
            let agent = self.clone();
            cx.spawn(async move |cx| {
                let connection = agent.connect_to(&project, cx).await?;
                Ok(connection as Rc<dyn AgentConnection>)
            })
        }

        fn into_any(self: Rc<Self>) -> Rc<dyn Any> {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::*,
        test_support::{FakeIdleAgent, PAUSE_OF_AGENT},
        *,
    };
    use crate::agent_did_not_start_again;
    use acp_thread::ThreadStatus;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::SettingsStore;
    use std::path::Path;
    use util::path;

    const MINUTE: Duration = Duration::from_secs(60);

    struct Conversation {
        connection: Rc<AcpConnection>,
        thread: Entity<AcpThread>,
        _project: Entity<Project>,
    }

    impl Conversation {
        async fn open(agent: &FakeIdleAgent, cx: &mut TestAppContext) -> Self {
            cx.update(|cx| {
                let store = SettingsStore::test(cx);
                cx.set_global(store);
            });
            let fs = fs::FakeFs::new(cx.executor());
            fs.insert_tree(path!("/project"), serde_json::json!({}))
                .await;
            let project = Project::test(fs, [Path::new(path!("/project"))], cx).await;
            let connection = agent
                .connect_to(&project, &mut cx.to_async())
                .await
                .expect("the agent starts");
            let thread = cx
                .update(|cx| {
                    connection.clone().new_session(
                        project.clone(),
                        PathList::new(&[Path::new(path!("/project"))]),
                        cx,
                    )
                })
                .await
                .expect("a session");
            cx.run_until_parked();
            Self {
                connection,
                thread,
                _project: project,
            }
        }

        async fn send(&self, message: &str, cx: &mut TestAppContext) -> Result<()> {
            let sent = self
                .thread
                .update(cx, |thread, cx| thread.send_raw(message, cx));
            let result = sent.await.map(|_| ());
            cx.run_until_parked();
            result
        }

        fn text(&self, cx: &TestAppContext) -> String {
            self.thread
                .read_with(cx, |thread, cx| thread.to_markdown(cx))
        }
    }

    fn wait(duration: Duration, cx: &mut TestAppContext) {
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
    }

    fn methods(received: &[(String, serde_json::Value)]) -> Vec<&str> {
        received.iter().map(|(method, _)| method.as_str()).collect()
    }

    #[gpui::test]
    async fn an_idle_agent_ends_after_the_time_and_not_before(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("first", cx).await.expect("an answer");
        let text = conversation.text(cx);

        wait(MINUTE * 9, cx);
        assert_eq!(agent.ended(), 0);
        // A message starts the time again.
        conversation.send("second", cx).await.expect("an answer");
        wait(MINUTE * 9, cx);
        assert_eq!(agent.ended(), 0);
        wait(MINUTE * 2, cx);
        assert_eq!(agent.ended(), 1);

        assert!(conversation.text(cx).starts_with(&text));
        conversation.thread.read_with(cx, |thread, _| {
            assert_eq!(thread.status(), acp_thread::ThreadStatus::Idle);
            assert!(!thread.had_error());
        });
        wait(MINUTE * 60, cx);
        assert_eq!(agent.started(), 1, "nothing needed the agent");
    }

    #[gpui::test]
    async fn the_next_message_continues_the_same_session(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        let session_id = acp_v2::SessionId::new("session-1");
        let connection = conversation.connection.clone();
        let options = cx
            .update(|cx| connection.session_config_options(&session_id, cx))
            .expect("options");
        cx.update(|cx| {
            options.set_config_option(
                acp_v2::SessionConfigId::new("effort"),
                acp_v2::SessionConfigOptionValue::id("high".to_string()),
                cx,
            )
        })
        .await
        .expect("the option changes");
        conversation.send("first", cx).await.expect("an answer");
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 1);
        agent.take_received();

        conversation.send("second", cx).await.expect("an answer");
        assert_eq!(agent.started(), 2);
        let received = agent.take_received();
        assert_eq!(
            methods(&received),
            [
                "initialize",
                "session/resume",
                "session/set_config_option",
                "session/prompt",
            ]
        );
        for (_, parameters) in &received[1..] {
            assert_eq!(parameters["sessionId"], "session-1");
        }
        assert!(
            received[1].1["cwd"]
                .as_str()
                .is_some_and(|directory| directory.contains("project"))
        );
        assert_eq!(received[2].1["value"], "high");
        assert!(conversation.text(cx).contains("Answer to second"));
    }

    #[gpui::test]
    async fn the_mode_stays_when_the_agent_starts_again(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true).without_options();
        let conversation = Conversation::open(&agent, cx).await;
        let session_id = acp_v2::SessionId::new("session-1");
        let connection = conversation.connection.clone();
        let modes = cx
            .update(|cx| connection.session_modes(&session_id, cx))
            .expect("modes");
        cx.update(|cx| modes.set_mode(acp_v2::SessionConfigValueId::new("code"), cx))
            .await
            .expect("the mode changes");
        conversation.send("first", cx).await.expect("an answer");
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 1);
        agent.take_received();

        conversation.send("second", cx).await.expect("an answer");
        let received = agent.take_received();
        assert_eq!(
            methods(&received),
            [
                "initialize",
                "session/resume",
                "session/set_mode",
                "session/prompt",
            ]
        );
        assert_eq!(received[2].1["modeId"], "code");
        assert_eq!(
            modes.current_mode(),
            acp_v2::SessionConfigValueId::new("code")
        );

        // A selector needs the agent as well, and it ends a second time after that.
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 2);
        cx.update(|cx| modes.set_mode(acp_v2::SessionConfigValueId::new("ask"), cx))
            .await
            .expect("the mode changes");
        assert_eq!(agent.started(), 3);
    }

    #[gpui::test]
    async fn a_repeated_history_is_not_shown_twice(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(false, true);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("first", cx).await.expect("an answer");
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 1);
        agent.take_received();

        conversation.send("second", cx).await.expect("an answer");
        assert_eq!(
            methods(&agent.take_received()),
            ["initialize", "session/load", "session/prompt"]
        );
        let text = conversation.text(cx);
        assert_eq!(text.matches("Answer to first").count(), 1, "{text}");
        assert_eq!(text.matches("Answer to second").count(), 1, "{text}");
        conversation
            .thread
            .read_with(cx, |thread, _| assert_eq!(thread.entries().len(), 4));
    }

    #[gpui::test]
    async fn an_agent_stays_while_a_command_runs(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("first", cx).await.expect("an answer");
        agent.set_running_commands(&["npm run dev"]);
        wait(MINUTE * 30, cx);
        assert_eq!(agent.ended(), 0);

        agent.set_running_commands(&[]);
        wait(MINUTE * 9, cx);
        assert_eq!(
            agent.ended(),
            0,
            "the time counts from the end of the command"
        );
        wait(MINUTE * 3, cx);
        assert_eq!(agent.ended(), 1);
    }

    #[gpui::test]
    async fn an_agent_stays_while_a_job_waits(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("plan", cx).await.expect("an answer");
        let jobs = conversation
            .thread
            .read_with(cx, |thread, _| thread.scheduled_jobs());
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "1a2b3c4d");
        wait(MINUTE * 60 * 24, cx);
        assert_eq!(agent.ended(), 0);

        conversation
            .send("cancel the plan", cx)
            .await
            .expect("an answer");
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 1);
    }

    #[gpui::test]
    async fn an_agent_that_goes_on_by_itself_works(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        let status = |cx: &TestAppContext| {
            conversation
                .thread
                .read_with(cx, |thread, _| thread.status())
        };
        conversation.send("first", cx).await.expect("an answer");
        assert_eq!(status(cx), ThreadStatus::Idle);

        conversation
            .send("go on by yourself", cx)
            .await
            .expect("an answer");
        assert_eq!(status(cx), ThreadStatus::Idle);
        wait(PAUSE_OF_AGENT, cx);
        assert_eq!(status(cx), ThreadStatus::Generating);
        wait(MINUTE * 30, cx);
        assert_eq!(agent.ended(), 0);

        // The end comes with the next message of the user.
        conversation.send("thanks", cx).await.expect("an answer");
        assert_eq!(status(cx), ThreadStatus::Idle);
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 1);
    }

    #[gpui::test]
    async fn an_agent_stays_while_a_turn_runs(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("first", cx).await.expect("an answer");
        let turn = conversation
            .thread
            .update(cx, |thread, cx| thread.send_raw("wait", cx));
        wait(MINUTE * 30, cx);
        assert_eq!(agent.ended(), 0);
        drop(turn);
    }

    #[gpui::test]
    async fn an_agent_that_could_not_continue_stays(cx: &mut TestAppContext) {
        // Neither resume nor load.
        let agent = FakeIdleAgent::new(false, false);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("first", cx).await.expect("an answer");
        wait(MINUTE * 30, cx);
        assert_eq!(agent.ended(), 0);
    }

    #[gpui::test]
    async fn an_agent_with_an_unused_session_stays(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        wait(MINUTE * 30, cx);
        assert_eq!(agent.ended(), 0, "nothing is stored about this session");
        conversation.send("first", cx).await.expect("an answer");
        assert_eq!(agent.started(), 1);
    }

    #[gpui::test]
    async fn zero_minutes_keep_the_process(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store
                    .set_user_settings(r#"{ "agent": { "idle_process_minutes": 0 } }"#, cx)
                    .unwrap();
            });
        });
        conversation.send("first", cx).await.expect("an answer");
        wait(MINUTE * 60, cx);
        assert_eq!(agent.ended(), 0);
    }

    #[gpui::test]
    async fn a_failed_restart_can_be_repeated(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("first", cx).await.expect("an answer");
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 1);

        agent.fail_starts(Some("the program is missing"));
        let error = conversation
            .send("second", cx)
            .await
            .expect_err("the agent does not start");
        assert!(agent_did_not_start_again(&error));
        assert!(format!("{error:#}").contains("the program is missing"));
        assert!(conversation.text(cx).contains("second"));
        assert_eq!(agent.prompts(), ["first"]);

        agent.fail_starts(None);
        conversation.send("second", cx).await.expect("an answer");
        assert_eq!(agent.prompts(), ["first", "second"]);
        assert_eq!(agent.started(), 2);
    }

    #[gpui::test]
    async fn an_ended_agent_starts_again_without_a_message(cx: &mut TestAppContext) {
        for (resumes, opening) in [(true, "session/resume"), (false, "session/load")] {
            let agent = FakeIdleAgent::new(resumes, true);
            let conversation = Conversation::open(&agent, cx).await;
            let runs = |cx: &TestAppContext| {
                conversation
                    .thread
                    .read_with(cx, |thread, _| thread.runs_agent_process())
            };
            let wake = |cx: &mut TestAppContext| {
                conversation
                    .thread
                    .update(cx, |thread, cx| thread.wake_agent_process(cx))
            };
            conversation.send("first", cx).await.expect("an answer");
            let text = conversation.text(cx);
            assert!(runs(cx));
            // An agent that runs is left alone.
            agent.take_received();
            wake(cx).await.expect("it runs");
            assert!(agent.take_received().is_empty());

            wait(MINUTE * 11, cx);
            assert_eq!(agent.ended(), 1);
            assert!(!runs(cx));
            agent.fail_starts(Some("the program is missing"));
            let error = wake(cx).await.expect_err("the agent does not start");
            assert!(format!("{error:#}").contains("the program is missing"));
            assert!(!runs(cx));

            agent.fail_starts(None);
            // The message comes while the agent starts, and does not start it a second time.
            let waking = wake(cx);
            conversation.send("second", cx).await.expect("an answer");
            waking.await.expect("the agent starts");
            assert!(runs(cx));
            assert_eq!(agent.started(), 2);
            assert_eq!(
                methods(&agent.take_received()),
                ["initialize", opening, "session/prompt"]
            );
            assert!(conversation.text(cx).starts_with(&text));
        }
    }

    #[gpui::test]
    async fn closing_a_thread_does_not_start_the_agent(cx: &mut TestAppContext) {
        let agent = FakeIdleAgent::new(true, true);
        let conversation = Conversation::open(&agent, cx).await;
        conversation.send("first", cx).await.expect("an answer");
        wait(MINUTE * 11, cx);
        assert_eq!(agent.ended(), 1);

        let Conversation {
            connection, thread, ..
        } = conversation;
        drop(thread);
        cx.update(|_| ());
        cx.run_until_parked();
        assert_eq!(agent.started(), 1);
        assert!(connection.sessions.borrow().is_empty());
    }
}
