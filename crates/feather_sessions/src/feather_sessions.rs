//! Agent sessions: how they start, in the project folder or on a branch and in a worktree of their
//! own, how their changes are reviewed, and how those of a worktree are brought back into the
//! checkout they came from.

mod bring_back;
mod bring_back_modal;
mod names;
mod new_session;
mod new_session_modal;
mod outside_start;
mod presets;
mod remove;
mod remove_modal;
mod review;
mod review_message;
mod session;
mod session_changes;
mod session_git;
mod session_header;
mod worktree;

#[cfg(test)]
mod git_tests;
#[cfg(test)]
mod session_tests;

use agent_ui::SessionTabHeader;
use feather_shell::NewSessionSlot;
use gpui::App;
use settings::{AgentSessionPresetContent, RegisterSetting, Settings};
use workspace::{Workspace, feather_side_windows::pass_on};
use zed_actions::feather_sessions::{
    BringSessionBack, NewSession, NewSessionInWorktree, RemoveSession,
};

pub use new_session::{new_session_button, start_session_now};
pub use new_session_modal::open_worktree_dialog;
pub use outside_start::{OutsideSession, OutsideStart, PromptState, start_from_outside};
pub use remove_modal::open_dialog as open_remove_dialog;

#[derive(Clone, Debug, PartialEq, Eq, RegisterSetting)]
pub struct SessionSettings {
    /// Patterns for ignored files that a new session gets a copy of.
    pub copy_files: Vec<String>,
    pub presets: Vec<AgentSessionPresetContent>,
}

impl Settings for SessionSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        let agent = content.agent.as_ref();
        Self {
            copy_files: agent
                .and_then(|agent| agent.session_copy_files.clone())
                .unwrap_or_default(),
            presets: agent
                .and_then(|agent| agent.session_presets.clone())
                .unwrap_or_default(),
        }
    }
}

pub fn init(cx: &mut App) {
    cx.set_global(NewSessionSlot(new_session_button));
    cx.set_global(SessionTabHeader(session_header::session_header));
    // Feather: a side window leaves these to its main window.
    pass_on::<NewSession>(cx);
    pass_on::<NewSessionInWorktree>(cx);
    pass_on::<BringSessionBack>(cx);
    pass_on::<RemoveSession>(cx);
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        new_session::register(workspace);
        new_session_modal::register(workspace);
        review::register(workspace);
        bring_back_modal::register(workspace);
        remove_modal::register(workspace);
    })
    .detach();
}
