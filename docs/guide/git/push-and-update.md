---
description: The branch widget, Push Commits, Update Project, and the dialogs for merge, rebase and pull.
---

# Push, update and merge

## The branch widget

Click the branch name at the top of the window, or press ``Alt+` ``. Type to search branches and actions.

* **Update Project…**, **Commit…**, **Push…**, **New Branch…**, **New Worktree…** and **Checkout Tag or Revision…** are at the top.
* Below are your recent, local and remote branches and your tags. A `/` in a name makes a folder. Favorites come first.
* Choose a branch to open its actions: check out, new branch, compare, show the difference to your files, rebase, merge, update, push, rename and delete. **Tracked Branch** has the actions for the remote branch that it follows.

An arrow down counts commits that wait on the remote. An arrow up counts commits that you have not pushed. Feather fetches for these numbers in the background and never asks for a password then.

![The branch widget with its actions and the local and remote branches](../.gitbook/assets/branch-popup.png)

## Push

Press `Ctrl+Shift+K`. **Push Commits** lists the commits of each repository. Select a commit to see its files, and a file to see what changes.

* Edit the branch name after the colon to push to another branch. **New** marks a branch that the remote does not have.
* **Push tags** also sends tags: those of the pushed commits, or all.
* **Cancel** changes nothing.

{% hint style="warning" %}
**Force Push** replaces commits on the remote. Feather names them and asks first. It pushes only while the remote branch is as you last fetched it, and never to a protected branch. Those are `main` and `master`; to change them, open **Settings**, **Version Control**, **Protected Branches**. `*` stands for any text, as in `release/*`.
{% endhint %}

If the remote has new commits, a push is rejected. Feather then offers to **Merge** or **Rebase** and push again.

![The dialog Push Commits with three commits, their files and the difference of one file](../.gitbook/assets/push-commits.png)

## Update Project

Press `Ctrl+T`. Choose **Merge** or **Rebase**, and whether your uncommitted changes wait in a **Stash** or on the **Shelf** of the Commit window. Feather remembers the choice. With **Do not ask again**, `Ctrl+T` updates at once. **Git**, **Update Project Options…** brings the questions back. Every repository of the project is updated, and a tab **Update Info**, with the time in its title, lists the new commits.

Your uncommitted changes come back afterwards. If the update stops at a conflict, resolve it and press **Continue** in the Git window, or **Abort**. Your changes then come back. If they cannot, Feather says which stash or which entry of the shelf holds them.

* From the shelf, each file goes back to its changelist, and what was staged is staged again. The shelf cannot hold a file that is staged only in part. Use the stash then.
* A shelved image, or another file that no patch can hold, comes back only when the update has not changed it. Otherwise it stays on the shelf, and Feather says so.
* If you close Feather while an update waits, **Continue** and **Abort** still bring the changes back from the stash. For changes on the shelf, Feather names the list.
* If the update would write over a file that Git does not track, also one that it ignores, Feather names the file and changes nothing.

![The dialog Update Project with Merge or Rebase and Stash or Shelve](../.gitbook/assets/update-project.png)

## Merge, rebase and pull

The **Git** menu has **Merge…**, **Rebase…** and **Pull…**. Each dialog asks for the branch and offers the common options of the Git command.

## Remotes

**Git**, **Manage Remotes…** lists the remotes of your repositories. `Alt+Insert` adds one, `Enter` changes the name or the address, and `Delete` removes it after a question. Nothing changes on the server. A password in an address is not shown.

## Limits

In a project that you have not trusted, Feather pushes, pulls and fetches nothing, and changes no remote.
