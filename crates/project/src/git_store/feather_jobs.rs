//! Feather: says when a Git job ended that can leave conflicts behind, so that the Conflicts dialog
//! opens after what the user started here, and not after a command in a terminal.

use super::{GitStoreEvent, Repository};
use gpui::Context;

impl Repository {
    pub(super) fn report_finished_job(&self, description: &str, cx: &mut Context<Self>) {
        if !can_leave_conflicts(description) {
            return;
        }
        let repository = cx.entity();
        if let Some(git_store) = self.git_store() {
            git_store.update(cx, |_, cx| {
                cx.emit(GitStoreEvent::MayHaveConflicts(repository));
            });
        }
    }
}

/// The words cover jobs that are added later. An aborted operation has no conflicts any more.
fn can_leave_conflicts(description: &str) -> bool {
    [
        "pull",
        "merge",
        "rebase",
        "cherry_pick",
        "revert",
        "stash_pop",
        "stash_apply",
        "continue",
        "skip",
        "feather_update",
        "restore_changes",
        "unshelve",
    ]
    .into_iter()
    .any(|word| description.contains(word))
}

#[cfg(test)]
mod tests {
    use super::can_leave_conflicts;

    #[test]
    fn only_jobs_that_merge_open_the_dialog() {
        for job in [
            "pull",
            "stash_pop",
            "stash_apply",
            "feather_merge",
            "feather_rebase",
            "feather_cherry_pick",
            "feather_revert",
            "feather_continue",
            "feather_skip",
            "feather_update",
            "feather_restore_changes",
            "unshelve with conflicts",
        ] {
            assert!(can_leave_conflicts(job), "{job}");
        }
        for job in [
            "feather_abort",
            "feather_checkout",
            "commit",
            "fetch",
            "feather_prepare_update",
            "push",
            "discard changes",
            "read conflicts",
            "resolve conflicts",
        ] {
            assert!(!can_leave_conflicts(job), "{job}");
        }
    }
}
