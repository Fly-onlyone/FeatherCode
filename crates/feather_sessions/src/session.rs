//! Starts sessions and finds the session of a project.

use std::{
    future::Future,
    path::{Path, PathBuf},
};

use agent_ui::{
    Agent, AgentPanel, NewExternalAgentThread, SessionConversation, SessionStore, SessionTerminal,
    ThreadId, terminal_thread_metadata_store::TerminalThreadMetadataStore,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use collections::HashSet;
use feather_terminal_agents::{TerminalAgent, TerminalAgentOptions};
use fs::Fs;
use git_ui_core::{
    feather_session_records::{
        SessionRecord, SessionRepository, forget_worktree, save_session, session_at,
    },
    feather_session_worktree::open_session_worktrees,
    worktree_service::classify_worktrees,
};
use gpui::{
    App, AsyncApp, AsyncWindowContext, Entity, Global, SharedString, Task, WeakEntity, Window,
};
use notifications::status_toast::StatusToast;
use project::{git_store::Repository, project_settings::ProjectSettings};
use settings::Settings as _;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace, session_tabs_enabled};

use crate::{
    SessionSettings,
    names::{folder_for_branch, free_name, title_for_task},
    presets::{Preparation, prepare_chat},
    session_changes::remember_start,
    session_git::SessionGit,
    worktree::{
        self, Cancellation, Cancelled, CreatedWorktree, RepositoryInfo, WorktreeRequest,
        discard_worktree,
    },
};

pub const NO_AGENT_PANEL: &str =
    "The agent panel is turned off. Turn on AI features in the settings first.";

