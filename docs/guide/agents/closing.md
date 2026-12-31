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
* The computer must be on and awake.
* This works on Windows only.

## Scheduled jobs

Claude Code can plan work for later, for example with `/loop` or when you ask it to check something every hour. This works in the chat view and in a terminal. In the list of sessions, a clock marks an idle session with such a job. Hold the pointer over it to see the prompts and the next times.

A job runs only while its session runs and has nothing else to do. So Feather treats a waiting job like a command that keeps running:

* If an agent plans a job after you closed the window, a notification names the job and has a **Stop** button. There is no notification for a job that already waited when you closed the window. The tray application lists both. There is no time limit: Feather stays until the last job has run or you stop the session.
* After Exit, a restart of Feather or **Stop**, no job runs. When you continue the session, Claude Code brings its scheduled jobs back, but not a loop that chooses its own times. It does not make up for runs that were missed.
* When you continue in a terminal a session that went on without Feather, Feather reads its jobs from the file in which Claude Code keeps the session. If it cannot find or read that file, it learns about the jobs only when the next turn ends. If you close the window before that, the session goes on in the background. The [tray application](../tray.md) shows it as **Idle. It may have scheduled jobs.** and can stop it. **Exit** ends it. To end such sessions with the window, or to be asked each time, change **Sessions That May Have Scheduled Jobs** in Settings, or `agent.unknown_jobs_on_close` in the settings file: `keep_running`, `end` or `ask`.
* The computer must be on and awake. Feather does not keep it awake for a waiting job.

Claude Code ends a recurring job after 30 days.

## Exit

If you choose Exit while agents work, wait for a scheduled job or are kept, Feather asks:

* **Finish in Background** closes the windows and lets the agents finish. With a recurring job or your switch **Keep Running When Closed**, Feather goes on until you stop it.
* **Stop Agents and Exit** ends their turns and the commands that they started.
* **Cancel** changes nothing.

An update from the tray waits for the agents, unless you choose **Update Now**, which ends them.

Signing out of Windows or shutting down ends the agents without a question.

![The question at Exit while two agents work, with Finish in Background, Stop Agents and Exit, and Cancel](../.gitbook/assets/exit-question.png)
