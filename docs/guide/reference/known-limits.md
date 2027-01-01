---
description: What Feather 1.0 does not do, or does only in part.
---

# Known limits

This page lists what Feather 1.0 does not do.

## System and installer

* Feather is built and tested for **Windows 11 on x64** only. There is no version for macOS or Linux.
* The installer is **not code signed**. Windows SmartScreen warns when you [run it](../getting-started/install.md).
* There is **no plugin system** and no marketplace.
* **Screen reader support** is experimental and off. See [Accessibility](../the-window/accessibility.md).

## Projects on another computer

There is no remote development in Feather 1.0: it cannot open a project over SSH, in WSL or in a dev container. No menu or command offers it, and `feathercode --wsl` or an `ssh://` address only says so. `git clone` over SSH and the SSH tunnel of a database work.

## Code intelligence

* It comes from language servers. What works depends on the server of the language.
* Rust language servers have no type hierarchy and report no inherited members.
* A file larger than 2.5 MB opens as plain text.
* A file template that creates several files does not work.

## Window

* Only Project, Commit, Bookmarks, Problems, TODO, Git, Database and Notifications can have a [window of their own](../the-window/tool-windows.md#view-modes). Terminal, Run, Debug, Find, Structure, Hierarchy, HTTP Client, Database Results and Agent Sessions stay in the main window.
* An agent session tab cannot move to a window of its own.
* A mouse button cannot be set as a shortcut.

## Run and debug

* Run configurations of other types than [the listed ones](../run-and-debug/run-configurations.md#what-can-run), such as a Java application, are shown but cannot run.
* In the Debug Console of Python, the list after an index, such as `shapes[0].`, has global names. It comes from the debugger, `debugpy`.
* The tree of `cargo test` shows no time for a single test, because `cargo test` reports none.
* Command completion in the terminal works in PowerShell and Git Bash only.

## Databases

* Only PostgreSQL, MySQL, MariaDB and SQLite.
* Passwords that a JetBrains IDE stored are not read.
* An SSH tunnel needs a key that works without a question.
* A diagram only shows tables and foreign keys. You cannot change them there.

## HTTP client

* Requests are not run configurations.
* Scripts run JavaScript, not TypeScript.
* `# @use-os-credentials`, the OAuth 2.0 grant type **Implicit** and WebSocket extensions do not work.

## AI agents

* **Codex** was not tested with the real program.
* GitHub Copilot CLI, Gemini CLI and OpenCode do not show in Feather whether they work, wait for you or are done. Gemini CLI and OpenCode start anew after a restart.
* Agents in a terminal show no cost.
* The [code tools](../agents/code-tools.md) are only for Claude Code in a terminal that Feather started.
* A pause at the [usage limit](../agents/closing.md#usage-limits) shows only for Claude Code in a terminal of Feather.
* [Keeping an idle session](../agents/closing.md#keep-an-idle-session) works on Windows only. GitHub Copilot CLI, Gemini CLI and OpenCode cannot be kept.
* Feather has no price list. It shows only a cost that a provider or an agent reports.
* A session with its own worktree is **not a sandbox**.
