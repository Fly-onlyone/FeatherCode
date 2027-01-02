//! Feather: agents such as Claude Code and Codex in the terminals of the panel. The crate
//! `feather_terminal_agents` knows the agents. This module finds and starts them, follows what they
//! report, and continues their conversations.

use super::{
    feather_background::PanelSessionSource,
    feather_background_jobs::BackgroundJob,
    feather_jobs::{remember_jobs, remembered_jobs},
    feather_keep::{AgentKeep, ClosedWindowsGoOn, KeptRunning, is_kept_by_user},
    *,
};
use crate::{
    ThreadWork,
    feather_session_store::{CostSource, SessionStore, StoredCost},
    terminal_thread_metadata_store::AgentInTerminal,
};
use ::feather_agent_tools::{
    AgentToolsSettings, Registration, SERVER_NAME, TOOLS_WITHOUT_QUESTION, ToolSession,
};
use ::feather_schedules::{
    ScheduledJob, Time, keep_planning_times, now, pause_among, waiting_jobs,
};
use agent_servers::TerminalCommands;
use chrono::Local;
use feather_terminal_agents::{
    AgentReport, ReportedState, TerminalAgent, TerminalAgentOptions, after_clearing_the_screen,
    candidates, claude_jobs, claude_sessions, command_line, is_below, is_conversation_id,
    program_extensions,
};
use fs::RemoveOptions;
use futures::{StreamExt as _, future::Shared};
use gpui::{AnyWindowHandle, Global};
use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    io::BufReader,
    path::Path,
    time::Instant,
};
use terminal::{Terminal, UserInput};
use util::shell::ShellKind;
use uuid::Uuid;

const START_CHECK_INTERVAL: Duration = Duration::from_millis(50);
/// Finding the agent and opening its terminal takes a second or two.
const START_TIMEOUT: Duration = Duration::from_secs(60);
const REPORT_LATENCY: Duration = Duration::from_millis(50);
/// How long after new output the agent is looked at. A program that ends leaves a prompt behind,
/// which is output too.
const CHECK_DELAY: Duration = Duration::from_secs(10);
/// An agent that works shows it all the time.
const QUIET_TIME: Duration = Duration::from_secs(5);
/// How often the end of a keep is looked at. A timer can stand still while the computer sleeps.
const KEEP_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// How often the file of a session that Claude Code runs in the background is looked at.
const JOB_CHECK_INTERVAL: Duration = Duration::from_secs(2);
/// As `KEEP_CHECK_INTERVAL`, for the end of a pause at the usage limit.
const PAUSE_CHECK_INTERVAL: Duration = Duration::from_secs(30);
/// The user can end the wait of Claude Code for the usage limit and start it again. It reports
/// neither, and only writes the first line once, and the second one at the bottom while it waits.
/// https://code.claude.com/docs/en/interactive-mode#cancel-the-wait
const WAIT_CANCELLED: &str = "Automatic continue cancelled";
const WAITS: &str = "Continuing automatically at";
/// How many of the last lines are the bottom: the input of Claude Code and its hints.
const BOTTOM_LINES: usize = 8;
/// Set once an agent that asks before it reports has reported.
const REPORTS_KEY_PREFIX: &str = "feather_terminal_agent_reports";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerminalAgentState {
    /// The agent waits for a task, and there is no news.
    Ready,
    Working,
    /// The agent goes on when the user permits or answers something.
    Waiting,
    Done,
}

impl TerminalAgentState {
    pub fn work(self) -> ThreadWork {
        match self {
            Self::Working => ThreadWork::Working,
            Self::Waiting => ThreadWork::WaitingForAnswer,
            Self::Ready | Self::Done => ThreadWork::Idle,
        }
    }
}

#[derive(Default)]
pub(super) struct TerminalAgents {
    /// The result of the last search.
    found: Vec<&'static TerminalAgent>,
    launches: HashMap<TerminalId, Launch>,
    sessions: HashMap<TerminalId, AgentSession>,
    /// Why agents that nobody looked at did not start, until their starter asks.
    failed_starts: HashMap<TerminalId, anyhow::Error>,
    watcher: Option<Task<()>>,
}

/// How the terminal of an agent starts.
#[derive(Default)]
struct Launch {
    /// `None` when the agent cannot start. The terminal opens without it.
    command: Option<String>,
    variables: HashMap<String, String>,
    /// The agent gets its first prompt with the command, and nobody has to type it.
    has_prompt: bool,
}

struct AgentSession {
    agent: &'static TerminalAgent,
    /// The conversation that the next start continues.
    conversation: Option<String>,
    working_directory: Option<PathBuf>,
    /// `None` while the agent has reported nothing, and after it ended.
    state: Option<TerminalAgentState>,
    /// The state that the time of the last activity was last looked at for.
    noted_state: Option<TerminalAgentState>,
    /// The name of the files of this start.
    file_id: Uuid,
    report_time: u64,
    /// The input of the user when the state changed.
    input: UserInput,
    last_output: Option<Instant>,
    is_check_scheduled: bool,
    /// The last toast says that the agent waits. The user can have closed it.
    has_waiting_toast: bool,
    /// The agent asks the user about the reports first, and has never reported before.
    may_ask_about_reports: bool,
    commands: TerminalCommands,
    /// What the agent will do by itself later, as of the end of its last turn.
    jobs: Vec<ScheduledJob>,
    /// The conversation went on without Feather before, so what its agent has planned is known only
    /// from the file of its session, or else at the end of the next turn.
    may_have_jobs: bool,
    limit: Option<LimitPause>,
    /// Says when a pause has passed without a sign of the agent.
    pause_end: Option<Task<()>>,
    /// The turn has ended while background agents still work. A key that stops a turn leaves them
    /// running.
    has_background_agents: bool,
    /// The agent wants the session to go on without its window. It is not saved.
    keep: Option<KeepOfAgent>,
    /// When the program began its conversation, see `AgentReport::conversation_began`.
    conversation_began: Option<u64>,
    /// The terminal has only joined a session that goes on without it. Such an agent reports nothing
    /// to Feather.
    joined: Option<JoinedJob>,
    /// The tools of Feather, which end with it.
    _code_tools: Option<Registration>,
    program: Program,
}

struct JoinedJob {
    job: BackgroundJob,
    _follow: Task<()>,
}

/// The usage limit has ended the turn.
struct LimitPause {
    resets_at: Time,
    /// The user does not want the agent to go on by itself.
    is_cancelled: bool,
    /// How often the terminal had the words of a cancelled wait before, as from an earlier limit.
    earlier_cancels: usize,
}

/// The program of an agent, as far as it is known without its reports. Codex says nothing before
/// its first prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Program {
    Started,
    /// It was not there at the first look. A slow computer can need more time to start it.
    NotFound,
    Runs,
    Ended,
}

struct KeepOfAgent {
    keep: AgentKeep,
    _end: Task<()>,
}

struct FoundAgent {
    agent: &'static TerminalAgent,
    program: PathBuf,
}

pub(super) struct AgentTerminalRequest {
    pub terminal_id: TerminalId,
    pub agent: &'static TerminalAgent,
    pub conversation: Option<String>,
    pub options: TerminalAgentOptions,
    pub working_directory: Option<PathBuf>,
    pub custom_title: Option<SharedString>,
    pub initial_title: Option<SharedString>,
    pub created_at: Option<DateTime<Utc>>,
    /// What the agent begins with by itself. It is among the pending tasks as well.
    pub prompt: Option<String>,
    /// Whether the panel shows the terminal.
    pub select: bool,
    pub focus: bool,
    pub source: AgentThreadSource,
}

impl AgentSession {
    fn new(agent: &'static TerminalAgent, conversation: Option<String>) -> Self {
        Self {
            agent,
            conversation,
            working_directory: None,
            state: None,
            noted_state: None,
            file_id: Uuid::new_v4(),
            report_time: 0,
            input: UserInput::default(),
            last_output: None,
            is_check_scheduled: false,
            has_waiting_toast: false,
            may_ask_about_reports: false,
            commands: TerminalCommands::default(),
            jobs: Vec::new(),
            may_have_jobs: false,
            limit: None,
            pause_end: None,
            has_background_agents: false,
            keep: None,
            conversation_began: None,
            joined: None,
            _code_tools: None,
            program: Program::Started,
        }
    }

