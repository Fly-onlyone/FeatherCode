//! Feather: a window that the user closes while its agents work hides, and goes away when they are
//! done. This module asks before work of the user ends, hides and shows the windows, watches what
//! the agents of the hidden ones do, and tells the tray which sessions work, in hidden windows and
//! in open ones.

use super::feather_background_state::{
    SessionReport, Step, WaitingJob, WindowWatch, keeps_window_alive, working_sessions,
};
use super::feather_keep_awake::{self, needs_computer};
use acp_thread::{AcpThread, RunningCommand};
use agent_ui::{
    AgentPanel, AgentPanelEvent, ClosedWindowsGoOn, ConversationView, PanelSession, ScheduledJob,
    SessionConversation, SessionProject, SessionStore, ThreadWork,
    system_notifications::{self, NotificationTag},
};
use anyhow::{Result, anyhow};
use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use feather_agent_tools::ClosedWindowServers;
use feather_background::{
    BackgroundAgent, BackgroundAgentState, BackgroundRequest, BackgroundStatus, UNKNOWN_JOBS,
    is_limit_pause,
};
use feather_run_window::RunPanel;
use futures::{StreamExt as _, channel::mpsc::UnboundedReceiver, future::Either};
use gpui::{
    AnyWindowHandle, App, AsyncApp, Entity, Global, PromptLevel, SharedString,
    SystemNotificationAction, Task, TaskExt as _, WeakEntity, WindowHandle,
};
use project::Project;
use settings::{RegisterSetting, Settings, SettingsStore, UnknownJobsOnClose};
use std::{path::PathBuf, rc::Rc, time::Duration};
use terminal::TaskStatus;
use terminal_view::{TerminalView, terminal_panel::TerminalPanel};
use util::ResultExt as _;
use workspace::{
    AppState, MultiWorkspace, MultiWorkspaceEvent, OpenOptions, PathList, Workspace,
    feather_hidden_windows::{self, HiddenWindowHooks, LeavingProjects},
    feather_side_windows::{close_hidden_side_windows, side_windows_of},
    notifications::DetachAndPromptErr as _,
    session_tabs_enabled,
};
use zed_actions::Quit;

/// A test that sets this gets windows with an agent panel.
#[cfg(test)]
pub(crate) struct AgentPanelInTests;

#[cfg(test)]
impl Global for AgentPanelInTests {}

const CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// How long changes of sessions are gathered before they are written for the tray. An agent that
/// works changes many times in a moment.
const STATUS_DELAY: Duration = Duration::from_millis(500);
/// How long an exit waits for agents to end their turns.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const STOP_CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// How long a window that closes waits for the agents of kept chats to start again. One that takes
/// longer ends with the window.
const WAKE_TIMEOUT: Duration = Duration::from_secs(20);
const STOP_ACTION: &str = "stop";
/// Set once the user was told that Feather goes on without a window.
const TOLD_ABOUT_BACKGROUND_KEY: &str = "feather_told_about_background";

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
struct BackgroundAgentSettings {
    /// 0 means no limit.
    answer_minutes: u64,
    unknown_jobs: UnknownJobsOnClose,
}

impl Settings for BackgroundAgentSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let agent = content.agent.as_ref();
        Self {
            answer_minutes: agent
                .and_then(|agent| agent.background_answer_minutes)
                .unwrap_or(30),
            unknown_jobs: agent
                .and_then(|agent| agent.unknown_jobs_on_close)
                .unwrap_or_default(),
        }
    }
}

impl BackgroundAgentSettings {
    fn answer_limit(self) -> Option<Duration> {
        (self.answer_minutes > 0)
            .then(|| Duration::from_secs(self.answer_minutes.saturating_mul(60)))
    }
}

/// Hides and shows the native window. Tests replace it.
pub(crate) trait WindowVisibility {
    fn hide(&self, window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<()>;
    fn show(&self, window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<()>;
}

struct HiddenWindow {
    window: WindowHandle<MultiWorkspace>,
    watch: WindowWatch,
    /// What the tray shows of this window.
    agents: Vec<BackgroundAgent>,
    /// Whether work stops here when the computer sleeps.
    needs_computer: bool,
    /// The workspaces whose language servers ended with the window, and start again with it. An
    /// agent can have started them in the meantime.
    workspaces_without_language_servers: Vec<WeakEntity<Workspace>>,
}

/// What the tray shows of a window that is open.
struct OpenWindow {
    window: WindowHandle<MultiWorkspace>,
    /// What each session did when the commands were looked up. `None` when a look-up is due.
    work: Option<HashMap<SessionConversation, ThreadWork>>,
    /// The commands that idle agents left running, as of the last look-up.
    commands: HashMap<SessionConversation, Vec<RunningCommand>>,
    agents: Vec<BackgroundAgent>,
    needs_computer: bool,
}

struct BackgroundWindows {
    /// `None` where windows cannot hide. They close there, with their agents.
    visibility: Option<Rc<dyn WindowVisibility>>,
    status_path: Option<PathBuf>,
    written_status: Option<BackgroundStatus>,
    has_told_about_background: bool,
    hidden: Vec<HiddenWindow>,
    open: Vec<OpenWindow>,
    /// A session can have changed since the last look at the open windows began.
    has_changes: bool,
    /// Looks at the open windows after changes. `None` when there is nothing to look at.
    status_task: Option<Task<()>>,
    /// Looks again while an agent in an open window has commands that still run.
    command_watcher: Option<Task<()>>,
    /// Writes the file again after a write that failed.
    status_retry: Option<Task<()>>,
    /// Workspaces in the background whose window is visible again. Their language servers stay
    /// off until the user opens the project.
    asleep: Vec<WeakEntity<Workspace>>,
    session_ids: HashMap<SessionConversation, u64>,
    /// Whether the user wants a session to go on whose agent has not said yet which jobs it has.
    /// `false` is the answer to one question only.
    keeps_unknown_jobs: HashMap<SessionConversation, bool>,
    watcher: Option<Task<()>>,
    asks_about_running_work: bool,
    /// The question about the agents is on the screen.
    is_asking: bool,
    #[cfg(test)]
    running_work: Vec<String>,
    #[cfg(test)]
    ended_processes: Vec<u32>,
}

impl Global for BackgroundWindows {}

/// `requests` come from the pipe of this instance only, so neither a link nor an argument of the
/// command line can stop an agent.
pub fn init(mut requests: UnboundedReceiver<BackgroundRequest>, cx: &mut App) {
    let has_told_about_background = KeyValueStore::global(cx)
        .read_kvp(TOLD_ABOUT_BACKGROUND_KEY)
        .log_err()
        .flatten()
        .is_some();
    start(
        native_visibility(),
        Some(feather_background::status_path()),
        has_told_about_background,
        cx,
    );
    cx.spawn(async move |cx| {
        while let Some(request) = requests.next().await {
            cx.update(feather_efficiency::user_asked);
            // One request can wait for an answer of the user while the next one comes.
            cx.spawn(async move |cx| handle_request(request, cx).await)
                .detach();
        }
    })
    .detach();
}

fn start(
    visibility: Option<Rc<dyn WindowVisibility>>,
    status_path: Option<PathBuf>,
    has_told_about_background: bool,
    cx: &mut App,
) {
    if let Some(path) = &status_path {
        // An IDE that crashed leaves its file behind.
        feather_background::remove_status(path).log_err();
    }
    if visibility.is_some() {
        cx.set_global(ClosedWindowsGoOn);
    }
    cx.set_global(ClosedWindowServers {
        wake: wake_servers_of_closed_window,
        sleep: end_servers_of_closed_window,
    });
    cx.set_global(BackgroundWindows {
        visibility,
        status_path,
        written_status: None,
        has_told_about_background,
        hidden: Vec::new(),
        open: Vec::new(),
        has_changes: false,
        status_task: None,
        command_watcher: None,
        status_retry: None,
        asleep: Vec::new(),
        session_ids: HashMap::default(),
        keeps_unknown_jobs: HashMap::default(),
        watcher: None,
        asks_about_running_work: true,
        is_asking: false,
        #[cfg(test)]
        running_work: Vec::new(),
        #[cfg(test)]
        ended_processes: Vec::new(),
    });
    feather_hidden_windows::init(
        HiddenWindowHooks {
            may_close,
            keep_alive,
            show: show_window,
            may_restart: |cx| {
                cx.spawn(async |cx| {
                    matches!(
                        ask_about_agents(AgentQuestion::Restart, cx).await,
                        ExitChoice::NothingWorks | ExitChoice::StopAgents
                    )
                })
            },
            before_restart: |cx| cx.spawn(async |cx| stop_agents(cx).await),
            may_leave,
            before_leaving,
        },
        cx,
    );

    cx.observe_new(|multi_workspace: &mut MultiWorkspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        #[cfg(target_os = "windows")]
        if multi_workspace.is_side_window(cx) {
            native_windows::mark_side_window(window).log_err();
        }
        #[cfg(not(target_os = "windows"))]
        let _ = multi_workspace;
        // Code that knows nothing of hidden windows can activate one.
        cx.observe_window_activation(window, |_, window, cx| {
            let handle = window.window_handle();
            if window.is_window_active()
                && feather_hidden_windows::is_hidden(handle.window_id(), cx)
                && let Some(handle) = handle.downcast::<MultiWorkspace>()
            {
                feather_hidden_windows::show(handle, cx);
            }
        })
        .detach();
        let window_handle = window.window_handle();
        cx.subscribe_self(move |multi_workspace, event: &MultiWorkspaceEvent, cx| {
            match event {
                MultiWorkspaceEvent::ActiveWorkspaceChanged { .. } => {
                    wake_language_servers(multi_workspace.workspace(), cx);
                }
                MultiWorkspaceEvent::WorkspaceLeftForBackground(workspace) => {
                    let workspace = workspace.downgrade();
                    cx.defer(move |cx| {
                        window_handle
                            .update(cx, |_, window, cx| {
                                agent_ui::unload_when_unused(&workspace, window, cx);
                            })
                            .log_err();
                    });
                }
                _ => {}
            }
            sessions_changed(cx);
        })
        .detach();
        cx.defer(leave_session_with_hidden_windows);
    })
    .detach();

    // It holds which sessions the user keeps running.
    if let Some(store) = SessionStore::try_global(cx) {
        cx.observe(&store, |_, cx| sessions_changed(cx)).detach();
    }

    cx.observe_new(|_: &mut AgentPanel, _, cx| {
        cx.subscribe_self(|_, _: &AgentPanelEvent, cx| sessions_changed(cx))
            .detach();
        // The sessions of a project that is closed end with its panel.
        cx.on_release(|_, cx| sessions_changed(cx)).detach();
    })
    .detach();

    // The user can turn the setting on while an agent works.
    cx.observe_global::<SettingsStore>(update_keep_awake)
        .detach();

    cx.on_window_closed(|cx, window_id| {
        let state = cx.global_mut::<BackgroundWindows>();
        let hidden = state.hidden.len();
        state
            .hidden
            .retain(|hidden| hidden.window.window_id() != window_id);
        if state.hidden.len() != hidden {
            save_status(cx);
        }
        sessions_changed(cx);
    })
    .detach();

    cx.on_app_quit(|cx| {
        // What still changes while Feather ends is not written any more.
        if let Some(path) = cx.global_mut::<BackgroundWindows>().status_path.take() {
            feather_background::remove_status(&path).log_err();
        }
        async {}
    })
    .detach();
}

/// While the user has a window open, the closed ones are not part of what the next start restores.
fn leave_session_with_hidden_windows(cx: &mut App) {
    for window in feather_hidden_windows::hidden_windows(cx) {
        feather_hidden_windows::leave_session(window, cx).log_err();
    }
}

// What a window does.

struct ObservedSession {
    id: u64,
    session: PanelSession,
    panel: Entity<AgentPanel>,
    workspace: Entity<Workspace>,
    project: String,
    commands: Vec<RunningCommand>,
    /// The user wants it to go on, because it can have jobs that are not known yet.
    goes_on_for_unknown_jobs: bool,
}

impl ObservedSession {
    fn report(&self) -> SessionReport {
        SessionReport {
            id: self.id,
            work: self.session.work,
            commands: self
                .commands
                .iter()
                .map(|command| command.name.to_string())
                .collect(),
            jobs: self
                .jobs()
                .iter()
                .map(|job| WaitingJob {
                    name: job.prompt.clone(),
                    text: job_text(job),
                    is_limit_reset: job.is_limit_reset(),
                })
                .chain(
                    (self.goes_on_for_unknown_jobs && self.may_have_jobs()).then(|| WaitingJob {
                        name: UNKNOWN_JOBS.to_string(),
                        text: UNKNOWN_JOBS.to_string(),
                        is_limit_reset: false,
                    }),
                )
                .collect(),
            kept: self.session.kept.clone(),
            has_own_process: self.session.view().is_none(),
        }
    }

