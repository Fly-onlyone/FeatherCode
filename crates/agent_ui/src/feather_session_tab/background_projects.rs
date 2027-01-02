//! Projects that a window loads only for the sessions in its tabs, and lets go of again.

use super::*;
use gpui::{AsyncApp, WindowHandle};
use workspace::{OpenMode, feather_side_windows::main_windows};

/// How long a project stays loaded after its last tab closed.
pub(super) const UNLOAD_DELAY: Duration = Duration::from_secs(60);
/// The task that loads the tool windows can be taken only once, and a link to the agent needs it at
/// the start.
const PANEL_CHECK_INTERVAL: Duration = Duration::from_millis(50);
const PANEL_CHECKS: usize = 200;

type LoadingProject = Shared<Task<Result<Entity<Workspace>, SharedString>>>;

#[derive(Default)]
struct BackgroundProjects {
    /// A project that is asked for twice is loaded once: two workspaces of one project would
    /// overwrite each other's layout.
    loading: Vec<(AnyWindowHandle, SessionProject, LoadingProject)>,
    unloading: HashMap<EntityId, Task<()>>,
}

impl gpui::Global for BackgroundProjects {}

/// The other window that has this project open, or in the background.
pub(super) fn window_of_project(
    project: &SessionProject,
    window: &Window,
    cx: &App,
) -> Option<WindowHandle<MultiWorkspace>> {
    if project.folders.is_empty() {
        return None;
    }
    let has_project = |multi_workspace: &MultiWorkspace| {
        multi_workspace
            .workspace_for_paths(&project.folders, project.remote.as_ref(), cx)
            .is_some()
    };
    let is_here = window
        .root::<MultiWorkspace>()
        .flatten()
        .is_some_and(|multi_workspace| has_project(multi_workspace.read(cx)));
    if is_here {
        return None;
    }
    main_windows(cx)
        .into_iter()
        .filter(|other| other.window_id() != window.window_handle().window_id())
        // A window that is being updated cannot be read.
        .find(|other| other.read(cx).is_ok_and(has_project))
}