    /// For a conversation that goes on: the agent brings its jobs back.
    fn recall_jobs(&mut self, cx: &App) {
        let Some(conversation) = &self.conversation else {
            return;
        };
        let remembered = remembered_jobs(conversation, cx);
        self.may_have_jobs = remembered.is_none() && self.agent.plans_jobs();
        self.jobs = remembered.unwrap_or_default();
    }

    /// What the agent waits for. The pause at the usage limit comes first.
    fn waiting_jobs(&self) -> Vec<ScheduledJob> {
        let pause = self
            .limit
            .as_ref()
            .filter(|limit| !limit.is_cancelled)
            .map(|limit| ScheduledJob::limit_reset(limit.resets_at));
        let jobs = pause
            .into_iter()
            .chain(self.jobs.iter().cloned())
            .collect::<Vec<_>>();
        waiting_jobs(&jobs, now())
    }

    fn is_busy(&self) -> bool {
        self.state
            .is_some_and(|state| state.work() != ThreadWork::Idle)
    }

    /// Whether the agent has started, and will only later say what it does.
    fn is_silent(&self) -> bool {
        self.state.is_none()
            && self.agent.reports_state()
            && self.program != Program::Ended
            && self.joined.is_none()
    }

    /// What the agent does. A silent one waits for its first prompt, which counts only while the
    /// user keeps the session.
    fn work(&self, is_kept_by_user: bool) -> Option<ThreadWork> {
        match self.state {
            Some(state) => Some(state.work()),
            None => (is_kept_by_user && self.is_silent()).then_some(ThreadWork::Idle),
        }
    }

    fn keep(&self) -> Option<&AgentKeep> {
        let keep = &self.keep.as_ref()?.keep;
        (!keep.is_over()).then_some(keep)
    }
}

// Files.

fn not_installed(agent: &TerminalAgent) -> anyhow::Error {
    anyhow!("{} is not installed on this computer.", agent.name)
}

fn reports_folder() -> PathBuf {
    paths::data_dir().join("terminal_agents")
}

fn report_path(file_id: Uuid) -> PathBuf {
    reports_folder().join(format!("{file_id}.json"))
}

fn settings_path(file_id: Uuid) -> PathBuf {
    reports_folder().join(format!("{file_id}.settings.json"))
}

/// `None` for the settings and for a report that is still being written.
fn file_id_of(path: &Path) -> Option<Uuid> {
    (path.extension() == Some(OsStr::new("json")))
        .then(|| Uuid::parse_str(path.file_stem()?.to_str()?).ok())
        .flatten()
}

struct OldReports(Shared<Task<()>>);

impl Global for OldReports {}

/// Deletes the files that an earlier run of Feather left behind.
pub(crate) fn remove_old_reports(fs: Arc<dyn Fs>, cx: &mut App) {
    let removal = cx
        .background_spawn(async move {
            let folder = reports_folder();
            if !fs.is_dir(&folder).await {
                return;
            }
            let Some(mut files) = fs.read_dir(&folder).await.log_err() else {
                return;
            };
            while let Some(file) = files.next().await {
                if let Some(file) = file.log_err() {
                    fs.remove_file(&file, RemoveOptions::default())
                        .await
                        .log_err();
                }
            }
        })
        .shared();
    cx.set_global(OldReports(removal));
}

// Finding the agents.

/// The value that the terminal gets. Tests do not see what is installed on their computer.
fn search_path(variables: &HashMap<String, String>) -> Option<OsString> {
    let own = variables
        .get("PATH")
        .or_else(|| {
            variables
                .iter()
                .find(|(name, _)| cfg!(windows) && name.eq_ignore_ascii_case("PATH"))
                .map(|(_, value)| value)
        })
        .map(OsString::from);
    if cfg!(any(test, feature = "test-support")) {
        return own;
    }
    own.or_else(|| std::env::var_os("PATH"))
}

/// Skips a program that lies in the project, also behind a link: opening a project must not be
/// enough to run something of it.
async fn find_program(
    fs: &dyn Fs,
    command: &str,
    search_path: &OsStr,
    extensions: &[&str],
    project_folders: &[PathBuf],
) -> Option<PathBuf> {
    for candidate in candidates(command, search_path, extensions) {
        if !fs.is_file(&candidate).await {
            continue;
        }
        let folder = candidate.parent()?;
        let (Ok(folder), Ok(program)) = (
            fs.canonicalize(folder).await,
            fs.canonicalize(&candidate).await,
        ) else {
            continue;
        };
        if is_below(&folder, project_folders) || is_below(&program, project_folders) {
            log::info!(
                "skipping {} because it is in the project",
                candidate.display()
            );
            continue;
        }
        return Some(candidate);
    }
    None
}

fn launch_line(
    agent: &TerminalAgent,
    conversation: Option<&str>,
    options: &TerminalAgentOptions,
    settings_path: &Path,
    tools_path: Option<&Path>,
    program: &Path,
    shell: ShellKind,
) -> Result<String> {
    let mut arguments = agent.option_arguments(options)?;
    arguments.extend(agent.arguments(conversation, settings_path, tools_path)?);
    command_line(shell, program, &arguments)
}

/// The rules for the tools of Feather that need no question.
fn rules_for_tools() -> Vec<String> {
    TOOLS_WITHOUT_QUESTION
        .iter()
        .map(|tool| format!("mcp__{SERVER_NAME}__{tool}"))
        .collect()
}

async fn prepare_launch(
    fs: &dyn Fs,
    file_id: Uuid,
    agent: &TerminalAgent,
    conversation: Option<&str>,
    options: &TerminalAgentOptions,
    prompt: Option<&str>,
    tools_path: Option<&Path>,
    program: &Path,
    shell: ShellKind,
) -> Result<Launch> {
    let reporter = std::env::current_exe().context("The program of Feather was not found.")?;
    fs.create_dir(&reports_folder()).await?;
    let settings_path = settings_path(file_id);
    let rules = tools_path.map(|_| rules_for_tools()).unwrap_or_default();
    if let Some(settings) = agent.settings(&reporter, &rules)? {
        fs.atomic_write(settings_path.clone(), settings).await?;
    }
    let mut line = launch_line(
        agent,
        conversation,
        options,
        &settings_path,
        tools_path,
        program,
        shell,
    )?;
    let mut variables = agent
        .environment(&report_path(file_id), &reporter)?
        .into_iter()
        .collect::<HashMap<_, _>>();
    let prompt = prompt.and_then(|prompt| agent.prompt_argument(prompt, shell, program));
    let has_prompt = prompt.is_some();
    if let Some(prompt) = prompt {
        line = format!("{line} {}", prompt.text);
        variables.extend([prompt.variable]);
    }
    Ok(Launch {
        command: Some(after_clearing_the_screen(shell, &line)),
        variables,
        has_prompt,
    })
}

fn prepare_joining(
    agent: &TerminalAgent,
    job: &BackgroundJob,
    program: &Path,
    shell: ShellKind,
) -> Result<Launch> {
    let line = command_line(shell, program, &agent.join_arguments(&job.id)?)?;
    Ok(Launch {
        command: Some(after_clearing_the_screen(shell, &line)),
        ..Launch::default()
    })
}

impl AgentPanel {
    /// The agents that the last search found.
    pub fn terminal_agents(&self) -> &[&'static TerminalAgent] {
        &self.terminal_agents.found
    }

    /// Searches again, because an agent can be installed while Feather runs.
    pub fn look_for_terminal_agents(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Task<Vec<&'static TerminalAgent>> {
        let folder = self.project.read(cx).first_project_directory(cx);
        let search = self.find_terminal_agents(folder, cx);
        cx.spawn(async move |this, cx| {
            let found = search
                .await
                .into_iter()
                .map(|found| found.agent)
                .collect::<Vec<_>>();
            // The panel can be gone, and then nobody waits for the result.
            this.update(cx, |this, cx| {
                if this.terminal_agents.found != found {
                    this.terminal_agents.found = found.clone();
                    cx.notify();
                }
            })
            .ok();
            found
        })
    }

