---
description: Let AI agents work in your project, and keep control of what they change.
icon: robot
---

# AI agents

The agent panel runs coding agents inside Feather. You can use:

* the **Feather Agent**, with a model provider that you set up,
* **external agents** that speak the Agent Client Protocol (ACP),
* installed command line agents **in a terminal**, such as **Claude Code in Terminal**,
* a plain **Terminal** for any other command line tool.

To open the panel, choose **View > Agent Panel**.

* [Connect an agent](connect.md)
* [Agent sessions](sessions.md): a branch and a worktree for each task.
* [Closing the window while agents work](closing.md)

{% hint style="danger" %}
An agent runs on your computer with your rights. It can change files and run commands. A session with its own worktree keeps its Git changes apart, but it is not a sandbox. The agent can still reach other files and programs.
{% endhint %}
