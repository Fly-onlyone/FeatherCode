//! The Commit window: changelists, commits of chosen files and lines, and the shelf, in the files
//! that JetBrains IDEs use for them.

mod changelists;
mod changes;
mod commit_panel;
mod file_text;
mod messages;
mod name_modal;
mod patch;
mod shelf;

pub use commit_panel::CommitPanel;

use gpui::{App, actions};
use workspace::Workspace;

actions!(
    feather_vcs,
    [
        /// Commits the ticked changes.
        Commit,
        /// Commits the ticked changes and pushes the branch.
        CommitAndPush,
        /// Replaces the last commit instead of adding one, or stops doing that.
        ToggleAmend,
        /// Shows the last commit messages of the project.
        ShowMessageHistory,
        /// Shows the options of a commit, such as signing off.
        ShowCommitOptions,
        /// Shows what Git and its hooks wrote during the last commit.
        ShowCommitOutput,
        /// Moves to the commit message.
        FocusMessage,
        /// Moves to the list of changes.
        FocusChanges,
        /// Shows the changes and the commit message.
        ShowCommitTab,
        /// Shows the shelved changes.
        ShowShelfTab,
        /// Shows the stashes.
        ShowStashTab,
        /// Ticks the selected change, or takes the tick away.
        ToggleTicked,
        /// Opens the selected list or file to show what is in it.
        ExpandSelected,
        /// Closes the selected list or file.
        CollapseSelected,
        /// Opens the selected file in the editor.
        OpenSelectedFile,
        /// Shows what can be done with the selected row.
        OpenContextMenu,
        /// Creates a changelist.
        NewChangelist,
        /// Renames the selected changelist or shelved changes.
        RenameSelected,
        /// Deletes the selected changelist or shelved changes, or rolls the selected file back.
        DeleteSelected,
        /// Makes the selected changelist the one that new changes go to.
        SetActiveChangelist,
        /// Moves the selected change to another changelist.
        MoveToChangelist,
        /// Brings the selected files back to the last commit.
        Rollback,
        /// Puts the ticked changes on the shelf.
        Shelve,
        /// Puts shelved changes back into the project.
        Unshelve,
    ]
);

/// Must run before `git_ui::init`: the Commit window handles the actions of the Git panel first.
pub fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| commit_panel::register(workspace))
        .detach();
}