    fn find_terminal_agents(
        &self,
        folder: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Task<Vec<FoundAgent>> {
        let Some(shell) = self.shell_for_agents(&folder, cx) else {
            return Task::ready(Vec::new());
        };
        let worktrees = self.project.read(cx).worktree_paths(cx);
        let project_folders = worktrees
            .folder_path_list()
            .paths()
            .iter()
            .chain(worktrees.main_worktree_path_list().paths())
            .cloned()
            .collect::<Vec<_>>();
        let variables = self.project.update(cx, |project, cx| {
            project.local_terminal_environment(folder, cx)
        });
        let fs = self.fs.clone();
        cx.background_spawn(async move {
            let Some(search_path) = search_path(&variables.await) else {
                return Vec::new();
            };
            let mut resolved_folders = Vec::new();
            for folder in project_folders {
                resolved_folders.push(fs.canonicalize(&folder).await.unwrap_or(folder));
            }
            let extensions = program_extensions(cfg!(windows), shell);
            let mut found = Vec::new();
            for agent in TerminalAgent::all() {
                let program = find_program(
                    fs.as_ref(),
                    agent.command,
                    &search_path,
                    extensions,
                    &resolved_folders,
                )
                .await;
                if let Some(program) = program {
                    found.push(FoundAgent { agent, program });
                }
            }
            found
        })
    }

    /// Why this agent cannot start with these options, before anything of its session is there.
    pub fn check_terminal_agent(
        &self,
        agent: &'static TerminalAgent,
        options: TerminalAgentOptions,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let folder = self.project.read(cx).first_project_directory(cx);
        let shell = self.shell_for_agents(&folder, cx);
        let search = self.find_terminal_agents(folder, cx);
        cx.background_spawn(async move {
            let program = search
                .await
                .into_iter()
                .find(|found| found.agent.id == agent.id)
                .map(|found| found.program);
            let (Some(program), Some(shell)) = (program, shell) else {
                return Err(not_installed(agent));
            };
            // The file of the session gets another name of the same form.
            let settings_path = settings_path(Uuid::nil());
            launch_line(agent, None, &options, &settings_path, None, &program, shell).map(|_| ())
        })
    }

    /// Ends when the terminal of a session is open. An error says why its agent did not start, and
    /// then nothing of a session that started behind the others is left in the panel. It always
    /// ends: a window that closes takes the start with it, and nothing else would say so.
    pub fn wait_for_start(
        &self,
        conversation: SessionConversation,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let SessionConversation::Terminal(terminal_id) = conversation else {
            return Task::ready(Ok(()));
        };
        cx.spawn(async move |this, cx| {
            let mut waited = Duration::ZERO;
            loop {
                let is_window_open = window.update(cx, |_, _, _| ()).is_ok();
                let result = this.update(cx, |this, cx| {
                    if let Some(error) = this.terminal_agents.failed_starts.remove(&terminal_id) {
                        return Some(Err(error));
                    }
                    if this.terminals.contains_key(&terminal_id) {
                        return Some(Ok(()));
                    }
                    let problem = if !is_window_open {
                        "The window was closed before the agent started."
                    } else if !this.starts_agent(terminal_id) {
                        "The session was closed before its agent started."
                    } else if waited >= START_TIMEOUT {
                        "The terminal of the agent did not open in time."
                    } else {
                        return None;
                    };
                    // It must not open later, when nobody expects it any more.
                    this.pending_terminal_tasks.remove(&terminal_id);
                    this.forget_agent(terminal_id, cx);
                    cx.emit(AgentPanelEvent::EntryChanged);
                    cx.notify();
                    Some(Err(anyhow!(problem)))
                })?;
                if let Some(result) = result {
                    return result;
                }
                cx.background_executor().timer(START_CHECK_INTERVAL).await;
                waited += START_CHECK_INTERVAL;
            }
        })
    }

    /// For a session behind the others: no empty terminal stays, and `wait_for_start` says why.
    pub(super) fn start_failed(
        &mut self,
        terminal_id: TerminalId,
        error: anyhow::Error,
        cx: &mut Context<Self>,
    ) {
        self.pending_terminal_tasks.remove(&terminal_id);
        self.forget_agent(terminal_id, cx);
        self.terminal_agents
            .failed_starts
            .insert(terminal_id, error);
        cx.emit(AgentPanelEvent::EntryChanged);
        cx.notify();
    }

    /// `None` when agents cannot run in the terminals of this project. A project on another
    /// computer and a Linux subsystem have programs of their own, and Feather's reports do not
    /// reach from there.
    fn shell_for_agents(&self, folder: &Option<PathBuf>, cx: &App) -> Option<ShellKind> {
        let project = self.project.read(cx);
        if !project.is_local() {
            return None;
        }
        let shell = &project.terminal_settings(folder, cx).shell;
        let program = shell.program();
        let is_linux_subsystem = Path::new(&program)
            .file_stem()
            .is_some_and(|name| name.eq_ignore_ascii_case("wsl"));
        (!is_linux_subsystem).then(|| shell.shell_kind(cfg!(windows)))
    }
}

// Starting an agent.

impl AgentPanel {
    pub fn new_agent_terminal(
        &mut self,
        agent: &'static TerminalAgent,
        workspace: Option<&Workspace>,
        source: AgentThreadSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.supports_terminal(cx) {
            return;
        }
        let request = AgentTerminalRequest {
            terminal_id: TerminalId::new(),
            agent,
            conversation: None,
            options: TerminalAgentOptions::default(),
            working_directory: self.terminal_working_directory(workspace, cx),
            custom_title: None,
            initial_title: Some(agent.name.into()),
            created_at: None,
            prompt: None,
            select: true,
            focus: true,
            source,
        };
        self.open_agent_terminal(request, window, cx);
    }

    /// Opens the terminal of an earlier run and continues the conversation of its agent. Returns
    /// false when no known agent ran there.
    pub(super) fn restore_agent_terminal(
        &mut self,
        metadata: &TerminalThreadMetadata,
        focus: bool,
        source: AgentThreadSource,
        workspace: Option<&Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(saved) = &metadata.agent else {
            return false;
        };
        let Some(agent) = TerminalAgent::by_id(&saved.id) else {
            return false;
        };
        if self.pending_terminal_spawn == Some(metadata.terminal_id) {
            return true;
        }
        let request = AgentTerminalRequest {
            terminal_id: metadata.terminal_id,
            agent,
            conversation: saved
                .conversation
                .as_ref()
                .filter(|conversation| is_conversation_id(conversation))
                .map(ToString::to_string),
            options: TerminalAgentOptions::default(),
            working_directory: self.terminal_restore_working_directory(metadata, workspace, cx),
            custom_title: metadata.custom_title.clone(),
            initial_title: Self::terminal_restore_initial_title(metadata),
            created_at: Some(metadata.created_at),
            prompt: None,
            select: true,
            focus,
            source,
        };
        self.open_agent_terminal(request, window, cx);
        true
    }