    /// Who keeps the idle session, in the words of `KeptRunning::texts`.
    fn keep_texts(&self) -> Vec<String> {
        match self.session.work {
            ThreadWork::Idle => self.session.kept.texts(&self.session.agent),
            ThreadWork::Working | ThreadWork::WaitingForAnswer => Vec::new(),
        }
    }

    fn is_idle_and_kept(&self) -> bool {
        self.session.work == ThreadWork::Idle && self.session.kept.is_kept()
    }

    /// Whatever it does now: the user has read in a notification that it goes on.
    fn is_kept_by_agent(&self) -> bool {
        self.session.kept.by_agent.is_some()
    }

    /// As `is_kept_by_agent`, for the notification about jobs.
    fn has_jobs(&self) -> bool {
        let may_have_jobs = self.goes_on_for_unknown_jobs && self.session.may_have_jobs;
        may_have_jobs || self.session.jobs.iter().any(|job| !job.is_limit_reset())
    }

    fn needs_computer(&self) -> bool {
        needs_computer(self.session.work, !self.commands.is_empty(), self.jobs())
    }

    /// Whether the session goes on only because somebody keeps it. It can have jobs that are not
    /// known.
    fn is_only_kept(&self) -> bool {
        self.is_idle_and_kept() && self.jobs().is_empty() && self.commands.is_empty()
    }

    /// Whether only the next turn of the idle agent tells which jobs it has.
    fn may_have_jobs(&self) -> bool {
        self.session.work == ThreadWork::Idle && self.session.may_have_jobs
    }

    /// The jobs that the agent waits for. While it works, it does not wait.
    fn jobs(&self) -> &[ScheduledJob] {
        match self.session.work {
            ThreadWork::Idle => &self.session.jobs,
            ThreadWork::Working | ThreadWork::WaitingForAnswer => &[],
        }
    }

    fn waits_for_job(&self) -> bool {
        self.report().jobs.iter().any(|job| !job.is_limit_reset)
    }

    /// Whether the agent stands still at its usage limit, and waits for no other job.
    fn is_paused(&self) -> bool {
        !self.waits_for_job() && self.jobs().iter().any(ScheduledJob::is_limit_reset)
    }

    /// Whether nothing but the time stands between the agent and its next turn.
    fn only_waits_for_job(&self) -> bool {
        self.waits_for_job() && self.commands.is_empty()
    }

    /// "Fix it · Claude Code · shop"
    fn name(&self) -> String {
        let session = &self.session;
        let name = format!("{} · {}", session.agent, self.project);
        // Until it has a topic, a session is called like its agent.
        if session.title == session.agent {
            name
        } else {
            format!("{} · {name}", session.title)
        }
    }

    fn works(&self) -> bool {
        working_sessions(&[self.report()]) > 0
    }

    fn background_agent(&self) -> Option<BackgroundAgent> {
        let state = match self.session.work {
            ThreadWork::Working => BackgroundAgentState::Working,
            ThreadWork::WaitingForAnswer => BackgroundAgentState::WaitingForAnswer,
            ThreadWork::Idle if !self.works() => return None,
            ThreadWork::Idle => {
                let report = self.report();
                let kept = self.keep_texts();
                BackgroundAgentState::CommandsLeft {
                    commands: report.commands,
                    jobs: report
                        .jobs
                        .into_iter()
                        .map(|job| job.text)
                        .chain(kept.iter().cloned())
                        .collect(),
                    kept,
                }
            }
        };
        Some(BackgroundAgent {
            id: self.id,
            agent: self.session.agent.to_string(),
            session: self.session.title.to_string(),
            project: self.project.clone(),
            state,
        })
    }
}

/// "Check the build, every hour at :23"
fn job_text(job: &ScheduledJob) -> String {
    format!("{}, {}", job.prompt, job.when(agent_ui::time_of_jobs()))
}

fn sessions_of(window: WindowHandle<MultiWorkspace>, cx: &mut App) -> Vec<ObservedSession> {
    let Some(workspaces) = window
        .read(cx)
        .map(|multi_workspace| multi_workspace.workspaces().cloned().collect::<Vec<_>>())
        .log_err()
    else {
        return Vec::new();
    };
    let mut sessions = Vec::new();
    for workspace in workspaces {
        let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) else {
            continue;
        };
        let project = project_name(&workspace, cx);
        for session in panel.read(cx).loaded_sessions(cx) {
            let ids = &mut cx.global_mut::<BackgroundWindows>().session_ids;
            let next_id = ids.len() as u64 + 1;
            let id = *ids.entry(session.conversation).or_insert(next_id);
            let goes_on_for_unknown_jobs = cx
                .global::<BackgroundWindows>()
                .keeps_unknown_jobs
                .get(&session.conversation)
                == Some(&true);
            sessions.push(ObservedSession {
                id,
                session,
                panel: panel.clone(),
                workspace: workspace.clone(),
                project: project.clone(),
                commands: Vec::new(),
                goes_on_for_unknown_jobs,
            });
        }
    }
    sessions
}

fn project_name(workspace: &Entity<Workspace>, cx: &App) -> String {
    workspace
        .read(cx)
        .project()
        .read(cx)
        .visible_worktrees(cx)
        .next()
        .map(|worktree| worktree.read(cx).root_name_str().to_string())
        .unwrap_or_else(|| "No project".to_string())
}

/// Sessions of one connection share the process of their agent.
fn connection_address(thread: &Entity<AcpThread>, cx: &App) -> *const () {
    Rc::as_ptr(thread.read(cx).connection()).cast::<()>()
}

/// Until then it is not known which sessions the user keeps running.
async fn wait_for_saved_sessions(cx: &mut AsyncApp) {
    let loading = cx.update(|cx| Some(SessionStore::try_global(cx)?.read(cx).loading()));
    if let Some(loading) = loading {
        loading.await;
    }
}

/// As `observe`, for some projects of the window.
async fn observe_projects(
    window: WindowHandle<MultiWorkspace>,
    workspaces: &[Entity<Workspace>],
    cx: &mut AsyncApp,
) -> Vec<ObservedSession> {
    let mut sessions = observe(window, cx).await;
    sessions.retain(|observed| workspaces.contains(&observed.workspace));
    sessions
}

