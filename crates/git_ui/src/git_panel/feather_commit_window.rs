//! Feather: the Commit window of `feather_vcs` takes the place of the Git panel. The panel stays
//! loaded, because push, pull and the branch views use it.

use crate::git_panel_settings::GitPanelSettings;
use gpui::{App, Context, Entity, Pixels, Window};
use project::{Project, git_store::Repository};
use settings::Settings as _;
use workspace::{Workspace, dock::DockPosition};

/// Whether the Commit window is used. It works only with repositories on this computer, so a
/// remote project keeps the Git panel.
pub fn uses_commit_window(project: &Project, cx: &App) -> bool {
    GitPanelSettings::get_global(cx).commit_window && project.is_local()
}

/// The settings of the Git panel that also hold for the Commit window.
pub struct CommitWindowSettings {
    pub dock: DockPosition,
    pub default_width: Pixels,
    pub has_button: bool,
    pub has_count_badge: bool,
    pub starts_open: bool,
}

impl CommitWindowSettings {
    pub fn get(cx: &App) -> Self {
        let settings = GitPanelSettings::get_global(cx);
        Self {
            dock: settings.dock,
            default_width: settings.default_width,
            has_button: settings.button,
            has_count_badge: settings.show_count_badge,
            starts_open: settings.starts_open,
        }
    }
}

/// "Commit and Rebase…": puts the commit that was just made into the one it is about.
pub fn rebase_into_target(
    workspace: &mut Workspace,
    repository: Entity<Repository>,
    target: String,
    commit: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    crate::feather_history::rebase_into_target(workspace, repository, target, commit, window, cx);
}

/// "Commit and Push…": the Push dialog for the repositories that were committed to.
pub fn push_in_turn(
    workspace: &mut Workspace,
    repositories: Vec<Entity<Repository>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let subjects = repositories
        .into_iter()
        .map(|repository| (repository, None))
        .collect();
    crate::feather_push::open_push_dialog(workspace, subjects, window, cx);
}
