//! Agent sessions: each works on a branch and in a worktree of its own, is reviewed there, and is
//! brought back into the checkout it came from.

mod bring_back;
mod bring_back_modal;
mod names;
mod new_session;
mod new_session_modal;
mod remove;
mod remove_modal;
mod review;
mod review_message;
mod session;
mod session_git;
mod worktree;

#[cfg(test)]
mod git_tests;
#[cfg(test)]
mod session_tests;

use gpui::App;
use settings::{AgentSessionPresetContent, RegisterSetting, Settings};
use workspace::Workspace;

pub use new_session::{new_session_button, start_session_now};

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
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        new_session_modal::register(workspace);
        review::register(workspace);
        bring_back_modal::register(workspace);
        remove_modal::register(workspace);
    })
    .detach();
}
