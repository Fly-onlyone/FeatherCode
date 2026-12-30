//! Starts a session for a program outside of Feather, which asks for it on the command line. The user
//! can be typing somewhere else, so nothing here takes the focus.

use std::{path::PathBuf, time::Duration};

use agent_ui::{AgentPanel, SessionConversation, SessionProject, TerminalAgentState, load_project};
use anyhow::{Context as _, Result, bail, ensure};
use feather_terminal_agents::{TerminalAgent, TerminalAgentOptions};
use fs::Fs;
use git_ui_core::feather_session_worktree::wait_for_repositories;
use gpui::{App, AsyncApp, AsyncWindowContext, Entity, SharedString, WindowHandle};
use serde::Serialize;
use workspace::{
    MultiWorkspace, PathList, Workspace,
    feather_hidden_windows::visible_workspace_windows,
    feather_side_windows::{active_main_window, main_windows},
};

use crate::{
    names::{branch_for_task, branch_problem},
    session::{
        self, ConversationStart, NO_AGENT_PANEL, NewSession, ProjectInfo, SessionAgent,
        StartedSession, first_folder, start_conversation, start_session,
    },
    session_changes::remember_start,
    worktree::Cancellation,
};

const CHECK_INTERVAL: Duration = Duration::from_millis(100);
/// Feather can have started a moment ago.
const WINDOW_CHECKS: usize = 300;
const READY_CHECKS: usize = 600;

