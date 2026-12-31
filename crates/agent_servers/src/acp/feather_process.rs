//! The process of an agent, which can end while the conversation stays open.
//!
//! The ACP client talks to a supervisor instead of the process. When the agent is idle, the
//! supervisor ends the process. The next message for the agent starts it again: the supervisor
//! initializes it as the client did, opens the session of the message again, sets the mode and the
//! options that the agent did not keep, and only then hands the message over. The client sees none
//! of this, so threads, selectors and lists keep working on the same connection.

use super::{
    debug_log::AcpDebugLog,
    feather_commands::{AgentRoot, CommandTracker, processes_of},
    runtime::ProcessStatus,
    transport,
};
use acp_thread::{ProtocolErrorInfo, RunningCommand};
use agent_client_protocol::v2::schema as acp_v2;
use anyhow::{Result, anyhow};
use collections::{HashMap, HashSet};
use futures::{
    FutureExt as _, Sink, SinkExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    future::{self, BoxFuture, Either, Fuse},
    stream::BoxStream,
};
use gpui::{App, AsyncApp, BackgroundExecutor, Task};
use project::agent_server_store::AgentInstallationLease;
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    collections::VecDeque,
    io,
    pin::Pin,
    process::ExitStatus,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How long an idle agent gets to end by itself, so that it can write its files.
const END_TIMEOUT: Duration = Duration::from_secs(3);
/// How long the last output of a process that has ended is waited for.
const LAST_OUTPUT_TIMEOUT: Duration = Duration::from_millis(250);
/// A setting can change another one, so each of them is set a second time when needed.
const SETTING_ATTEMPTS: usize = 2;
/// The code of the error that answers a request when the agent could not be started again. It is
/// from the range that JSON-RPC leaves to implementations, and ACP does not use it.
const NOT_STARTED_AGAIN: i32 = -32_051;

/// Whether a request failed because an idle agent could not be started again. The agent has not
/// seen the request then.
pub fn agent_did_not_start_again(error: &anyhow::Error) -> bool {
    ProtocolErrorInfo::from_error(error).is_some_and(|error| error.code == NOT_STARTED_AGAIN)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) type Outgoing = Pin<Box<dyn Sink<String, Error = io::Error> + Send>>;

pub(super) struct LaunchedProcess {
    /// Dropping it kills the process and everything below it.
    pub child: Option<transport::OwnedChild>,
    pub exit: BoxFuture<'static, Result<ExitStatus>>,
    pub incoming: BoxStream<'static, io::Result<String>>,
    pub outgoing: Outgoing,
    pub stderr: BoxFuture<'static, Result<()>>,
}

pub(super) type Launch = Box<dyn FnMut() -> Result<LaunchedProcess> + Send>;

pub(super) fn launch_stdio(
    command: transport::StdioCommand,
    installation_lease: Option<AgentInstallationLease>,
    debug_log: AcpDebugLog,
) -> Launch {
    Box::new(move || {
        // The installation must stay while the agent can be started from it again.
        let _installation_lease = &installation_lease;
        let transport::StdioProcess {
            child,
            incoming,
            outgoing,
            stderr,
            debug_log: _,
        } = command.spawn(debug_log.clone())?;
        let mut child = transport::OwnedChild(child);
        let exit = child.0.status();
        Ok(LaunchedProcess {
            child: Some(child),
            exit: async move {
                exit.await
                    .map_err(|error| anyhow!("failed to wait for agent server exit: {error}"))
            }
            .boxed(),
            incoming,
            outgoing,
            stderr,
        })
    })
}

/// Where the commands that an agent left running are looked for.
#[derive(Clone)]
pub(super) enum CommandSource {
    ProcessTree,
    /// The agent runs on another computer, and only the connection to it runs here. Its commands
    /// cannot be seen, so its process never ends for being idle.
    Remote,
    #[cfg(any(test, feature = "test-support"))]
    Fixed(Arc<Mutex<Vec<RunningCommand>>>),
}

/// What the client gets in place of the pipes of the process.
pub(super) struct StartedProcess {
    pub process: AgentProcess,
    pub incoming: BoxStream<'static, io::Result<String>>,
    pub outgoing: Outgoing,
    pub stderr: BoxFuture<'static, Result<()>>,
    /// Resolves when the process ends on its own, not when it ends for being idle.
    pub status: ProcessStatus,
    pub debug_log: AcpDebugLog,
}

pub(super) async fn start(
    mut launch: Launch,
    commands: CommandSource,
    debug_log: AcpDebugLog,
    cx: &AsyncApp,
) -> Result<StartedProcess> {
    let executor = cx.background_executor().clone();
    // Finding the shell and starting a program can take half a second on Windows.
    let (launch, launched) = executor
        .spawn(async move {
            let launched = launch();
            (launch, launched)
        })
        .await;
    let launched = launched?;
    let shared = Arc::new(Shared {
        ledger: Mutex::new(Ledger::new(executor.now())),
        child: Mutex::new(ChildSlot::default()),
        commands,
        tracker: Mutex::new(CommandTracker::default()),
        executor: executor.clone(),
    });
    let (command_sender, command_receiver) = mpsc::unbounded();
    let (incoming_sender, incoming) = mpsc::unbounded();
    let (exit_sender, exited) = oneshot::channel();
    let (stderr_sender, stderr_closed) = oneshot::channel::<()>();
    let process = shared.adopt(launched, Phase::Connected, &incoming_sender);
    let supervisor = Supervisor {
        launch: Some(launch),
        shared: shared.clone(),
        commands: command_receiver,
        waiting: VecDeque::new(),
        incoming: incoming_sender,
        process: Some(process),
        exit: Some(exit_sender),
        stderr: Some(stderr_sender),
        debug_log: debug_log.clone(),
    };
    let supervisor = executor.spawn(supervisor.run());
    let outgoing = futures::sink::unfold(
        command_sender.clone(),
        async move |commands: mpsc::UnboundedSender<Command>, line: String| {
            commands
                .unbounded_send(Command::Line(line))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            Ok::<_, io::Error>(commands)
        },
    );
    Ok(StartedProcess {
        process: AgentProcess {
            shared,
            commands: command_sender,
            _supervisor: supervisor,
        },
        incoming: incoming.boxed(),
        outgoing: Box::pin(outgoing),
        stderr: async move {
            // The sender is dropped without a value.
            if stderr_closed.await.is_err() {
                log::debug!("The agent closed its error output");
            }
            Ok(())
        }
        .boxed(),
        status: async move {
            match exited.await {
                Ok(status) => status,
                Err(_) => future::pending().await,
            }
        }
        .boxed_local(),
        debug_log,
    })
}

