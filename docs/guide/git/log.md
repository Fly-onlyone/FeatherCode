---
description: Browse the history and work with branches from one tool window.
---

# Log and branches

Press `Alt+9` to open the **Git** window. It shows your branches and tags on the left and the commit graph beside them.

![The Git window below the editor, with the branch tree, the search field, the filters and the commit graph](../.gitbook/assets/git-log.png)

## Find commits

Type a message or a hash in the search field. You can turn on **Match Case** and **Regular Expression**. The buttons **Branch**, **Author**, **Date** and **Path** filter the list. With some filters the list has no graph lines.

To see the history of one file, right-click in the editor and choose **View File History**. It opens as a tab of the Git window.

## Act on a commit

Right-click a commit. You can:

* check out the commit or one of its branches,
* create a branch or a tag,
* cherry-pick or revert,
* reset the current branch to the commit (**Soft**, **Mixed**, **Keep** or **Hard**),
* push up to the commit,
* compare it with your files.

With several commits selected you can cherry-pick or revert them. With two you can compare them.

Right-click a changed file in the details of a commit to compare it with your file, open that version, revert or cherry-pick only this file, create a patch, get the file from the commit, or see its history up to there. **Get** and **Revert** ask first.

## The Git menu of a file

Right-click a file in the project or in the editor and open **Git**. You can commit only this file, see who changed each line, compare it with a commit, a branch or a tag, and see its history, also for the selected lines.

## Act on a branch

Right-click a branch or tag to check it out, create a branch from it, compare it, merge it, rebase onto it, update, push, rename or delete it. The [branch widget](push-and-update.md#the-branch-widget) offers the same. You can also mark a branch as a favorite.

The buttons above the branches create, update, delete and compare a branch, fetch all remotes, mark a favorite, open or close all folders, and show or hide folders and tags.

## Safety

* A **Hard** reset lists the files whose changes would be lost and asks first.
* Deleting a branch asks first when commits would be lost. Deleting on a remote removes it for everybody who uses the remote.
* If an action would overwrite uncommitted changes, Git does not start it. Feather names the files.
* If an action stops at a conflict, a dialog lists the files. See [Conflicts](conflicts.md). Then press **Continue**, or press **Skip** or **Abort**.

The log has no interactive rebase.