async fn observe(window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Vec<ObservedSession> {
    wait_for_saved_sessions(cx).await;
    let (mut sessions, commands) = cx.update(|cx| {
        let sessions = sessions_of(window, cx);
        // The commands of an agent whose turn runs belong to that turn, and not to the other
        // sessions of the same process.
        let busy_connections = sessions
            .iter()
            .filter(|observed| observed.session.work != ThreadWork::Idle)
            .filter_map(|observed| Some(connection_address(observed.session.thread()?, cx)))
            .collect::<Vec<_>>();
        let commands = sessions
            .iter()
            .map(|observed| {
                let shares_busy_process = observed.session.thread().is_some_and(|thread| {
                    busy_connections.contains(&connection_address(thread, cx))
                });
                if observed.session.work == ThreadWork::Idle && !shares_busy_process {
                    observed.session.running_commands(cx)
                } else {
                    Task::ready(Vec::new())
                }
            })
            .collect::<Vec<_>>();
        (sessions, commands)
    });
    let commands = futures::future::join_all(commands).await;
    let mut known_processes = HashSet::default();
    for (observed, commands) in sessions.iter_mut().zip(commands) {
        observed.commands = commands
            .into_iter()
            .filter(|command| known_processes.insert(command.process_id))
            .collect();
    }
    sessions
}

fn reports(sessions: &[ObservedSession]) -> Vec<SessionReport> {
    sessions.iter().map(ObservedSession::report).collect()
}

// Closing a window.

fn may_close(window: WindowHandle<MultiWorkspace>, cx: &mut App) -> Task<bool> {
    if !cx.global::<BackgroundWindows>().asks_about_running_work {
        return Task::ready(true);
    }
    let running = running_work(window, cx);
    cx.spawn(async move |cx| {
        let running = running.await;
        if running.is_empty() {
            return decide_about_unknown_jobs(window, cx).await;
        }
        let (message, detail) = running_work_question(&running);
        let answer = window
            .update(cx, |_, window, cx| {
                window.activate_window();
                window.prompt(
                    PromptLevel::Warning,
                    &message,
                    Some(&detail),
                    &["Close Anyway", "Cancel"],
                    cx,
                )
            })
            .log_err();
        match answer {
            Some(answer) => answer.await == Ok(0) && decide_about_unknown_jobs(window, cx).await,
            // The window is gone, so there is nothing to keep open.
            None => true,
        }
    })
}

/// A conversation that went on outside Feather can have jobs, and its agent names them only at the
/// end of its next turn. The setting says what happens to it. Returns whether the window may close.
async fn decide_about_unknown_jobs(
    window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) -> bool {
    wait_for_saved_sessions(cx).await;
    let sessions = cx.update(|cx| {
        if cx.global::<BackgroundWindows>().visibility.is_none()
            || feather_hidden_windows::is_hidden(window.window_id(), cx)
        {
            return Vec::new();
        }
        let mut sessions = sessions_of(window, cx);
        let answers = &mut cx.global_mut::<BackgroundWindows>().keeps_unknown_jobs;
        sessions.retain(|observed| {
            let conversation = observed.session.conversation;
            let answer = answers.get(&conversation).copied();
            if answer == Some(false) {
                answers.remove(&conversation);
            }
            observed.may_have_jobs() && answer.is_none()
        });
        sessions
    });
    // The answer counts for those that are kept as well, in case that they are not any more.
    let conversations = sessions
        .iter()
        .map(|observed| observed.session.conversation)
        .collect::<Vec<_>>();
    let keep = |cx: &mut App| answer_for_unknown_jobs(conversations, true, cx);
    match cx.update(|cx| BackgroundAgentSettings::get_global(cx).unknown_jobs) {
        UnknownJobsOnClose::KeepRunning => {
            cx.update(keep);
            return true;
        }
        UnknownJobsOnClose::End => return true,
        UnknownJobsOnClose::Ask => {}
    }
    let sessions = sessions
        .iter()
        .filter(|observed| !observed.is_idle_and_kept())
        .collect::<Vec<_>>();
    if sessions.is_empty() {
        return true;
    }
    let message = match sessions.as_slice() {
        [only] => format!("“{}” may have scheduled jobs.", only.session.title),
        _ => format!("{} sessions may have scheduled jobs.", sessions.len()),
    };
    let mut detail = "The agent names its jobs only at the end of its next turn. They do not run \
                      when it has ended."
        .to_string();
    if sessions.len() > 1 {
        for observed in &sessions {
            detail.push_str(&format!("\n{}", observed.session.title));
        }
    }
    let answer = window
        .update(cx, |_, window, cx| {
            window.activate_window();
            window.prompt(
                PromptLevel::Warning,
                &message,
                Some(&detail),
                &["Keep Running in Background", "End and Close", "Cancel"],
                cx,
            )
        })
        .log_err();
    let Some(answer) = answer else {
        return true;
    };
    match answer.await {
        Ok(0) => {
            cx.update(keep);
            true
        }
        Ok(1) => true,
        _ => false,
    }
}

fn running_work_question(running: &[String]) -> (String, String) {
    let message = match running {
        [name] => format!("“{name}” is still running."),
        _ => format!("{} commands and sessions are still running.", running.len()),
    };
    let end = match running {
        [_] => "It ends when the window closes.".to_string(),
        _ => format!("They end when the window closes:\n{}", running.join("\n")),
    };
    (message, end)
}

/// The names of what the user started in this window and what still runs. The commands of agents
/// are not among them.
fn running_work(window: WindowHandle<MultiWorkspace>, cx: &mut App) -> Task<Vec<String>> {
    let mut names = Vec::new();
    #[cfg(test)]
    names.extend(
        cx.global::<BackgroundWindows>()
            .running_work
            .iter()
            .cloned(),
    );

    let mut shells = Vec::new();
    let Some(multi_workspace) = window.read(cx).log_err() else {
        return Task::ready(names);
    };
    for workspace in multi_workspace.workspaces() {
        for terminal in terminals_of_user(workspace, cx) {
            let terminal = terminal.read(cx).terminal().read(cx);
            match terminal.task() {
                Some(task) => {
                    if task.status == TaskStatus::Running {
                        names.push(task.spawned_task.label.clone());
                    }
                }
                None => {
                    if let Some(process_id) = terminal.pid() {
                        let name = terminal
                            .foreground_process_command_name()
                            .unwrap_or_else(|| terminal.title(true));
                        shells.push((process_id.as_u32(), name));
                    }
                }
            }
        }
        let debug_sessions = workspace.read(cx).project().read(cx).dap_store();
        for session in debug_sessions.read(cx).sessions() {
            let session = session.read(cx);
            if session.is_terminated() {
                continue;
            }
            names.push(match session.label() {
                Some(label) => format!("{label} (debugging)"),
                None => "Debug session".to_string(),
            });
        }
    }
    if shells.is_empty() {
        return Task::ready(names);
    }
    cx.background_executor().spawn(async move {
        let process_ids = shells.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        let busy_shells = feather_efficiency::processes_with_children(&process_ids);
        names.extend(
            shells
                .into_iter()
                .filter(|(process_id, _)| busy_shells.contains(process_id))
                .map(|(_, name)| name),
        );
        names
    })
}

/// The terminals of the terminal panel, the Run window, the editor tabs and the agent panel. Those
/// of the tool calls of an agent live in its thread, and an agent in a terminal that says what it
/// does counts as a session.
fn terminals_of_user(workspace: &Entity<Workspace>, cx: &App) -> Vec<Entity<TerminalView>> {
    let workspace = workspace.read(cx);
    let mut terminals = workspace
        .items_of_type::<TerminalView>(cx)
        .collect::<Vec<_>>();
    if let Some(terminal_panel) = workspace.panel::<TerminalPanel>(cx) {
        for pane in terminal_panel.read(cx).panes() {
            terminals.extend(pane.read(cx).items_of_type::<TerminalView>());
        }
    }
    if let Some(run_panel) = workspace.panel::<RunPanel>(cx) {
        terminals.extend(run_panel.read(cx).terminals(cx));
    }
    if let Some(agent_panel) = workspace.panel::<AgentPanel>(cx) {
        terminals.extend(agent_panel.read(cx).terminals_without_reports(cx));
    }
    terminals
}

fn keep_alive(window: WindowHandle<MultiWorkspace>, cx: &mut App) -> Task<bool> {
    let Some(visibility) = cx.global::<BackgroundWindows>().visibility.clone() else {
        return Task::ready(false);
    };
    if feather_hidden_windows::is_hidden(window.window_id(), cx) {
        return Task::ready(true);
    }
    cx.spawn(async move |cx| {
        wake_kept_chats(window, cx).await;
        let sessions = observe(window, cx).await;
        if !keeps_window_alive(&reports(&sessions)) {
            return false;
        }
        if let Err(error) = visibility.hide(window, cx) {
            log::error!("could not hide a window whose agent works: {error:#}");
            return false;
        }
        for side_window in cx.update(|cx| side_windows_of(window, cx)) {
            visibility.hide(side_window, cx).log_err();
        }
        cx.update(|cx| window_was_hidden(window, &sessions, cx));
        true
    })
}

/// Without its process, nothing can reach the agent of a chat that the user keeps. A chat whose
/// agent does not start again is not kept.
async fn wake_kept_chats(window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) {
    wait_for_saved_sessions(cx).await;
    let waking = cx.update(|cx| {
        sessions_of(window, cx)
            .into_iter()
            .filter_map(|observed| {
                let waking = observed.session.wake_when_kept(cx)?;
                let timeout = cx.background_executor().timer(WAKE_TIMEOUT);
                Some(async move {
                    let result = match futures::future::select(waking, timeout).await {
                        Either::Left((result, _)) => result,
                        Either::Right(_) => Err(anyhow!("it takes too long")),
                    };
                    (observed, result)
                })
            })
            .collect::<Vec<_>>()
    });
    for (observed, result) in futures::future::join_all(waking).await {
        if let Err(error) = result {
            log::error!("the agent of a kept chat did not start again: {error:#}");
            cx.update(|cx| show_not_kept_toast(window, &observed, cx));
        }
    }
}

fn window_was_hidden(
    window: WindowHandle<MultiWorkspace>,
    sessions: &[ObservedSession],
    cx: &mut App,
) {
    if feather_hidden_windows::is_hidden(window.window_id(), cx) {
        return;
    }
    feather_hidden_windows::mark_hidden(window, cx);
    cx.global_mut::<BackgroundWindows>()
        .open
        .retain(|open| open.window != window);
    let workspaces = window
        .read(cx)
        .map(|multi_workspace| multi_workspace.workspaces().cloned().collect())
        .log_err()
        .unwrap_or_default();
    let workspaces_without_language_servers =
        leave_to_agents(window, workspaces, sessions, true, cx);
    cx.global_mut::<BackgroundWindows>()
        .hidden
        .push(HiddenWindow {
            window,
            watch: WindowWatch::new(&reports(sessions)),
            agents: sessions
                .iter()
                .filter_map(ObservedSession::background_agent)
                .collect(),
            needs_computer: sessions.iter().any(ObservedSession::needs_computer),
            workspaces_without_language_servers,
        });

    feather_efficiency::window_activation_changed(false, cx);
    let closes_app = feather_hidden_windows::visible_workspace_windows(cx).is_empty();
    if closes_app {
        close_settings_window(cx);
    }
    let works_and_is_kept = sessions.iter().any(|observed| {
        observed.session.work != ThreadWork::Idle && observed.session.kept.is_kept()
    });
    show_closing_toast(closes_app, works_and_is_kept, cx);
    save_status(cx);
    start_watcher(cx);
}

// Closing a project in a window that stays open.

fn may_leave(leaving: LeavingProjects, cx: &mut App) -> Task<Option<Vec<Entity<Workspace>>>> {
    cx.spawn(async move |cx| {
        let window = leaving.window;
        keep_unknown_jobs(&leaving, cx).await;
        let sessions = observe_projects(window, &leaving.workspaces, cx).await;
        let working = sessions
            .iter()
            .filter(|observed| observed.session.work != ThreadWork::Idle)
            .map(ObservedSession::name)
            .collect::<Vec<_>>();
        if !working.is_empty() {
            let choices: &[(&str, ExitChoice)] = if leaving.can_go_on {
                &[
                    ("Finish in Background", ExitChoice::FinishInBackground),
                    ("Stop Agents and Close", ExitChoice::StopAgents),
                    ("Cancel", ExitChoice::Cancel),
                ]
            } else {
                &[
                    ("Stop Agents and Close", ExitChoice::StopAgents),
                    ("Cancel", ExitChoice::Cancel),
                ]
            };
            let message = working_agents(working.len());
            match choose(window, &message, &working.join("\n"), choices, cx).await {
                ExitChoice::Cancel => return None,
                ExitChoice::StopAgents => return Some(Vec::new()),
                ExitChoice::NothingWorks | ExitChoice::FinishInBackground => {}
            }
        }
        if !leaving.can_go_on {
            return Some(Vec::new());
        }
        let going_on = leaving
            .workspaces
            .into_iter()
            .filter(|workspace| {
                sessions
                    .iter()
                    .any(|observed| observed.workspace == *workspace && observed.works())
            })
            .collect();
        Some(going_on)
    })
}

/// Nobody is asked about jobs that are not known when a project closes, but the setting counts.
async fn keep_unknown_jobs(leaving: &LeavingProjects, cx: &mut AsyncApp) {
    wait_for_saved_sessions(cx).await;
    cx.update(|cx| {
        let setting = BackgroundAgentSettings::get_global(cx).unknown_jobs;
        if !leaving.can_go_on || setting != UnknownJobsOnClose::KeepRunning {
            return;
        }
        let conversations = sessions_of(leaving.window, cx)
            .iter()
            .filter(|observed| {
                leaving.workspaces.contains(&observed.workspace) && observed.may_have_jobs()
            })
            .map(|observed| observed.session.conversation)
            .collect();
        answer_for_unknown_jobs(conversations, true, cx);
    });
}

fn before_leaving(
    leaving: LeavingProjects,
    going_on: Vec<Entity<Workspace>>,
    cx: &mut App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let window = leaving.window;
        let (going_on_sessions, mut ending) = observe_projects(window, &leaving.workspaces, cx)
            .await
            .into_iter()
            .partition::<Vec<_>, _>(|observed| going_on.contains(&observed.workspace));
        ending.retain(ObservedSession::works);
        let ids = ending
            .iter()
            .map(|observed| observed.id)
            .collect::<Vec<_>>();
        for observed in &ending {
            end_session_and_jobs(window, observed, &ids, cx).await;
        }
        let views = ending
            .iter()
            .filter_map(|observed| observed.session.view().cloned())
            .collect::<Vec<_>>();
        wait_until_idle(&views, cx).await;

        if going_on.is_empty() {
            return;
        }
        cx.update(|cx| {
            let have_focus = window
                .read(cx)
                .is_ok_and(|multi_workspace| going_on.contains(multi_workspace.workspace()));
            let without_language_servers =
                leave_to_agents(window, going_on, &going_on_sessions, have_focus, cx);
            let asleep = &mut cx.global_mut::<BackgroundWindows>().asleep;
            asleep.retain(|workspace| workspace.upgrade().is_some());
            asleep.extend(without_language_servers);
        });
    })
}

