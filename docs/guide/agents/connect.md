---
description: Set up an agent and use it in the chat view or in a terminal.
---

# Connect an agent

## Chat view or terminal

You can use an installed agent in two ways. The menu for a new thread and **New Session** list both, for example:

| Entry | What you get |
| --- | --- |
| **Claude Code** | The chat view in the agent panel. |
| **Claude Code in Terminal** | The agent's own command line program, in a terminal. |

An entry that ends in **in Terminal** appears when Feather finds the agent's command on your `PATH`. You do not need to change a setting. Feather does not list a command that lies inside the project, nor any agent when the project is on another computer or its terminal runs WSL.

## Feather Agent

Open the settings (`Ctrl+Alt+S`), go to **AI**, open **LLM Providers** and set up your provider. Then start a new thread with **Feather Agent** in the agent panel.

## External agents

{% stepper %}
{% step %}
### Open the list of agents

In the agent panel, open the menu for a new thread and choose **Add More Agents**.
{% endstep %}

{% step %}
### Install

Find the agent in the **ACP Registry** and press **Install**.
{% endstep %}

{% step %}
### Start a thread

Choose the agent under **External Agents** in the same menu. Sign in if the agent asks you to.
{% endstep %}
{% endstepper %}

To add an agent that is not in the registry, open the settings page **External Agents**, press **Add Agent** and choose **Add Custom Agent**. Give it a name and the command that starts it.

## Agents in a terminal

Choose the entry that ends in **in Terminal**. These agents are known:

| Agent | Command | Shows its state | Continues after a restart |
| --- | --- | --- | --- |
| Claude Code | `claude` | Yes | Yes |
| Codex | `codex` | Yes, after you allow it once | Yes |
| GitHub Copilot CLI | `copilot` | No | Yes |
| Gemini CLI | `gemini` | No | No, it starts anew |
| OpenCode | `opencode` | No | No, it starts anew |

An agent that shows its state is listed in the session list as **Working**, **Waiting for You** or **Done**, and you get the same notifications as for a chat thread. To know the state, Feather adds hooks to the agent for that one start. Your own settings and hooks of the agent stay in force and are not changed.

{% hint style="info" %}
Codex asks you to review the hooks the first time. Until you allow them, Feather does not know what Codex does.
{% endhint %}

## Plain terminal

Choose **Terminal** for a shell. To start a command in each new one, set `agent.terminal_init_command`.

## Permissions

**Feather Agent.** By default it asks before it uses a tool that needs permission, such as a terminal command. Press **Allow** or **Deny**, and choose whether the answer counts only this time or always. The setting `agent.tool_permissions` changes the rules.

{% hint style="warning" %}
By default, the Feather Agent changes files **inside your project without asking**.
{% endhint %}

**External agents** decide themselves when to ask. Feather shows their questions. `agent.tool_permissions` is not their setting. Look at the modes and settings of the agent.

**Agents in a terminal** ask in the terminal, by their own rules.

## Projects that are not trusted

In a project that you have not trusted, the Feather Agent cannot use tools that are not allowed there. Do not expect the same limit for external agents or agents in a terminal.

## Memory

An external agent in the chat view that has had no work for 10 minutes is ended to free memory. Your next message starts it again with the same conversation. It stays while a command that it started still runs, or when it cannot resume a conversation. To change the time, set `agent.idle_process_minutes`. `0` keeps the process.