/// The workspace of a project in this window, with its agent panel. A project that is not open is
/// loaded in the background: its sessions work, and the user does not see it as open. It is
/// unloaded when no tab needs it any more.
pub fn load_project(
    project: SessionProject,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Entity<Workspace>>> {
    let window_handle = window.window_handle();
    let running = cx
        .default_global::<BackgroundProjects>()
        .loading
        .iter()
        .find(|(other_window, other_project, _)| {
            *other_window == window_handle && *other_project == project
        })
        .map(|(_, _, loading)| loading.clone());
    let loading = running.unwrap_or_else(|| {
        let loading = cx
            .spawn({
                let project = project.clone();
                async move |cx| {
                    let result = load_in_background(&project, window_handle, cx).await;
                    cx.update(|cx| {
                        cx.default_global::<BackgroundProjects>().loading.retain(
                            |(other_window, other_project, _)| {
                                *other_window != window_handle || *other_project != project
                            },
                        );
                    });
                    if let Ok(workspace) = &result {
                        // The window can have closed in the meantime.
                        window_handle
                            .update(cx, |_, window, cx| {
                                present(workspace, window, cx);
                                unload_when_unused(&workspace.downgrade(), window, cx);
                            })
                            .ok();
                    }
                    result.map_err(|error| SharedString::from(format!("{error:#}")))
                }
            })
            .shared();
        // It goes on when nobody waits for it, so that no project stays loaded by half.
        cx.default_global::<BackgroundProjects>().loading.push((
            window_handle,
            project,
            loading.clone(),
        ));
        loading
    });
    cx.spawn(async move |_| loading.await.map_err(|message| anyhow!(message)))
}

async fn load_in_background(
    project: &SessionProject,
    window_handle: AnyWindowHandle,
    cx: &mut AsyncApp,
) -> Result<Entity<Workspace>> {
    let (found, app_state) = window_handle.update(cx, |_, window, cx| {
        let multi_workspace = window
            .root::<MultiWorkspace>()
            .flatten()
            .context("This window cannot open a project.")?;
        let app_state = multi_workspace
            .read(cx)
            .workspace()
            .read(cx)
            .app_state()
            .clone();
        anyhow::Ok((find_here(project, window, cx)?, app_state))
    })??;
    if let Some(workspace) = found {
        return Ok(with_agent_panel(workspace, cx).await);
    }

    let mut folders = Vec::new();
    for folder in project.folders.ordered_paths() {
        if matches!(app_state.fs.metadata(folder).await, Ok(Some(_))) {
            // The workspace will have this path, and is searched for with it.
            let canonical = app_state.fs.canonicalize(folder).await;
            folders.push(canonical.unwrap_or_else(|_| folder.clone()));
        }
    }
    anyhow::ensure!(
        !folders.is_empty(),
        "The folder of this project is no longer there."
    );
    let project = SessionProject {
        folders: PathList::new(&folders),
        remote: None,
    };
    let found = window_handle.update(cx, |_, window, cx| find_here(&project, window, cx))??;
    if let Some(workspace) = found {
        return Ok(with_agent_panel(workspace, cx).await);
    }

    let opening = cx.update(|cx| {
        Workspace::new_local(
            folders,
            app_state,
            window_handle.downcast::<MultiWorkspace>(),
            None,
            None,
            OpenMode::Background,
            cx,
        )
    });
    Ok(with_agent_panel(opening.await?.workspace, cx).await)
}

/// `None` when the project is to be loaded. An error when it cannot be shown in this window.
fn find_here(
    project: &SessionProject,
    window: &Window,
    cx: &App,
) -> Result<Option<Entity<Workspace>>> {
    let multi_workspace = window
        .root::<MultiWorkspace>()
        .flatten()
        .context("This window cannot open a project.")?;
    let multi_workspace = multi_workspace.read(cx);
    // A session that began without a project has no folder. Its workspace can be in the background.
    if project.folders.is_empty() {
        let displayed = multi_workspace.workspace();
        let found = if displayed.read(cx).root_paths(cx).is_empty() {
            None
        } else {
            multi_workspace.workspace_for_paths(&project.folders, None, cx)
        };
        return Ok(Some(found.unwrap_or_else(|| displayed.clone())));
    }
    let found = multi_workspace.workspace_for_paths(&project.folders, project.remote.as_ref(), cx);
    if found.is_none() {
        anyhow::ensure!(project.remote.is_none(), REMOTE_PROJECT);
        anyhow::ensure!(
            window_of_project(project, window, cx).is_none(),
            "This project is open in another window. Open its sessions there."
        );
    }
    Ok(found)
}

async fn with_agent_panel(workspace: Entity<Workspace>, cx: &mut AsyncApp) -> Entity<Workspace> {
    for _ in 0..PANEL_CHECKS {
        let is_complete = workspace.read_with(cx, |workspace, cx| {
            workspace.panel::<AgentPanel>(cx).is_some()
                || !AgentSettings::get_global(cx).enabled(cx)
        });
        if is_complete {
            break;
        }
        cx.background_executor().timer(PANEL_CHECK_INTERVAL).await;
    }
    workspace
}

enum UnloadCheck {
    /// The project is open, has a tab again, or is gone.
    Stop,
    Wait,
    /// Ends with whether something that a session started still runs.
    WhenDone(Task<bool>),
}

/// Unloads a project of the background some time after its last tab closed, as soon as nothing of
/// it works, waits, or would be lost.
pub fn unload_when_unused(workspace: &WeakEntity<Workspace>, window: &mut Window, cx: &mut App) {
    if matches!(check_unload(workspace, window, cx), UnloadCheck::Stop) {
        return;
    }
    let workspace_id = workspace.entity_id();
    let workspace = workspace.clone();
    let unloading = window.spawn(cx, async move |cx| {
        loop {
            cx.background_executor().timer(UNLOAD_DELAY).await;
            // The check fails when the window closed.
            let Ok(check) = cx.update(|window, cx| check_unload(&workspace, window, cx)) else {
                return;
            };
            match check {
                UnloadCheck::Stop => break,
                UnloadCheck::Wait => continue,
                UnloadCheck::WhenDone(runs) => {
                    if runs.await {
                        continue;
                    }
                }
            }
            let is_done = cx.update(|window, cx| {
                match check_unload(&workspace, window, cx) {
                    UnloadCheck::Stop => true,
                    // Something began in the meantime.
                    UnloadCheck::Wait => false,
                    UnloadCheck::WhenDone(_) => {
                        unload(&workspace, window, cx);
                        true
                    }
                }
            });
            if is_done.unwrap_or(true) {
                break;
            }
        }
        cx.update(|_, cx| {
            cx.default_global::<BackgroundProjects>()
                .unloading
                .remove(&workspace_id);
        })
        .ok();
    });
    // A check that waits already begins anew.
    cx.default_global::<BackgroundProjects>()
        .unloading
        .insert(workspace_id, unloading);
}

fn check_unload(
    workspace: &WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> UnloadCheck {
    let Some((workspace, multi_workspace)) = workspace
        .upgrade()
        .zip(window.root::<MultiWorkspace>().flatten())
    else {
        return UnloadCheck::Stop;
    };
    if !multi_workspace.read(cx).is_in_background(&workspace) {
        return UnloadCheck::Stop;
    }
    let panel = workspace.read(cx).panel::<AgentPanel>(cx);
    if panel.as_ref().is_some_and(|panel| {
        panel
            .read(cx)
            .has_reachable_tabs(multi_workspace.read(cx), cx)
    }) {
        return UnloadCheck::Stop;
    }
    // Without a window, other rules decide what ends.
    if feather_hidden_windows::is_hidden(window.window_handle().window_id(), cx) {
        return UnloadCheck::Wait;
    }
    // A dialog on the screen can be about this project.
    if displayed_workspace(window, cx).is_some_and(|displayed| {
        displayed.update(cx, |displayed, cx| displayed.has_active_modal(window, cx))
    }) {
        return UnloadCheck::Wait;
    }
    let has_unsaved_files = workspace
        .read(cx)
        .project()
        .read(cx)
        .opened_buffers(cx)
        .iter()
        .any(|buffer| {
            let buffer = buffer.read(cx);
            buffer.is_dirty() || buffer.has_conflict()
        });
    if has_unsaved_files {
        return UnloadCheck::Wait;
    }
    let Some(panel) = panel else {
        return UnloadCheck::WhenDone(Task::ready(false));
    };
    if panel.read(cx).would_lose_something(cx) {
        return UnloadCheck::Wait;
    }

    let panel = panel.read(cx);
    let commands = panel
        .loaded_sessions(cx)
        .iter()
        .map(|session| session.running_commands(cx))
        .collect::<Vec<_>>();
    // An agent that does not report what it does can still work.
    let shells = panel
        .terminals_without_reports(cx)
        .iter()
        .filter_map(|terminal| {
            let terminal = terminal.read(cx).terminal().read(cx);
            (!terminal.has_exited())
                .then(|| terminal.shell_process_id())
                .flatten()
        })
        .collect::<Vec<_>>();
    UnloadCheck::WhenDone(cx.spawn(async move |cx| {
        let commands = futures::future::join_all(commands).await;
        if commands.iter().any(|commands| !commands.is_empty()) {
            return true;
        }
        if shells.is_empty() {
            return false;
        }
        cx.background_spawn(async move { feather_efficiency::any_process_has_children(&shells) })
            .await
    }))
}

fn unload(workspace: &WeakEntity<Workspace>, window: &Window, cx: &mut App) {
    if let Some((workspace, multi_workspace)) = workspace
        .upgrade()
        .zip(window.root::<MultiWorkspace>().flatten())
    {
        // The user still has to read how an agent ended.
        if let Some(panel) = workspace.read(cx).panel::<AgentPanel>(cx) {
            let sessions = panel.read(cx).loaded_sessions(cx);
            for session in sessions {
                session.keep_final_notification(&panel, cx);
            }
        }
        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.unload_background(&workspace, cx);
        });
    }
}

impl AgentPanel {
    /// Whether a session works, waits, starts, has planned a job, is kept running, or holds
    /// something that is saved nowhere.
    fn would_lose_something(&self, cx: &App) -> bool {
        self.pending_terminal_spawn.is_some()
            || self.starts_agents()
            || self.loaded_sessions(cx).iter().any(|session| {
                session.work != ThreadWork::Idle
                    || !session.jobs.is_empty()
                    || session.may_have_jobs
                    || session.kept.is_kept()
            })
            || self.conversation_views().iter().any(|view| {
                let view = view.read(cx);
                if view.is_loading() || view.has_pending_selections() || view.has_saved_input() {
                    return true;
                }
                let Some(thread_view) = view.root_thread_view() else {
                    return false;
                };
                let thread_view = thread_view.read(cx);
                let thread = thread_view.thread.read(cx);
                // The text of a draft is saved while the user types.
                if thread.is_draft_thread() {
                    return false;
                }
                let has_text = !thread_view
                    .message_editor
                    .read(cx)
                    .text(cx)
                    .trim()
                    .is_empty();
                has_text || !thread.connection().supports_load_session()
            })
    }
}
