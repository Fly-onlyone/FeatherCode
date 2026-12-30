---
description: "What Feather sends over the network, and when: updates, languages, agents and crash reports."
---

# Privacy

Feather has no account. It collects no usage data. Your code stays on your computer unless you use a feature that sends it, such as an AI agent, Git push or the HTTP client.

## What connects by itself

| What | When | Goes to |
| --- | --- | --- |
| Update check | About once an hour while Feather runs | GitHub releases of Feather |
| Update check of the tray icon | After it starts, then every few hours. With automatic updates off, only when you open its window | GitHub releases of Feather |
| Git fetch | In a trusted project, every 20 minutes and when you open the branch widget. It never asks for a password. To stop it, set `"git": {"auto_fetch": {"enabled": false}}` | The remotes of your repository |
| Language support | When you open the first file of a new language, and about once a day to update it | Feather's releases on GitHub |
| Language servers and Node.js | When a language needs them | Their publishers, such as GitHub, npm and `nodejs.org` |
| List of agents | When Feather has no copy of it, and when you use an agent from the list | `cdn.agentclientprotocol.com` |
| Author pictures | When a view shows commit authors | The host of your repository, such as GitHub. The request can hold the author's email address. |

These servers see your IP address, as with any download.

To stop the update checks, set `"auto_update": false`. Language support and language servers run only in projects you trust.

## AI agents

An agent sends your prompts, and the files and output it reads, to its model provider. That is the provider you set up, or the one the agent signs in to itself, also when it runs in a terminal. That provider's terms apply. No provider is set up at the start. Inline code predictions are off by default.

With the [code tools](../agents/code-tools.md), Claude Code in a terminal can read from Feather the problems, symbols and run configurations of a trusted project. What it reads goes to its model provider, like the files it reads. The tools themselves open no network port.

The list of agent sessions also shows the sessions that Claude Code keeps on this computer. For that, Feather reads the beginning and the end of its session files while the list is open, and takes the title, the folder, the branch and the times. Nothing of it is sent. The title is saved only when you open such a session in Feather. To stop this, set `"agent": {"show_outside_sessions": false}`.

For a session with [scheduled jobs](../agents/closing.md#scheduled-jobs), Feather saves the times and the beginning of the prompts on your computer, to show what the session waits for.

To turn off all AI features, set `"disable_ai": true`.

## What you start yourself

Databases, the HTTP client, Git, tasks and the terminal connect to what you tell them to. Nothing connects to a database by itself, and no request file sends from a project you do not trust.

A [background image](../the-window/background-image.md) from the web is loaded only when you name one in your own settings. The settings of a project cannot name one.

## Crash reports

Crash reports are **off** until you turn them on. Use **Send crash reports** on the welcome page, or **Send Crash Reports** in Settings.

When they are on, the next start after a crash sends a report to Sentry, which stores it in the United States. The report holds:

* what the program was doing, and the error message,
* the Feather version and your Windows version,
* your graphics card,
* a random installation number.

Feather hides your user folder name in the report. The report can still hold small pieces of memory, such as text from an open file.

## What stays on your computer

Settings, logs, Local History and database passwords are not uploaded. [Backup and Sync](backup-and-sync.md) writes only to the file you choose.
