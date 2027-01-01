---
description: Run agents in tabs, find the sessions of all projects, and review what each one changed.
---

# Agent sessions

A session is one conversation with an agent. It opens as a tab in the editor area. The list of sessions is at the left.

## Start a session

Press **New Session** in the main toolbar or at the top of the list. The session starts at once, in the project folder, with what you used last.

The arrow beside the button lists the agents and your presets. It also has **In a New Worktree…** and **Manage Agents…**.

## The list

Click **Agent Sessions** at the edge of the window, or choose **View**, **Tool Windows**, **Agent Sessions** in the main menu. The list shows the sessions of all projects, also of projects that are not open. It is grouped by project. A project shows five sessions, then **Show more…**.

The three counters at the top count the sessions that need your input, that work, and that are done and not read. Click a counter to see only those. In a narrow tool window, the counters that are 0 are left out.

Click a session to open it. Press `Ctrl+F` in the list to search titles and projects.

Right-click a session for more:

| Entry | What it does |
| --- | --- |
| **Open as Chat**, **Open in Terminal** | For a session of Claude Code that was started elsewhere: chooses how it goes on. |
| **Rename…** | Gives the session a name. |
| **Pin** | Keeps it at the top of the list. |
| **Keep Running When Closed** | [Keeps the session](closing.md#keep-an-idle-session) when you close the window, also when it is idle. |
| **Move to Group** | Puts it in a group of your own. |
| **Mark as Unread** | Counts it as not read again. |
| **Archive** | Takes it out of the list. Feather asks first when its agent still works, is paused at its [usage limit](closing.md#usage-limits), waits for a [scheduled job](closing.md#scheduled-jobs) or is [kept](closing.md#keep-an-idle-session). **View Options > Archived** shows it, and **Bring Back from Archive** restores it. |
| **Delete…** | Deletes the session. Feather asks first. A session that was started elsewhere is only hidden. |
| **Copy Session ID** | Copies the ID under which the agent knows the conversation. |

**View Options** also hides the cost or the changed lines, groups by state, and sets the number of rows for each project.

Right-click a project to start a session in it, open it, or open its folder.

### Sessions that were started elsewhere

The list also shows the past sessions of your projects that you did not start in Feather. They stand among the others, sorted by time. There is nothing to import.

| Agent | What the list shows |
| --- | --- |
| Claude Code | All its sessions in the folders of the list and in their Git worktrees, from any terminal or program. If `CLAUDE_CONFIG_DIR` is set, Feather looks there. |
| Another agent in the chat view | What the agent lists, if it can. Feather asks it only when it runs already. |

Sessions of `claude -p`, such as those of a script, are not in the list at first. Claude Code leaves them out of its own list too, and a script can make very many. To see them, turn on **View Options > Sessions of claude -p**, or set `agent.show_claude_print_sessions` to `true`. They open and continue like the others, and a project still shows only its number of rows. This works only while **Sessions of Other Programs** is on.

Click such a session to go on with it. Claude Code opens in the chat view if it is [connected](connect.md) there, and otherwise in a terminal.

**Open elsewhere** in a row means that another program has the session open right now. Feather then asks before it opens the session, because messages can get lost when two programs write to one session. A tab that comes back after a restart stays closed to such a session until you press **Continue Anyway**.

**In background** in a row means that Claude Code itself runs the session, as `claude --bg` starts it. A click opens it in a terminal with `claude attach`, without a question: you see the same running session and can answer it. Closing the tab or the window leaves it at work. Such a session has no [code tools](code-tools.md) of Feather, and the tray window does not list it. Once it has ended, a click continues its conversation as usual.

**Delete…** only takes such a session off the list. No file of the agent is deleted, and Claude Code can still resume it. The list has no command that brings it back.

To see only the sessions of Feather, turn off **View Options > Sessions of Other Programs**, or set `agent.show_outside_sessions` to `false`.

## The tab

The line at the top of the tab names the project and the branch. **Review Code** is at the right. The **…** menu has the rest.

Closing the tab does **not** end the agent. Click the session in the list to open it again. Tabs come back after a restart. When the agent of a session has ended, press **Continue**.

### Notifications

A Windows notification tells you when an agent has answered or needs you. Click it to go to the session. To get it only while the session is not in front of you, set **Notify When Agent Waiting** to **When Hidden** in the settings.

### A session of another project

It opens as a tab in this window. Its agent works in its own project, which Feather loads in the background.

* When you go to the tab, Feather asks whether you trust a project that you have not trusted yet.
* A project that is open in another window shows the session there.

## In a new worktree

A worktree is a second folder of the same Git repository. Your checkout stays as it is while the agent works.

{% stepper %}
{% step %}
### Open the dialog

Open the arrow menu of **New Session** and choose **In a New Worktree…**.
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

![The New Session dialog with the fields Task, Agent, Starts From and Branch](../.gitbook/assets/new-session-dialog.png)

## From a script

A script, or an agent that directs others, can start a session in the running Feather:

```powershell
feathercode --new-session D:\Shop --name fix-login --model opus --permission-mode plan --worktree --prompt "Find out why the login fails."
```

The session opens as a tab **behind** the current one, and in the list under its project. The project need not be open. The focus stays where you work, and Feather does not come to the front.

| Option | What it does |
| --- | --- |
| `--new-session <FOLDER>` | The folder of the project. |
| `--agent <AGENT>` | `claude`, `codex`, `gemini`, `copilot` or `opencode`, in a terminal. Without it, `claude`. |
| `--name <NAME>` | The name in Feather and in Claude Code. |
| `--model <MODEL>`, `--permission-mode <MODE>` | As the agent calls them. See [Presets](#presets). |
| `--worktree` | Works [in a new worktree](#in-a-new-worktree), without your uncommitted changes and with the copied ignored files. `--worktree=<BRANCH>` names the branch. |
| `--add-dir <FOLDER>` | One more folder that Claude Code may use. Can be given several times. |
| `--prompt <TEXT>` | The first prompt, which is **sent at once**. `--prompt -` reads it from the input, for a long text. |

`--name`, `--add-dir` and `--prompt` work with Claude Code only.

When the agent has taken the prompt, the command prints one line of JSON:

```json
{"name":"fix-login","agent":"claude","folder":"D:\\worktrees\\Shop\\fix-login\\Shop","branch":"feather/fix-login","session_id":"0b7f1c5e-3a52-4d0e-9d0a-2f6f1f8f6a11","prompt":"sent"}
```

| Exit code | Meaning |
| --- | --- |
| 0 | The agent runs and has taken the prompt. |
| 1 | Nothing was started. The message says why, for example that Feather is not running. |
| 2 | An option is wrong. |
| 3 | The session is there, and its agent was not ready after a minute. The JSON says `"prompt":"waiting"`. Look at the tab: the agent can be asking something. The prompt is sent as soon as it is ready. |

* **Trust:** Feather trusts nothing for you, and asks when you go to the tab. The agent **starts before that**: Claude Code asks by itself in a folder that it does not know, and the prompt waits for your answer. In a folder that Claude Code trusts already, it gets the prompt at once.
* **A window you closed:** when the project is in a window that is closed while its agents work, nothing is started, because you would not see it. Open the project first.
* **After a restart of Feather** the session goes on, without the folders of `--add-dir`.
* A link, such as one on a web page, cannot start a session. Only a program on your computer can.

## Presets

A preset saves an agent with its model, effort, mode and first text under a name. Press **Save as Preset…** in the dialog, or open the settings (`Ctrl+Alt+S`), go to **AI** and open **Session Presets**.

The first text of a preset goes into the input. It is not sent.

An agent in the chat view gets the choices when it is connected. A message names a choice that it does not offer. An agent in a terminal gets them as options of its program:

| Agent in a terminal | Model | Effort | Mode |
| --- | --- | --- | --- |
| Claude Code | Yes | Yes | A permission mode, such as `plan` or `acceptEdits` |
| Codex | Yes | Yes | `read-only`, `workspace-write`, `danger-full-access`, `on-request` or `never` |
| GitHub Copilot CLI | Yes | Yes | `interactive`, `plan` or `autopilot` |
| Gemini CLI | Yes | No | `default`, `auto_edit`, `yolo` or `plan` |
| OpenCode | No | No | No |

If a preset chooses something that the program cannot take, the agent does not start, and Feather says why.

## Review

**Review Code** shows what changed since the session began, with the number of added and removed lines.

In a session in the project folder, this is every change in the project since then. It includes changes of yours and of other sessions, and changes that were not committed before the start.

The arrow beside it has **All Changes of the Session**, **Only Uncommitted Changes**, **Bring Changes Back…** and **Create Pull Request…**.

To comment, select lines in the diff and press `Ctrl+Shift+X`. Then press **Send Review to Agent**. Each session has its own comments.

## Bring the changes back

This is for a session with a worktree. Choose **Bring Changes Back…**. The work must be committed. The dialog can do that with **Commit Session Work**.

| Way | Result |
| --- | --- |
| **Merge** | A merge commit that keeps the session's commits. |
| **Squash** | One new commit with all changes. |
| **Apply Without Commit** | Your files change. Nothing is committed. |

Feather checks for problems first. It does not go on, for example, when both sides changed the same lines, or when you have uncommitted changes in the same files.

## Remove the worktree

The worktree and the branch **stay** after you bring the changes back. To delete them, choose **Remove Worktree…** in the **…** menu of the tab. **Archive** offers this too.

The dialog names everything that will be lost: uncommitted changes, new and ignored files, copied files and commits. Read the list. This cannot be undone.

**Delete the branch as well** is already on when nothing is lost with the branch, or when its changes were brought back. Turn it off to keep the branch.

## Cost

Feather has no price list and calculates no cost. It shows only what was reported.

| Shown | Reported by |
| --- | --- |
| `$1.23` | The provider of the model, with its answer. This is for the **Feather Agent** with OpenRouter, with xAI and an API key, with the Vercel AI Gateway, and with services that send the cost as xAI does. |
| `~$1.23` | The agent about itself, in the chat view. It can be an estimate. |
| Nothing | Nobody reported a cost. |

* An OpenAI-compatible provider that points at OpenRouter shows no cost. Use the **OpenRouter** provider.
* A request that you stop before its end is not counted.
* Agents in a terminal show no cost. Claude Code tells it only to a status line, and Feather does not change yours.