pub struct OutsideStart {
    pub folder: PathBuf,
    /// The id of an agent that runs in a terminal.
    pub agent: String,
    pub options: TerminalAgentOptions,
    /// Sent without the user.
    pub prompt: Option<String>,
    pub in_new_worktree: bool,
    /// The name of the new branch. Without one it follows the name or the prompt.
    pub branch: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptState {
    Sent,
    /// It is sent as soon as the agent takes it.
    Waiting,
}

/// What the program outside gets to know.
#[derive(Debug, Serialize)]
pub struct OutsideSession {
    pub name: Option<String>,
    pub agent: &'static str,
    pub folder: PathBuf,
    pub branch: Option<String>,
    pub session_id: Option<SharedString>,
    pub prompt: Option<PromptState>,
    /// What the user has to look at, when the agent is not at work yet.
    #[serde(skip)]
    pub problem: Option<String>,
}

/// Starts the session in a tab behind the one on the screen, and waits until its agent has taken
/// the prompt. An error means that nothing was started.
pub async fn start_from_outside(
    request: OutsideStart,
    cx: &mut AsyncApp,
) -> Result<OutsideSession> {
    let agent = TerminalAgent::by_id(&request.agent).with_context(|| {
        let ids = TerminalAgent::all()
            .iter()
            .map(|agent| agent.id)
            .collect::<Vec<_>>();
        format!(
            "There is no agent {:?}. Use one of: {}.",
            request.agent,
            ids.join(", ")
        )
    })?;
    // The agent would say it only in its terminal.
    agent.option_arguments(&request.options)?;
    ensure!(
        request.prompt.is_none() || agent.says_when_ready(),
        "{} cannot take a prompt when it starts in a terminal.",
        agent.name
    );

    let fs = cx.update(|cx| <dyn Fs>::global(cx));
    ensure!(
        fs.is_dir(&request.folder).await,
        "{} is not a folder.",
        request.folder.display()
    );
    let folder = fs.canonicalize(&request.folder).await?;
    let project = SessionProject {
        folders: PathList::new(&[folder]),
        remote: None,
    };
    let window = window_for(&project, cx).await?;
    let starting = window.update(cx, |_, window, cx| {
        window.spawn(cx, async move |cx| {
            start_in_window(request, agent, project, cx).await
        })
    })?;
    starting.await
}

async fn window_for(
    project: &SessionProject,
    cx: &mut AsyncApp,
) -> Result<WindowHandle<MultiWorkspace>> {
    for _ in 0..WINDOW_CHECKS {
        if let Some(window) = cx.update(|cx| find_window(project, cx))? {
            return Ok(window);
        }
        cx.background_executor().timer(CHECK_INTERVAL).await;
    }
    bail!("Feather has no window open.")
}

/// The window that has the project, or else the one that the user works in. A window that the user
/// closed while its agents work is not shown again for this: Windows would give it the focus.
fn find_window(project: &SessionProject, cx: &App) -> Result<Option<WindowHandle<MultiWorkspace>>> {
    let windows = main_windows(cx);
    let visible = visible_workspace_windows(cx);
    let with_project = windows.iter().copied().find(|window| {
        window.read(cx).is_ok_and(|multi_workspace| {
            multi_workspace
                .workspace_for_paths(&project.folders, None, cx)
                .is_some()
        })
    });
    if let Some(window) = with_project {
        ensure!(
            visible.contains(&window),
            "This project is in a window that was closed while its agents work. Open the project \
             in Feather and try again."
        );
        return Ok(Some(window));
    }
    ensure!(
        !visible.is_empty() || windows.is_empty(),
        "Feather has no window open, only agents that still work. Open a project and try again."
    );
    let last_used = active_main_window(cx)
        .filter(|window| visible.contains(window))
        .or_else(|| {
            cx.window_stack()?
                .into_iter()
                .filter_map(|window| window.downcast::<MultiWorkspace>())
                .find(|window| visible.contains(window))
        });
    Ok(last_used.or_else(|| visible.first().copied()))
}

async fn start_in_window(
    request: OutsideStart,
    agent: &'static TerminalAgent,
    project: SessionProject,
    cx: &mut AsyncWindowContext,
) -> Result<OutsideSession> {
    let workspace = cx
        .update(|window, cx| load_project(project, window, cx))?
        .await?;
    // Before anything of the session is there.
    panel_of(&workspace, cx)?
        .update(cx, |panel, cx| {
            panel.check_terminal_agent(agent, request.options.clone(), cx)
        })
        .await?;

    let name = request.options.name.clone();
    let has_prompt = request.prompt.is_some();
    let (session, branch) = if request.in_new_worktree {
        let (session, branch) = start_in_worktree(request, agent, &workspace, cx).await?;
        (session, Some(branch))
    } else {
        (start_in_project(request, agent, workspace, cx).await?, None)
    };

    let panel = panel_of(&session.workspace, cx)?;
    let mut report = None;
    if agent.says_when_ready() {
        match wait_for_agent(&panel, session.conversation, has_prompt, cx).await {
            Ok(reported) => report = reported,
            Err(error) => {
                drop(panel);
                return Err(session.take_back(error, cx).await);
            }
        }
    }
    let is_ready = report.is_some() || !agent.says_when_ready();
    let problem = (!is_ready).then(|| {
        if has_prompt {
            format!(
                "{} has not taken the prompt yet. Look at its tab. The prompt is sent as soon as \
                 it is ready.",
                agent.name
            )
        } else {
            format!("{} is not ready yet. Look at its tab.", agent.name)
        }
    });
    Ok(OutsideSession {
        name,
        agent: agent.id,
        folder: session.folder,
        branch,
        session_id: report.flatten(),
        prompt: has_prompt.then_some(if is_ready {
            PromptState::Sent
        } else {
            PromptState::Waiting
        }),
        problem,
    })
}

fn panel_of(
    workspace: &Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<AgentPanel>> {
    workspace
        .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
        .context(NO_AGENT_PANEL)
}

async fn start_in_project(
    request: OutsideStart,
    agent: &'static TerminalAgent,
    workspace: Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<StartedSession> {
    let conversation = cx.update(|window, cx| {
        let start = ConversationStart {
            agent: SessionAgent::AgentInTerminal(agent),
            title: request.options.name.clone().map(SharedString::from),
            options: request.options,
            text: request.prompt,
            sends_text: true,
            is_from_outside: true,
        };
        start_conversation(&workspace, start, None, window, cx)
    })??;
    let window = cx.window_handle();
    panel_of(&workspace, cx)?
        .update(cx, |panel, cx| {
            panel.wait_for_start(conversation, window, cx)
        })
        .await?;
    cx.update(|_, cx| {
        let project = workspace.read(cx).project().clone();
        remember_start(conversation, &project, cx);
        let folder = first_folder(&workspace, cx)?;
        Ok(StartedSession {
            conversation,
            workspace,
            folder,
            worktrees: None,
        })
    })?
}

async fn start_in_worktree(
    request: OutsideStart,
    agent: &'static TerminalAgent,
    workspace: &Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<(StartedSession, String)> {
    // The project can have been loaded for this.
    wait_for_repositories(workspace, cx).await;
    let project = workspace
        .update(cx, |workspace, cx| session::load_project(workspace, cx))
        .await?;
    let ProjectInfo::Repositories { sources, .. } = &project else {
        bail!(
            "A new worktree needs a Git repository with a commit, and {} has none.",
            request.folder.display()
        );
    };
    let taken = sources
        .iter()
        .flat_map(|source| source.info.branches.iter().cloned())
        .collect::<Vec<_>>();
    let title = request.options.name.clone();
    let task = request.prompt.unwrap_or_default();
    let branch = match request.branch {
        Some(branch) => {
            if let Some(problem) = branch_problem(&branch, &taken) {
                bail!(problem);
            }
            branch
        }
        None => branch_for_task(title.as_deref().unwrap_or(&task), &taken),
    };
    let new_session = NewSession {
        task,
        title,
        agent: SessionAgent::AgentInTerminal(agent),
        options: request.options,
        branch: branch.clone(),
        base: None,
        take_changes: false,
        copy_files: true,
        is_from_outside: true,
    };
    let session = cx
        .update(|window, cx| {
            start_session(
                workspace.downgrade(),
                project,
                new_session,
                Cancellation::default(),
                window,
                cx,
            )
        })?
        .await?;
    Ok((session, branch))
}

/// The id of the conversation, once the agent is ready or has taken its prompt. `None` when that
/// takes too long: it can be asking the user something first. An error when the session was closed,
/// because its agent ended with it.
async fn wait_for_agent(
    panel: &Entity<AgentPanel>,
    conversation: SessionConversation,
    has_prompt: bool,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Option<SharedString>>> {
    for _ in 0..READY_CHECKS {
        let (report, is_there) = panel.read_with(cx, |panel, _| {
            let is_there = match conversation {
                SessionConversation::Terminal(terminal_id) => panel.has_terminal(terminal_id),
                SessionConversation::Thread(_) => true,
            };
            (panel.reported_state(conversation), is_there)
        });
        if let Some((state, session_id)) = report
            && (!has_prompt || state != TerminalAgentState::Ready)
        {
            return Ok(Some(session_id));
        }
        ensure!(
            is_there && cx.update(|_, _| ()).is_ok(),
            "The session was closed before its agent was at work."
        );
        cx.background_executor().timer(CHECK_INTERVAL).await;
    }
    Ok(None)
}