/// The settings close with the last window, as they do when that window goes away.
fn close_settings_window(cx: &mut App) {
    for window in feather_hidden_windows::visible_windows(cx) {
        if let Some(window) = window.downcast::<settings_ui::SettingsWindow>() {
            window
                .update(cx, |_, window, _| window.remove_window())
                .log_err();
        }
    }
}

/// The user is gone from these projects, and only their agents go on. Returns the workspaces whose
/// language servers ended.
fn leave_to_agents(
    window: WindowHandle<MultiWorkspace>,
    workspaces: Vec<Entity<Workspace>>,
    sessions: &[ObservedSession],
    have_focus: bool,
    cx: &mut App,
) -> Vec<WeakEntity<Workspace>> {
    if have_focus {
        // A queued message is not sent while its text has the focus.
        AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| window.blur(cx))
            .log_err();
    }
    let without_language_servers = end_work_of_user(window, workspaces, sessions, cx);
    for observed in sessions {
        AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                observed.session.send_waiting_message(window, cx);
            })
            .log_err();
    }
    without_language_servers
}

/// Ends the terminals, tasks, debug sessions and language servers of these projects. Their agents
/// go on and still edit files through the project.
fn end_work_of_user(
    window: WindowHandle<MultiWorkspace>,
    workspaces: Vec<Entity<Workspace>>,
    sessions: &[ObservedSession],
    cx: &mut App,
) -> Vec<WeakEntity<Workspace>> {
    // The commands that an agent left running are below its terminal.
    let working_conversations = sessions
        .iter()
        .filter(|observed| observed.works())
        .map(|observed| observed.session.conversation)
        .collect::<Vec<_>>();
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            let mut without_language_servers = Vec::new();
            for workspace in workspaces {
                let (panes, run_panel, agent_panel, project) = {
                    let workspace = workspace.read(cx);
                    let mut panes = workspace.panes().to_vec();
                    if let Some(terminal_panel) = workspace.panel::<TerminalPanel>(cx) {
                        panes.extend(terminal_panel.read(cx).panes().into_iter().cloned());
                    }
                    (
                        panes,
                        workspace.panel::<RunPanel>(cx),
                        workspace.panel::<AgentPanel>(cx),
                        workspace.project().clone(),
                    )
                };
                for pane in panes {
                    let terminals = pane
                        .read(cx)
                        .items_of_type::<TerminalView>()
                        .collect::<Vec<_>>();
                    for terminal_view in terminals {
                        let terminal = terminal_view.read(cx).terminal().clone();
                        terminal.update(cx, |terminal, _| terminal.kill_active_task());
                        pane.update(cx, |pane, cx| {
                            pane.remove_item(terminal_view.entity_id(), false, true, window, cx);
                        });
                    }
                }
                if let Some(run_panel) = run_panel {
                    run_panel.update(cx, |panel, cx| panel.end_all(window, cx));
                }
                if let Some(agent_panel) = agent_panel {
                    agent_panel.update(cx, |panel, cx| {
                        panel.end_terminals(&working_conversations, window, cx);
                    });
                }

                let debug_sessions = project.read(cx).dap_store();
                debug_sessions
                    .update(cx, |sessions, cx| sessions.shutdown_sessions(cx))
                    .detach();
                let language_servers = project.read(cx).lsp_store();
                // Servers that the user stopped stay stopped when the window comes back.
                if language_servers.read(cx).starts_language_servers() {
                    language_servers.update(cx, |servers, cx| {
                        servers.stop_all_language_servers(cx);
                    });
                    without_language_servers.push(workspace.downgrade());
                }
            }
            without_language_servers
        })
        .log_err()
        .unwrap_or_default()
}

// Showing a window again.

/// The hook of `feather_hidden_windows::show`. It can run while the window is updated, so
/// everything that touches the window comes later.
fn show_window(window: WindowHandle<MultiWorkspace>, cx: &mut App) {
    let state = cx.global_mut::<BackgroundWindows>();
    let visibility = state.visibility.clone();
    let mut workspaces = Vec::new();
    if let Some(index) = state
        .hidden
        .iter()
        .position(|hidden| hidden.window == window)
    {
        let hidden = state.hidden.remove(index);
        workspaces = hidden.workspaces_without_language_servers;
        // Its sessions stay in the tray's list until the next look at them.
        state.open.push(OpenWindow {
            window,
            work: None,
            commands: HashMap::default(),
            agents: hidden.agents,
            needs_computer: hidden.needs_computer,
        });
    }
    if state.hidden.is_empty() {
        state.watcher = None;
        system_notifications::dismiss(cx, &closing_tag());
    }
    system_notifications::dismiss(cx, &commands_tag(window));
    system_notifications::dismiss(cx, &jobs_tag(window));
    system_notifications::dismiss(cx, &kept_tag(window));
    save_status(cx);
    sessions_changed(cx);

    cx.spawn(async move |cx| {
        if let Some(visibility) = visibility {
            // The main window comes last, in front of the others.
            for side_window in cx.update(|cx| side_windows_of(window, cx)) {
                visibility.show(side_window, cx).log_err();
            }
            visibility.show(window, cx).log_err();
        }
        cx.update(|cx| {
            feather_hidden_windows::return_to_session(window, cx).log_err();
            leave_session_with_hidden_windows(cx);
            for workspace in workspaces.iter().filter_map(WeakEntity::upgrade) {
                let is_in_background = window
                    .read(cx)
                    .is_ok_and(|multi_workspace| multi_workspace.is_in_background(&workspace));
                if is_in_background {
                    let asleep = &mut cx.global_mut::<BackgroundWindows>().asleep;
                    asleep.retain(|workspace| workspace.upgrade().is_some());
                    asleep.push(workspace.downgrade());
                } else {
                    restart_language_servers(&workspace, cx);
                }
            }
            // A tab can show a session of any of the projects.
            let agent_panels = window
                .read(cx)
                .map(|multi_workspace| {
                    multi_workspace
                        .workspaces()
                        .filter_map(|workspace| workspace.read(cx).panel::<AgentPanel>(cx))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            AnyWindowHandle::from(window)
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    for agent_panel in agent_panels {
                        agent_panel.update(cx, |panel, cx| panel.window_shown_again(window, cx));
                    }
                })
                .log_err();
            // Hiding took the focus away. Without one the window would not react to the keyboard.
            window
                .update(cx, |multi_workspace, window, cx| {
                    if window.focused(cx).is_none() {
                        multi_workspace.focus_active_workspace(window, cx);
                    }
                })
                .log_err();
        });
    })
    .detach();
}

/// Leaves those alone that an agent has started while the window was closed.
fn restart_language_servers(workspace: &Entity<Workspace>, cx: &mut App) {
    let project = workspace.read(cx).project().read(cx);
    let language_servers = project.lsp_store();
    // Only a local project knows whether they run.
    if project.is_local() && language_servers.read(cx).starts_language_servers() {
        return;
    }
    language_servers.update(cx, |servers, cx| {
        servers.restart_all_language_servers(cx);
    });
}

/// The workspace of a project whose language servers ended with a window. The window can be back
/// while the project is still in the background.
fn workspace_without_language_servers(
    project: &Entity<Project>,
    cx: &App,
) -> Option<Entity<Workspace>> {
    let state = cx.try_global::<BackgroundWindows>()?;
    state
        .hidden
        .iter()
        .flat_map(|hidden| &hidden.workspaces_without_language_servers)
        .chain(&state.asleep)
        .filter_map(WeakEntity::upgrade)
        .find(|workspace| workspace.read(cx).project() == project)
}

/// An agent goes on without its window and needs the language servers of its project. `false` when
/// they did not end with a window.
fn wake_servers_of_closed_window(project: &Entity<Project>, cx: &mut App) -> bool {
    let Some(workspace) = workspace_without_language_servers(project, cx) else {
        return false;
    };
    restart_language_servers(&workspace, cx);
    true
}

/// The agent has not needed them for some time. They stay when the user sees the project again.
fn end_servers_of_closed_window(project: &Entity<Project>, cx: &mut App) {
    if workspace_without_language_servers(project, cx).is_none() {
        return;
    }
    let language_servers = project.read(cx).lsp_store();
    language_servers.update(cx, |servers, cx| servers.stop_all_language_servers(cx));
}

/// The user opened a project that was in the background while its window was hidden.
fn wake_language_servers(workspace: &Entity<Workspace>, cx: &mut App) {
    let Some(state) = cx.try_global::<BackgroundWindows>() else {
        return;
    };
    let Some(index) = state
        .asleep
        .iter()
        .position(|asleep| asleep.entity_id() == workspace.entity_id())
    else {
        return;
    };
    cx.global_mut::<BackgroundWindows>().asleep.remove(index);
    restart_language_servers(workspace, cx);
}

/// Shows the window that was hidden last. `false` when none is hidden.
pub(crate) fn show_latest(cx: &mut App) -> bool {
    let Some(window) = feather_hidden_windows::hidden_windows(cx).pop() else {
        return false;
    };
    cx.activate(true);
    feather_hidden_windows::show(window, cx);
    true
}

fn open_session(
    window: WindowHandle<MultiWorkspace>,
    workspace: &Entity<Workspace>,
    conversation: SessionConversation,
    cx: &mut App,
) -> Result<()> {
    feather_hidden_windows::show(window, cx);
    cx.activate(true);
    if session_tabs_enabled(cx) {
        // The tab opens in the project on the screen, whatever project the session belongs to.
        let project = SessionProject {
            folders: PathList::new(&workspace.read(cx).root_paths(cx)),
            remote: workspace
                .read(cx)
                .project()
                .read(cx)
                .remote_connection_options(cx)
                .cloned(),
        };
        return AnyWindowHandle::from(window).update(cx, |_, window, cx| {
            window.activate_window();
            agent_ui::open_session(conversation, project, true, window, cx).detach_and_prompt_err(
                "The session did not open",
                window,
                cx,
                |_, _, _| None,
            );
        });
    }
    window.update(cx, |multi_workspace, window, cx| {
        window.activate_window();
        multi_workspace.activate(workspace.clone(), None, window, cx);
        workspace.update(cx, |workspace, cx| {
            workspace.reveal_panel::<AgentPanel>(window, cx);
            if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    if !panel.show_session(conversation, window, cx) {
                        log::warn!("the session of a hidden window is gone");
                    }
                });
            }
            workspace.focus_panel::<AgentPanel>(window, cx);
        });
    })
}

