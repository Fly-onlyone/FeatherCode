---
description: Agents finish their work after you close the window.
---

# Closing the window while agents work

You can close the window while an agent works. This is true for agents in the chat view, and for Claude Code and Codex in a terminal when they [show their state](connect.md#agents-in-a-terminal). It is true for the sessions of other projects that you opened in the window, too. The window goes away, and the agent goes on. The first time that this happens, a notification says how many agents still work and that Feather goes on. It does not appear again.

When the agents and the commands that they started are done, and all is quiet for a minute, Feather ends them. If it was the last window, Feather exits.

{% hint style="warning" %}
The agents keep changing files while you do not see them.
{% endhint %}

![The notification that appears the first time: 2 agents are still working. Feather closes when they finish.](../.gitbook/assets/agents-still-working-notification.png)

## What ends with the window

Your terminals, runs, debug sessions and language servers end with the window. Feather asks first (**Close Anyway** or **Cancel**) if a command, run or debug session still runs. Files that are not saved are asked about as usual. Minimizing the window changes nothing.

An agent in a terminal that shows its state is the exception. It goes on, waits and ends like a chat session. Any other program in a terminal counts as a running command: Feather asks, and then it ends.

A program from the Microsoft Store that you started from a terminal, such as Notepad, stays open. Windows starts it apart from Feather.

## Get the window back

Open the project again. The window returns with the running session. You can also use the [tray application](../tray.md). It lists the sessions that run, whether their window is open or closed, and can stop them.

## When an agent needs an answer

A notification shows the window again with that session in a tab. After 30 minutes without an answer, Feather saves the session and ends the agent. A second notification tells you. Set `agent.background_answer_minutes` to change the time. `0` waits without a limit.

## Commands that keep running

An agent that is done can leave a command running, such as a development server. If it finishes after you closed the window, and the command still runs 30 seconds later, a notification names it and has a **Stop** button. There is no notification for a command that was already left when you closed the window. There is no time limit: Feather stays until the command ends or you stop it.

## Scheduled jobs

Claude Code can plan work for later, for example with `/loop` or when you ask it to check something every hour. This works in the chat view and in a terminal. In the list of sessions, a clock marks an idle session with such a job. Hold the pointer over it to see the prompts and the next times.

A job runs only while its session runs and has nothing else to do. So Feather treats a waiting job like a command that keeps running:

* If an agent plans a job after you closed the window, a notification names the job and has a **Stop** button. There is no notification for a job that already waited when you closed the window. The tray application lists both. There is no time limit: Feather stays until the last job has run or you stop the session.
* After Exit, a restart of Feather or **Stop**, no job runs. When you continue the session, Claude Code brings its scheduled jobs back, but not a loop that chooses its own times. It does not make up for runs that were missed.
* When you continue in a terminal a session that went on without Feather, Feather reads its jobs from the file in which Claude Code keeps the session. If it cannot find or read that file, it learns about the jobs only when the next turn ends. If you close the window before that, the session goes on in the background. The [tray application](../tray.md) shows it as **Idle. It may have scheduled jobs.** and can stop it. **Exit** ends it. To end such sessions with the window, or to be asked each time, change **Sessions That May Have Scheduled Jobs** in Settings, or `agent.unknown_jobs_on_close` in the settings file: `keep_running`, `end` or `ask`.
* The computer must be on and awake. Feather does not keep it awake for a waiting job.

Claude Code ends a recurring job after 30 days.

## Exit

If you choose Exit while agents work or wait for a scheduled job, Feather asks:

* **Finish in Background** closes the windows and lets the agents finish. With a recurring job, Feather goes on until you stop it.
* **Stop Agents and Exit** ends their turns and the commands that they started.
* **Cancel** changes nothing.

An update from the tray waits for the agents, unless you choose **Update Now**, which ends them.

Signing out of Windows or shutting down ends the agents without a question.

![The question at Exit while two agents work, with Finish in Background, Stop Agents and Exit, and Cancel](../.gitbook/assets/exit-question.png)
