//! Feather: opens the worktrees of a new agent session the way the worktree picker opens its own, so
//! that trust and the `create_worktree` task hook work the same.

use std::path::PathBuf;

use anyhow::Result;
use gpui::{AsyncWindowContext, Entity, WeakEntity};
use workspace::{MultiWorkspace, Workspace};

use crate::worktree_service::{WorktreeOperation, open_worktree_workspace};

/// Opens worktrees that exist already, beside the current project. `other_paths` are folders of
/// the project that are not in a Git repository.
pub async fn open_session_worktrees(
    source: WeakEntity<Workspace>,
    worktree_paths: Vec<PathBuf>,
    other_paths: Vec<PathBuf>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<Workspace>> {
    let (previous_state, window_handle) = source.update_in(cx, |workspace, window, cx| {
        (
            workspace.capture_state_for_worktree_switch(window, None, cx),
            window.window_handle().downcast::<MultiWorkspace>(),
        )
    })?;
    let mut all_paths = worktree_paths;
    all_paths.extend(other_paths.iter().cloned());
    let has_other_paths = !other_paths.is_empty();

    open_worktree_workspace(
        all_paths,
        Vec::new(),
        other_paths,
        has_other_paths,
        previous_state,
        source,
        window_handle,
        None,
        WorktreeOperation::Create,
        // The caller shows the workspace once the agent runs in it. A clean checkout suits a
        // session better than the tabs of the project it came from.
        false,
        cx,
    )
    .await
}