// Following the open windows.

/// A session can have changed: the file of the tray is brought up to date soon.
fn sessions_changed(cx: &mut App) {
    if !cx
        .try_global::<BackgroundWindows>()
        .is_some_and(|state| state.status_path.is_some())
    {
        return;
    }
    let state = cx.global_mut::<BackgroundWindows>();
    state.has_changes = true;
    if state.status_task.is_some() {
        return;
    }
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(STATUS_DELAY).await;
            cx.update(|cx| cx.global_mut::<BackgroundWindows>().has_changes = false);
            look_at_open_windows(cx).await;
            let is_done = cx.update(|cx| {
                let state = cx.global_mut::<BackgroundWindows>();
                if !state.has_changes {
                    state.status_task = None;
                }
                !state.has_changes
            });
            if is_done {
                break;
            }
        }
    });
    cx.global_mut::<BackgroundWindows>().status_task = Some(task);
}

async fn look_at_open_windows(cx: &mut AsyncApp) {
    for window in cx.update(|cx| feather_hidden_windows::visible_workspace_windows(cx)) {
        look_at_open_window(window, cx).await;
    }
    cx.update(|cx| {
        let visible = feather_hidden_windows::visible_workspace_windows(cx);
        cx.global_mut::<BackgroundWindows>()
            .open
            .retain(|open| visible.contains(&open.window));
        save_status(cx);
        watch_commands(cx);
    });
}

/// The processes are only looked up when a session began or ended a turn, or a question: they take
/// long to list, and most changes are only more text.
async fn look_at_open_window(window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) {
    let (mut sessions, is_looked_up) = cx.update(|cx| {
        let sessions = sessions_of(window, cx);
        let work = work_of(&sessions);
        let is_looked_up = cx
            .global::<BackgroundWindows>()
            .open
            .iter()
            .any(|open| open.window == window && open.work.as_ref() == Some(&work));
        (sessions, is_looked_up)
    });
    if !is_looked_up {
        sessions = observe(window, cx).await;
    }
    cx.update(|cx| {
        // The user can have closed the window during the look-up.
        if feather_hidden_windows::is_hidden(window.window_id(), cx) {
            return;
        }
        let state = cx.global_mut::<BackgroundWindows>();
        let index = state.open.iter().position(|open| open.window == window);
        let index = index.unwrap_or_else(|| {
            state.open.push(OpenWindow {
                window,
                work: None,
                commands: HashMap::default(),
                agents: Vec::new(),
                needs_computer: false,
            });
            state.open.len() - 1
        });
        let Some(open) = state.open.get_mut(index) else {
            return;
        };
        if is_looked_up {
            for observed in &mut sessions {
                let commands = open.commands.get(&observed.session.conversation);
                observed.commands = commands.cloned().unwrap_or_default();
            }
        } else {
            open.work = Some(work_of(&sessions));
            open.commands = sessions
                .iter()
                .filter(|observed| !observed.commands.is_empty())
                .map(|observed| (observed.session.conversation, observed.commands.clone()))
                .collect();
        }
        open.needs_computer = sessions.iter().any(ObservedSession::needs_computer);
        open.agents = sessions
            .iter()
            .filter_map(ObservedSession::background_agent)
            .collect();
    });
}

fn work_of(sessions: &[ObservedSession]) -> HashMap<SessionConversation, ThreadWork> {
    sessions
        .iter()
        .map(|observed| (observed.session.conversation, observed.session.work))
        .collect()
}

/// Nothing says when a command ends, so they are looked up for as long as one runs.
fn watch_commands(cx: &mut App) {
    let state = cx.global_mut::<BackgroundWindows>();
    if state.open.iter().all(|open| open.commands.is_empty()) {
        state.command_watcher = None;
        return;
    }
    if state.command_watcher.is_some() {
        return;
    }
    let watcher = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(CHECK_INTERVAL).await;
            cx.update(|cx| {
                for open in &mut cx.global_mut::<BackgroundWindows>().open {
                    if !open.commands.is_empty() {
                        open.work = None;
                    }
                }
                sessions_changed(cx);
            });
        }
    });
    cx.global_mut::<BackgroundWindows>().command_watcher = Some(watcher);
}

// Watching the hidden windows.

fn start_watcher(cx: &mut App) {
    let watcher = cx.spawn(async move |cx| {
        while check_windows(cx).await {
            cx.background_executor().timer(CHECK_INTERVAL).await;
        }
    });
    cx.global_mut::<BackgroundWindows>().watcher = Some(watcher);
}

/// `false` when no window is hidden any more.
async fn check_windows(cx: &mut AsyncApp) -> bool {
    for window in cx.update(|cx| feather_hidden_windows::hidden_windows(cx)) {
        let sessions = observe(window, cx).await;
        let steps = cx.update(|cx| {
            let now = cx.background_executor().now();
            let answer_limit = BackgroundAgentSettings::get_global(cx).answer_limit();
            // The user can have opened the window in the meantime.
            let hidden = cx
                .global_mut::<BackgroundWindows>()
                .hidden
                .iter_mut()
                .find(|hidden| hidden.window == window)?;
            let steps = hidden.watch.check(&reports(&sessions), answer_limit, now);
            hidden.needs_computer = sessions
                .iter()
                .filter(|observed| !hidden.watch.has_ended(observed.id))
                .any(ObservedSession::needs_computer);
            hidden.agents = sessions
                .iter()
                .filter(|observed| !hidden.watch.has_ended(observed.id))
                .filter_map(ObservedSession::background_agent)
                .collect();
            save_status(cx);
            Some(steps)
        });
        for step in steps.into_iter().flatten() {
            take_step(step, window, &sessions, cx).await;
        }
    }
    cx.update(|cx| !feather_hidden_windows::hidden_windows(cx).is_empty())
}

async fn take_step(
    step: Step,
    window: WindowHandle<MultiWorkspace>,
    sessions: &[ObservedSession],
    cx: &mut AsyncApp,
) {
    let session = |id: u64| sessions.iter().find(|observed| observed.id == id);
    match step {
        Step::AskForAnswer(id) => {
            if let Some(observed) = session(id) {
                AnyWindowHandle::from(window)
                    .update(cx, |_, window, cx| {
                        observed.session.show_waits(&observed.panel, window, cx);
                    })
                    .log_err();
            }
        }
        Step::GiveUp(id) => {
            if let Some(observed) = session(id) {
                end_session_and_jobs(window, observed, &[id], cx).await;
                cx.update(|cx| show_unanswered_toast(window, observed, cx));
            }
        }
        Step::ShowCommands(commands) => {
            cx.update(|cx| show_commands_toast(window, &commands, cx));
        }
        Step::ShowJobs(jobs) => {
            cx.update(|cx| show_jobs_toast(window, &jobs, cx));
        }
        Step::ShowKept(ids) => {
            let kept = ids.into_iter().filter_map(session).collect::<Vec<_>>();
            cx.update(|cx| show_kept_toast(window, &kept, cx));
        }
        Step::End(id) => cx.update(|cx| end_done_terminal(window, id, cx)),
        Step::Close => close_hidden_window(window, cx).await,
    }
}

/// Ends the terminal of an agent that is done, while other sessions still need the window. What
/// it leaves is what a window that closes leaves.
fn end_done_terminal(window: WindowHandle<MultiWorkspace>, id: u64, cx: &mut App) {
    // The user can have opened the window, or the agent gone on, since the check.
    if !feather_hidden_windows::is_hidden(window.window_id(), cx) {
        return;
    }
    let Some(observed) = sessions_of(window, cx)
        .into_iter()
        .find(|observed| observed.id == id && !observed.works())
    else {
        return;
    };
    observed
        .session
        .keep_final_notification(&observed.panel, cx);
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            observed.panel.update(cx, |panel, cx| {
                panel.stop_session(observed.session.conversation, window, cx);
            });
        })
        .log_err();
}

async fn close_hidden_window(window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) {
    workspace::flush_windows_serialization(&[window], cx).await;
    // The user can have opened the window while it was saved.
    if !cx.update(|cx| feather_hidden_windows::is_hidden(window.window_id(), cx)) {
        return;
    }
    close_hidden_side_windows(window, cx).await;
    cx.update(|cx| {
        if !feather_hidden_windows::unmark_hidden(window, cx) {
            return;
        }
        let state = cx.global_mut::<BackgroundWindows>();
        state.hidden.retain(|hidden| hidden.window != window);
        if state.hidden.is_empty() {
            system_notifications::dismiss(cx, &closing_tag());
        }
        system_notifications::dismiss(cx, &commands_tag(window));
        system_notifications::dismiss(cx, &jobs_tag(window));
        system_notifications::dismiss(cx, &kept_tag(window));
        save_status(cx);
        for observed in sessions_of(window, cx) {
            observed
                .session
                .keep_final_notification(&observed.panel, cx);
        }
        // The app exits here when this was the last window.
        window
            .update(cx, |_, window, _| window.remove_window())
            .log_err();
    });
}

/// Whether another session needs the process of this one, and the commands below it.
fn shares_busy_process(
    window: WindowHandle<MultiWorkspace>,
    observed: &ObservedSession,
    ending: &[u64],
    cx: &mut App,
) -> bool {
    let Some(connection) = observed
        .session
        .thread()
        .map(|thread| connection_address(thread, cx))
    else {
        return false;
    };
    sessions_of(window, cx).iter().any(|other| {
        other.id != observed.id
            && !ending.contains(&other.id)
            && other.session.work != ThreadWork::Idle
            && other
                .session
                .thread()
                .is_some_and(|thread| connection_address(thread, cx) == connection)
    })
}

/// Cancels the turn and ends the commands that the agent started. `ending` are all sessions that
/// end now: the others keep their commands.
async fn end_session(
    window: WindowHandle<MultiWorkspace>,
    observed: &ObservedSession,
    ending: &[u64],
    cx: &mut AsyncApp,
) {
    let is_in_terminal = observed.session.view().is_none();
    let is_shared = cx.update(|cx| shares_busy_process(window, observed, ending, cx));
    // The commands of an agent in a terminal are not found any more when their terminal is gone.
    let commands = if is_in_terminal {
        cx.update(|cx| observed.session.running_commands(cx)).await
    } else {
        Vec::new()
    };
    if is_in_terminal || observed.session.work != ThreadWork::Idle {
        AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                observed.panel.update(cx, |panel, cx| {
                    panel.stop_session(observed.session.conversation, window, cx);
                });
            })
            .log_err();
    }
    let commands = if is_in_terminal {
        commands
    } else if is_shared {
        cx.update(|cx| observed.session.own_commands(cx)).await
    } else {
        cx.update(|cx| observed.session.running_commands(cx)).await
    };
    let process_ids = commands
        .iter()
        .map(|command| command.process_id)
        .collect::<Vec<_>>();
    if !process_ids.is_empty() {
        #[cfg(test)]
        cx.update(|cx| {
            cx.global_mut::<BackgroundWindows>()
                .ended_processes
                .extend(&process_ids);
        });
        cx.background_executor()
            .spawn(async move { feather_efficiency::end_process_trees(&process_ids) })
            .await;
    }
}

