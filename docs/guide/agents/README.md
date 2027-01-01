---
description: Let AI agents work in your project, and keep control of what they change.
icon: robot
---

# AI agents

Feather runs coding agents in tabs of the editor area. You can use:

* the **Feather Agent**, with a model provider that you set up,
* **external agents** that speak the Agent Client Protocol (ACP),
* installed command line agents **in a terminal**, such as **Claude Code in Terminal**,
* a plain **Terminal** for any other command line tool.

Press **New Session** in the main toolbar to start one. The **Agent Sessions** tool window lists the sessions of all projects. Open it with its button, or in the main menu with **View**, **Tool Windows**, **Agent Sessions**.

* [Connect an agent](connect.md)
* [Agent sessions](sessions.md): the list, the tabs, worktrees, review and cost.
* [Closing the window while agents work](closing.md)
* [Code tools for Claude Code](code-tools.md): problems of a file, formatting and renaming for Claude Code in a terminal.

![The Agent Sessions window with a session that works, one that waits and one that is done](../.gitbook/assets/agent-sessions.png)

{% hint style="danger" %}
An agent runs on your computer with your rights. It can change files and run commands. A session with its own worktree keeps its Git changes apart, but it is not a sandbox. The agent can still reach other files and programs.
{% endhint %}
