//! Conflicts of a merge, a rebase and the like: the dialog that lists the files, and the window
//! that merges one of them from three versions.

mod conflicts_dialog;
mod merge_window;
mod scroll_map;
mod simple_conflicts;
#[cfg(test)]
mod test_support;
mod three_way;
mod versions;

pub use conflicts_dialog::ConflictsDialog;
pub use merge_window::{MergeWindow, may_quit};

use gpui::{App, actions};
use project::git_store::GitStoreEvent;
use workspace::Workspace;
use zed_actions::feather_merge::{MergeConflictedFile, ShowConflicts};

actions!(
    feather_merge,
    [
        /// Goes to the next change that is still open.
        NextChange,
        /// Goes to the previous change that is still open.
        PreviousChange,
        /// Takes the change at the cursor from the left side.
        AcceptLeftSide,
        /// Takes the change at the cursor from the right side.
        AcceptRightSide,
        /// Leaves the change of the left side at the cursor out.
        IgnoreLeftSide,
        /// Leaves the change of the right side at the cursor out.
        IgnoreRightSide,
        /// Takes every change that only one side made.
        ApplyNonConflicting,
        /// Takes every change that only the left side made.
        ApplyNonConflictingLeft,
        /// Takes every change that only the right side made.
        ApplyNonConflictingRight,
        /// Joins the changes of both sides where they changed different words.
        ResolveSimpleConflicts,
        /// Moves to the next of the three texts.
        FocusNextPane,
        /// Writes the result and marks the file as resolved.
        Apply,
        /// Takes the whole file from the left side.
        AcceptLeft,
        /// Takes the whole file from the right side.
        AcceptRight,
        /// Selects the file above as well.
        ExtendSelectionUp,
        /// Selects the file below as well.
        ExtendSelectionDown,
        /// Selects every file in the Conflicts dialog.
        SelectAllFiles,
        /// Lists the files whose conflicts can be resolved without a decision, and resolves them after
        /// a confirmation.
        ResolveAllSimpleConflicts,
    ]
);

pub fn init(cx: &mut App) {
    // The merge window opens a tab.
    workspace::feather_side_windows::pass_on::<MergeConflictedFile>(cx);
    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        workspace.register_action(|workspace, _: &ShowConflicts, window, cx| {
            ConflictsDialog::show(workspace, window, cx);
        });
        workspace.register_action(|workspace, action: &MergeConflictedFile, window, cx| {
            ConflictsDialog::show_file(workspace, action, window, cx);
        });
        let Some(window) = window else {
            return;
        };
        // The dialog opens by itself in the main window.
        if workspace.is_side_window() {
            return;
        }
        let git_store = workspace.project().read(cx).git_store().clone();
        cx.subscribe_in(
            &git_store,
            window,
            |workspace, _, event: &GitStoreEvent, window, cx| {
                if let GitStoreEvent::MayHaveConflicts(repository) = event {
                    ConflictsDialog::show_after_job(workspace, repository.clone(), window, cx);
                }
            },
        )
        .detach();
    })
    .detach();
}