    pub(super) fn open_agent_terminal(
        &mut self,
        mut request: AgentTerminalRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let agent = request.agent;
        let goes_on = request.conversation.is_some();
        if request.conversation.is_none() && agent.takes_new_conversation_id() {
            request.conversation = Some(Uuid::new_v4().to_string());
        }
        let mut session = AgentSession::new(agent, request.conversation.clone());
        session.working_directory = request.working_directory.clone();
        if goes_on {
            session.recall_jobs(cx);
        }
        let file_id = session.file_id;
        self.terminal_agents
            .sessions
            .insert(request.terminal_id, session);
        self.read_jobs(request.terminal_id, false, cx);
        // As for every terminal, so that the panel does not open something else meanwhile.
        if request.select {
            self.pending_terminal_spawn = Some(request.terminal_id);
        }
        self.watch_reports(window, cx);

        let shell = self.shell_for_agents(&request.working_directory, cx);
        let registration =
            shell.and_then(|_| self.register_code_tools(request.terminal_id, agent, file_id, cx));
        let search = self.find_terminal_agents(request.working_directory.clone(), cx);
        let old_reports = cx
            .try_global::<OldReports>()
            .map(|old_reports| old_reports.0.clone());
        let fs = self.fs.clone();
        let store = KeyValueStore::global(cx);
        let conversation = request.conversation.clone();
        let claude_folder = folder_of_claude_code(cx).filter(|_| agent.runs_in_background());
        let options = request.options.clone();
        let prompt = request.prompt.clone();
        cx.spawn_in(window, async move |this, cx| {
            // Without the tools, the agent starts all the same.
            let code_tools = match registration {
                Some(registration) => registration
                    .await
                    .context("the agent starts without the tools of Feather")
                    .log_err(),
                None => None,
            };
            let tools_path = code_tools
                .as_ref()
                .map(|code_tools| code_tools.config_path().to_path_buf());
            let launch = cx.background_spawn(async move {
                if let Some(old_reports) = old_reports {
                    old_reports.await;
                }
                let has_reported = store
                    .read_kvp(&reports_key(agent))
                    .log_err()
                    .flatten()
                    .is_some();
                let program = search
                    .await
                    .into_iter()
                    .find(|found| found.agent.id == agent.id)
                    .map(|found| found.program);
                // At the last moment, because such a session can begin and end at any time.
                let job = match (&claude_folder, &conversation) {
                    (Some(claude_folder), Some(conversation)) => {
                        BackgroundJob::find(fs.as_ref(), claude_folder, conversation).await
                    }
                    _ => None,
                };
                let launch = match (program, shell, &job) {
                    (Some(program), Some(shell), Some(job)) => {
                        prepare_joining(agent, job, &program, shell)
                    }
                    (Some(program), Some(shell), None) => {
                        prepare_launch(
                            fs.as_ref(),
                            file_id,
                            agent,
                            conversation.as_deref(),
                            &options,
                            prompt.as_deref(),
                            tools_path.as_deref(),
                            &program,
                            shell,
                        )
                        .await
                    }
                    _ => Err(not_installed(agent)),
                };
                let job = job.filter(|_| launch.is_ok());
                (launch, has_reported, job)
            });
            let (launch, has_reported, job) = launch.await;
            this.update_in(cx, |this, window, cx| {
                let session = this
                    .terminal_agents
                    .sessions
                    .get_mut(&request.terminal_id)
                    .filter(|session| session.file_id == file_id);
                // The window closed, or the terminal was opened a second time.
                let Some(session) = session else {
                    remove_files(this.fs.clone(), file_id, cx);
                    return;
                };
                session.may_ask_about_reports = agent.asks_before_reporting() && !has_reported;
                session._code_tools = code_tools.filter(|_| launch.is_ok() && job.is_none());
                if launch.is_err() {
                    session.program = Program::Ended;
                }
                let launch = match launch {
                    Ok(launch) => launch,
                    Err(error) if !request.select => {
                        this.start_failed(request.terminal_id, error, cx);
                        return;
                    }
                    Err(error) => {
                        this.show_terminal_message(
                            format!("{} did not start. {error:#}", agent.name),
                            cx,
                        );
                        Launch::default()
                    }
                };
                if launch.has_prompt || (launch.command.is_none() && request.prompt.is_some()) {
                    this.pending_terminal_tasks.remove(&request.terminal_id);
                }
                this.terminal_agents
                    .launches
                    .insert(request.terminal_id, launch);
                if let Some(job) = job {
                    this.follow_job(request.terminal_id, job, cx);
                }
                this.place_terminal(
                    request.terminal_id,
                    request.working_directory,
                    request.custom_title,
                    request.initial_title,
                    request.created_at,
                    request.select,
                    request.focus,
                    request.source,
                    window,
                    cx,
                )
                .log_err();
            })
            // The panel is gone, and its terminals with it.
            .ok();
        })
        .detach();
    }

    /// Keeps what is known of a session that the terminal has joined up to date.
    fn follow_job(&mut self, terminal_id: TerminalId, job: BackgroundJob, cx: &mut Context<Self>) {
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        let fs = self.fs.clone();
        let mut known = job.clone();
        // It ends with the session, which holds it.
        let follow = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(JOB_CHECK_INTERVAL).await;
                let job = known.clone().look_again(fs.as_ref()).await;
                if job == known {
                    continue;
                }
                known = job.clone();
                let updated = this.update(cx, |this, cx| {
                    let session = this.terminal_agents.sessions.get_mut(&terminal_id);
                    if let Some(joined) = session.and_then(|session| session.joined.as_mut()) {
                        joined.job = job;
                        cx.emit(AgentPanelEvent::EntryChanged);
                        cx.notify();
                    }
                });
                // The panel is gone, and its terminals with it.
                if updated.is_err() {
                    return;
                }
            }
        });
        session.joined = Some(JoinedJob {
            job,
            _follow: follow,
        });
    }

    /// What the agent of a session does that the terminal has joined. `None` for every other one.
    pub(super) fn work_of_joined_session(&self, terminal_id: TerminalId) -> Option<ThreadWork> {
        let session = self.terminal_agents.sessions.get(&terminal_id)?;
        Some(session.joined.as_ref()?.job.work())
    }

    /// Whether the session that a terminal had joined has ended, so that only the shell is left there.
    pub fn joined_session_has_ended(&self, conversation: SessionConversation) -> bool {
        let SessionConversation::Terminal(terminal_id) = conversation else {
            return false;
        };
        let session = self.terminal_agents.sessions.get(&terminal_id);
        session
            .and_then(|session| session.joined.as_ref())
            .is_some_and(|joined| joined.job.has_ended)
    }

    /// Ends the terminal of such a session, which then opens like every other one that is not open.
    /// What the user runs in the shell meanwhile stays, and the terminal with it.
    pub fn leave_ended_session(
        &mut self,
        conversation: SessionConversation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let SessionConversation::Terminal(terminal_id) = conversation else {
            return Task::ready(());
        };
        let shell = self.terminals.get(&terminal_id).and_then(|terminal| {
            let terminal = terminal.view.read(cx).terminal().read(cx);
            terminal.shell_process_id()
        });
        cx.spawn_in(window, async move |this, cx| {
            let is_in_use = match shell {
                Some(shell) => {
                    cx.background_spawn(async move {
                        feather_efficiency::any_process_has_children(&[shell])
                    })
                    .await
                }
                None => false,
            };
            if is_in_use {
                return;
            }
            // The panel is gone, and its terminals with it.
            this.update_in(cx, |this, window, cx| {
                if this.joined_session_has_ended(conversation) {
                    this.stop_session(conversation, window, cx);
                }
            })
            .ok();
        })
    }

    /// `None` when the agent gets no tools.
    fn register_code_tools(
        &self,
        terminal_id: TerminalId,
        agent: &TerminalAgent,
        file_id: Uuid,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Registration>>> {
        if !agent.takes_code_tools() || !AgentToolsSettings::get_global(cx).enabled {
            return None;
        }
        let session = ToolSession {
            project: self.project.downgrade(),
            keeper: self.session_keeper(terminal_id, cx),
        };
        Some(::feather_agent_tools::register(session, file_id, cx))
    }

    pub(super) fn show_terminal_message(&self, message: String, cx: &mut Context<Self>) {
        let toast = StatusToast::new(message, cx, |toast, _| {
            toast
                .icon(
                    Icon::new(IconName::Warning)
                        .size(IconSize::Small)
                        .color(Color::Warning),
                )
                .auto_dismiss(false)
                .dismiss_button(true)
        });
        self.workspace
            .update(cx, |workspace, cx| workspace.toggle_status_toast(toast, cx))
            .log_err();
    }

    /// What is typed into the shell of a new terminal.
    pub(super) fn first_command(
        &self,
        terminal_id: TerminalId,
        run_init_command: bool,
        cx: &App,
    ) -> Option<String> {
        match self.terminal_agents.launches.get(&terminal_id) {
            Some(launch) => launch.command.clone(),
            None => Self::terminal_init_command(run_init_command, cx),
        }
    }

    pub(super) fn terminal_variables(&self, terminal_id: TerminalId) -> HashMap<String, String> {
        self.terminal_agents
            .launches
            .get(&terminal_id)
            .map(|launch| launch.variables.clone())
            .unwrap_or_default()
    }

    pub(super) fn terminal_agent(&self, terminal_id: TerminalId) -> Option<&'static TerminalAgent> {
        let session = self.terminal_agents.sessions.get(&terminal_id)?;
        Some(session.agent)
    }

    /// What is saved with a terminal.
    pub(super) fn agent_in_terminal(&self, terminal_id: TerminalId) -> Option<AgentInTerminal> {
        let session = self.terminal_agents.sessions.get(&terminal_id)?;
        Some(AgentInTerminal {
            id: session.agent.id.into(),
            conversation: session.conversation.clone().map(SharedString::from),
        })
    }

    pub(super) fn forget_agent(&mut self, terminal_id: TerminalId, cx: &mut App) {
        self.terminal_agents.launches.remove(&terminal_id);
        if let Some(session) = self.terminal_agents.sessions.remove(&terminal_id) {
            remove_files(self.fs.clone(), session.file_id, cx);
        }
    }

    /// An agent whose terminal is still being prepared does not open it any more.
    pub(super) fn forget_unopened_agents(&mut self, cx: &mut App) {
        let terminal_ids = self
            .terminal_agents
            .sessions
            .keys()
            .copied()
            .filter(|terminal_id| !self.terminals.contains_key(terminal_id))
            .collect::<Vec<_>>();
        for terminal_id in terminal_ids {
            self.forget_agent(terminal_id, cx);
        }
    }

    pub(super) fn forget_all_agents(&mut self, cx: &mut App) {
        let terminal_ids = self
            .terminal_agents
            .sessions
            .keys()
            .copied()
            .collect::<Vec<_>>();
        for terminal_id in terminal_ids {
            self.forget_agent(terminal_id, cx);
        }
    }
}

