//! Feather: a window that the user closed while its agents still work stays alive without being
//! visible. The crate that knows the agents decides that and hides the window; this module knows
//! which windows are hidden, so that nothing here offers one of them to the user as open.

use crate::{CloseIntent, MultiWorkspace, PathList, Workspace, feather_side_windows};
use anyhow::{Context as _, Result};
use gpui::{AnyWindowHandle, App, AsyncApp, Entity, Global, Task, WindowHandle, WindowId};
use std::path::PathBuf;

/// What the crate that knows the agents does for the windows.
#[derive(Clone, Copy)]
pub struct HiddenWindowHooks {
    /// Asks about commands and other work of the user that ends with the window. `false` keeps the
    /// window open.
    pub may_close: fn(WindowHandle<MultiWorkspace>, &mut App) -> Task<bool>,
    /// Called instead of removing a window. `true` when the window is hidden and stays alive, with
    /// its side windows.
    pub keep_alive: fn(WindowHandle<MultiWorkspace>, &mut App) -> Task<bool>,
    /// Makes a hidden window visible again. It is not among the hidden windows any more when this
    /// is called.
    pub show: fn(WindowHandle<MultiWorkspace>, &mut App),
    /// Asks before a restart ends agents that work. `false` cancels the restart.
    pub may_restart: fn(&mut App) -> Task<bool>,
    /// Ends the agents in good order, right before the process ends.
    pub before_restart: fn(&mut App) -> Task<()>,
    /// Asks before projects leave a window while their agents work. The answer holds the projects
    /// that stay loaded in the background for their agents, and `None` keeps all of them open.
    pub may_leave: fn(LeavingProjects, &mut App) -> Task<Option<Vec<Entity<Workspace>>>>,
    /// Called when no question is left. Ends the agents of `workspaces`, and everything but the
    /// agents in `going_on`.
    pub before_leaving: fn(LeavingProjects, going_on: Vec<Entity<Workspace>>, &mut App) -> Task<()>,
}

/// Projects that close while their window stays.
#[derive(Clone)]
pub struct LeavingProjects {
    pub window: WindowHandle<MultiWorkspace>,
    pub workspaces: Vec<Entity<Workspace>>,
    /// `false` when their folders are deleted next.
    pub can_go_on: bool,
}

struct HiddenWindows {
    hooks: HiddenWindowHooks,
    /// The one that was hidden last is at the end.
    windows: Vec<WindowHandle<MultiWorkspace>>,
}

impl Global for HiddenWindows {}

pub fn init(hooks: HiddenWindowHooks, cx: &mut App) {
    cx.set_global(HiddenWindows {
        hooks,
        windows: Vec::new(),
    });
    cx.on_window_closed(|cx, window_id| {
        cx.global_mut::<HiddenWindows>()
            .windows
            .retain(|window| window.window_id() != window_id);
    })
    .detach();
}

/// A side window hides with its main window.
pub fn is_hidden(window_id: WindowId, cx: &App) -> bool {
    let window_id = feather_side_windows::main_window_of(window_id, cx)
        .map_or(window_id, |main_window| main_window.window_id());
    cx.try_global::<HiddenWindows>().is_some_and(|hidden| {
        hidden
            .windows
            .iter()
            .any(|window| window.window_id() == window_id)
    })
}

/// The one that was hidden last is at the end.
pub fn hidden_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.try_global::<HiddenWindows>()
        .map(|hidden| hidden.windows.clone())
        .unwrap_or_default()
}

/// The windows that the user sees as open, of all kinds.
pub fn visible_windows(cx: &App) -> Vec<AnyWindowHandle> {
    cx.windows()
        .into_iter()
        .filter(|window| !is_hidden(window.window_id(), cx))
        .collect()
}

/// The windows with projects. Those with tabs of such a window are not among them.
pub fn visible_workspace_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    feather_side_windows::main_windows(cx)
        .into_iter()
        .filter(|window| !is_hidden(window.window_id(), cx))
        .collect()
}

pub fn mark_hidden(window: WindowHandle<MultiWorkspace>, cx: &mut App) {
    if !is_hidden(window.window_id(), cx) && cx.has_global::<HiddenWindows>() {
        cx.global_mut::<HiddenWindows>().windows.push(window);
    }
}

/// `false` when the window was not hidden.
pub fn unmark_hidden(window: WindowHandle<MultiWorkspace>, cx: &mut App) -> bool {
    if !is_hidden(window.window_id(), cx) {
        return false;
    }
    cx.global_mut::<HiddenWindows>()
        .windows
        .retain(|hidden| *hidden != window);
    true
}