/// Owns the process of an agent: dropping it ends the process.
pub(super) struct AgentProcess {
    shared: Arc<Shared>,
    commands: mpsc::UnboundedSender<Command>,
    _supervisor: Task<()>,
}

impl AgentProcess {
    /// Since when nothing was said in either direction. `None` while an answer is outstanding, and
    /// when no process runs.
    pub fn quiet_since(&self) -> Option<Instant> {
        let ledger = lock(&self.shared.ledger);
        (ledger.running && ledger.is_quiet()).then_some(ledger.last_activity)
    }

    /// Whether the agent can open these sessions again. It has nothing stored about a session that
    /// never got a message.
    pub fn can_open_again<'a>(&self, session_ids: impl IntoIterator<Item = &'a str>) -> bool {
        if matches!(self.shared.commands, CommandSource::Remote) {
            return false;
        }
        let ledger = lock(&self.shared.ledger);
        (ledger.resumes || ledger.loads)
            && session_ids.into_iter().all(|id| {
                ledger
                    .sessions
                    .get(id)
                    .is_some_and(|session| session.is_stored)
            })
    }

    /// Ends the process unless something was said after `quiet_since`. `open_sessions` are the
    /// ones to open again later.
    pub fn end(&self, quiet_since: Instant, open_sessions: HashSet<String>) {
        let command = Command::End {
            quiet_since,
            open_sessions,
        };
        if self.commands.unbounded_send(command).is_err() {
            log::debug!("The process of the agent has ended already");
        }
    }

    /// Whether a process runs that knows this session, so that something can reach the agent there.
    pub fn runs_session(&self, session_id: &str) -> bool {
        let ledger = lock(&self.shared.ledger);
        ledger.running
            && ledger
                .sessions
                .get(session_id)
                .is_some_and(|session| session.is_attached)
    }

    /// Starts an agent again that ended for being idle, and opens this session there, as the next
    /// message would do. Ends at once when the session is open already.
    pub fn wake(&self, session_id: String) -> BoxFuture<'static, Result<()>> {
        let (answer, answered) = oneshot::channel();
        let is_sent = self
            .commands
            .unbounded_send(Command::Wake { session_id, answer })
            .is_ok();
        async move {
            anyhow::ensure!(is_sent, "The agent has ended.");
            match answered.await {
                Ok(result) => result.map_err(|error| anyhow!("{}", error_message(&error))),
                Err(_) => Err(anyhow!("The agent has ended.")),
            }
        }
        .boxed()
    }

    pub fn running_commands(&self, cx: &App) -> Task<Vec<RunningCommand>> {
        match &self.shared.commands {
            CommandSource::Remote => return Task::ready(Vec::new()),
            CommandSource::ProcessTree => {}
            #[cfg(any(test, feature = "test-support"))]
            CommandSource::Fixed(commands) => return Task::ready(lock(commands).clone()),
        }
        let Some(root) = self.shared.root() else {
            return Task::ready(Vec::new());
        };
        let shared = self.shared.clone();
        cx.background_executor().spawn(async move {
            let processes = processes_of(&root);
            lock(&shared.tracker).commands(&root, &processes)
        })
    }
}

impl Drop for AgentProcess {
    fn drop(&mut self) {
        let child = {
            let mut slot = lock(&self.shared.child);
            slot.closed = true;
            slot.child.take()
        };
        drop(child);
    }
}

#[derive(Default)]
struct ChildSlot {
    child: Option<transport::OwnedChild>,
    /// The connection is gone, so a process that starts just now must end at once.
    closed: bool,
}

struct Shared {
    ledger: Mutex<Ledger>,
    child: Mutex<ChildSlot>,
    commands: CommandSource,
    tracker: Mutex<CommandTracker>,
    executor: BackgroundExecutor,
}

impl Shared {
    fn adopt(
        self: &Arc<Self>,
        launched: LaunchedProcess,
        phase: Phase,
        incoming: &mpsc::UnboundedSender<io::Result<String>>,
    ) -> RunningProcess {
        let LaunchedProcess {
            child,
            exit,
            incoming: lines,
            outgoing,
            stderr,
        } = launched;
        {
            let mut slot = lock(&self.child);
            if !slot.closed {
                slot.child = child;
            }
        }
        lock(&self.ledger).running = true;
        *lock(&self.tracker) = CommandTracker::default();
        let phase = Arc::new(Mutex::new(phase));
        RunningProcess {
            outgoing,
            exit: exit.fuse(),
            reader: self.executor.spawn(read_process(
                lines,
                phase.clone(),
                self.clone(),
                incoming.clone(),
            )),
            phase,
            stderr: self.executor.spawn(async move {
                if let Err(error) = stderr.await {
                    log::warn!("Failed to read the error output of an agent: {error:#}");
                }
            }),
        }
    }

