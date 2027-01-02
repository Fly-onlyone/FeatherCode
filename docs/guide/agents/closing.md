---
description: Agents finish their work after you close the window.
---

# Closing the window while agents work

You can close the window while an agent works. This is true for agents in the chat view, and for Claude Code and Codex in a terminal when they [show their state](connect.md#agents-in-a-terminal). It is true for the sessions of other projects that you opened in the window, too. The window goes away, and the agent goes on. The first time that this happens, a notification says how many agents still work and that Feather goes on. It does not appear again.

When the agents and the commands that they started are done, and all is quiet for a minute, Feather ends them. A [kept session](#keep-an-idle-session) is the exception. If it was the last window, Feather exits.

{% hint style="warning" %}
The agents keep changing files while you do not see them.
{% endhint %}

![The notification that appears the first time: 2 agents are still working. Feather closes when they finish.](../.gitbook/assets/agents-still-working-notification.png)

## What ends with the window

Your terminals, runs, debug sessions and language servers end with the window. Feather asks first (**Close Anyway** or **Cancel**) if a command, run or debug session still runs. Files that are not saved are asked about as usual. Minimizing the window changes nothing.

An agent in a terminal that shows its state is the exception. It goes on, waits and ends like a chat session. Any other program in a terminal counts as a running command: Feather asks, and then it ends.

{% hint style="warning" %}
This is about closing the window. When you open another folder and answer **This Window**, Feather ends the agent that works in the project of that window, without a question. Choose **New Window** while an agent works. The next release is to repair this.
{% endhint %}

When Claude Code in such a session uses a [code tool](code-tools.md) after the window closed, Feather starts the language servers of the project again. They end 10 minutes after the last call. Until then they use memory although you see no window.

A program from the Microsoft Store that you started from a terminal, such as Notepad, stays open. Windows starts it apart from Feather.

## Get the window back

Open the project again. The window returns with the running session. You can also use the [tray application](../tray.md). It lists the sessions that run, whether their window is open or closed, and can stop them.

## When an agent needs an answer

A notification shows the window again with that session in a tab. After 30 minutes without an answer, Feather saves the session and ends the agent. A second notification tells you. Set `agent.background_answer_minutes` to change the time. `0` waits without a limit.

## Commands that keep running

An agent that is done can leave a command running, such as a development server. If it finishes after you closed the window, and the command still runs 30 seconds later, a notification names it and has a **Stop** button. There is no notification for a command that was already left when you closed the window. There is no time limit: Feather stays until the command ends or you stop it.

## Keep an idle session

A session can wait for something that Feather cannot see, such as a message from another agent. Its turn has ended, so Feather takes it for idle. To keep it, open the **…** menu at the top of its tab and turn on **Keep Running When Closed**. The same entry is in the right-click menu of the [list of sessions](sessions.md#the-list), also for several sessions and for one whose tab is closed.

The switch is saved with the session, so it stays on after a restart. It has no end time. It is there for chat sessions, and for Claude Code and Codex in a terminal. The other agents in a terminal do not tell Feather what they do, so they do not have it.

Claude Code in a terminal can also keep its own session, with the [code tools](code-tools.md). It gives a reason and a time of at most 24 hours. It can ask again in a later turn, and it cannot keep another session. This ends:

* when Claude releases the session,
* at the end of that time, also when the computer slept past it,
* when you press **Stop**,
* after `/clear` or another conversation in that terminal,
* when Claude Code ends or the terminal closes,
* when Feather restarts, because it is not saved,
* when you turn off the [code tools](code-tools.md#turn-them-off).

Your switch and Claude's request are separate. Neither changes the other.

| Where | What you see |
| --- | --- |
| [Tray application](../tray.md) | **Kept running by you**, or for example **Kept running by Claude Code until 18:40: waits for the director's message** |
| List of sessions | A coffee cup. Hold the pointer over it for the same text |
| **Exit** | **1 agent is kept running.**, with the reason |
| **Archive** and **Delete…** | The question also says that the session is kept |

If Claude keeps a session after you closed the window, a notification tells you and has a **Stop** button.

* A kept session that asks you something still ends after 30 minutes without an answer. See [When an agent needs an answer](#when-an-agent-needs-an-answer).
* An update from the tray waits for a kept session in a closed window, until you choose **Update Now**.
* The computer must be on and awake. Feather does not [keep it awake](#what-keeps-the-computer-awake) for a kept session that is idle.
* This works on Windows only.

## Scheduled jobs

Claude Code can plan work for later, for example with `/loop` or when you ask it to check something every hour. This works in the chat view and in a terminal. In the list of sessions, a clock marks an idle session with such a job. Hold the pointer over it to see the prompts and the next times.

A job runs only while its session runs and has nothing else to do. So Feather treats a waiting job like a command that keeps running:

* If an agent plans a job after you closed the window, a notification names the job and has a **Stop** button. There is no notification for a job that already waited when you closed the window. The tray application lists both. There is no time limit: Feather stays until the last job has run or you stop the session.
* After Exit, a restart of Feather or **Stop**, no job runs. When you continue the session, Claude Code brings its scheduled jobs back, but not a loop that chooses its own times. It does not make up for runs that were missed.
* When you continue in a terminal a session that went on without Feather, Feather reads its jobs from the file in which Claude Code keeps the session. If it cannot find or read that file, it learns about the jobs only when the next turn ends. If you close the window before that, the session goes on in the background. The [tray application](../tray.md) shows it as **Idle. It may have scheduled jobs.** and can stop it. **Exit** ends it. To end such sessions with the window, or to be asked each time, change **Sessions That May Have Scheduled Jobs** in Settings, or `agent.unknown_jobs_on_close` in the settings file: `keep_running`, `end` or `ask`.
* The computer must be on and awake. Feather does not [keep it awake](#what-keeps-the-computer-awake) for a waiting job, except for one that goes on after a usage limit.

Claude Code ends a recurring job after 30 days.

## Usage limits

When Claude Code in a terminal reaches the usage limit of your plan, it waits and [goes on by itself](https://code.claude.com/docs/en/interactive-mode#wait-for-a-usage-limit-to-reset) after the reset. Feather shows such a session as paused and not as done:

| Where | What you see |
| --- | --- |
| List of sessions | A clock with the time of the reset. Hold the pointer over it for the text |
| Tab of the session | A clock. Its tooltip has the time |
| [Tray application](../tray.md) | For example **Goes on when the usage limit resets, today at 23:45** |
| **Exit** | **1 agent is paused until its usage limit resets.** |

You can close the window during the pause. The pause ends:

* when Claude Code goes on, or you send a prompt,
* when you cancel the wait of Claude Code, with `Esc` or `/rate-limit-options`,
* 15 minutes after the reset, when Claude Code has given no sign. The session then counts as done.

If Feather cannot read the time of the reset, the pause counts as 5 hours. A limit that resets more than 24 hours later, or that somebody has to raise, is no pause: Claude Code does not go on by itself.

An agent can also plan its own way on: a [scheduled job](#scheduled-jobs) that runs once, after the reset. Feather recognizes it when the prompt of the job has the words "limit" and "reset", and shows its time in the same places.

Feather cannot show a pause:

* **In the chat view.** The turn of Claude Agent ends with the message about the limit, and nothing goes on by itself. Send a prompt after the reset.
* **For a session that runs outside Feather.** The list most likely shows it as idle.
* **For the other agents in a terminal.** They do not report a limit.

## What keeps the computer awake

While agents work, Feather keeps Windows from going to sleep for lack of input. This is true for chat sessions and for Claude Code and Codex in a terminal when they [show their state](connect.md#agents-in-a-terminal), also after you closed the window.

| The agent | The computer |
| --- | --- |
| Works, or its subagents do | Stays awake |
| Is done, and a command that it started still runs | Stays awake, also for a development server |
| Is paused until its usage limit resets, or goes on by its own job after the reset | Stays awake |
| Waits for your answer | Can sleep |
| Is idle, or kept running | Can sleep |
| Waits for any other scheduled job | Can sleep |

The display can still turn off. When you put the computer to sleep yourself, it sleeps. After the last of the work, it stays awake for one more minute.

To turn this off, switch off **Prevent Idle Sleep** in Settings, or set `agent.prevent_idle_sleep` to `false`.

## Exit

If you choose Exit while agents work, wait for a scheduled job or are kept, Feather asks:

* **Finish in Background** closes the windows and lets the agents finish. With a recurring job or your switch **Keep Running When Closed**, Feather goes on until you stop it.
* **Stop Agents and Exit** ends their turns and the commands that they started.
* **Cancel** changes nothing.

An update from the tray waits for the agents, unless you choose **Update Now**, which ends them.

Signing out of Windows or shutting down ends the agents without a question.

![The question at Exit while two agents work, with Finish in Background, Stop Agents and Exit, and Cancel](../.gitbook/assets/exit-question.png)