fn reports_key(agent: &TerminalAgent) -> String {
    format!("{REPORTS_KEY_PREFIX}:{}", agent.id)
}

fn remove_files(fs: Arc<dyn Fs>, file_id: Uuid, cx: &mut App) {
    cx.background_spawn(async move {
        let options = RemoveOptions {
            ignore_if_not_exists: true,
            ..RemoveOptions::default()
        };
        for path in [report_path(file_id), settings_path(file_id)] {
            fs.remove_file(&path, options).await.log_err();
        }
    })
    .detach();
}

// What the agents report.

impl AgentPanel {
    fn watch_reports(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_agents.watcher.is_some() {
            return;
        }
        let fs = self.fs.clone();
        self.terminal_agents.watcher = Some(cx.spawn_in(window, async move |this, cx| {
            let folder = reports_folder();
            fs.create_dir(&folder).await.log_err();
            let (mut events, _watcher) = fs.watch(&folder, REPORT_LATENCY).await;
            // An agent can have reported before the watcher was there.
            let mut changed_files = None;
            loop {
                let Ok(terminals) = this.read_with(cx, |this, _| {
                    this.terminal_agents
                        .sessions
                        .iter()
                        .map(|(terminal_id, session)| (*terminal_id, session.file_id))
                        .filter(|(_, file_id)| {
                            changed_files
                                .as_ref()
                                .is_none_or(|files: &Vec<Uuid>| files.contains(file_id))
                        })
                        .collect::<Vec<_>>()
                }) else {
                    return;
                };
                for (terminal_id, file_id) in terminals {
                    let path = report_path(file_id);
                    if !fs.is_file(&path).await {
                        continue;
                    }
                    let report = match fs.load(&path).await {
                        Ok(content) => AgentReport::from_file(&content),
                        Err(error) => Err(error),
                    };
                    let Some(report) = report.log_err() else {
                        continue;
                    };
                    let applied = this.update_in(cx, |this, window, cx| {
                        this.apply_report(terminal_id, report, window, cx);
                    });
                    if applied.is_err() {
                        return;
                    }
                }
                let Some(events) = events.next().await else {
                    return;
                };
                // An event for the folder itself means that events were lost.
                changed_files = (!events.iter().any(|event| event.path == folder)).then(|| {
                    events
                        .iter()
                        .filter_map(|event| file_id_of(&event.path))
                        .collect()
                });
            }
        }));
    }

    pub(super) fn apply_report(
        &mut self,
        terminal_id: TerminalId,
        report: AgentReport,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(terminal) = self
            .terminals
            .get(&terminal_id)
            .map(|terminal| terminal.view.read(cx).terminal().clone())
        else {
            return;
        };
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        if report.time <= session.report_time {
            return;
        }
        let is_first_report = std::mem::take(&mut session.may_ask_about_reports);
        session.report_time = report.time;
        session.input = terminal.read(cx).user_input();
        // A question of a background agent comes in between and ends none of them.
        if report.state != ReportedState::Waiting {
            session.has_background_agents = report.state == ReportedState::Answered;
        }
        let previous = session.state;
        session.state = match report.state {
            ReportedState::Ready => Some(TerminalAgentState::Ready),
            ReportedState::Working | ReportedState::Answered => Some(TerminalAgentState::Working),
            ReportedState::Waiting => Some(TerminalAgentState::Waiting),
            ReportedState::Done | ReportedState::Failed | ReportedState::Paused => {
                Some(TerminalAgentState::Done)
            }
            ReportedState::Ended => None,
        };
        session.limit = report.limit_resets_at.map(|resets_at| LimitPause {
            resets_at,
            is_cancelled: false,
            earlier_cancels: count_cancels(terminal.read(cx)),
        });
        let state = session.state;
        session.program = match state {
            Some(_) => Program::Runs,
            None => Program::Ended,
        };
        let conversation = report
            .conversation
            .filter(|conversation| is_conversation_id(conversation));
        let is_new_conversation = conversation.is_some() && conversation != session.conversation;
        // The agent does not know in another conversation what it waited for in the last one.
        let has_begun_anew = match report.conversation_began {
            // `/clear` changes only this. The id follows with the first message, and its report can
            // come after the agent has asked to keep the session.
            Some(began) => session.conversation_began != Some(began),
            None => is_new_conversation && session.conversation.is_some(),
        };
        session.conversation_began = report.conversation_began;
        if has_begun_anew || state.is_none() {
            session.keep = None;
        }
        if is_new_conversation {
            session.conversation = conversation;
            if report.jobs.is_none() {
                session.recall_jobs(cx);
            }
        }
        if let Some(mut jobs) = report.jobs {
            keep_planning_times(&mut jobs, &session.jobs);
            let was_unknown = std::mem::take(&mut session.may_have_jobs);
            // The jobs of an agent that ended come back with its conversation.
            if state.is_some()
                && (was_unknown || is_new_conversation || jobs != session.jobs)
                && let Some(conversation) = &session.conversation
            {
                remember_jobs(conversation, &jobs, cx);
            }
            session.jobs = jobs;
        }
        // The agent names its jobs only when a turn ends in good order.
        let has_cut_turn = matches!(report.state, ReportedState::Failed | ReportedState::Paused)
            && session.agent.plans_jobs();
        if state == Some(TerminalAgentState::Working) && previous != state {
            session
                .commands
                .turn_starts(terminal.read(cx).shell_process_id(), cx);
        }

        if is_first_report {
            let store = KeyValueStore::global(cx);
            let key = reports_key(session.agent);
            cx.background_spawn(async move { store.write_kvp(key, "true".to_string()).await })
                .detach_and_log_err(cx);
        }
        if is_new_conversation {
            self.persist_terminal_metadata(terminal_id, cx);
        }
        if is_new_conversation || has_cut_turn {
            self.read_jobs(terminal_id, has_cut_turn, cx);
        }
        self.watch_pause(terminal_id, cx);
        if let Some(total) = report
            .total_cost_usd
            .and_then(|total| StoredCost::from_amount(total, "USD".into(), CostSource::Agent))
            && let Some(store) = SessionStore::try_global(cx)
        {
            store.update(cx, |store, cx| {
                store.report_total_cost(SessionConversation::Terminal(terminal_id), total, cx);
            });
        }
        if matches!(
            report.state,
            ReportedState::Answered | ReportedState::Done | ReportedState::Failed
        ) {
            self.agent_finished(terminal_id, window, cx);
        }
        if report.state == ReportedState::Paused {
            // It goes on, so the mark of an earlier turn would call it done.
            set_unread(SessionConversation::Terminal(terminal_id), false, cx);
        }
        let message = match report.state {
            ReportedState::Waiting if previous != state => Some("Waiting for your answer"),
            ReportedState::Answered => Some("Answered, background agents still work"),
            ReportedState::Done => Some("Finished"),
            ReportedState::Failed => Some("Agent stopped because of an error"),
            ReportedState::Paused => Some("Paused until the usage limit resets"),
            _ => None,
        };
        self.agent_state_changed(terminal_id, message, window, cx);
        self.hand_over_task(terminal_id, &terminal, window, cx);
    }

    /// The list of sessions marks what the user has not seen yet.
    fn agent_finished(&self, terminal_id: TerminalId, window: &Window, cx: &mut App) {
        let session = SessionConversation::Terminal(terminal_id);
        if !self.is_session_shown(session, window, cx) {
            mark_unread(session, cx);
        }
    }

