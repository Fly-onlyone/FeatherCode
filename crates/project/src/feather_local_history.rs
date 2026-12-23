//! Feather: tells Local History (the crate `feather_local_history`) what is about to change files.
//!
//! Local History sees most changes by itself. It has to be asked first when a change takes content
//! away that is nowhere else, because an event about it only comes afterwards. Without a hook, as in
//! the tests of other crates, nothing here does anything.

use crate::{Project, git_store::Repository, worktree_store::WorktreeStore};
use gpui::{App, AsyncApp, Entity, Global, SharedString, Task, WeakEntity};
use std::{path::PathBuf, rc::Rc};
use worktree::{ProjectEntryId, Worktree};

/// Something that can take content away.
pub struct RiskyAction {
    /// What the list of versions shows. A deletion has none, the files themselves are listed.
    pub label: Option<SharedString>,
    /// The files whose content is kept before the action runs.
    pub files: Vec<PathBuf>,
}

pub trait LocalHistoryHook {
    /// The action may run when the task has ended. The task always ends, also when nothing could be
    /// kept.
    fn before(
        &self,
        action: RiskyAction,
        worktree_store: &Entity<WorktreeStore>,
        cx: &mut App,
    ) -> Task<()>;
}

struct GlobalHook(Rc<dyn LocalHistoryHook>);

impl Global for GlobalHook {}

pub fn set_hook(hook: Rc<dyn LocalHistoryHook>, cx: &mut App) {
    cx.set_global(GlobalHook(hook));
}

fn hook(cx: &App) -> Option<Rc<dyn LocalHistoryHook>> {
    cx.try_global::<GlobalHook>().map(|hook| hook.0.clone())
}

/// Whether the menus offer Local History: it covers only files of this computer.
pub fn is_available(project: &Project, cx: &App) -> bool {
    project.is_local() && cx.has_global::<GlobalHook>()
}

/// Puts a label before a change that goes through open buffers, whose content is kept anyway.
pub fn put_label(label: &'static str, worktree_store: &Entity<WorktreeStore>, cx: &mut App) {
    if let Some(hook) = hook(cx) {
        let action = RiskyAction {
            label: Some(label.into()),
            files: Vec::new(),
        };
        hook.before(action, worktree_store, cx).detach();
    }
}

/// Keeps the content of files that something other than Git is about to change.
pub fn before_files_change(
    label: &'static str,
    files: Vec<PathBuf>,
    worktree_store: &Entity<WorktreeStore>,
    cx: &mut App,
) -> Task<()> {
    match hook(cx) {
        Some(hook) => {
            let action = RiskyAction {
                label: Some(label.into()),
                files,
            };
            hook.before(action, worktree_store, cx)
        }
        None => Task::ready(()),
    }
}

/// Returns `None` when there is nothing to wait for.
pub(crate) fn before_delete(
    worktree_store: &Entity<WorktreeStore>,
    worktree: &Entity<Worktree>,
    entry_id: ProjectEntryId,
    cx: &mut App,
) -> Option<Task<()>> {
    let hook = hook(cx)?;
    let files = {
        let worktree = worktree.read(cx);
        if !worktree.is_local() {
            return None;
        }
        let entry = worktree.entry_for_id(entry_id)?;
        worktree
            .traverse_from_path(true, false, false, &entry.path)
            .take_while(|file| file.path.starts_with(&entry.path))
            .map(|file| worktree.absolutize(&file.path))
            .collect()
    };
    let action = RiskyAction { label: None, files };
    Some(hook.before(action, worktree_store, cx))
}

/// Runs inside the queue of Git jobs, so that nothing else of Git comes in between.
pub(crate) async fn before_git_job(
    description: &str,
    repository: &WeakEntity<Repository>,
    cx: &mut AsyncApp,
) {
    let Some(label) = label_of_git_job(description) else {
        return;
    };
    let kept = cx.update(|cx| {
        let hook = hook(cx)?;
        let repository = repository.upgrade()?;
        let repository = repository.read(cx);
        let worktree_store = repository.git_store()?.read(cx).worktree_store.clone();
        let files = repository
            .cached_status()
            .filter(|entry| !entry.status.is_deleted())
            .map(|entry| repository.repo_path_to_abs_path(&entry.repo_path))
            .collect();
        let action = RiskyAction {
            label: Some(label.into()),
            files,
        };
        Some(hook.before(action, &worktree_store, cx))
    });
    if let Some(kept) = kept {
        kept.await;
    }
}

/// The label for the Git jobs that change files of the working tree. The words cover jobs that are
/// added later; a job that only reads must not contain them.
fn label_of_git_job(description: &str) -> Option<&'static str> {
    Some(match description {
        "checkout_files" | "discard changes" => "Before Git Discard",
        "take shelved changes out" => "Before Shelving Changes",
        "create_branch" | "change_branch" => "Before Git Checkout",
        "stash_pop" | "stash_apply" => "Before Applying a Git Stash",
        "stash_entries" | "stash_staged" => "Before Git Stash",
        "pull" => "Before Git Pull",
        "bring_session_back" => "Before Taking Over an Agent Session",
        "resolve conflicts" => "Before Resolving Conflicts",
        "feather_merge" => "Before Git Merge",
        "feather_update" => "Before Update Project",
        "feather_restore_changes" => "Before Applying a Git Stash",
        "feather_continue" => "Before Continuing a Git Operation",
        "feather_skip" => "Before Skipping a Commit",
        "feather_abort" => "Before Aborting a Git Operation",
        "restore_archive_checkpoint" => "Before Restoring a Checkpoint",
        // It works in another folder.
        "checkout_branch_in_worktree" => return None,
        _ if description.contains("cherry_pick") => "Before Git Cherry-Pick",
        _ if description.contains("revert") => "Before Git Revert",
        _ if description.contains("reset") => "Before Git Reset",
        _ if description.contains("rebase") => "Before Git Rebase",
        _ if description.contains("checkout") => "Before Git Checkout",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_git_jobs_that_change_files_have_a_label() {
        for job in [
            "reset",
            "checkout_files",
            "stash_pop",
            "cherry_pick",
            "revert_commit",
            "feather_checkout",
            "feather_cherry_pick",
            "feather_revert",
            "feather_reset",
            "feather_merge",
            "feather_rebase",
            "feather_continue",
            "feather_skip",
            "feather_abort",
            "discard changes",
            "take shelved changes out",
            "bring_session_back",
            "resolve conflicts",
        ] {
            assert!(label_of_git_job(job).is_some(), "{job}");
        }
        for job in [
            "commit",
            "fetch",
            "push",
            "diff",
            "show",
            "stage_or_unstage_entries",
            "feather_operation",
            "commit chosen changes",
            "read changes for the shelf",
            "read conflicts",
        ] {
            assert!(label_of_git_job(job).is_none(), "{job}");
        }
    }

    #[test]
    fn test_edits_of_the_history_that_move_files_have_a_label() {
        for job in [
            "feather_rebase_history",
            "feather_rebase_undo",
            "feather_checkout_stash",
        ] {
            assert!(label_of_git_job(job).is_some(), "{job}");
        }
        // These only change commits.
        for job in ["feather_undo_commit", "feather_extract_changes"] {
            assert!(label_of_git_job(job).is_none(), "{job}");
        }
    }
}
