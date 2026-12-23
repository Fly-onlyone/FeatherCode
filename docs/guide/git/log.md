---
description: Browse the history and work with branches from one tool window.
---

# Log and branches

Press `Alt+9` to open the **Git** window. It shows your branches and tags on the left and the commit graph beside them.

![The Git window below the editor, with the branch tree, the search field, the filters and the commit graph](../.gitbook/assets/git-log.png)

## Find commits

Type a message or a hash in the search field. You can turn on **Match Case** and **Regular Expression**. The buttons **Branch**, **Author**, **Date** and **Path** filter the list. With some filters the list has no graph lines.

The buttons at the top right refresh the log, fetch, cherry-pick the selected commits, choose what the log shows, and go to a hash, a branch or a tag (`Ctrl+G`). **View Options** has the order of the commits, **First Parent**, **No Merges**, how branches and tags are shown, the columns, and highlights for your commits, merges and the current branch.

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

## Change commits that are not pushed

These entries work for commits of the current branch that no remote branch has. For other commits they are gray and say why.

| Entry | What it does |
| --- | --- |
| **Undo Commit…** | Takes the last commit back. Its changes stay in your files, in the changelist you name. |
| **Edit Commit Message…** (`F2`) | Changes the message, also of an older commit. |
| **Fixup…**, **Squash Into…** | Open the Commit window. The next interactive rebase puts that commit into the selected one. |
| **Drop Commit** | Removes the commit and its changes. |
| **Extract Selected Changes to Separate Commit…** | Moves files that you tick into a new commit after this one. |
| **Squash Commits…** | Makes one commit of several selected ones. |
| **Interactively Rebase from Here…** | Opens a dialog for all commits from this one on. |

In the dialog you can move commits with the mouse or with `Alt+Up` and `Alt+Down`, and pick, reword, squash, fix up or drop them, or stop to edit one. On the right you see the message and the branch as it will be. Nothing happens before you press **Start Rebasing**.

After each change a message offers **Undo**. It works until the branch changes again.

## Act on a branch

Right-click a branch or tag to check it out, create a branch from it, merge it, rebase onto it, pull, push, rename or delete it. You can also mark it as a favorite.

## Safety

* A **Hard** reset lists the files whose changes would be lost and asks first.
* Deleting a branch asks first. Deleting on a remote removes it for everybody who uses the remote.
* If an action would overwrite uncommitted changes, Git does not start it. Feather names the files.
* If an action stops at a conflict, you can resolve the files and press **Continue**, or press **Skip** or **Abort**.

* Your uncommitted changes stay when you change commits. If they are in the way, Feather puts them into a stash and brings them back.

In a file with a conflict, buttons let you take one side or both. There is no three-way merge window.