/// The jobs of a thread end only with its session, which other threads of the process outlive. A
/// thread that is kept would go on as well. The switch of the user stays on.
fn end_waiting_thread(
    window: WindowHandle<MultiWorkspace>,
    observed: &ObservedSession,
    cx: &mut AsyncApp,
) {
    let SessionConversation::Thread(thread_id) = observed.session.conversation else {
        return;
    };
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            observed
                .panel
                .update(cx, |panel, cx| panel.end_thread(thread_id, window, cx));
        })
        .log_err();
}

/// A turn that is only cancelled leaves the jobs of its agent, which would go on by itself.
async fn end_session_and_jobs(
    window: WindowHandle<MultiWorkspace>,
    observed: &ObservedSession,
    ending: &[u64],
    cx: &mut AsyncApp,
) {
    end_session(window, observed, ending, cx).await;
    if !observed.session.jobs.is_empty() || observed.session.kept.is_kept() {
        end_waiting_thread(window, observed, cx);
    }
}

/// Ends sessions of a window that can be hidden, and closes it soon when nothing else works there.
async fn stop_sessions(
    window: WindowHandle<MultiWorkspace>,
    sessions: Vec<ObservedSession>,
    cx: &mut AsyncApp,
) {
    let ending = sessions
        .iter()
        .map(|observed| observed.id)
        .collect::<Vec<_>>();
    for observed in &sessions {
        end_session_and_jobs(window, observed, &ending, cx).await;
        cx.update(|cx| {
            let state = cx.global_mut::<BackgroundWindows>();
            if let Some(hidden) = state
                .hidden
                .iter_mut()
                .find(|hidden| hidden.window == window)
            {
                hidden.watch.end_session(observed.id);
            }
        });
    }
    cx.update(|cx| {
        if feather_hidden_windows::is_hidden(window.window_id(), cx) {
            start_watcher(cx);
            return;
        }
        // No event of a session says that its commands are gone.
        for open in &mut cx.global_mut::<BackgroundWindows>().open {
            if open.window == window {
                open.work = None;
            }
        }
        sessions_changed(cx);
    });
}

// Toasts and the tray.

fn closing_tag() -> NotificationTag {
    NotificationTag::new("feather-closed-windows")
}

fn commands_tag(window: WindowHandle<MultiWorkspace>) -> NotificationTag {
    NotificationTag::new(format!("feather-commands-{}", window.window_id().as_u64()))
}

fn jobs_tag(window: WindowHandle<MultiWorkspace>) -> NotificationTag {
    NotificationTag::new(format!("feather-jobs-{}", window.window_id().as_u64()))
}

fn kept_tag(window: WindowHandle<MultiWorkspace>) -> NotificationTag {
    NotificationTag::new(format!("feather-kept-{}", window.window_id().as_u64()))
}

/// Only the first time that a window ever hides, so that a new user learns that Feather goes on.
fn show_closing_toast(closes_app: bool, works_and_is_kept: bool, cx: &mut App) {
    let state = cx.global_mut::<BackgroundWindows>();
    if std::mem::replace(&mut state.has_told_about_background, true) {
        return;
    }
    let store = KeyValueStore::global(cx);
    cx.background_executor()
        .spawn(async move {
            store
                .write_kvp(TOLD_ABOUT_BACKGROUND_KEY.to_string(), "true".to_string())
                .await
        })
        .detach_and_log_err(cx);
    let agents = cx
        .global::<BackgroundWindows>()
        .hidden
        .iter()
        .flat_map(|hidden| &hidden.agents)
        .collect::<Vec<_>>();
    let waiting = agents
        .iter()
        .filter(|agent| waits_for_job(&agent.state))
        .count();
    let kept = agents
        .iter()
        .filter(|agent| is_only_kept(&agent.state))
        .count();
    let unknown = agents
        .iter()
        .filter(|agent| only_may_have_jobs(&agent.state))
        .count();
    let paused = agents
        .iter()
        .filter(|agent| is_paused(&agent.state))
        .count();
    let (title, body) = if paused == agents.len() && kept == 0 {
        let title = paused_agents(paused);
        (title, closing_toast(paused, closes_app, false).1)
    } else if paused > 0 && paused + waiting == agents.len() && kept == 0 {
        let title = paused_or_waiting_agents(agents.len());
        (
            title,
            "Feather stays for scheduled jobs until you stop them.",
        )
    } else if kept > 0 {
        closing_toast_with_kept(agents.len(), kept)
    } else if waiting > 0 || unknown > 0 {
        closing_toast_with_jobs(agents.len(), waiting, unknown)
    } else {
        closing_toast(agents.len(), closes_app, works_and_is_kept)
    };
    system_notifications::show(cx, closing_tag(), title.into(), body.into(), |cx| {
        show_latest(cx);
    });
}

fn working_agents(count: usize) -> String {
    match count {
        1 => "1 agent is still working.".to_string(),
        _ => format!("{count} agents are still working."),
    }
}

fn closing_toast(
    agents: usize,
    closes_app: bool,
    works_and_is_kept: bool,
) -> (String, &'static str) {
    let title = working_agents(agents);
    let body = match (agents, closes_app) {
        _ if works_and_is_kept => {
            "Feather stays for sessions that are kept running, as long as they are kept."
        }
        (1, true) => "Feather closes when it finishes.",
        (_, true) => "Feather closes when they finish.",
        (1, false) => "Its project closes when it finishes.",
        (_, false) => "Their projects close when they finish.",
    };
    (title, body)
}

/// The other sessions are not told apart: there is room for one sentence.
fn closing_toast_with_kept(agents: usize, kept: usize) -> (String, &'static str) {
    let others = agents.saturating_sub(kept);
    match (others, kept) {
        (0, 1) => (
            "1 agent is kept running.".to_string(),
            "Feather stays as long as it is kept, or until you stop it.",
        ),
        (0, _) => (
            format!("{kept} agents are kept running."),
            "Feather stays as long as they are kept, or until you stop them.",
        ),
        (1, _) => (
            "1 agent is still working or waiting.".to_string(),
            "Feather also stays for sessions that are kept running, as long as they are kept.",
        ),
        _ => (
            format!("{others} agents are still working or waiting."),
            "Feather also stays for sessions that are kept running, as long as they are kept.",
        ),
    }
}

fn paused_agents(count: usize) -> String {
    match count {
        1 => "1 agent is paused until its usage limit resets.".to_string(),
        _ => format!("{count} agents are paused until their usage limits reset."),
    }
}

/// For more than one, and some of each.
fn paused_or_waiting_agents(count: usize) -> String {
    format!("{count} agents are paused at their usage limit or have scheduled jobs.")
}

/// Whether the agent waits for a job that it has named.
fn waits_for_job(state: &BackgroundAgentState) -> bool {
    matches!(state, BackgroundAgentState::CommandsLeft { jobs, kept, .. }
        if jobs
            .iter()
            .any(|job| job != UNKNOWN_JOBS && !kept.contains(job) && !is_limit_pause(job)))
}

/// Whether the agent goes on when its usage limit resets, and waits for no other job.
fn is_paused(state: &BackgroundAgentState) -> bool {
    matches!(state, BackgroundAgentState::CommandsLeft { jobs, .. }
        if jobs.iter().any(|job| is_limit_pause(job)))
        && !waits_for_job(state)
}

/// Whether the agent has named no job, and left no command. It can have jobs that are not known.
fn is_only_kept(state: &BackgroundAgentState) -> bool {
    matches!(state, BackgroundAgentState::CommandsLeft { commands, kept, .. }
        if commands.is_empty() && !kept.is_empty())
        && !waits_for_job(state)
}

/// Whether the agent may have jobs, and has named none. A session that is kept goes on anyway.
fn only_may_have_jobs(state: &BackgroundAgentState) -> bool {
    matches!(state, BackgroundAgentState::CommandsLeft { jobs, kept, .. }
        if !jobs.is_empty() && kept.is_empty())
        && !waits_for_job(state)
        && !is_paused(state)
}

/// An agent that waits for a job, or may have one, never finishes by itself.
fn closing_toast_with_jobs(
    agents: usize,
    waiting: usize,
    unknown: usize,
) -> (String, &'static str) {
    let working = agents.saturating_sub(waiting + unknown);
    if working > 0 {
        let title = closing_toast(working, false, false).0;
        let body = match (waiting, unknown) {
            (0, 1) => {
                "Feather also stays for a session that may have scheduled jobs, until you stop it."
            }
            (0, _) => {
                "Feather also stays for sessions that may have scheduled jobs, until you stop them."
            }
            _ => "Feather also stays for scheduled jobs, until you stop them.",
        };
        return (title, body);
    }
    if waiting == 0 {
        return match unknown {
            1 => (
                "1 agent may have scheduled jobs.".to_string(),
                "Feather stays until you stop it.",
            ),
            _ => (
                format!("{unknown} agents may have scheduled jobs."),
                "Feather stays until you stop them.",
            ),
        };
    }
    let title = match waiting {
        1 => "1 agent waits for its next scheduled run.".to_string(),
        _ => format!("{waiting} agents wait for their next scheduled runs."),
    };
    let body = match unknown {
        0 => "Feather stays until you stop it.",
        1 => "Feather also stays for a session that may have scheduled jobs, until you stop them.",
        _ => "Feather also stays for sessions that may have scheduled jobs, until you stop them.",
    };
    (title, body)
}

/// `jobs` has one `UNKNOWN_JOBS` for each session whose jobs are not known. `None` when the agents
/// have named no job.
fn jobs_toast_body(jobs: &[String]) -> Option<String> {
    let named = jobs
        .iter()
        .map(String::as_str)
        .filter(|job| *job != UNKNOWN_JOBS)
        .collect::<Vec<_>>();
    if named.is_empty() {
        return None;
    }
    let end = match jobs.len() - named.len() {
        0 => "Feather stays until you stop it.",
        1 => "Another session may have scheduled jobs. Feather stays until you stop them.",
        _ => "Other sessions may have scheduled jobs. Feather stays until you stop them.",
    };
    Some(format!("{}. {end}", named.join("; ")))
}

fn show_jobs_toast(window: WindowHandle<MultiWorkspace>, jobs: &[String], cx: &mut App) {
    let Some(body) = jobs_toast_body(jobs) else {
        return;
    };
    show_toast_with_stop(
        window,
        jobs_tag(window),
        "Waits for its next scheduled run",
        body,
        ObservedSession::has_jobs,
        cx,
    );
}

