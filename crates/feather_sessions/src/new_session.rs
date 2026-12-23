//! Starts a session at once, in the project folder, and draws the button for it.

use agent_ui::SessionConversation;
use anyhow::{Result, anyhow};
use gpui::{
    AnyElement, App, Empty, Entity, IntoElement as _, SharedString, Task, WeakEntity, Window,
};
use workspace::Workspace;

/// Starts a session with the preset of this name, or with the agent that was used last.
pub fn start_session_now(
    _workspace: Entity<Workspace>,
    _preset: Option<SharedString>,
    _window: &mut Window,
    _cx: &mut App,
) -> Task<Result<SessionConversation>> {
    Task::ready(Err(anyhow!(
        "Feather cannot start a session without the New Session dialog yet."
    )))
}

/// The button that starts a session, with a menu of the agents and the presets.
pub fn new_session_button(
    _workspace: WeakEntity<Workspace>,
    _window: &mut Window,
    _cx: &mut App,
) -> AnyElement {
    Empty.into_any_element()
}