    fn release_child(&self) {
        let child = lock(&self.child).child.take();
        drop(child);
    }

    fn root(&self) -> Option<AgentRoot> {
        if !matches!(self.commands, CommandSource::ProcessTree) {
            return None;
        }
        let slot = lock(&self.child);
        let child = slot.child.as_ref()?;
        Some(AgentRoot {
            id: child.0.id(),
            members: child.0.process_ids(),
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Started again, and the client does not know about it.
    Starting,
    Connected,
    /// Told to end for being idle.
    Ending,
}

struct RunningProcess {
    outgoing: Outgoing,
    exit: Fuse<BoxFuture<'static, Result<ExitStatus>>>,
    phase: Arc<Mutex<Phase>>,
    reader: Task<()>,
    stderr: Task<()>,
}

async fn read_process(
    mut lines: BoxStream<'static, io::Result<String>>,
    phase: Arc<Mutex<Phase>>,
    shared: Arc<Shared>,
    incoming: mpsc::UnboundedSender<io::Result<String>>,
) {
    while let Some(line) = lines.next().await {
        let current_phase = *lock(&phase);
        if current_phase == Phase::Ending {
            continue;
        }
        let is_for_client = match &line {
            Ok(line) => {
                let now = shared.executor.now();
                lock(&shared.ledger).received(line, now)
            }
            Err(_) => current_phase == Phase::Connected,
        };
        if is_for_client && incoming.unbounded_send(line).is_err() {
            return;
        }
    }
    let last_phase = *lock(&phase);
    if last_phase == Phase::Connected {
        incoming.close_channel();
    }
    if last_phase != Phase::Ending {
        lock(&shared.ledger).forget_own_requests();
    }
}

enum Command {
    Line(String),
    End {
        quiet_since: Instant,
        open_sessions: HashSet<String>,
    },
    Wake {
        session_id: String,
        answer: oneshot::Sender<Result<(), Value>>,
    },
}

enum Event {
    Command(Option<Command>),
    Answered(Result<Result<(), Value>, oneshot::Canceled>),
    Exited(Result<ExitStatus>),
}

/// The process went away while the client was connected to it.
enum Lost {
    Exited(Result<ExitStatus>),
    Disconnected,
}

enum Failure {
    /// The agent answered with this JSON-RPC error.
    Refused(Value),
    Lost(Lost),
}

struct Supervisor {
    launch: Option<Launch>,
    shared: Arc<Shared>,
    commands: mpsc::UnboundedReceiver<Command>,
    /// What came from the client while the agent was being started again.
    waiting: VecDeque<Command>,
    incoming: mpsc::UnboundedSender<io::Result<String>>,
    process: Option<RunningProcess>,
    exit: Option<oneshot::Sender<Result<ExitStatus>>>,
    stderr: Option<oneshot::Sender<()>>,
    debug_log: AcpDebugLog,
}

impl Supervisor {
    async fn run(mut self) {
        loop {
            let event = match self.waiting.pop_front() {
                Some(command) => Event::Command(Some(command)),
                None => self.next_event().await,
            };
            let outcome = match event {
                Event::Command(Some(Command::Line(line))) => self.deliver(line).await,
                Event::Command(Some(Command::End {
                    quiet_since,
                    open_sessions,
                })) => {
                    self.end(quiet_since, &open_sessions).await;
                    Ok(())
                }
                Event::Command(Some(Command::Wake { session_id, answer })) => {
                    self.wake(&session_id, answer).await
                }
                Event::Exited(status) => Err(Lost::Exited(status)),
                Event::Command(None) | Event::Answered(_) => return,
            };
            if let Err(lost) = outcome {
                self.connection_lost(lost).await;
                return;
            }
        }
    }

    async fn next_event(&mut self) -> Event {
        let command = self.commands.next();
        let Some(process) = &mut self.process else {
            return Event::Command(command.await);
        };
        match future::select(command, &mut process.exit).await {
            Either::Left((command, _)) => Event::Command(command),
            Either::Right((status, _)) => Event::Exited(status),
        }
    }

    async fn write(&mut self, line: String) -> Result<(), Lost> {
        let Some(process) = &mut self.process else {
            return Err(Lost::Disconnected);
        };
        process.outgoing.send(line).await.map_err(|error| {
            log::warn!("Failed to write to an agent: {error}");
            Lost::Disconnected
        })
    }

    fn send_to_client(&self, message: Value) {
        if self
            .incoming
            .unbounded_send(Ok(message.to_string()))
            .is_err()
        {
            log::debug!("The client of an agent is gone");
        }
    }

    async fn deliver(&mut self, line: String) -> Result<(), Lost> {
        let message = Message::parse(&line);
        let answer = lock(&self.shared.ledger).answer_without_agent(&message);
        match answer {
            Answer::AskAgent => {}
            Answer::Nothing => return Ok(()),
            Answer::Reply(reply) => {
                self.send_to_client(reply);
                return Ok(());
            }
        }

        if self.process.is_none()
            && let Err(error) = self.start_again().await
        {
            self.refuse_waiting(&message, &error);
            return Ok(());
        }
        let session_id = lock(&self.shared.ledger).session_to_restore(&message);
        if let Some(session_id) = session_id {
            match self.restore(&session_id).await {
                Ok(()) => {}
                Err(Failure::Refused(error)) => {
                    self.refuse(&message, &not_continued(error));
                    return Ok(());
                }
                Err(Failure::Lost(lost)) => {
                    // The other conversations with this process learn about it the usual way.
                    if lock(&self.shared.ledger).has_attached_session() {
                        return Err(lost);
                    }
                    let error = self.give_up_start(lost).await;
                    self.refuse_waiting(&message, &error);
                    return Ok(());
                }
            }
        }

        if message.method.as_deref() == Some("session/prompt") {
            self.turn_starts();
        }
        if let Some(process) = &self.process {
            *lock(&process.phase) = Phase::Connected;
        }
        let now = self.shared.executor.now();
        lock(&self.shared.ledger).sent(&line, &message, now);
        self.write(line).await
    }

    async fn wake(
        &mut self,
        session_id: &str,
        answer: oneshot::Sender<Result<(), Value>>,
    ) -> Result<(), Lost> {
        if self.process.is_none()
            && let Err(error) = self.start_again().await
        {
            answer_wake(answer, Err(error.clone()));
            self.refuse_all_waiting(&error);
            return Ok(());
        }
        let is_detached = lock(&self.shared.ledger).is_detached(Some(&session_id.to_owned()));
        if is_detached {
            match self.restore(session_id).await {
                Ok(()) => {}
                Err(Failure::Refused(error)) => {
                    answer_wake(answer, Err(not_continued(error)));
                    return Ok(());
                }
                Err(Failure::Lost(lost)) => {
                    if lock(&self.shared.ledger).has_attached_session() {
                        return Err(lost);
                    }
                    let error = self.give_up_start(lost).await;
                    answer_wake(answer, Err(error.clone()));
                    self.refuse_all_waiting(&error);
                    return Ok(());
                }
            }
        }
        if let Some(process) = &self.process {
            *lock(&process.phase) = Phase::Connected;
        }
        answer_wake(answer, Ok(()));
        Ok(())
    }

    /// Runs before the agent gets the message, so everything it starts for the message is new.
    fn turn_starts(&self) {
        let Some(root) = self.shared.root() else {
            return;
        };
        let last_turn_ended = lock(&self.shared.ledger).last_turn_ended();
        let processes = processes_of(&root);
        lock(&self.shared.tracker).turn_started(&root, &processes, last_turn_ended);
    }

    fn refuse(&self, message: &Message, error: &Value) {
        if let (Some(id), Some(_)) = (&message.id, &message.method) {
            self.refuse_request(id, error);
        }
    }

    fn refuse_request(&self, id: &str, error: &Value) {
        self.send_to_client(json!({
            "jsonrpc": "2.0",
            "id": id_value(id),
            "error": error,
        }));
    }

    /// Without this, each of the waiting messages would try to start the agent again.
    fn refuse_waiting(&mut self, message: &Message, error: &Value) {
        self.refuse(message, error);
        self.refuse_all_waiting(error);
    }

    fn refuse_all_waiting(&mut self, error: &Value) {
        for command in std::mem::take(&mut self.waiting) {
            match command {
                Command::Line(line) => self.refuse(&Message::parse(&line), error),
                Command::Wake { answer, .. } => answer_wake(answer, Err(error.clone())),
                Command::End { .. } => {}
            }
        }
    }

    async fn start_again(&mut self) -> Result<(), Value> {
        log::info!("Starting an idle agent again");
        let launched = match &mut self.launch {
            Some(launch) => launch(),
            None => Err(anyhow!("The agent has ended")),
        };
        let launched = launched.map_err(|error| not_started(&format!("{error:#}")))?;
        self.process = Some(self.shared.adopt(launched, Phase::Starting, &self.incoming));
        let parameters = lock(&self.shared.ledger).initialize.clone();
        match self.request("initialize", parameters).await {
            Ok(()) => Ok(()),
            Err(Failure::Refused(error)) => {
                self.give_up_start(Lost::Disconnected).await;
                Err(not_started(error_message(&error)))
            }
            Err(Failure::Lost(lost)) => Err(self.give_up_start(lost).await),
        }
    }

    /// Ends a process that did not get as far as working, and tells what it said last.
    async fn give_up_start(&mut self, lost: Lost) -> Value {
        let Some(mut process) = self.process.take() else {
            return not_started("");
        };
        let status = match lost {
            Lost::Exited(status) => status.ok(),
            Lost::Disconnected => {
                let timeout = self.shared.executor.timer(LAST_OUTPUT_TIMEOUT);
                match future::select(&mut process.exit, timeout).await {
                    Either::Left((status, _)) => status.ok(),
                    Either::Right(_) => None,
                }
            }
        };
        let timeout = self.shared.executor.timer(LAST_OUTPUT_TIMEOUT);
        future::select(&mut process.stderr, timeout).await;
        *lock(&process.phase) = Phase::Ending;
        self.shared.release_child();

        let mut reason = Vec::new();
        if let Some(status) = status {
            reason.push(format!("Server exited with status {status}"));
        }
        reason.extend(self.debug_log.trailing_stderr());
        let error = not_started(&reason.join("\n"));
        let unanswered = lock(&self.shared.ledger).agent_ended();
        for id in unanswered {
            self.refuse_request(&id, &error);
        }
        error
    }

    /// Opens a session in the new process and brings it to the state that the client shows.
    async fn restore(&mut self, session_id: &str) -> Result<(), Failure> {
        let opening = lock(&self.shared.ledger).begin_restore(session_id);
        let Some((method, parameters)) = opening else {
            return Ok(());
        };
        let result = self.open_and_set(method, parameters).await;
        let updates = lock(&self.shared.ledger).finish_restore(result.is_ok());
        for update in updates {
            self.send_to_client(update);
        }
        result
    }

    async fn open_and_set(
        &mut self,
        method: &'static str,
        parameters: Value,
    ) -> Result<(), Failure> {
        self.request(method, parameters).await?;
        let mut attempts = HashMap::default();
        loop {
            let setting = lock(&self.shared.ledger).next_setting(&mut attempts);
            let Some((method, parameters)) = setting else {
                return Ok(());
            };
            match self.request(method, parameters).await {
                Ok(()) => {}
                Err(Failure::Refused(error)) => {
                    log::warn!(
                        "An agent that was started again refused a setting: {}",
                        error_message(&error)
                    );
                }
                Err(lost) => return Err(lost),
            }
        }
    }

    async fn request(&mut self, method: &'static str, parameters: Value) -> Result<(), Failure> {
        let now = self.shared.executor.now();
        let (line, mut answer) = lock(&self.shared.ledger).own_request(method, parameters, now);
        self.write(line).await.map_err(Failure::Lost)?;
        loop {
            let Some(process) = &mut self.process else {
                return Err(Failure::Lost(Lost::Disconnected));
            };
            let mut exit = &mut process.exit;
            let mut command = self.commands.next();
            let event = futures::select_biased! {
                result = answer => Event::Answered(result),
                status = exit => Event::Exited(status),
                command = command => Event::Command(command),
            };
            match event {
                Event::Answered(Ok(result)) => return result.map_err(Failure::Refused),
                Event::Exited(status) => return Err(Failure::Lost(Lost::Exited(status))),
                Event::Answered(Err(_)) | Event::Command(None) => {
                    return Err(Failure::Lost(Lost::Disconnected));
                }
                Event::Command(Some(Command::End { .. })) => {}
                Event::Command(Some(wake @ Command::Wake { .. })) => self.waiting.push_back(wake),
                Event::Command(Some(Command::Line(line))) => {
                    let message = Message::parse(&line);
                    if message.method.is_some() {
                        self.waiting.push_back(Command::Line(line));
                    } else {
                        // The agent may need this answer before it can give its own.
                        let now = self.shared.executor.now();
                        lock(&self.shared.ledger).sent(&line, &message, now);
                        self.write(line).await.map_err(Failure::Lost)?;
                    }
                }
            }
        }
    }

    async fn end(&mut self, quiet_since: Instant, open_sessions: &HashSet<String>) {
        let Some(process) = self.process.take() else {
            return;
        };
        let ends = {
            let mut ledger = lock(&self.shared.ledger);
            let ends = ledger.is_quiet() && ledger.last_activity == quiet_since;
            if ends {
                *lock(&process.phase) = Phase::Ending;
                ledger.sessions.retain(|id, _| open_sessions.contains(id));
                ledger.agent_ended();
            }
            ends
        };
        if !ends {
            self.process = Some(process);
            return;
        }
        let RunningProcess {
            outgoing,
            exit,
            reader,
            stderr,
            ..
        } = process;
        // The end of its input tells the agent to end.
        drop(outgoing);
        let timeout = self.shared.executor.timer(END_TIMEOUT);
        future::select(exit, timeout).await;
        self.shared.release_child();
        drop((reader, stderr));
        log::info!("Ended the process of an idle agent");
    }

    async fn connection_lost(&mut self, lost: Lost) {
        self.commands.close();
        let Some(mut process) = self.process.take() else {
            return;
        };
        let status = match lost {
            Lost::Exited(status) => status,
            Lost::Disconnected => {
                let timeout = self.shared.executor.timer(END_TIMEOUT);
                match future::select(&mut process.exit, timeout).await {
                    Either::Left((status, _)) => status,
                    Either::Right(_) => {
                        self.incoming.close_channel();
                        (&mut process.exit).await
                    }
                }
            }
        };
        lock(&self.shared.ledger).running = false;
        // Nothing starts from this installation any more, so an update may remove it.
        drop(self.launch.take());
        if let Some(exit) = self.exit.take()
            && exit.send(status).is_err()
        {
            log::debug!("Nobody waits for the end of an agent");
        }

        let RunningProcess {
            outgoing,
            reader,
            stderr,
            ..
        } = process;
        drop(outgoing);
        let incoming = self.incoming.clone();
        let stderr_closed = self.stderr.take();
        futures::join!(
            async move {
                reader.await;
                incoming.close_channel();
            },
            async move {
                stderr.await;
                drop(stderr_closed);
            }
        );
    }
}

fn answer_wake(answer: oneshot::Sender<Result<(), Value>>, result: Result<(), Value>) {
    if answer.send(result).is_err() {
        log::debug!("Nobody waits any more for an agent that was started again");
    }
}

fn not_started(reason: &str) -> Value {
    let mut message = "The agent could not be started again.".to_owned();
    if !reason.is_empty() {
        message.push('\n');
        message.push_str(reason);
    }
    json!({ "code": NOT_STARTED_AGAIN, "message": message })
}

fn not_continued(error: Value) -> Value {
    // The client offers to sign in when it gets this error as it is.
    let is_auth_required = error.get("code").and_then(Value::as_i64)
        == Some(i64::from(i32::from(acp_v2::ErrorCode::AuthRequired)));
    if is_auth_required {
        return error;
    }
    json!({
        "code": NOT_STARTED_AGAIN,
        "message": format!(
            "The agent could not continue this conversation: {}",
            error_message(&error)
        ),
    })
}

fn error_message(error: &Value) -> &str {
    error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown error")
}

#[derive(Deserialize)]
struct Envelope<'a> {
    #[serde(borrow)]
    id: Option<&'a RawValue>,
    method: Option<String>,
    #[serde(borrow)]
    params: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
    #[serde(borrow)]
    error: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionParameters {
    session_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateParameters<'a> {
    session_id: String,
    #[serde(borrow)]
    update: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateKind {
    session_update: String,
}

fn raw_to_value(raw: Option<&RawValue>) -> Value {
    raw.and_then(|raw| serde_json::from_str(raw.get()).ok())
        .unwrap_or_default()
}

/// The two sides may write the same id differently, for example with other escapes.
fn id_text(raw: &RawValue) -> String {
    raw_to_value(Some(raw)).to_string()
}

fn id_value(id: &str) -> Value {
    serde_json::from_str(id).unwrap_or_default()
}

struct Message {
    id: Option<String>,
    method: Option<String>,
    session_id: Option<String>,
}

impl Message {
    fn parse(line: &str) -> Self {
        let Ok(envelope) = serde_json::from_str::<Envelope>(line) else {
            return Self {
                id: None,
                method: None,
                session_id: None,
            };
        };
        Self {
            id: envelope.id.map(id_text),
            session_id: envelope
                .params
                .and_then(|raw| serde_json::from_str::<SessionParameters>(raw.get()).ok())
                .and_then(|parameters| parameters.session_id),
            method: envelope.method,
        }
    }
}

enum Answer {
    AskAgent,
    Nothing,
    Reply(Value),
}

/// The mode and the options of a session as the agent reports them.
#[derive(Clone, Debug, Default, PartialEq)]
struct Settings {
    mode: Option<String>,
    options: Vec<Value>,
}

impl Settings {
    fn from_response(result: &Value) -> Self {
        Self {
            mode: text_at(result, "/modes/currentModeId"),
            options: options_of(result),
        }
    }
}

fn text_at(value: &Value, pointer: &str) -> Option<String> {
    value.pointer(pointer)?.as_str().map(str::to_owned)
}

fn options_of(value: &Value) -> Vec<Value> {
    value
        .get("configOptions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Whether a list of choices, which can have groups, has this value.
fn offers(option: &Value, value: &Value) -> bool {
    if value.is_boolean() {
        return true;
    }
    option
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|choices| {
            choices
                .iter()
                .any(|choice| choice.get("value") == Some(value) || offers(choice, value))
        })
}

struct Session {
    /// What it was opened with: the folders and the tool servers.
    opened_with: Value,
    settings: Settings,
    /// Whether the running process knows the session.
    is_attached: bool,
    is_stored: bool,
}

struct Restoring {
    session_id: String,
    /// The agent repeats a history that the thread shows already.
    replays: bool,
    wanted: Settings,
}

struct Pending {
    method: String,
    session_id: Option<String>,
    parameters: Value,
    /// Only for the requests of the supervisor itself.
    answer: Option<oneshot::Sender<Result<(), Value>>>,
}

/// Follows what the client and the agent say to each other, as far as it is needed to start the
/// agent again in the same state.
struct Ledger {
    running: bool,
    last_activity: Instant,
    last_turn_ended: Option<u64>,
    initialize: Value,
    resumes: bool,
    loads: bool,
    sessions: HashMap<String, Session>,
    /// The session that announced a subagent, by the session of the subagent.
    parents: HashMap<String, String>,
    pending: HashMap<String, Pending>,
    requests_from_agent: HashSet<String>,
    restoring: Option<Restoring>,
    own_requests: u64,
}

impl Ledger {
    fn new(now: Instant) -> Self {
        Self {
            running: false,
            last_activity: now,
            last_turn_ended: None,
            initialize: Value::Null,
            resumes: false,
            loads: false,
            sessions: HashMap::default(),
            parents: HashMap::default(),
            pending: HashMap::default(),
            requests_from_agent: HashSet::default(),
            restoring: None,
            own_requests: 0,
        }
    }

    fn is_quiet(&self) -> bool {
        self.pending.is_empty() && self.requests_from_agent.is_empty()
    }

    fn has_attached_session(&self) -> bool {
        self.sessions.values().any(|session| session.is_attached)
    }

    fn is_detached(&self, session_id: Option<&String>) -> bool {
        session_id
            .and_then(|id| self.sessions.get(id))
            .is_some_and(|session| !session.is_attached)
    }

    /// `None` while a turn runs, and before the first one.
    fn last_turn_ended(&self) -> Option<u64> {
        let turn_runs = self
            .pending
            .values()
            .any(|pending| pending.method == "session/prompt");
        self.last_turn_ended.filter(|_| !turn_runs)
    }

    /// An agent need not start only to hear that a session it does not know is closed.
    fn answer_without_agent(&mut self, message: &Message) -> Answer {
        if self.running && !self.is_detached(message.session_id.as_ref()) {
            return Answer::AskAgent;
        }
        match (&message.id, message.method.as_deref()) {
            // An answer to the process that has ended.
            (_, None) => Answer::Nothing,
            (_, Some("session/cancel")) => Answer::Nothing,
            (_, Some("$/cancel_request")) if !self.running => Answer::Nothing,
            (Some(id), Some("session/close")) => {
                if let Some(session_id) = &message.session_id {
                    self.sessions.remove(session_id);
                }
                Answer::Reply(json!({ "jsonrpc": "2.0", "id": id_value(id), "result": {} }))
            }
            _ => Answer::AskAgent,
        }
    }

    fn session_to_restore(&self, message: &Message) -> Option<String> {
        let method = message.method.as_deref()?;
        if matches!(
            method,
            "session/load" | "session/resume" | "session/close" | "session/delete"
        ) {
            return None;
        }
        message
            .session_id
            .clone()
            .filter(|id| self.is_detached(Some(id)))
    }

    fn sent(&mut self, line: &str, message: &Message, now: Instant) {
        self.last_activity = now;
        let Some(id) = &message.id else {
            return;
        };
        let Some(method) = &message.method else {
            self.requests_from_agent.remove(id);
            return;
        };
        let keeps_parameters = matches!(
            method.as_str(),
            "initialize"
                | "session/new"
                | "session/load"
                | "session/resume"
                | "session/fork"
                | "session/set_mode"
        );
        let parameters = if keeps_parameters {
            serde_json::from_str::<Envelope>(line)
                .map(|envelope| raw_to_value(envelope.params))
                .unwrap_or_default()
        } else {
            Value::Null
        };
        if method == "initialize" {
            self.initialize = parameters.clone();
        }
        self.pending.insert(
            id.clone(),
            Pending {
                method: method.clone(),
                session_id: message.session_id.clone(),
                parameters,
                answer: None,
            },
        );
    }

    fn own_request(
        &mut self,
        method: &'static str,
        parameters: Value,
        now: Instant,
    ) -> (String, oneshot::Receiver<Result<(), Value>>) {
        self.last_activity = now;
        self.own_requests += 1;
        let id = Value::from(format!("feather-restart-{}", self.own_requests));
        let (answer, answered) = oneshot::channel();
        let line = json!({
            "jsonrpc": "2.0",
            "id": &id,
            "method": method,
            "params": &parameters,
        })
        .to_string();
        self.pending.insert(
            id.to_string(),
            Pending {
                method: method.to_owned(),
                session_id: text_at(&parameters, "/sessionId"),
                parameters,
                answer: Some(answer),
            },
        );
        (line, answered)
    }

    fn forget_own_requests(&mut self) {
        self.pending.retain(|_, pending| pending.answer.is_none());
    }

    /// Returns whether the client gets the message.
    fn received(&mut self, line: &str, now: Instant) -> bool {
        self.last_activity = now;
        let Ok(envelope) = serde_json::from_str::<Envelope>(line) else {
            return true;
        };
        match (envelope.id, envelope.method.as_deref()) {
            (Some(id), None) => {
                let Some(pending) = self.pending.remove(&id_text(id)) else {
                    return true;
                };
                if envelope.error.is_none() {
                    self.apply(&pending, envelope.result);
                }
                if pending.method == "session/prompt" {
                    self.last_turn_ended = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .map(|elapsed| elapsed.as_secs());
                }
                let Some(answer) = pending.answer else {
                    return true;
                };
                let result = match envelope.error {
                    Some(error) => Err(raw_to_value(Some(error))),
                    None => Ok(()),
                };
                if answer.send(result).is_err() {
                    log::debug!("Nobody waits for the answer of an agent that was started again");
                }
                false
            }
            (Some(id), Some(_)) => {
                self.requests_from_agent.insert(id_text(id));
                true
            }
            (None, Some("session/update")) => envelope
                .params
                .and_then(|raw| serde_json::from_str::<UpdateParameters>(raw.get()).ok())
                .is_none_or(|parameters| self.received_update(&parameters)),
            _ => true,
        }
    }

    fn apply(&mut self, pending: &Pending, result: Option<&RawValue>) {
        let session = pending
            .session_id
            .as_ref()
            .and_then(|id| self.sessions.get_mut(id));
        match pending.method.as_str() {
            "initialize" => {
                let result = raw_to_value(result);
                self.loads =
                    result.pointer("/agentCapabilities/loadSession") == Some(&Value::Bool(true));
                self.resumes = result
                    .pointer("/agentCapabilities/sessionCapabilities/resume")
                    .is_some_and(|resume| !resume.is_null());
            }
            "session/new" | "session/fork" => {
                let result = raw_to_value(result);
                if let Some(session_id) = text_at(&result, "/sessionId") {
                    let is_stored = pending.method == "session/fork";
                    self.opened(session_id, &pending.parameters, &result, is_stored);
                }
            }
            "session/load" | "session/resume" => {
                if let Some(session_id) = pending.session_id.clone() {
                    if let Some(restoring) = &mut self.restoring
                        && restoring.session_id == session_id
                    {
                        restoring.replays = false;
                    }
                    let result = raw_to_value(result);
                    self.opened(session_id, &pending.parameters, &result, true);
                }
            }
            "session/prompt" => {
                if let Some(session) = session {
                    session.is_stored = true;
                }
            }
            "session/set_mode" => {
                if let Some(session) = session {
                    session.settings.mode = text_at(&pending.parameters, "/modeId");
                }
            }
            "session/set_config_option" => {
                if let Some(session) = session {
                    session.settings.options = options_of(&raw_to_value(result));
                }
            }
            "session/close" | "session/delete" => {
                if let Some(session_id) = &pending.session_id {
                    self.sessions.remove(session_id);
                }
            }
            _ => {}
        }
    }

    fn opened(&mut self, session_id: String, parameters: &Value, result: &Value, is_stored: bool) {
        let mut opened_with = parameters.clone();
        if let Some(parameters) = opened_with.as_object_mut() {
            parameters.retain(|name, _| name != "sessionId" && name != "configOptions");
        }
        self.sessions.insert(
            session_id,
            Session {
                opened_with,
                settings: Settings::from_response(result),
                is_attached: true,
                is_stored,
            },
        );
    }

    fn received_update(&mut self, parameters: &UpdateParameters) -> bool {
        let session_id = &parameters.session_id;
        let Ok(UpdateKind {
            session_update: kind,
        }) = serde_json::from_str(parameters.update.get())
        else {
            return true;
        };
        if kind == "subagent_update"
            && let Some(child) = text_at(&raw_to_value(Some(parameters.update)), "/sessionId")
            && child != *session_id
        {
            self.parents.insert(child, session_id.clone());
        }

        let is_setting = matches!(
            kind.as_str(),
            "current_mode_update" | "config_option_update"
        );
        let mut is_hidden = false;
        if let Some(restoring) = &self.restoring {
            let root = self.root_of(session_id);
            if root == restoring.session_id {
                if restoring.replays {
                    return kind == "available_commands_update";
                }
                // The client gets the final settings when all of them are set.
                is_hidden = is_setting && *session_id == restoring.session_id;
            } else if restoring.replays && !self.sessions.contains_key(root) {
                // The history has subagents that were not announced to this client.
                return false;
            }
        }
        if is_setting && let Some(session) = self.sessions.get_mut(session_id) {
            let update = raw_to_value(Some(parameters.update));
            if kind == "current_mode_update" {
                session.settings.mode = text_at(&update, "/currentModeId");
            } else {
                session.settings.options = options_of(&update);
            }
        }
        !is_hidden
    }

    fn root_of<'a>(&'a self, session_id: &'a str) -> &'a str {
        let mut root = session_id;
        // An agent could announce two sessions as subagents of each other.
        for _ in 0..self.parents.len() {
            match self.parents.get(root) {
                Some(parent) => root = parent,
                None => break,
            }
        }
        root
    }

    fn begin_restore(&mut self, session_id: &str) -> Option<(&'static str, Value)> {
        let session = self.sessions.get(session_id)?;
        let method = if self.resumes {
            "session/resume"
        } else {
            "session/load"
        };
        let mut parameters = session.opened_with.clone();
        parameters
            .as_object_mut()?
            .insert("sessionId".to_owned(), session_id.into());
        self.restoring = Some(Restoring {
            session_id: session_id.to_owned(),
            replays: !self.resumes,
            wanted: session.settings.clone(),
        });
        Some((method, parameters))
    }

    /// The next request that brings the session closer to the settings it had.
    fn next_setting(&self, attempts: &mut HashMap<String, usize>) -> Option<(&'static str, Value)> {
        let Restoring {
            session_id, wanted, ..
        } = self.restoring.as_ref()?;
        let current = &self.sessions.get(session_id)?.settings;
        let mut may_try = |name: String| {
            let attempts = attempts.entry(name).or_default();
            *attempts += 1;
            *attempts <= SETTING_ATTEMPTS
        };
        for option in &wanted.options {
            let (Some(id), Some(value)) = (
                option.get("id").and_then(Value::as_str),
                option.get("currentValue"),
            ) else {
                continue;
            };
            let is_different = current.options.iter().any(|option| {
                option.get("id").and_then(Value::as_str) == Some(id)
                    && option.get("currentValue") != Some(value)
                    && offers(option, value)
            });
            if is_different && may_try(format!("option {id}")) {
                let mut parameters = json!({
                    "sessionId": session_id,
                    "configId": id,
                    "value": value,
                });
                if value.is_boolean()
                    && let Some(parameters) = parameters.as_object_mut()
                {
                    parameters.insert("type".to_owned(), "boolean".into());
                }
                return Some(("session/set_config_option", parameters));
            }
        }
        if let (Some(mode), Some(current)) = (&wanted.mode, &current.mode)
            && mode != current
            && may_try("mode".to_owned())
        {
            return Some((
                "session/set_mode",
                json!({ "sessionId": session_id, "modeId": mode }),
            ));
        }
        None
    }

    /// Returns what the client has to be told, because the session could not be brought to the
    /// state that the client shows.
    fn finish_restore(&mut self, succeeded: bool) -> Vec<Value> {
        let Some(restoring) = self.restoring.take() else {
            return Vec::new();
        };
        let Some(session) = self.sessions.get_mut(&restoring.session_id) else {
            return Vec::new();
        };
        if !succeeded {
            session.is_attached = false;
            session.settings = restoring.wanted;
            return Vec::new();
        }
        let mut updates = Vec::new();
        if session.settings.options != restoring.wanted.options {
            updates.push(json!({
                "sessionUpdate": "config_option_update",
                "configOptions": &session.settings.options,
            }));
        }
        if session.settings.mode != restoring.wanted.mode
            && let Some(mode) = &session.settings.mode
        {
            updates.push(json!({
                "sessionUpdate": "current_mode_update",
                "currentModeId": mode,
            }));
        }
        updates
            .into_iter()
            .map(|update| {
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": { "sessionId": &restoring.session_id, "update": update },
                })
            })
            .collect()
    }

    /// Returns the requests of the client that get no answer any more.
    fn agent_ended(&mut self) -> Vec<String> {
        self.running = false;
        self.requests_from_agent.clear();
        for session in self.sessions.values_mut() {
            session.is_attached = false;
        }
        self.pending
            .drain()
            .filter(|(_, pending)| pending.answer.is_none())
            .map(|(id, _)| id)
            .collect()
    }
}