    /// Shows the state in the list of threads, and as a toast when the user has to know it.
    fn agent_state_changed(
        &mut self,
        terminal_id: TerminalId,
        message: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        let state = session.state;
        let previous = std::mem::replace(&mut session.noted_state, state);
        // An agent that only says it is there, as after a restart, has done nothing.
        let is_busy = |state: Option<TerminalAgentState>| {
            state.is_some_and(|state| state.work() != ThreadWork::Idle)
        };
        let is_activity = previous != state
            && (is_busy(previous) || is_busy(state) || state == Some(TerminalAgentState::Done));
        let is_toast_outdated = state == Some(TerminalAgentState::Working)
            || (session.has_waiting_toast && state != Some(TerminalAgentState::Waiting));
        if is_activity && let Some(store) = SessionStore::try_global(cx) {
            let now = Utc::now();
            store.update(cx, |store, cx| {
                let session = SessionConversation::Terminal(terminal_id);
                store.update_extras(session, |extras| extras.active_at = Some(now), cx);
            });
        }
        if let Some(message) = message {
            self.notify_about_agent(terminal_id, message, window, cx);
        } else if is_toast_outdated {
            self.dismiss_terminal_notifications(terminal_id, cx);
            if let Some(terminal) = self.terminals.get_mut(&terminal_id) {
                terminal.has_notification = false;
            }
            if let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) {
                session.has_waiting_toast = false;
            }
        }
        cx.emit(AgentPanelEvent::EntryChanged);
        cx.notify();
    }

    fn notify_about_agent(
        &mut self,
        terminal_id: TerminalId,
        message: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.mark_terminal_notification(terminal_id, Some(message.into()), window, cx);
        let has_toast = self
            .terminals
            .get(&terminal_id)
            .is_some_and(|terminal| terminal.notification_tag.is_some());
        if let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) {
            session.has_waiting_toast =
                has_toast && session.state == Some(TerminalAgentState::Waiting);
        }
    }

    /// The bell and the notifications of the program. An agent that reports has said the same.
    pub(super) fn terminal_rang(
        &mut self,
        terminal_id: TerminalId,
        message: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_state(terminal_id).is_none() {
            self.mark_terminal_notification(terminal_id, message, window, cx);
        }
    }

    pub(super) fn agent_state(&self, terminal_id: TerminalId) -> Option<TerminalAgentState> {
        self.terminal_agents.sessions.get(&terminal_id)?.state
    }

    /// What the agent of a session in a terminal does, and the id of its conversation. `None` until
    /// it has reported something.
    pub fn reported_state(
        &self,
        conversation: SessionConversation,
    ) -> Option<(TerminalAgentState, Option<SharedString>)> {
        let SessionConversation::Terminal(terminal_id) = conversation else {
            return None;
        };
        let session = self.terminal_agents.sessions.get(&terminal_id)?;
        Some((
            session.state?,
            session.conversation.clone().map(SharedString::from),
        ))
    }

    pub(super) fn agent_name(&self, terminal_id: TerminalId) -> Option<&'static str> {
        let session = self.terminal_agents.sessions.get(&terminal_id)?;
        session.state.is_some().then_some(session.agent.name)
    }

    /// Whether the agent gets a toast while the user sees its session. The bell of a terminal
    /// without an agent that reports does not.
    pub(super) fn notifies_in_front(&self, terminal_id: TerminalId, cx: &App) -> bool {
        self.agent_state(terminal_id).is_some()
            && AgentSettings::get_global(cx)
                .notify_when_agent_waiting
                .should_notify(true)
    }

    /// Without a window, the toast is the only way to learn that an agent waits.
    pub(super) fn waits_in_hidden_window(
        &self,
        terminal_id: TerminalId,
        window: &Window,
        cx: &App,
    ) -> bool {
        self.agent_state(terminal_id) == Some(TerminalAgentState::Waiting)
            && workspace::feather_hidden_windows::is_hidden(window.window_handle().window_id(), cx)
    }

    /// Whether the agent takes text now. `None` when it does not say so.
    pub(super) fn takes_text(&self, terminal_id: TerminalId) -> Option<bool> {
        let session = self.terminal_agents.sessions.get(&terminal_id)?;
        (session.agent.says_when_ready() && session.joined.is_none())
            .then_some(session.state.is_some())
    }

    /// Whether the terminal of an agent opens as soon as the agent is ready to start.
    pub(super) fn starts_agent(&self, terminal_id: TerminalId) -> bool {
        self.terminal_agents.sessions.contains_key(&terminal_id)
            && !self.terminals.contains_key(&terminal_id)
    }

    pub(super) fn starts_agents(&self) -> bool {
        self.terminal_agents
            .sessions
            .keys()
            .any(|terminal_id| self.starts_agent(*terminal_id))
    }

    /// Whether the agent can show a question first that would swallow text.
    pub(super) fn may_ask_about_reports(&self, terminal_id: TerminalId) -> bool {
        self.terminal_agents
            .sessions
            .get(&terminal_id)
            .is_some_and(|session| session.may_ask_about_reports)
    }
}

// The jobs of a conversation that went on without Feather. Claude Code writes them into the file of
// its session.

/// The folder of Claude Code, for tests.
#[cfg(test)]
struct ClaudeFolder(PathBuf);

#[cfg(test)]
impl Global for ClaudeFolder {}

#[cfg(test)]
fn folder_of_claude_code(cx: &App) -> Option<PathBuf> {
    let folder = cx.try_global::<ClaudeFolder>()?;
    Some(folder.0.clone())
}

/// `None` in the tests of other crates, which must not read what is on their computer.
#[cfg(not(test))]
fn folder_of_claude_code(_: &App) -> Option<PathBuf> {
    (!cfg!(feature = "test-support")).then(|| {
        claude_sessions::claude_folder(
            std::env::var_os("CLAUDE_CONFIG_DIR"),
            util::paths::home_dir(),
        )
    })
}

/// The file in which Claude Code keeps this conversation. Its folder is named after the one in which
/// the session began, which need not be that of the terminal.
async fn session_file(
    fs: &dyn Fs,
    claude_folder: &Path,
    conversation: &str,
    working_directory: Option<&Path>,
) -> Option<PathBuf> {
    let name = format!("{conversation}.jsonl");
    // This also keeps out of the path a name that is no id of a session.
    if claude_sessions::session_id_of(Path::new(&name)).as_deref() != Some(conversation) {
        return None;
    }
    let projects = claude_folder.join("projects");
    // Claude Code makes it with its first session.
    if !fs.is_dir(&projects).await {
        return None;
    }
    let mut entries = fs.read_dir(&projects).await.log_err()?;
    let mut folders = Vec::new();
    while let Some(folder) = entries.next().await {
        folders.extend(folder.log_err());
    }
    // The likely one first.
    folders.sort_by_cached_key(|folder| {
        !folder
            .file_name()
            .zip(working_directory)
            .is_some_and(|(name, working_directory)| {
                claude_sessions::is_sessions_folder_of(&name.to_string_lossy(), working_directory)
            })
    });
    for folder in folders {
        let file = folder.join(&name);
        if fs.is_file(&file).await {
            return Some(file);
        }
    }
    None
}

async fn jobs_in_session_file(fs: &dyn Fs, file: &Path) -> Result<Vec<ScheduledJob>> {
    let file = fs.open_sync(file).await?;
    let mut file = BufReader::with_capacity(64 * 1024, file);
    Ok(claude_jobs::jobs_of_session(&mut file, now())?)
}