/// “Fix it” until 18:40: waits for the message
fn show_kept_toast(
    window: WindowHandle<MultiWorkspace>,
    sessions: &[&ObservedSession],
    cx: &mut App,
) {
    let kept = sessions
        .iter()
        .filter_map(|observed| {
            let keep = observed.session.kept.by_agent.as_ref()?;
            Some(format!(
                "“{}” until {}: {}",
                observed.session.title,
                keep.end(),
                keep.reason
            ))
        })
        .collect::<Vec<_>>();
    let title = match kept.as_slice() {
        // It ended a moment ago.
        [] => return,
        [_] => "An agent keeps its session running",
        _ => "Agents keep their sessions running",
    };
    show_toast_with_stop(
        window,
        kept_tag(window),
        title,
        kept.join("\n"),
        ObservedSession::is_kept_by_agent,
        cx,
    );
}

fn show_commands_toast(window: WindowHandle<MultiWorkspace>, commands: &[String], cx: &mut App) {
    let title = match commands {
        [_] => "A command is still running",
        _ => "Commands are still running",
    };
    let body = format!(
        "The agent is done and left this running: {}",
        commands.join(", ")
    );
    show_toast_with_stop(
        window,
        commands_tag(window),
        title,
        body,
        |observed| !observed.commands.is_empty(),
        cx,
    );
}

/// `is_meant` tells which sessions the button ends.
fn show_toast_with_stop(
    window: WindowHandle<MultiWorkspace>,
    tag: NotificationTag,
    title: &'static str,
    body: String,
    is_meant: fn(&ObservedSession) -> bool,
    cx: &mut App,
) {
    system_notifications::show_with_actions(
        cx,
        tag,
        title.into(),
        body.into(),
        vec![SystemNotificationAction {
            id: STOP_ACTION.into(),
            label: "Stop".into(),
        }],
        move |action, cx| {
            if action.as_deref() != Some(STOP_ACTION) {
                feather_hidden_windows::show(window, cx);
                return;
            }
            cx.spawn(async move |cx| {
                let mut sessions = observe(window, cx).await;
                sessions.retain(is_meant);
                stop_sessions(window, sessions, cx).await;
            })
            .detach();
        },
    );
}

fn show_unanswered_toast(
    window: WindowHandle<MultiWorkspace>,
    observed: &ObservedSession,
    cx: &mut App,
) {
    let time = match BackgroundAgentSettings::get_global(cx).answer_minutes {
        1 => "1 minute".to_string(),
        minutes => format!("{minutes} minutes"),
    };
    let body = format!(
        "{} waited {time} for an answer. Feather saved the session and ended the agent.",
        observed.session.agent
    );
    let tag = NotificationTag::new(format!("feather-unanswered-{}", observed.id));
    show_ended_toast(window, observed, tag, body, cx);
}

fn show_not_kept_toast(
    window: WindowHandle<MultiWorkspace>,
    observed: &ObservedSession,
    cx: &mut App,
) {
    let body = format!(
        "{} did not start again, so this session does not go on without its window.",
        observed.session.agent
    );
    let tag = NotificationTag::new(format!("feather-not-kept-{}", observed.id));
    show_ended_toast(window, observed, tag, body, cx);
}

/// A click on it opens the session again.
fn show_ended_toast(
    window: WindowHandle<MultiWorkspace>,
    observed: &ObservedSession,
    tag: NotificationTag,
    body: String,
    cx: &mut App,
) {
    let title: SharedString = observed.session.title.clone();
    let conversation = observed.session.conversation;
    let workspace = observed.workspace.downgrade();
    let paths = observed
        .workspace
        .read(cx)
        .root_paths(cx)
        .iter()
        .map(|path| path.to_path_buf())
        .collect::<Vec<_>>();
    system_notifications::show(cx, tag, title, body.into(), move |cx| {
        // The window is gone a moment after the session ended, and the project opens anew.
        if let Some(workspace) = workspace.upgrade()
            && open_session(window, &workspace, conversation, cx).is_ok()
        {
            return;
        }
        workspace::open_paths(&paths, AppState::global(cx), OpenOptions::default(), cx)
            .detach_and_log_err(cx);
    });
}

/// Keeps the computer awake while a session in one of the windows needs it. Each look at them ends
/// here.
fn update_keep_awake(cx: &mut App) {
    let state = cx.global::<BackgroundWindows>();
    let is_needed = state.hidden.iter().any(|hidden| hidden.needs_computer)
        || state.open.iter().any(|open| open.needs_computer);
    feather_keep_awake::update(
        is_needed,
        |cx| {
            sessions_changed(cx);
            update_keep_awake(cx);
        },
        cx,
    );
}

/// Writes the file that the tray reads, when it changes. While no session runs there is no file.
fn save_status(cx: &mut App) {
    update_keep_awake(cx);
    let state = cx.global_mut::<BackgroundWindows>();
    let Some(path) = &state.status_path else {
        return;
    };
    let agents = state
        .hidden
        .iter()
        .flat_map(|hidden| hidden.agents.iter().cloned())
        .collect::<Vec<_>>();
    let mut open_agents = state
        .open
        .iter()
        .flat_map(|open| open.agents.iter().cloned())
        .collect::<Vec<_>>();
    // The panels list their sessions in no fixed order.
    open_agents.sort_by_key(|agent| agent.id);
    let status = (!agents.is_empty() || !open_agents.is_empty()).then(|| BackgroundStatus {
        process_id: std::process::id(),
        agents,
        open_agents,
    });
    if status == state.written_status {
        state.status_retry = None;
        return;
    }
    let result = match &status {
        Some(status) => feather_background::write_status(path, status),
        None => feather_background::remove_status(path),
    };
    if result.log_err().is_some() {
        state.written_status = status;
        state.status_retry = None;
        return;
    }
    // Windows refuses while the tray reads the file, and no session may change for a long time.
    let retry = cx.spawn(async move |cx| {
        cx.background_executor().timer(CHECK_INTERVAL).await;
        cx.update(save_status);
    });
    cx.global_mut::<BackgroundWindows>().status_retry = Some(retry);
}

async fn handle_request(request: BackgroundRequest, cx: &mut AsyncApp) {
    match request {
        // The user waits for the window. `find_session` looks up the commands of the agents, which
        // takes a list of all processes, and nothing here needs them.
        BackgroundRequest::Open(id) => cx.update(|cx| {
            let found = all_workspace_windows(cx).into_iter().find_map(|window| {
                sessions_of(window, cx)
                    .into_iter()
                    .find(|observed| observed.id == id)
                    .map(|observed| (window, observed))
            });
            match found {
                Some((window, observed)) => {
                    open_session(
                        window,
                        &observed.workspace,
                        observed.session.conversation,
                        cx,
                    )
                    .log_err();
                }
                None => log::warn!("the tray asked for agent {id}, which is gone"),
            }
        }),
        BackgroundRequest::Stop(id) => match find_session(id, cx).await {
            Some((window, observed)) => stop_sessions(window, vec![observed], cx).await,
            None => log::warn!("the tray asked to stop agent {id}, which is gone"),
        },
        BackgroundRequest::Exit => cx.update(|cx| super::quit(&Quit, cx)),
        BackgroundRequest::ExitNow => exit_now(cx).await,
    }
}

async fn find_session(
    id: u64,
    cx: &mut AsyncApp,
) -> Option<(WindowHandle<MultiWorkspace>, ObservedSession)> {
    for window in cx.update(|cx| all_workspace_windows(cx)) {
        let sessions = observe(window, cx).await;
        if let Some(observed) = sessions.into_iter().find(|observed| observed.id == id) {
            return Some((window, observed));
        }
    }
    None
}

fn all_workspace_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    workspace::feather_side_windows::main_windows(cx)
}

// Exit and restart.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AgentQuestion {
    Exit,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ExitChoice {
    /// Nobody was asked.
    NothingWorks,
    FinishInBackground,
    StopAgents,
    Cancel,
}

/// Asks what happens to the agents that work, in visible windows and in hidden ones.
pub(crate) async fn ask_about_agents(question: AgentQuestion, cx: &mut AsyncApp) -> ExitChoice {
    let earlier_choice = cx.update(|cx| {
        if !cx.has_global::<BackgroundWindows>() {
            return Some(ExitChoice::NothingWorks);
        }
        let state = cx.global_mut::<BackgroundWindows>();
        // The user pressed Exit again instead of answering.
        std::mem::replace(&mut state.is_asking, true).then_some(ExitChoice::Cancel)
    });
    if let Some(choice) = earlier_choice {
        return choice;
    }
    let choice = ask(question, cx).await;
    cx.update(|cx| cx.global_mut::<BackgroundWindows>().is_asking = false);
    choice
}

