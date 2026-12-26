//! Feather: opens the worktrees of a new agent session behind the project that is on the screen, with
//! the trust and the `create_worktree` task hook of the worktrees that the picker creates.

use std::path::PathBuf;

use anyhow::Result;
use futures::future::join_all;
use gpui::{AsyncWindowContext, Entity, WeakEntity};
use util::ResultExt as _;
use workspace::{MultiWorkspace, OpenMode, Workspace};

use crate::worktree_service::maybe_propagate_worktree_trust;

/// Opens worktrees that exist already, without showing them. `other_paths` are folders of the
/// project that are not in a Git repository.
pub async fn open_session_worktrees(
    source: WeakEntity<Workspace>,
    worktree_paths: Vec<PathBuf>,
    other_paths: Vec<PathBuf>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<Workspace>> {
    let mut all_paths = worktree_paths;
    all_paths.extend(other_paths);
    let opening = source.update_in(cx, |workspace, window, cx| {
        Workspace::new_local(
            all_paths.clone(),
            workspace.app_state().clone(),
            window.window_handle().downcast::<MultiWorkspace>(),
            None,
            None,
            OpenMode::Background,
            cx,
        )
    })?;
    let opened = opening.await?.workspace;

    let panels = opened.update(cx, |workspace, _| workspace.take_panels_task());
    if let Some(panels) = panels {
        panels.await.log_err();
    }
    wait_for_repositories(&opened, cx).await;

    maybe_propagate_worktree_trust(&source, &opened, &all_paths, cx).await;
    opened.update_in(cx, |workspace, window, cx| {
        workspace.run_create_worktree_tasks(window, cx);
    })?;
    Ok(opened)
}

/// Until then, a project that was just loaded does not know the repositories it has.
pub async fn wait_for_repositories(workspace: &Entity<Workspace>, cx: &mut AsyncWindowContext) {
    workspace
        .update(cx, |workspace, cx| {
            workspace.project().read(cx).wait_for_initial_scan(cx)
        })
        .await;
    workspace
        .update(cx, |workspace, cx| {
            let repositories = workspace
                .project()
                .read(cx)
                .repositories(cx)
                .values()
                .cloned()
                .collect::<Vec<_>>();
            join_all(
                repositories
                    .into_iter()
                    .map(|repository| repository.update(cx, |repository, _| repository.barrier())),
            )
        })
        .await;
}
