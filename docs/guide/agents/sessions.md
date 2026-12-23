---
description: Give an agent a task on its own branch, review the changes and bring them back.
---

# Agent sessions

A session gives an agent a task, a branch and a worktree of its own. A worktree is a second folder of the same Git repository. Your checkout stays as it is while the agent works.

## Start

{% stepper %}
{% step %}
### Open the dialog

In the agent panel, open the menu for a new thread and choose **New Session…**.
{% endstep %}

{% step %}
### Describe the task

Choose the agent. An entry that ends in **in Terminal** runs the agent's own program in a terminal. See [Connect an agent](connect.md). Choose the branch in **Starts From**. Feather suggests a branch name such as `feather/fix-the-login`.
{% endstep %}

{% step %}
### Choose what to take along

**Take uncommitted changes along** is off by default. **Copy ignored files** is on by default.

Then press **Start Session**.
{% endstep %}
{% endstepper %}

{% hint style="warning" %}
**Copy ignored files** copies your `.env*` files into the session, so the agent can read them. Turn it off if they hold secrets. The setting `agent.session_copy_files` chooses the files.
{% endhint %}

By default the worktree is created next to your project, in `..\worktrees\<project>\`. The setting `git.worktree_directory` changes this. A folder of your project that is in no Git repository gets no worktree: the session works in it directly.

When the agent runs in a terminal, the task is put into its input. Press `Enter` to send it.

![The New Session dialog with the fields Task, Agent, Starts From and Branch and the switch Take uncommitted changes along](../.gitbook/assets/new-session-dialog.png)

## Review

In the menu of the agent panel, choose **Review Changes**. It shows what changed since the session began.

To comment, select lines in the diff and press `Ctrl+Shift+X`. Then press **Send Review to Agent**.

## Bring the changes back

Choose **Bring Changes Back…**. The work must be committed. The dialog can do that with **Commit Session Work**.

| Way | Result |
| --- | --- |
| **Merge** | A merge commit that keeps the session's commits. |
| **Squash** | One new commit with all changes. |
| **Apply Without Commit** | Your files change. Nothing is committed. |

Feather checks for problems first. It does not go on, for example, when both sides changed the same lines, or when you have uncommitted changes in the same files. **Create Pull Request…** is there too.

## Remove the session

The worktree and the branch **stay** after you bring the changes back. To delete them, choose **Remove Worktree…**.

The dialog names everything that will be lost: uncommitted changes, new and ignored files, copied files and commits. Read the list. This cannot be undone. The conversation moves to the history.

**Delete the branch as well** is already on when nothing is lost with the branch, or when its changes were brought back. Turn it off to keep the branch.
