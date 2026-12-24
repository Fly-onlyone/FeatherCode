//! The Agent Sessions tool window: the sessions of all projects, those included that are not open.

mod commands;
mod model;
mod outside_commands;
mod outside_sessions;
#[cfg(test)]
mod outside_tests;
mod session_list;
mod session_panel;
#[cfg(test)]
mod tests;

use agent_ui::{AgentPanel, RunsElsewhere};
use anyhow::Result;
use gpui::{
    App, AsyncWindowContext, Context, Entity, FocusHandle, Focusable as _, Global, WeakEntity,
    Window,
};
use workspace::{MultiWorkspace, SessionTabs, Workspace};
use zed_actions::feather_agent_sessions::ToggleFocus;

use crate::session_list::SessionList;

pub use session_panel::AgentSessionsPanel;

/// The place of the window in its dock: the second one, below the project. Two tool windows must
/// not have the same.
pub const ACTIVATION_PRIORITY: u32 = 1;

/// Where the focus was before the list took it.
#[derive(Default)]
struct FocusBeforeList(Option<FocusHandle>);

impl Global for FocusBeforeList {}

/// Sets `workspace::SessionTabs`, which turns the tabs of sessions on and the threads sidebar off.
pub fn init(cx: &mut App) {
    cx.set_global(SessionTabs {
        toggle_list,
        focus_list,
        step,
    });
    cx.set_global(RunsElsewhere(outside_sessions::runs_elsewhere));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            toggle_focus(workspace, window, cx);
        });
    })
    .detach();
    // The list shows what the loaded agents of every window do.
    cx.observe_new(
        |_: &mut AgentPanel, window: Option<&mut Window>, cx: &mut Context<AgentPanel>| {
            let handle = window.map(|window| window.window_handle());
            let panel = cx.entity();
            cx.defer(move |cx| {
                SessionList::global(cx)
                    .update(cx, |list, cx| list.observe_panel(panel, handle, cx));
            });
        },
    )
    .detach();
}

/// Loads the window into a new workspace, with the other tool windows.
pub async fn add_panel(workspace: WeakEntity<Workspace>, cx: AsyncWindowContext) -> Result<()> {
    session_panel::load(workspace, cx).await
}

fn toggle_focus(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !workspace.toggle_panel_focus::<AgentSessionsPanel>(window, cx) {
        workspace.close_panel::<AgentSessionsPanel>(window, cx);
    }
}

fn shown_workspace(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    let multi_workspace = window.root::<MultiWorkspace>().flatten()?;
    Some(multi_workspace.read(cx).workspace().clone())
}

fn toggle_list(window: &mut Window, cx: &mut App) {
    if let Some(workspace) = shown_workspace(window, cx) {
        workspace.update(cx, |workspace, cx| toggle_focus(workspace, window, cx));
    }
}

fn focus_list(window: &mut Window, cx: &mut App) {
    let Some(workspace) = shown_workspace(window, cx) else {
        return;
    };
    let Some(panel) = workspace.read(cx).panel::<AgentSessionsPanel>(cx) else {
        return;
    };
    if panel.focus_handle(cx).contains_focused(window, cx) {
        let previous = cx
            .default_global::<FocusBeforeList>()
            .0
            .take()
            .unwrap_or_else(|| workspace.read(cx).active_pane().focus_handle(cx));
        window.focus(&previous, cx);
    } else {
        cx.default_global::<FocusBeforeList>().0 = window.focused(cx);
        workspace.update(cx, |workspace, cx| {
            workspace.focus_panel::<AgentSessionsPanel>(window, cx);
        });
    }
}

fn step(forward: bool, window: &mut Window, cx: &mut App) {
    let panel = shown_workspace(window, cx)
        .and_then(|workspace| workspace.read(cx).panel::<AgentSessionsPanel>(cx));
    if let Some(panel) = panel {
        panel.update(cx, |panel, cx| panel.step(forward, window, cx));
    }
}
