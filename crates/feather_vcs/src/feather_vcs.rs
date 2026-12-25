//! The Commit window: changelists, commits of chosen files and lines, and the shelf, in the files
//! that JetBrains IDEs use for them.

mod changelists;
mod changes;
mod commit_diff;
mod commit_panel;
mod feather_file_confirmation;
mod file_text;
mod git_menu;
mod messages;
mod modules;
mod name_modal;
mod patch;
mod shelf;
mod unshelve_modal;
mod update_shelf;

pub use commit_panel::CommitPanel;

use gpui::{App, actions};
use workspace::{
    Workspace,
    feather_side_windows::{pass_on, pass_on_to},
};
use zed_actions::feather_history::{KeepUndoneCommit, WriteCommitMessage};

actions!(
    feather_vcs,
    [
        /// Commits the ticked changes.
        Commit,
        /// Commits the ticked changes and pushes the branch.
        CommitAndPush,
        /// Commits the ticked changes and puts them into the commit that they fix.
        CommitAndRebase,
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
        /// Selects the row above as well.
        ExtendSelectionUp,
        /// Selects the row below as well.
        ExtendSelectionDown,
        /// Selects every row of the list.
        SelectAllRows,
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
        /// Deletes the selected changelist, shelved changes or files. Files go to the recycle bin.
        DeleteSelected,
        /// Makes the selected changelist the one that new changes go to.
        SetActiveChangelist,
        /// Moves the selected change to another changelist.
        MoveToChangelist,
        /// Brings the selected files back to the last commit.
        Rollback,
        /// Puts the ticked changes on the shelf.
        Shelve,
        /// Puts shelved changes back into the project, after asking for the changelist.
        Unshelve,
        /// Puts the ticked changes on the shelf without asking for a name.
        ShelveSilently,
        /// Puts shelved changes back into the changelist that they came from.
        UnshelveSilently,
        /// Asks Git for the changes again.
        RefreshChanges,
        /// Opens all changelists and folders.
        ExpandAll,
        /// Closes all changelists and folders.
        CollapseAll,
        /// Shows by what the changes are grouped.
        ShowViewOptions,
        /// Ticks only the selected files and moves to the message.
        CommitSelected,
        /// Tells Git to track the selected files.
        AddToGit,
        /// Moves the selected files to the recycle bin.
        DeleteFiles,
        /// Shows the commits that changed the selected file.
        ShowHistory,
        /// Writes the selected changes into a patch file.
        CreatePatch,
        /// Copies the selected changes as a patch.
        CopyAsPatch,
        /// Applies a patch file to the project.
        ApplyPatch,
        /// Applies the patch in the clipboard to the project.
        ApplyPatchFromClipboard,
        /// Puts patch files on the shelf.
        ImportPatches,
        /// Asks for the author of the next commit.
        SetAuthor,
        /// Shows the differences of the next changed file.
        CompareNextFile,
        /// Shows the differences of the changed file before this one.
        ComparePreviousFile,
        /// Opens the file at the line of the differences.
        JumpToSource,
        /// Ticks the chunk at the caret for the commit, or takes the tick away.
        ToggleChunkIncluded,
        /// Ticks the selected lines for the commit, or takes the ticks away.
        ToggleLinesIncluded,
        /// Ticks the file of the differences for the commit, or takes the tick away.
        ToggleFileIncluded,
        /// Hides or shows the lines around the differences.
        ToggleUnchangedLines,
    ]
);

/// Must run before `git_ui::init`: the Commit window handles the actions of the Git panel first.
pub fn init(cx: &mut App) {
    // Where the user sees the Commit window. The Git panel, which takes its place in some projects,
    // is always in the main window.
    pass_on_to::<CommitPanel, git::Commit>(cx);
    pass_on_to::<CommitPanel, git::Amend>(cx);
    pass_on_to::<CommitPanel, git::StashAll>(cx);
    pass_on_to::<CommitPanel, git_ui::git_panel::FocusEditor>(cx);
    pass_on_to::<CommitPanel, zed_actions::git::ViewStash>(cx);
    pass_on_to::<CommitPanel, ApplyPatch>(cx);
    pass_on_to::<CommitPanel, ApplyPatchFromClipboard>(cx);
    pass_on_to::<CommitPanel, git_ui::feather_stash::StashChanges>(cx);
    pass_on_to::<CommitPanel, WriteCommitMessage>(cx);
    pass_on_to::<CommitPanel, KeepUndoneCommit>(cx);
    pass_on::<zed_actions::feather_vcs::OnCommittedFile>(cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| commit_panel::register(workspace))
        .detach();
    update_shelf::init(cx);
    feather_file_confirmation::init(cx);
}