impl AgentPanel {
    /// Reads the jobs that are not known from the file of the session, so that an idle agent does not
    /// count as one that may have jobs until its next turn ends. `anew` is for those that the agent
    /// has planned since it named them last.
    fn read_jobs(&mut self, terminal_id: TerminalId, anew: bool, cx: &mut Context<Self>) {
        let Some(session) = self.terminal_agents.sessions.get(&terminal_id) else {
            return;
        };
        if !session.may_have_jobs && !anew {
            return;
        }
        let report_time = session.report_time;
        let (Some(conversation), Some(claude_folder)) =
            (session.conversation.clone(), folder_of_claude_code(cx))
        else {
            return;
        };
        let file_id = session.file_id;
        let working_directory = session.working_directory.clone();
        let fs = self.fs.clone();
        let reading = cx.background_spawn({
            let conversation = conversation.clone();
            async move {
                let file = session_file(
                    fs.as_ref(),
                    &claude_folder,
                    &conversation,
                    working_directory.as_deref(),
                )
                .await?;
                jobs_in_session_file(fs.as_ref(), &file).await.log_err()
            }
        });
        cx.spawn(async move |this, cx| {
            let Some(jobs) = reading.await else {
                return;
            };
            // The panel is gone, and its terminals with it.
            this.update(cx, |this, cx| {
                let session = this
                    .terminal_agents
                    .sessions
                    .get_mut(&terminal_id)
                    // What a report has said meanwhile is newer than the file.
                    .filter(|session| {
                        session.file_id == file_id
                            && (session.may_have_jobs || session.report_time == report_time)
                            && session.conversation.as_ref() == Some(&conversation)
                    });
                let Some(session) = session else {
                    return;
                };
                session.may_have_jobs = false;
                remember_jobs(&conversation, &jobs, cx);
                session.jobs = jobs;
                this.watch_pause(terminal_id, cx);
                cx.emit(AgentPanelEvent::EntryChanged);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

// A pause at the usage limit.

fn count_cancels(terminal: &Terminal) -> usize {
    terminal.get_content().matches(WAIT_CANCELLED).count()
}

impl AgentPanel {
    /// What the agent of a session waits for when its usage limit has stopped it: the reset, or a
    /// job that it has planned for the time after.
    pub(crate) fn pause_of_agent(&self, terminal_id: TerminalId) -> Option<ScheduledJob> {
        let session = self.terminal_agents.sessions.get(&terminal_id)?;
        if session.state?.work() != ThreadWork::Idle {
            return None;
        }
        pause_among(&session.waiting_jobs()).cloned()
    }

    /// Nothing else says that the time of a pause has passed.
    fn watch_pause(&mut self, terminal_id: TerminalId, cx: &mut Context<Self>) {
        let is_paused = self.pause_of_agent(terminal_id).is_some();
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        session.pause_end = is_paused.then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(PAUSE_CHECK_INTERVAL).await;
                    let is_over = this.update(cx, |this, cx| {
                        let is_over = this.pause_of_agent(terminal_id).is_none();
                        if is_over {
                            cx.emit(AgentPanelEvent::EntryChanged);
                            cx.notify();
                        }
                        is_over
                    });
                    // Without its panel, the terminal is gone as well.
                    if is_over.unwrap_or(true) {
                        return;
                    }
                }
            })
        });
    }
}

// What an agent does not report itself: that the user answered, that the user stopped it, and that
// its process is gone.

impl AgentPanel {
    /// Called when a terminal has new output.
    pub(super) fn agent_progressed(
        &mut self,
        terminal_id: TerminalId,
        terminal: &Entity<Terminal>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_exited = terminal.read(cx).has_exited();
        let input = terminal.read(cx).user_input();
        let now = cx.background_executor().now();
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        session.last_output = Some(now);
        if session.state.is_none() && !session.is_silent() {
            return;
        }
        if has_exited {
            self.agent_ended(terminal_id, window, cx);
            return;
        }
        if session.state == Some(TerminalAgentState::Waiting)
            && input.answers != session.input.answers
        {
            session.input.answers = input.answers;
            session.state = Some(TerminalAgentState::Working);
            self.agent_state_changed(terminal_id, None, window, cx);
        }
        self.schedule_agent_check(terminal_id, window, cx);
    }

