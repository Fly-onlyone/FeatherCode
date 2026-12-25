---
description: Browse the history and work with branches from one tool window.
---

# Log and branches

Press `Alt+9` to open the **Git** window. It shows your branches and tags on the left and the commit graph beside them.

## Find commits

Type a message or a hash in the search field. You can turn on **Match Case** and **Regular Expression**. The buttons **Branch**, **Author**, **Date** and **Path** filter the list. With some filters the list has no graph lines.

The buttons at the top right refresh the log, fetch, cherry-pick the selected commits, choose what the log shows, and go to a hash, a branch or a tag (`Ctrl+G`). **View Options** has the order of the commits, **First Parent**, **No Merges**, how branches and tags are shown, the columns, and highlights for your commits, merges and the current branch. The current branch is also marked in a filtered list.

**Collapse Linear Branches** in **View Options** hides the commits between the first and the last one of a straight line. The first one says how many are hidden, for example **+12 commits**. Click that to see them. Commits with a branch or a tag stay visible. If you go to a hidden commit, its line opens.

![The Git log with branches, the commit graph and the details of one commit](../.gitbook/assets/git-log.png)

## Several repositories in one project

If a project has several repositories, the log lists the commits of all of them by their dates. The stripe at the left has one color for each repository. Point at it to see the name. The details of a commit name its repository too.

![The log of three repositories, with a color stripe for each, the branches at the left and the filters Branch, Author, Date and Paths](../.gitbook/assets/git-log-repositories.png)

* **Paths** has a list of the repositories under **Roots**. Click one to show or hide it. `Ctrl` with a click shows only that one. Feather remembers the choice for the project. A path in this filter begins with the folder of its repository, for example `backend/src/main.rs`.
* A branch filter shows every repository that has a branch with this name.
* A branch or tag that all repositories have stands once in the list of branches. Its menu has **In All Repositories** and one entry for each repository. The other branches are under the name of their repository.
* An action for all repositories goes from one to the next. If one of them refuses, Feather stops there and names the repositories where it was done and where not.
* An action on a commit always works in the repository of that commit. If you select commits of different repositories, you can copy their hashes. Everything else is gray, because it needs one repository.
* If you go to a branch or a hash that several repositories have, Feather asks which one you mean.

**Open Log in Editor** and the history of a file show one repository.

To see the history of one file, right-click in the editor and choose **View File History**. It opens as a tab of the Git window.

## Act on a commit

Right-click a commit. You can:

* check out the commit or one of its branches,
* create a branch or a tag,
* cherry-pick or revert,
* [reset](#reset-modes) the current branch to the commit (**Soft**, **Mixed**, **Keep** or **Hard**),
* push up to the commit,
* compare it with your files.

With several commits selected you can cherry-pick or revert them. With two you can compare them.

### Reset modes

**Git**, **Reset HEAD…** in the main menu has the same modes.

| Mode | Your files and changes |
| --- | --- |
| **Soft** | Your files stay as they are. The differences are staged for a commit. |
| **Mixed** | Your files stay as they are. The differences are not staged. |
| **Keep** | Files go back to the commit. Your uncommitted changes stay. |
| **Hard** | Files go back to the commit. Your uncommitted changes are lost. |

## Change commits that are not pushed

These entries work for commits of the current branch that no remote branch has. For other commits they are gray and say why.

| Entry | What it does |
| --- | --- |
| **Undo Commit…** | Takes the last commit back. Its changes stay in your files, in the changelist you name. |
| **Edit Commit Message…** (`F2`) | Changes the message, also of an older commit. |
| **Fixup…**, **Squash Into…** | Open the Commit window. [**Commit and Rebase…**](commit.md#fix-an-earlier-commit) there puts your changes into the selected commit at once. After a plain **Commit**, the next interactive rebase does it. |
| **Drop Commit** | Removes the commit and its changes. |
| **Extract Selected Changes to Separate Commit…** | Moves files that you tick into a new commit after this one. |
| **Squash Commits…** | Makes one commit of several selected ones. |
| **Interactively Rebase from Here…** | Opens a dialog for all commits from this one on. **Git**, **Interactively Rebase…** opens it for all commits that are not pushed. |

In the dialog you can move commits with the mouse or with `Alt+Up` and `Alt+Down`, and pick, reword, squash, fix up or drop them, or stop to edit one. On the right you see the message and the branch as it will be. Nothing happens before you press **Start Rebasing**.

![The dialog Rebasing Commits with one commit dropped and the branch as it will be at the right](../.gitbook/assets/interactive-rebase.png)

After each change a message offers **Undo**. It works until the branch changes again.

Right-click a changed file in the details of a commit to compare it with your file, open that version, revert or cherry-pick only this file, move this file into a commit of its own, create a patch, get the file from the commit, or see its history up to there. **Get** and **Revert** ask first.

## The Git menu of a file

Right-click a file in the project or in the editor and open **Git**. You can commit only this file, see who changed each line, compare it with a commit, a branch or a tag, and see its history, also for the selected lines.

## Act on a branch

Right-click a branch or tag to check it out, create a branch from it, compare it, merge it, rebase onto it, update, push, rename or delete it. The [branch widget](push-and-update.md#the-branch-widget) offers the same. You can also mark a branch as a favorite.

The buttons above the branches create, update, delete and compare a branch, fetch all remotes, mark a favorite, open or close all folders, and show or hide folders and tags. **Show My Branches** leaves only branches whose own commits, the ones that no other branch has, are all yours.

**New Worktree from…** checks a branch out into a second folder, so that you can work on both at the same time. Name an existing or a new branch and an empty folder.

## Safety

* A **Hard** reset lists the files whose changes would be lost and asks first.
* Deleting a branch asks first when commits would be lost. Deleting on a remote removes it for everybody who uses the remote.
* If an action would overwrite uncommitted changes, Git does not start it. Feather names the files.
* If an action stops at a conflict, a dialog lists the files. See [Conflicts](conflicts.md). Then press **Continue**, or press **Skip** or **Abort**.
* Your uncommitted changes stay when you change commits. If they are in the way, Feather puts them into a stash and brings them back.