/// Shows a hidden window again. Does nothing for a window that is visible. The caller activates it.
pub fn show(window: WindowHandle<MultiWorkspace>, cx: &mut App) {
    let window = feather_side_windows::main_window_of(window.window_id(), cx).unwrap_or(window);
    let Some(hook) = cx
        .try_global::<HiddenWindows>()
        .map(|hidden| hidden.hooks.show)
    else {
        return;
    };
    if unmark_hidden(window, cx) {
        hook(window, cx);
    }
}

/// Closes a window that was prepared for it: the window goes away, or hides while its agents work.
pub async fn close(window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<()> {
    let keep_alive = cx.update(|cx| {
        let hook = cx.try_global::<HiddenWindows>()?.hooks.keep_alive;
        Some(hook(window, cx))
    });
    if let Some(keep_alive) = keep_alive
        && keep_alive.await
    {
        return Ok(());
    }
    // Its side windows go first. The user can have typed in one after all questions were answered.
    if !feather_side_windows::close_side_windows(window, cx).await {
        return cx.update(|cx| return_to_session(window, cx));
    }
    window
        .update(cx, |_, window, _| window.remove_window())
        .context("removing the closed window")
}

pub(crate) async fn may_close(
    window: WindowHandle<MultiWorkspace>,
    close_intent: CloseIntent,
    cx: &mut AsyncApp,
) -> bool {
    if close_intent == CloseIntent::ReplaceWindow {
        return true;
    }
    let question = cx.update(|cx| {
        let hook = cx.try_global::<HiddenWindows>()?.hooks.may_close;
        Some(hook(window, cx))
    });
    match question {
        Some(question) => question.await,
        None => true,
    }
}

pub(crate) async fn may_leave(
    leaving: &LeavingProjects,
    cx: &mut AsyncApp,
) -> Option<Vec<Entity<Workspace>>> {
    let question = cx.update(|cx| {
        let hook = cx.try_global::<HiddenWindows>()?.hooks.may_leave;
        Some(hook(leaving.clone(), cx))
    });
    match question {
        Some(question) => question.await,
        None => Some(Vec::new()),
    }
}

pub(crate) async fn before_leaving(
    leaving: LeavingProjects,
    going_on: Vec<Entity<Workspace>>,
    cx: &mut AsyncApp,
) {
    let task = cx.update(|cx| {
        let hook = cx.try_global::<HiddenWindows>()?.hooks.before_leaving;
        Some(hook(leaving, going_on, cx))
    });
    if let Some(task) = task {
        task.await;
    }
}

pub(crate) async fn may_restart(cx: &mut AsyncApp) -> bool {
    let question = cx.update(|cx| {
        let hook = cx.try_global::<HiddenWindows>()?.hooks.may_restart;
        Some(hook(cx))
    });
    match question {
        Some(question) => question.await,
        None => true,
    }
}

pub(crate) async fn before_restart(cx: &mut AsyncApp) {
    let task = cx.update(|cx| {
        let hook = cx.try_global::<HiddenWindows>()?.hooks.before_restart;
        Some(hook(cx))
    });
    if let Some(task) = task {
        task.await;
    }
}

/// The hidden window with this local project, whatever window the user wants to open it in: the
/// same project must not be open twice, once with the live agent and once without.
pub fn window_of_project(
    paths: &[PathBuf],
    cx: &App,
) -> Option<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    if paths.is_empty() {
        return None;
    }
    let paths = PathList::new(paths);
    hidden_windows(cx).into_iter().rev().find_map(|window| {
        let workspace = window
            .read(cx)
            .ok()?
            .workspaces()
            .find(|workspace| {
                let workspace = workspace.read(cx);
                workspace.project().read(cx).is_local()
                    && PathList::new(&workspace.root_paths(cx)) == paths
            })?
            .clone();
        Some((window, workspace))
    })
}

/// A window that is visible again belongs to the session, which the next start restores.
pub fn return_to_session(window: WindowHandle<MultiWorkspace>, cx: &mut App) -> Result<()> {
    window.update(cx, |multi_workspace, window, cx| {
        for workspace in multi_workspace.workspaces() {
            // It was in no session before the window hid.
            if multi_workspace.is_in_background(workspace) {
                continue;
            }
            workspace.update(cx, |workspace, cx| workspace.return_to_session(window, cx));
        }
    })
}

/// The next start does not restore a window that the user closed before another one.
pub fn leave_session(window: WindowHandle<MultiWorkspace>, cx: &mut App) -> Result<()> {
    window.update(cx, |multi_workspace, window, cx| {
        for workspace in multi_workspace.workspaces() {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.remove_from_session(window, cx)
                })
                .detach();
        }
    })
}