    fn schedule_agent_check(
        &mut self,
        terminal_id: TerminalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        if std::mem::replace(&mut session.is_check_scheduled, true) {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(CHECK_DELAY).await;
            let shell = this.read_with(cx, |this, cx| {
                let terminal = this.terminals.get(&terminal_id)?;
                let terminal = terminal.view.read(cx).terminal().read(cx);
                terminal.shell_process_id()
            });
            let is_running = match shell {
                Ok(Some(shell)) => {
                    cx.background_spawn(async move {
                        feather_efficiency::any_process_has_children(&[shell])
                    })
                    .await
                }
                _ => true,
            };
            // The panel is gone, and its terminals with it.
            this.update_in(cx, |this, window, cx| {
                this.agent_checked(terminal_id, is_running, window, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn agent_checked(
        &mut self,
        terminal_id: TerminalId,
        is_running: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self
            .terminals
            .get(&terminal_id)
            .map(|terminal| terminal.view.read(cx).terminal().read(cx).user_input())
            .unwrap_or_default();
        let now = cx.background_executor().now();
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        session.is_check_scheduled = false;
        if session.is_silent() {
            match (is_running, session.program) {
                (true, _) => session.program = Program::Runs,
                (false, Program::Started) => {
                    session.program = Program::NotFound;
                    self.schedule_agent_check(terminal_id, window, cx);
                }
                (false, _) => self.agent_ended(terminal_id, window, cx),
            }
            return;
        }
        if !is_running {
            self.agent_ended(terminal_id, window, cx);
            return;
        }
        if let Some(limit) = &mut session.limit {
            let terminal = self.terminals.get(&terminal_id);
            let is_cancelled = terminal.is_some_and(|terminal| {
                let terminal = terminal.view.read(cx).terminal().read(cx);
                let bottom = terminal.last_n_non_empty_lines(BOTTOM_LINES);
                !bottom.iter().any(|line| line.contains(WAITS))
                    && count_cancels(terminal) > limit.earlier_cancels
            });
            if std::mem::replace(&mut limit.is_cancelled, is_cancelled) != is_cancelled {
                self.watch_pause(terminal_id, cx);
                self.agent_state_changed(terminal_id, None, window, cx);
            }
            return;
        }
        let was_interrupted = session.state == Some(TerminalAgentState::Working)
            && !session.has_background_agents
            && input.interruptions != session.input.interruptions;
        if !was_interrupted {
            return;
        }
        let is_quiet = session
            .last_output
            .is_none_or(|output| now.duration_since(output) >= QUIET_TIME);
        if is_quiet {
            session.input = input;
            session.state = Some(TerminalAgentState::Ready);
            self.agent_state_changed(terminal_id, None, window, cx);
        } else {
            self.schedule_agent_check(terminal_id, window, cx);
        }
    }

    fn agent_ended(
        &mut self,
        terminal_id: TerminalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return;
        };
        let was_busy = session.is_busy();
        let name = session.agent.name;
        session.keep = None;
        let was_silent = session.is_silent();
        session.program = Program::Ended;
        if session.state.take().is_none() {
            if was_silent {
                cx.emit(AgentPanelEvent::EntryChanged);
                cx.notify();
            }
            return;
        }
        if was_busy {
            self.agent_finished(terminal_id, window, cx);
        }
        log::info!("{name} ended without a report");
        let message = was_busy.then_some("Agent ended before it was done");
        self.agent_state_changed(terminal_id, message, window, cx);
    }
}

// An agent that keeps its session without the window.

impl AgentPanel {
    /// Replaces what the agent asked for before.
    pub(super) fn keep_for_agent(
        &mut self,
        terminal_id: TerminalId,
        keep: AgentKeep,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        anyhow::ensure!(
            cx.has_global::<ClosedWindowsGoOn>(),
            "Feather cannot keep a session without its window on this system."
        );
        let session = self
            .terminal_agents
            .sessions
            .get_mut(&terminal_id)
            .context("This session has ended.")?;
        // Feather would not notice when the agent ends.
        anyhow::ensure!(
            session.state.is_some(),
            "Feather cannot keep this session, because its agent does not say what it does."
        );
        let until = keep.until;
        let end = cx.spawn(async move |this, cx| {
            while let Ok(remaining) = (until - Local::now()).to_std() {
                let wait = remaining.min(KEEP_CHECK_INTERVAL);
                cx.background_executor().timer(wait).await;
            }
            // The panel is gone, and its terminals with it.
            this.update(cx, |this, cx| this.end_keep_of_agent(terminal_id, cx))
                .ok();
        });
        session.keep = Some(KeepOfAgent { keep, _end: end });
        cx.emit(AgentPanelEvent::EntryChanged);
        cx.notify();
        Ok(())
    }

    /// In a closed window, a silent agent counts from now on as one that waits for a task: it then
    /// ends as the others that are done, and does not stay where nobody sees it.
    pub(super) fn keep_of_silent_agent_ended(
        &mut self,
        terminal_id: TerminalId,
        cx: &mut Context<Self>,
    ) {
        if !self.is_in_closed_window(cx) {
            return;
        }
        if let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id)
            && session.is_silent()
        {
            session.state = Some(TerminalAgentState::Ready);
            cx.emit(AgentPanelEvent::EntryChanged);
            cx.notify();
        }
    }

    /// The agent has no way to end what it asked for once its tools are turned off.
    pub(super) fn end_keeps_without_tools(&mut self, cx: &mut Context<Self>) {
        if AgentToolsSettings::get_global(cx).enabled {
            return;
        }
        let kept = self
            .terminal_agents
            .sessions
            .iter()
            .filter(|(_, session)| session.keep.is_some())
            .map(|(terminal_id, _)| *terminal_id)
            .collect::<Vec<_>>();
        for terminal_id in kept {
            self.end_keep_of_agent(terminal_id, cx);
        }
    }

    /// Whether the agent kept the session until now.
    pub(super) fn end_keep_of_agent(
        &mut self,
        terminal_id: TerminalId,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session) = self.terminal_agents.sessions.get_mut(&terminal_id) else {
            return false;
        };
        let was_kept = session.keep().is_some();
        if session.keep.take().is_some() {
            cx.emit(AgentPanelEvent::EntryChanged);
            cx.notify();
        }
        was_kept
    }
}

// The sessions of a window that closes.

impl AgentPanel {
    /// Whether it is known what the agent of this terminal does.
    pub(super) fn is_agent_session(&self, terminal_id: TerminalId, cx: &App) -> bool {
        let is_kept = is_kept_by_user(SessionConversation::Terminal(terminal_id), cx);
        self.terminal_agents
            .sessions
            .get(&terminal_id)
            .is_some_and(|session| session.work(is_kept).is_some())
    }

    /// The terminals whose agent has reported what it does, and those that the user keeps running.
    pub(super) fn agent_sessions(&self, cx: &App) -> Vec<PanelSession> {
        self.terminal_agents
            .sessions
            .iter()
            .filter_map(|(terminal_id, session)| {
                let conversation = SessionConversation::Terminal(*terminal_id);
                let is_kept_by_user = is_kept_by_user(conversation, cx);
                let work = session.work(is_kept_by_user)?;
                let terminal = self.terminals.get(terminal_id)?;
                Some(PanelSession {
                    conversation,
                    agent: session.agent.name.into(),
                    title: terminal.title(cx),
                    work,
                    jobs: session.waiting_jobs(),
                    may_have_jobs: session.may_have_jobs,
                    kept: KeptRunning {
                        by_user: is_kept_by_user,
                        by_agent: session.keep().cloned(),
                    },
                    source: PanelSessionSource::Terminal {
                        commands: session.commands.clone(),
                        shell_process_id: terminal
                            .view
                            .read(cx)
                            .terminal()
                            .read(cx)
                            .shell_process_id(),
                    },
                })
            })
            .collect()
    }

    pub(super) fn agent_is_busy(&self, terminal_id: TerminalId) -> bool {
        self.terminal_agents
            .sessions
            .get(&terminal_id)
            .is_some_and(AgentSession::is_busy)
    }

    fn shows_waiting_toast(&self, terminal_id: TerminalId) -> bool {
        let is_shown = self
            .terminals
            .get(&terminal_id)
            .is_some_and(|terminal| terminal.notification_tag.is_some());
        let session = self.terminal_agents.sessions.get(&terminal_id);
        is_shown && session.is_some_and(|session| session.has_waiting_toast)
    }

    /// Says that the agent waits, unless a toast on the screen says so already.
    pub(super) fn show_agent_waits(
        &mut self,
        terminal_id: TerminalId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.agent_state(terminal_id) == Some(TerminalAgentState::Waiting)
            && !self.shows_waiting_toast(terminal_id)
        {
            self.notify_about_agent(terminal_id, "Waiting for your answer", window, cx);
        }
    }

    /// Leaves the toast that says how the agent ended in the notification center.
    pub(super) fn keep_final_agent_notification(&mut self, terminal_id: TerminalId) {
        if !self.shows_waiting_toast(terminal_id)
            && let Some(terminal) = self.terminals.get_mut(&terminal_id)
        {
            terminal.notification_tag = None;
            terminal.notification_subscriptions.clear();
        }
    }
}

// The menu.

/// The entries of the terminal agents, which stand between those of the other agents.
pub(super) struct TerminalAgentEntries {
    workspace: WeakEntity<Workspace>,
    agents: VecDeque<&'static TerminalAgent>,
}

impl TerminalAgentEntries {
    pub fn new(agents: &[&'static TerminalAgent], workspace: WeakEntity<Workspace>) -> Self {
        Self {
            workspace,
            agents: agents
                .iter()
                .copied()
                .sorted_by_key(|agent| agent.name.to_lowercase())
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.agents.is_empty()
    }

    /// Adds the entries that come before this name. "Claude Code" stands before "Claude Code in
    /// Terminal".
    pub fn add_before(&mut self, name: &str, mut menu: ContextMenu) -> ContextMenu {
        let name = name.to_lowercase();
        while let Some(agent) = self
            .agents
            .pop_front_if(|agent| agent.name_in_terminal().to_lowercase() < name)
        {
            menu = menu.item(self.entry(agent));
        }
        menu
    }

    pub fn add_rest(&mut self, mut menu: ContextMenu) -> ContextMenu {
        while let Some(agent) = self.agents.pop_front() {
            menu = menu.item(self.entry(agent));
        }
        menu
    }

    fn entry(&self, agent: &'static TerminalAgent) -> ContextMenuEntry {
        let workspace = self.workspace.clone();
        ContextMenuEntry::new(agent.name_in_terminal())
            .icon(agent.icon)
            .icon_color(Color::Muted)
            .handler(move |window, cx| {
                let Some(workspace) = workspace.upgrade() else {
                    return;
                };
                workspace.update(cx, |workspace, cx| {
                    if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                        panel.update(cx, |panel, cx| {
                            panel.new_agent_terminal(
                                agent,
                                Some(workspace),
                                AgentThreadSource::AgentPanel,
                                window,
                                cx,
                            );
                        });
                    }
                });
            })
    }
}

#[cfg(any(test, feature = "test-support"))]
impl AgentPanel {
    /// A terminal in which the agent has started and reported nothing yet.
    pub fn insert_test_agent_terminal(
        &mut self,
        agent: &str,
        title: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<TerminalId> {
        let agent = TerminalAgent::by_id(agent).context("no such agent")?;
        let terminal_id = TerminalId::new();
        self.terminal_agents
            .sessions
            .insert(terminal_id, AgentSession::new(agent, None));
        self.place_terminal(
            terminal_id,
            None,
            Some(SharedString::from(title.to_string())),
            None,
            None,
            true,
            true,
            AgentThreadSource::AgentPanel,
            window,
            cx,
        )?;
        Ok(terminal_id)
    }

    pub fn report_test_agent(
        &mut self,
        terminal_id: TerminalId,
        state: ReportedState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.terminal_agents.sessions.get(&terminal_id);
        let jobs = session.map(|session| session.jobs.clone());
        self.report_test_jobs(terminal_id, state, jobs, window, cx);
    }

    /// The usage limit has ended the turn, and resets at this time. Such an event names no jobs.
    pub fn report_test_pause(
        &mut self,
        terminal_id: TerminalId,
        limit_resets_at: Time,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.terminal_agents.sessions.get(&terminal_id);
        let report = AgentReport {
            state: ReportedState::Paused,
            conversation: Some("conversation-1".to_string()),
            time: session.map_or(0, |session| session.report_time) + 1,
            total_cost_usd: None,
            jobs: None,
            conversation_began: session.and_then(|session| session.conversation_began),
            limit_resets_at: Some(limit_resets_at),
        };
        self.apply_report(terminal_id, report, window, cx);
    }

    /// Without jobs, the agent has not said yet which it has.
    pub fn report_test_jobs(
        &mut self,
        terminal_id: TerminalId,
        state: ReportedState,
        jobs: Option<Vec<ScheduledJob>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session = self.terminal_agents.sessions.get(&terminal_id);
        let time = session.map_or(0, |session| session.report_time) + 1;
        let report = AgentReport {
            state,
            conversation: Some("conversation-1".to_string()),
            time,
            total_cost_usd: None,
            jobs,
            conversation_began: session.and_then(|session| session.conversation_began),
            limit_resets_at: None,
        };
        self.apply_report(terminal_id, report, window, cx);
    }
}

#[cfg(test)]
#[path = "feather_agent_terminals_tests.rs"]
mod tests;
