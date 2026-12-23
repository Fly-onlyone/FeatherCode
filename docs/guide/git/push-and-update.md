---
description: The branch widget, Push Commits, Update Project, and the dialogs for merge, rebase and pull.
---

# Push, update and merge

## The branch widget

Click the branch name at the top of the window, or press ``Alt+` ``. Type to search branches and actions.

* **Update Project…**, **Commit…**, **Push…**, **New Branch…** and **Checkout Tag or Revision…** are at the top.
* Below are your recent, local and remote branches and your tags. A `/` in a name makes a folder. Favorites come first.
* Choose a branch to open its actions: check out, new branch, compare, show the difference to your files, rebase, merge, update, push, rename and delete.

An arrow down counts commits that wait on the remote. An arrow up counts commits that you have not pushed. Feather fetches for these numbers in the background and never asks for a password then.

## Push

Press `Ctrl+Shift+K`. **Push Commits** lists the commits of each repository. Select a commit to see its files, and a file to see what changes.

* Edit the branch name after the colon to push to another branch. **New** marks a branch that the remote does not have.
* **Push tags** also sends tags: those of the pushed commits, or all.
* **Cancel** changes nothing.

{% hint style="warning" %}
**Force Push** replaces commits on the remote. Feather names them and asks first. It pushes only while the remote branch is as you last fetched it, and never to `main` or `master`.
{% endhint %}

If the remote has new commits, a push is rejected. Feather then offers to **Merge** or **Rebase** and push again.

## Update Project

Press `Ctrl+T`. Choose **Merge** or **Rebase**. Feather remembers the choice. Every repository of the project is updated, and the tab **Update Info** lists the new commits.

Your uncommitted changes wait in a stash meanwhile and come back afterwards. If the update stops at a conflict, resolve it and press **Continue** in the Git window, or **Abort**. Your changes then come back. If they cannot, Feather says which stash holds them.

## Merge, rebase and pull

The **Git** menu has **Merge…**, **Rebase…** and **Pull…**. Each dialog asks for the branch and offers the common options of the Git command.

A project on another computer pushes at once, without the Push Commits dialog.

In a project that you have not trusted, Feather pushes, pulls and fetches nothing.
