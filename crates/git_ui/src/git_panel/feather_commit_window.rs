//! Feather: the Commit window of `feather_vcs` takes the place of the Git panel. The panel stays
//! loaded, because push, pull and the branch views use it.

use super::GitStatusEntry;
use crate::{git_panel_settings::GitPanelSettings, solo_diff_view::SoloDiffView};
use anyhow::Result;
use git::{
    repository::RepoPath,
    status::{DiffStat, FileStatus},
};
use gpui::{App, Context, Entity, Pixels, Task, WeakEntity, Window};
use project::{
    Project,
    git_store::{Repository, diff_buffer_list::DiffBase},
};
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

/// Opens the changes of one file since the last commit.
pub fn open_file_changes(
    repository: Entity<Repository>,
    repo_path: RepoPath,
    status: FileStatus,
    diff_stat: Option<DiffStat>,
    workspace: WeakEntity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let entry = GitStatusEntry {
        repo_path,
        status,
        staging: status.staging(),
        diff_stat,
    };
    let view =
        SoloDiffView::open_or_focus(entry, repository, DiffBase::Head, workspace, window, cx);
    cx.spawn(async move |_| view.await.map(|_| ()))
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
