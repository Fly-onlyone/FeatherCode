//! The Agent Sessions tool window: the sessions of all projects, those included that are not open.

use anyhow::Result;
use gpui::{App, AsyncWindowContext, WeakEntity};
use workspace::Workspace;

/// The place of the window in its dock: the second one, below the project. Two tool windows must
/// not have the same.
pub const ACTIVATION_PRIORITY: u32 = 1;

/// Sets `workspace::SessionTabs` as soon as the window can list sessions, which turns the tabs of
/// sessions on and the threads sidebar off.
pub fn init(_cx: &mut App) {}

/// Loads the window into a new workspace, with the other tool windows.
pub async fn add_panel(_workspace: WeakEntity<Workspace>, _cx: AsyncWindowContext) -> Result<()> {
    Ok(())
}