#[derive(Clone, Debug, PartialEq)]
pub enum SessionAgent {
    Agent(Agent),
    /// An agent in a terminal, which the setting of the user starts.
    Terminal,
    AgentInTerminal(&'static TerminalAgent),
}

/// A repository of the project a session is started from.
#[derive(Clone)]
pub struct Source {
    pub repository: Entity<Repository>,
    pub folder: PathBuf,
    pub info: RepositoryInfo,
}

/// What a session can be started from.
#[derive(Clone)]
pub enum ProjectInfo {
    Repositories {
        sources: Vec<Source>,
        /// Folders of the project without a repository. The session shares them.
        other_folders: Vec<PathBuf>,
    },
    /// The session works in the project folder itself, for this reason.
    WithoutWorktree(SharedString),
}

pub struct NewSession {
    pub task: String,
    /// `None` names the session after its task.
    pub title: Option<String>,
    pub agent: SessionAgent,
    /// What a preset or a command chooses for the agent.
    pub options: TerminalAgentOptions,
    pub branch: String,
    pub base: Option<String>,
    pub take_changes: bool,
    pub copy_files: bool,
    /// See `ConversationStart`.
    pub is_from_outside: bool,
}

/// A session that runs.
pub struct StartedSession {
    pub conversation: SessionConversation,
    /// The workspace of its project.
    pub workspace: Entity<Workspace>,
    pub folder: PathBuf,
    /// `None` when the session works in the project folder itself.
    pub worktrees: Option<SessionWorktrees>,
}

/// What was created for a session.
pub struct SessionWorktrees {
    sources: Vec<Source>,
    created: Vec<CreatedWorktree>,
    record: SessionRecord,
}

impl StartedSession {
    /// Leaves nothing of the session, and returns the error. Only for one whose agent has done
    /// nothing yet.
    pub async fn take_back(
        self,
        error: anyhow::Error,
        cx: &mut AsyncWindowContext,
    ) -> anyhow::Error {
        let conversation = self.conversation;
        let error = match self.worktrees {
            Some(SessionWorktrees {
                sources,
                created,
                record,
            }) => take_back(&sources, created, &record, self.workspace, error, cx).await,
            None => {
                drop(self.workspace);
                error
            }
        };
        // Its panel saves the session as long as it is there.
        AsyncApp::update(cx, |cx| {
            if let SessionConversation::Terminal(terminal_id) = conversation
                && let Some(store) = TerminalThreadMetadataStore::try_global(cx)
            {
                store.update(cx, |store, cx| store.delete(terminal_id, cx));
            }
            if let Some(store) = SessionStore::try_global(cx) {
                store.update(cx, |store, cx| store.forget(conversation, cx));
            }
        });
        error
    }
}

/// Runs an operation on a repository after the Git commands that it already waits for.
pub fn with_git<R, Operation>(
    repository: &Entity<Repository>,
    description: &'static str,
    operation: impl FnOnce(SessionGit) -> Operation + Send + 'static,
    cx: &mut App,
) -> Task<Result<R>>
where
    R: Send + 'static,
    Operation: Future<Output = Result<R>> + Send + 'static,
{
    let result = repository.update(cx, |repository, _| {
        let folder = repository.work_directory_abs_path.to_path_buf();
        repository.send_job(description, None, move |state, cx| async move {
            let git = SessionGit::for_repository(&state, folder)?;
            cx.background_executor().spawn(operation(git)).await
        })
    });
    cx.spawn(async move |_| result.await.context("The repository was closed.")?)
}

/// Looks at the repositories of the project.
pub fn load_project(workspace: &Workspace, cx: &mut App) -> Task<Result<ProjectInfo>> {
    let project = workspace.project().clone();
    let without_worktree =
        |reason: String| Task::ready(Ok(ProjectInfo::WithoutWorktree(reason.into())));
    if !project.read(cx).is_local() {
        return without_worktree(
            "This project is not on this computer, so the session works in the project folder \
             itself."
                .into(),
        );
    }
    let (repositories, other_folders) = classify_worktrees(project.read(cx), cx);
    if repositories.is_empty() {
        return without_worktree(
            "This project does not use Git, so the session works in the project folder itself."
                .into(),
        );
    }

    let patterns = SessionSettings::get_global(cx).copy_files.clone();
    // Two checkouts of one repository would get the same worktree.
    let mut common_folders = Vec::new();
    let mut tasks = Vec::new();
    for repository in repositories {
        let common_folder = repository.read(cx).common_dir_abs_path.clone();
        if common_folders.contains(&common_folder) {
            continue;
        }
        common_folders.push(common_folder);
        let folder = repository.read(cx).work_directory_abs_path.to_path_buf();
        let patterns = patterns.clone();
        let info = with_git(
            &repository,
            "inspect_for_session",
            move |git| async move { worktree::inspect(&git, &patterns).await },
            cx,
        );
        tasks.push((repository, folder, info));
    }
    cx.spawn(async move |_| {
        let mut sources = Vec::new();
        for (repository, folder, info) in tasks {
            let info = info.await?;
            if info.head.is_none() {
                return Ok(ProjectInfo::WithoutWorktree(
                    format!(
                        "The repository {} has no commit yet, so the session works in the \
                         project folder itself. Make a first commit to give sessions a worktree.",
                        folder_name(&folder)
                    )
                    .into(),
                ));
            }
            sources.push(Source {
                repository,
                folder,
                info,
            });
        }
        Ok(ProjectInfo::Repositories {
            sources,
            other_folders,
        })
    })
}

pub fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .unwrap_or(folder.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// The folders the worktrees of a branch get, with a name that is free for all repositories.
pub fn worktree_paths(sources: &[Source], branch: &str, cx: &App) -> Result<Vec<PathBuf>> {
    let setting = &ProjectSettings::get_global(cx).git.worktree_directory;
    let paths = |name: &str| {
        sources
            .iter()
            .map(|source| {
                source
                    .repository
                    .read(cx)
                    .path_for_new_linked_worktree(name, setting)
            })
            .collect::<Result<Vec<_>>>()
    };
    let name = folder_for_branch(branch);
    // A name that is not allowed is reported once, and not tried with each number.
    paths(&name)?;
    let name = free_name(&name, |name| {
        paths(name).is_ok_and(|paths| {
            paths
                .iter()
                .any(|path| path.exists() || path.parent().is_some_and(Path::exists))
        })
    });
    paths(&name)
}

/// Starts a session. After a cancellation or an error nothing of it is left. The project on the
/// screen stays there, and the session shows in a tab.
pub fn start_session(
    workspace: WeakEntity<Workspace>,
    project: ProjectInfo,
    request: NewSession,
    cancellation: Cancellation,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<StartedSession>> {
    window.spawn(cx, async move |cx| {
        let has_agent_panel = workspace.read_with(cx, |workspace, cx| {
            workspace.panel::<AgentPanel>(cx).is_some()
        })?;
        ensure!(has_agent_panel, NO_AGENT_PANEL);
        let title = request
            .title
            .clone()
            .unwrap_or_else(|| title_for_task(&request.task));
        let (sources, other_folders) = match project {
            ProjectInfo::WithoutWorktree(_) => {
                cancellation.check()?;
                let workspace = workspace.upgrade().context("The project was closed.")?;
                return cx.update(|window, cx| {
                    let folder = first_folder(&workspace, cx)?;
                    let start = conversation_start(&request, title.into());
                    let conversation = start_conversation(&workspace, start, None, window, cx)?;
                    let project = workspace.read(cx).project().clone();
                    remember_start(conversation, &project, cx);
                    anyhow::Ok(StartedSession {
                        conversation,
                        workspace,
                        folder,
                        worktrees: None,
                    })
                })?;
            }
            ProjectInfo::Repositories {
                sources,
                other_folders,
            } => (sources, other_folders),
        };

        let created = create_worktrees(&sources, &request, &cancellation, cx).await?;
        let opened = open_worktrees(&workspace, &created, other_folders, &cancellation, cx).await;
        let session_workspace = match opened {
            Ok(session_workspace) => session_workspace,
            Err(error) => return Err(discard(&sources, created, error, cx).await),
        };

        // The project was opened at the real folder, without links and short names on the way, and
        // the session is looked up there.
        let fs = AsyncApp::update(cx, |cx| <dyn Fs>::global(cx));
        let mut worktree_paths = Vec::new();
        for created in &created {
            let path = fs.canonicalize(&created.path).await;
            worktree_paths.push(path.unwrap_or_else(|_| created.path.clone()));
        }
        let mut record = SessionRecord {
            title: title.clone(),
            task: request.task.clone(),
            conversation: None,
            took_changes: request.take_changes,
            repositories: sources
                .iter()
                .zip(&created)
                .zip(worktree_paths)
                .map(|((source, created), worktree_path)| SessionRepository {
                    worktree_path,
                    source_path: source.folder.clone(),
                    branch: created.branch.clone(),
                    base_sha: created.base_sha.clone(),
                    base_branch: request.base.clone().or_else(|| source.info.branch.clone()),
                    copied_files: created.copied_files.clone(),
                    brought_back: false,
                })
                .collect(),
        };
        // Without the record the worktree would be there and nobody would know it is a session.
        let saved = AsyncApp::update(cx, |cx| save_session(&record, cx));
        saved
            .await
            .context("The session was created and could not be saved.")?;

        let folder = created
            .first()
            .map(|created| created.path.clone())
            .context("The session has no worktree.")?;
        let start = conversation_start(&request, title.into());
        let started = start_in_worktree(&session_workspace, start, folder.clone(), cx).await;
        let is_window_open = cx.update(|_, _| ()).is_ok();
        let conversation = match started {
            Ok(conversation) => conversation,
            Err(error) if request.is_from_outside || !is_window_open => {
                return Err(
                    take_back(&sources, created, &record, session_workspace, error, cx).await,
                );
            }
            Err(error) => {
                return Err(error.context("The worktree is ready, and the agent did not start."));
            }
        };
        record.conversation = Some(serde_json::to_string(&conversation)?);
        AsyncApp::update(cx, |cx| save_session(&record, cx)).await?;
        Ok(StartedSession {
            conversation,
            workspace: session_workspace,
            folder,
            worktrees: Some(SessionWorktrees {
                sources,
                created,
                record,
            }),
        })
    })
}

async fn start_in_worktree(
    workspace: &Entity<Workspace>,
    start: ConversationStart,
    folder: PathBuf,
    cx: &mut AsyncWindowContext,
) -> Result<SessionConversation> {
    let is_from_outside = start.is_from_outside;
    let conversation = cx.update(|window, cx| {
        // Without tabs only the panel of its own project shows the session.
        if !session_tabs_enabled(cx)
            && let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten()
        {
            multi_workspace.update(cx, |multi_workspace, cx| {
                multi_workspace.activate(workspace.clone(), None, window, cx);
            });
        }
        start_conversation(workspace, start, Some(folder), window, cx)
    })??;
    if is_from_outside {
        // Nobody sees the message of an agent that does not start.
        let panel = workspace
            .read_with(cx, |workspace, cx| workspace.panel::<AgentPanel>(cx))
            .context(NO_AGENT_PANEL)?;
        let window = cx.window_handle();
        panel
            .update(cx, |panel, cx| {
                panel.wait_for_start(conversation, window, cx)
            })
            .await?;
    }
    Ok(conversation)
}

/// Leaves nothing of a session whose agent did not start, and returns the error.
async fn take_back(
    sources: &[Source],
    created: Vec<CreatedWorktree>,
    record: &SessionRecord,
    workspace: Entity<Workspace>,
    error: anyhow::Error,
    cx: &mut AsyncWindowContext,
) -> anyhow::Error {
    let mut record = record.clone();
    while let Some(repository) = record.repositories.first().cloned() {
        AsyncApp::update(cx, |cx| {
            forget_worktree(&record, &repository.worktree_path, cx)
        })
        .await
        .log_err();
        record.repositories.remove(0);
    }
    // The project holds files of its folder as long as it is open.
    cx.update(|window, cx| {
        if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
            multi_workspace.update(cx, |multi_workspace, cx| {
                multi_workspace.unload_background(&workspace, cx);
            });
        }
    })
    // A closed window has let go of it already.
    .ok();
    drop(workspace);
    discard(sources, created, error, cx).await
}

pub fn first_folder(workspace: &Entity<Workspace>, cx: &App) -> Result<PathBuf> {
    workspace
        .read(cx)
        .root_paths(cx)
        .first()
        .map(|path| path.to_path_buf())
        .context("Open a folder first. An agent works in one.")
}

fn conversation_start(request: &NewSession, title: SharedString) -> ConversationStart {
    ConversationStart {
        agent: request.agent.clone(),
        options: request.options.clone(),
        title: Some(title),
        text: Some(request.task.clone()),
        sends_text: true,
        is_from_outside: request.is_from_outside,
    }
}

async fn create_worktrees(
    sources: &[Source],
    request: &NewSession,
    cancellation: &Cancellation,
    // Not the window: it can close meanwhile, and what was created is known only here.
    cx: &mut AsyncApp,
) -> Result<Vec<CreatedWorktree>> {
    let paths = cx.update(|cx| worktree_paths(sources, &request.branch, cx))?;
    let mut created = Vec::new();
    for (source, path) in sources.iter().zip(paths) {
        let worktree = WorktreeRequest {
            path,
            branch: request.branch.clone(),
            base: request.base.clone(),
            take_changes: request.take_changes,
            files_to_copy: if request.copy_files {
                source.info.files_to_copy.clone()
            } else {
                Vec::new()
            },
        };
        let cancellation = cancellation.clone();
        let result = cx
            .update(|cx| {
                with_git(
                    &source.repository,
                    "create_session_worktree",
                    move |git| async move {
                        worktree::create_worktree(&git, &worktree, &cancellation).await
                    },
                    cx,
                )
            })
            .await;
        match result {
            Ok(worktree) => created.push(worktree),
            Err(error) => return Err(discard(sources, created, error, cx).await),
        }
    }
    Ok(created)
}

async fn open_worktrees(
    workspace: &WeakEntity<Workspace>,
    created: &[CreatedWorktree],
    other_folders: Vec<PathBuf>,
    cancellation: &Cancellation,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<Workspace>> {
    // From here on the session is opened, and that cannot be taken back.
    cancellation.check()?;
    let paths = created.iter().map(|created| created.path.clone()).collect();
    open_session_worktrees(workspace.clone(), paths, other_folders, cx).await
}

/// Deletes the worktrees that were created and returns the error, with what is left if something is.
async fn discard(
    sources: &[Source],
    created: Vec<CreatedWorktree>,
    mut error: anyhow::Error,
    cx: &mut AsyncApp,
) -> anyhow::Error {
    for (source, worktree) in sources.iter().zip(created) {
        let discarded = cx.update(|cx| {
            with_git(
                &source.repository,
                "discard_session_worktree",
                move |git| async move { discard_worktree(&git, &worktree).await },
                cx,
            )
        });
        if let Err(leftover) = discarded.await {
            error = anyhow!("{error:#}\n{leftover:#}");
        }
    }
    error
}

/// How the conversation of a session starts.
pub struct ConversationStart {
    pub agent: SessionAgent,
    /// What a preset or a command chooses.
    pub options: TerminalAgentOptions,
    /// `None` lets the agent or the first message name the session.
    pub title: Option<SharedString>,
    pub text: Option<String>,
    /// Whether an agent in the chat begins with the text. A terminal gets it into its input in any
    /// case.
    pub sends_text: bool,
    /// Another program starts the session, while the user can be typing somewhere else. It opens
    /// behind the tab on the screen, and an agent in a terminal begins with the text as well.
    pub is_from_outside: bool,
}

/// Starts an agent in the project of the workspace. An empty chat with the same agent is used
/// again. No workspace of the window may be updating.
pub fn start_conversation(
    workspace: &Entity<Workspace>,
    start: ConversationStart,
    folder: Option<PathBuf>,
    window: &mut Window,
    cx: &mut App,
) -> Result<SessionConversation> {
    let panel = workspace
        .read(cx)
        .panel::<AgentPanel>(cx)
        .context(NO_AGENT_PANEL)?;
    let folder = match folder {
        Some(folder) => folder,
        None => first_folder(workspace, cx)?,
    };
    if !start.is_from_outside {
        // The panel is asked for its tab after this, when the session is in it.
        workspace.update(cx, |workspace, cx| {
            workspace.focus_panel::<AgentPanel>(window, cx);
        });
    }

    let ConversationStart {
        agent,
        options,
        title,
        text,
        sends_text,
        is_from_outside,
    } = start;
    let terminal_agent = match agent {
        SessionAgent::Agent(agent) => {
            let has_options = options != TerminalAgentOptions::default();
            return match text {
                Some(task) if sends_text && !has_options => Ok(panel.update(cx, |panel, cx| {
                    let title = title.unwrap_or_else(|| title_for_task(&task).into());
                    panel.start_session_thread(agent, title, task, window, cx)
                })),
                text => {
                    let preparation = Preparation {
                        options,
                        text,
                        sends_text,
                    };
                    start_chat(&panel, &agent, preparation, window, cx)
                }
            };
        }
        SessionAgent::Terminal => None,
        SessionAgent::AgentInTerminal(agent) => Some(agent),
    };
    panel.update(cx, |panel, cx| {
        panel.start_session_terminal(
            SessionTerminal {
                agent: terminal_agent,
                options,
                // Without a title and a text the terminal names itself, and nothing is put into it.
                title: title.unwrap_or_default(),
                task: text.unwrap_or_default(),
                sends_task: is_from_outside,
                working_directory: folder,
                focus: !is_from_outside,
            },
            window,
            cx,
        )
    })
}

/// Shows an empty chat, and prepares it as soon as its agent is connected.
fn start_chat(
    panel: &Entity<AgentPanel>,
    agent: &Agent,
    preparation: Preparation,
    window: &mut Window,
    cx: &mut App,
) -> Result<SessionConversation> {
    let action = serde_json::from_value::<NewExternalAgentThread>(
        serde_json::json!({ "agent": agent.id().0.to_string() }),
    )?;
    let has_options = preparation.options != TerminalAgentOptions::default();
    let thread_id = panel.update(cx, |panel, cx| {
        // An unused chat keeps what a preset chose for it, which nobody asked for now.
        let unused = panel.ephemeral_draft_thread_id(cx);
        if let Some(unused) = unused
            && cx.default_global::<PreparedChats>().0.remove(&unused)
        {
            panel.remove_thread_without_activating_draft(unused, window, cx);
        }
        panel.new_external_agent_thread(&action, window, cx);
        panel.active_thread_id(cx)
    });
    let thread_id = thread_id.context("The agent panel did not open a chat.")?;
    let conversation = SessionConversation::Thread(thread_id);
    if has_options {
        cx.default_global::<PreparedChats>().0.insert(thread_id);
    }
    if has_options || preparation.text.is_some() {
        let view = panel
            .read(cx)
            .conversation_view_for_id(&thread_id, cx)
            .context("The agent panel did not open a chat.")?
            .downgrade();
        prepare_chat(
            panel.downgrade(),
            conversation,
            view,
            preparation,
            window,
            cx,
        );
    }
    Ok(conversation)
}

/// The chats that began with the choices of a preset.
#[derive(Default)]
struct PreparedChats(HashSet<ThreadId>);

impl Global for PreparedChats {}

pub fn is_cancellation(error: &anyhow::Error) -> bool {
    error.downcast_ref::<Cancelled>().is_some()
}

/// A session whose worktree is open.
#[derive(Clone)]
pub struct OpenSession {
    pub record: SessionRecord,
    /// The part of the session in the repository the user looks at.
    pub part: SessionRepository,
    pub repository: Entity<Repository>,
}

/// The session of the open project, or `None` when the project is not the worktree of one.
pub fn open_session(workspace: &Workspace, cx: &App) -> Option<OpenSession> {
    let project = workspace.project().read(cx);
    let active = project.active_repository(cx);
    let others = project.repositories(cx).values().cloned();
    active.into_iter().chain(others).find_map(|repository| {
        let folder = repository.read(cx).work_directory_abs_path.clone();
        let record = session_at(&folder, cx)?;
        let part = record.repository_at(&folder)?.clone();
        Some(OpenSession {
            record,
            part,
            repository,
        })
    })
}

pub fn conversation_of(record: &SessionRecord) -> Option<SessionConversation> {
    record
        .conversation
        .as_deref()
        .and_then(|conversation| serde_json::from_str(conversation).log_err())
}

/// Shows a message in the workspace the user looks at.
pub fn show_message(
    message: impl Into<SharedString>,
    is_error: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() else {
        return;
    };
    let workspace = multi_workspace.read(cx).workspace().clone();
    let toast = message_toast(message, is_error, cx);
    workspace.update(cx, |workspace, cx| {
        workspace.toggle_status_toast(toast, cx);
    });
}

pub fn message_toast(
    message: impl Into<SharedString>,
    is_error: bool,
    cx: &mut App,
) -> Entity<StatusToast> {
    let (icon, color) = if is_error {
        (IconName::Close, Color::Error)
    } else {
        (IconName::Check, Color::Success)
    };
    StatusToast::new(message, cx, |toast, _| {
        toast
            .icon(Icon::new(icon).size(IconSize::Small).color(color))
            .auto_dismiss(!is_error)
            .dismiss_button(true)
    })
}
