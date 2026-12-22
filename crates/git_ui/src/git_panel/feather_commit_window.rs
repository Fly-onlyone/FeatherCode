//! Feather: the Commit window of `feather_vcs` takes the place of the Git panel. The panel stays
//! loaded, because push, pull and the branch views use it.

use super::{GitPanel, GitStatusEntry};
use crate::{git_panel_settings::GitPanelSettings, solo_diff_view::SoloDiffView};
use anyhow::Result;
use git::{
    repository::RepoPath,
    status::{DiffStat, FileStatus},
};
use gpui::{App, Context, Entity, Pixels, Task, TaskExt as _, WeakEntity, Window};
use project::{
    Project,
    git_store::{Repository, diff_buffer_list::DiffBase},
};
use settings::Settings as _;
use std::time::Duration;
use workspace::{Workspace, dock::DockPosition};

const PUSH_POLL_INTERVAL: Duration = Duration::from_millis(200);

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

/// Pushes one repository after the other, each with the panel's choice of a remote and its password
/// prompt. The panel runs only one such operation at a time.
pub fn push_in_turn(
    workspace: &mut Workspace,
    repositories: Vec<Entity<Repository>>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(panel) = workspace.panel::<GitPanel>(cx) else {
        workspace.show_error("The commit was made, but not pushed. Push it yourself.", cx);
        return;
    };
    cx.spawn_in(window, async move |_, cx| {
        for repository in repositories {
            while panel.read_with(cx, |panel, _| panel.pending_remote_operation.is_some()) {
                cx.background_executor().timer(PUSH_POLL_INTERVAL).await;
            }
            panel.update_in(cx, |panel, window, cx| {
                repository.update(cx, |repository, cx| {
                    repository.set_as_active_repository(cx);
                });
                panel.active_repository = Some(repository);
                panel.push(false, false, window, cx);
            })?;
        }
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}