async fn ask(question: AgentQuestion, cx: &mut AsyncApp) -> ExitChoice {
    let mut names = Vec::new();
    let mut waiting = 0;
    let mut paused = 0;
    let mut kept = 0;
    let mut has_jobs = false;
    let mut has_kept = false;
    let mut unknown = Vec::new();
    // Nobody is asked about their jobs, but the answer counts for them as well.
    let mut kept_with_unknown_jobs = Vec::new();
    let unknown_jobs = cx.update(|cx| BackgroundAgentSettings::get_global(cx).unknown_jobs);
    let asks_about_unknown = unknown_jobs == UnknownJobsOnClose::Ask;
    for window in cx.update(|cx| all_workspace_windows(cx)) {
        for observed in observe(window, cx).await {
            // Also one that goes on in the background for no other reason.
            let goes_on_anyway = observed.is_idle_and_kept() || !observed.jobs().is_empty();
            let is_unknown =
                observed.may_have_jobs() && observed.commands.is_empty() && !goes_on_anyway;
            if is_unknown {
                unknown.push(observed.session.conversation);
            } else if observed.may_have_jobs() && goes_on_anyway {
                kept_with_unknown_jobs.push(observed.session.conversation);
            }
            let is_asked_about = if is_unknown {
                asks_about_unknown
            } else {
                observed.works()
            };
            if is_asked_about {
                let mut name = observed.name();
                for job in observed.jobs() {
                    name.push_str(&format!("\n    {}", job.label(agent_ui::time_of_jobs())));
                }
                if observed.may_have_jobs() {
                    name.push_str("\n    It may have scheduled jobs.");
                }
                for text in observed.keep_texts() {
                    name.push_str(&format!("\n    {text}"));
                }
                names.push(name);
                // Also one that works: it goes on after its turn.
                has_kept |= observed.session.kept.is_kept();
                kept += usize::from(observed.is_only_kept());
                has_jobs |= observed.waits_for_job() || is_unknown;
                paused += usize::from(observed.is_paused() && !observed.is_idle_and_kept());
                waiting += usize::from(
                    observed.only_waits_for_job() && !is_unknown && !observed.is_only_kept(),
                );
            }
        }
    }
    if names.is_empty() {
        // Exit means exit: the jobs come back when the session is continued.
        cx.update(|cx| answer_for_unknown_jobs(unknown, false, cx));
        return ExitChoice::NothingWorks;
    }

    let can_hide = cx.update(|cx| cx.global::<BackgroundWindows>().visibility.is_some());
    let choices: &[(&str, ExitChoice)] = match question {
        AgentQuestion::Exit if can_hide => &[
            ("Finish in Background", ExitChoice::FinishInBackground),
            ("Stop Agents and Exit", ExitChoice::StopAgents),
            ("Cancel", ExitChoice::Cancel),
        ],
        AgentQuestion::Exit => &[
            ("Stop Agents and Exit", ExitChoice::StopAgents),
            ("Cancel", ExitChoice::Cancel),
        ],
        AgentQuestion::Restart => &[
            ("Stop Agents and Restart", ExitChoice::StopAgents),
            ("Cancel", ExitChoice::Cancel),
        ],
    };
    let count = names.len();
    let unknown_count = if asks_about_unknown { unknown.len() } else { 0 };
    let message = match count {
        1 if kept == 1 => "1 agent is kept running.".to_string(),
        _ if kept == count => format!("{count} agents are kept running."),
        _ if kept > 0 && kept + waiting + unknown_count == count => {
            format!("{count} agents are kept running or have scheduled jobs.")
        }
        1 if unknown_count == 1 => "1 agent may have scheduled jobs.".to_string(),
        _ if unknown_count > 0 && waiting + unknown_count == count => {
            format!("{count} agents have scheduled jobs, or may have some.")
        }
        1 if waiting == 1 => "1 agent waits for its next scheduled run.".to_string(),
        _ if waiting == count => format!("{count} agents wait for their next scheduled runs."),
        _ if paused == count => paused_agents(paused),
        _ if paused > 0 && paused + waiting == count => paused_or_waiting_agents(count),
        _ => working_agents(count),
    };
    let goes_on = question == AgentQuestion::Exit && can_hide;
    let consequence = match (has_jobs, has_kept) {
        (true, true) if goes_on => {
            "\nIn the background, Feather goes on until you stop the scheduled jobs, and as long as \
             a session is kept."
        }
        (true, true) => {
            "\nScheduled jobs do not run while Feather is closed, and sessions that are kept do not \
             go on."
        }
        (true, false) if goes_on => {
            "\nIn the background, Feather goes on until you stop the scheduled jobs."
        }
        (true, false) => "\nScheduled jobs do not run while Feather is closed.",
        (false, true) if goes_on => {
            "\nIn the background, Feather goes on for a session as long as it is kept."
        }
        (false, true) => {
            "\nA session does not go on while Feather is closed, also when it is kept."
        }
        (false, false) => "",
    };
    if !consequence.is_empty() {
        names.push(consequence.to_string());
    }
    if paused > 0 {
        names.push(
            if goes_on {
                "\nIn the background, a paused agent goes on after the reset."
            } else {
                "\nA paused agent does not go on by itself once it has ended."
            }
            .to_string(),
        );
    }

    // A question needs a window. Without a visible one, a hidden one comes back for it.
    let visible_window = cx.update(|cx| windows_in_front(cx).into_iter().next());
    let window = match visible_window {
        Some(window) => window,
        None => {
            let Some(window) = cx.update(|cx| {
                let window = feather_hidden_windows::hidden_windows(cx).pop()?;
                show_latest(cx);
                Some(window)
            }) else {
                return ExitChoice::NothingWorks;
            };
            window
        }
    };
    let choice = choose(window, &message, &names.join("\n"), choices, cx).await;
    if choice == ExitChoice::Cancel && visible_window.is_none() {
        feather_hidden_windows::close(window, cx).await.log_err();
    }
    // The windows close next, and need not ask again.
    let keeps = match choice {
        ExitChoice::FinishInBackground => Some(unknown_jobs != UnknownJobsOnClose::End),
        ExitChoice::StopAgents => Some(false),
        ExitChoice::NothingWorks | ExitChoice::Cancel => None,
    };
    if let Some(keeps) = keeps {
        unknown.extend(kept_with_unknown_jobs);
        cx.update(|cx| answer_for_unknown_jobs(unknown, keeps, cx));
    }
    choice
}

/// Without an answer, as when the window is gone, nothing ends.
async fn choose(
    window: WindowHandle<MultiWorkspace>,
    message: &str,
    detail: &str,
    choices: &[(&str, ExitChoice)],
    cx: &mut AsyncApp,
) -> ExitChoice {
    let labels = choices.iter().map(|(label, _)| *label).collect::<Vec<_>>();
    let answer = window
        .update(cx, |_, window, cx| {
            window.activate_window();
            window.prompt(PromptLevel::Warning, message, Some(detail), &labels, cx)
        })
        .log_err();
    match answer {
        Some(answer) => answer
            .await
            .ok()
            .and_then(|index| choices.get(index))
            .map_or(ExitChoice::Cancel, |(_, choice)| *choice),
        None => ExitChoice::Cancel,
    }
}

fn answer_for_unknown_jobs(sessions: Vec<SessionConversation>, keeps: bool, cx: &mut App) {
    cx.global_mut::<BackgroundWindows>()
        .keeps_unknown_jobs
        .extend(
            sessions
                .into_iter()
                .map(|conversation| (conversation, keeps)),
        );
}

/// For an exit that did not happen: the next question about jobs is asked again.
pub(crate) fn forget_exit_answers(cx: &mut App) {
    if cx.has_global::<BackgroundWindows>() {
        cx.global_mut::<BackgroundWindows>()
            .keeps_unknown_jobs
            .retain(|_, keeps| *keeps);
    }
}

/// The visible windows with a project, the active one first.
pub(crate) fn windows_in_front(cx: &mut App) -> Vec<WindowHandle<MultiWorkspace>> {
    let mut windows = feather_hidden_windows::visible_workspace_windows(cx);
    windows.sort_by_key(|window| window.is_active(cx) == Some(false));
    windows
}

/// Closes every visible window. Those with an agent that works hide.
pub(crate) async fn finish_in_background(cx: &mut AsyncApp) {
    let windows = cx.update(windows_in_front);
    if !workspace::prepare_windows_to_quit(&windows, cx).await {
        return;
    }
    for window in windows {
        feather_hidden_windows::close(window, cx).await.log_err();
    }
}

/// Cancels every turn, ends the commands that agents left running, and saves the windows.
pub(crate) async fn stop_agents(cx: &mut AsyncApp) {
    if !cx.update(|cx| cx.has_global::<BackgroundWindows>()) {
        return;
    }
    let windows = cx.update(|cx| all_workspace_windows(cx));
    let mut stopped = Vec::new();
    for window in &windows {
        let sessions = observe(*window, cx).await;
        let ending = sessions
            .iter()
            .map(|observed| observed.id)
            .collect::<Vec<_>>();
        for observed in sessions {
            // An agent in a terminal ends with Feather and saves as it goes. Its terminal stays, so
            // that the next start shows it again.
            if observed.works()
                && let Some(view) = observed.session.view()
            {
                end_session(*window, &observed, &ending, cx).await;
                stopped.push(view.clone());
            }
        }
    }
    wait_until_idle(&stopped, cx).await;
    workspace::flush_windows_serialization(&windows, cx).await;
}

async fn wait_until_idle(chats: &[Entity<ConversationView>], cx: &mut AsyncApp) {
    let mut waited = Duration::ZERO;
    while waited < STOP_TIMEOUT
        && cx.update(|cx| {
            chats
                .iter()
                .any(|view| view.read(cx).work(cx) != ThreadWork::Idle)
        })
    {
        cx.background_executor().timer(STOP_CHECK_INTERVAL).await;
        waited += STOP_CHECK_INTERVAL;
    }
}

/// The tray asked, and the user has said there that the agents may end. Files with changes in
/// visible windows are still asked about.
async fn exit_now(cx: &mut AsyncApp) {
    let windows = cx.update(|cx| {
        cx.global_mut::<BackgroundWindows>().asks_about_running_work = false;
        windows_in_front(cx)
    });
    let may_exit = workspace::prepare_windows_to_quit(&windows, cx).await;
    cx.update(|cx| cx.global_mut::<BackgroundWindows>().asks_about_running_work = true);
    if may_exit {
        stop_agents(cx).await;
        cx.update(|cx| cx.quit());
    }
}

// The native windows.

#[cfg(not(target_os = "windows"))]
fn native_visibility() -> Option<Rc<dyn WindowVisibility>> {
    None
}

#[cfg(target_os = "windows")]
fn native_visibility() -> Option<Rc<dyn WindowVisibility>> {
    Some(Rc::new(native_windows::NativeWindows))
}

/// GPUI has no function that hides a window, and `activate_window` restores only a minimized one.
#[cfg(target_os = "windows")]
mod native_windows {
    use super::WindowVisibility;
    use anyhow::{Result, anyhow, bail};
    use gpui::{AsyncApp, Window, WindowHandle};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use util::ResultExt as _;
    use windows::Win32::{
        Foundation::{HANDLE, HWND},
        Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow},
        UI::WindowsAndMessaging::{
            GetWindowPlacement, SW_HIDE, SW_SHOW, SetPropW, SetWindowPlacement, ShowWindow,
            WINDOWPLACEMENT,
        },
    };
    use windows::core::HSTRING;
    use workspace::MultiWorkspace;

    pub(super) struct NativeWindows;

    // `ShowWindow` calls back into the window, so it runs while the app is not borrowed.
    impl WindowVisibility for NativeWindows {
        fn hide(&self, window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<()> {
            let handle = native_handle(window, cx)?;
            let was_visible = unsafe { ShowWindow(handle, SW_HIDE) }.as_bool();
            log::info!("hid a window whose agent works (it was visible: {was_visible})");
            Ok(())
        }

        fn show(&self, window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<()> {
            let handle = native_handle(window, cx)?;
            // Its monitor can have been removed while it was hidden.
            if unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTONULL) }.is_invalid() {
                move_to_a_monitor(handle).log_err();
            }
            let was_visible = unsafe { ShowWindow(handle, SW_SHOW) }.as_bool();
            log::info!("showed a hidden window again (it was visible: {was_visible})");
            Ok(())
        }
    }

    /// Windows corrects a placement that lies outside of every monitor when it is set.
    fn move_to_a_monitor(handle: HWND) -> Result<()> {
        let mut placement = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        unsafe {
            GetWindowPlacement(handle, &mut placement)?;
            SetWindowPlacement(handle, &placement)?;
        }
        Ok(())
    }

    /// The tray leaves this window out when it closes the IDE: it closes with its main window.
    pub(super) fn mark_side_window(window: &Window) -> Result<()> {
        let handle = handle_of(window)?;
        // The value only has to be something. Windows removes it with the window.
        unsafe {
            SetPropW(
                handle,
                &HSTRING::from(feather_background::SIDE_WINDOW_PROPERTY),
                Some(HANDLE(1 as *mut _)),
            )?;
        }
        Ok(())
    }

    fn native_handle(window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<HWND> {
        window.update(cx, |_, window, _| handle_of(window))?
    }

    fn handle_of(window: &Window) -> Result<HWND> {
        let handle = HasWindowHandle::window_handle(window).map(|handle| handle.as_raw());
        match handle.map_err(|error| anyhow!("the window has no native handle: {error}"))? {
            RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
            handle => bail!("unexpected native handle {handle:?}"),
        }
    }
}

#[cfg(test)]
#[path = "feather_background_windows_tests.rs"]
mod tests;
