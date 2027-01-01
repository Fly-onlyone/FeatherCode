---
description: Claude Code in a terminal can check, format and rename code through Feather.
---

# Code tools for Claude Code

The editor knows things about your code that a program in a terminal does not. With the code tools, Claude Code can ask Feather: what is wrong in this file, where is this symbol, format this, rename that. It can also [keep its session](closing.md#keep-an-idle-session) after you close the window.

There is nothing to set up. Every [Claude Code in a terminal](connect.md#agents-in-a-terminal) that Feather starts has the tools, also when you continue a session, and so do its subagents. Feather adds them for that one start, as an MCP server named `feather`. Your own MCP servers stay.

## The tools

| Tool | What it does |
| --- | --- |
| `mcp__feather__get_file_problems` | Lists the errors and warnings of files. |
| `mcp__feather__reformat_file` | Formats files and saves them. |
| `mcp__feather__rename_refactoring` | Renames a symbol everywhere it is used and saves the files. |
| `mcp__feather__search_symbol` | Finds a class, function or other symbol by name. |
| `mcp__feather__get_symbol_info` | Shows where a symbol is defined, its signature and its documentation. |
| `mcp__feather__get_run_configurations` | Lists the [run configurations](../run-and-debug/run-configurations.md). Of environment variables it gives only the names, because values can be secrets. |
| `mcp__feather__keep_session_running` | Keeps this session for a while after you close the window, with a reason. |
| `mcp__feather__release_session` | Ends that. |

Claude must give file paths in full.

The answers come from the language servers of Feather, so they are as good as [the server of the language](../editing/languages.md).

## What a check says

`get_file_problems` gives each file a status. A file without problems is fine only with `checked`.

| Status | Meaning |
| --- | --- |
| `checked` | Every language server of the file confirmed this text. For Rust, `cargo check` did too. |
| `incomplete` | The time ran out, a server did not confirm, or a server ended by itself. The answer has what is known so far and says what is missing. |
| `not_ready` | The server is starting, loading the project or downloading, or it failed or ended by itself. The answer says why. |
| `no_language_server` | Nothing in Feather checks this language. |
| `failed` | The file could not be read, or it lies outside the project. The answer says why. |

Some servers only accompany others, such as that of Tailwind CSS. A project without Tailwind does not need it: when it says nothing or does not run, the file is `checked` all the same, and the answer names the server. A project uses Tailwind when a `package.json` or a `tailwind.config` file says so, or the file itself does.

In a project with Tailwind, its server says nothing about any file as long as a CSS file that it loads has an error, such as `@apply` with an unknown class. After 10 seconds of silence the file is `checked` by the other servers, and the answer says that problems of Tailwind can be missing. The first check after a start can wait 30 seconds.

When a server ended by itself, the next call starts it again, once. If it ends again before it has confirmed a file, the answer says so. Then choose **Restart All Servers** in the language server menu of the status bar. A worktree without a window has no such menu. There, the server starts again with the first call after a pause of 10 minutes.

For Rust, `cargo check` stops at a crate that does not compile. As long as one file of the project has such an error, the other Rust files are `incomplete`, and the answer names the file to repair first. A new Rust file that no `mod` line names is `incomplete` too.

## What asks you first

`reformat_file` and `rename_refactoring` change files. Claude Code asks you before them, by its own permission rules. The other six tools run without a question: they change none of your files.

## Which project answers

The file decides, not the window in front.

* A file of the session's project is answered by that project.
* A file in another worktree of the same repository is answered by that worktree, if it is open in Feather. Worktrees that Feather made for a session are.
* A worktree that is not open, such as one that Claude Code made during the session, is loaded without showing it. It closes 10 minutes after the last call. At most two are loaded at a time.
* Any other file is refused, also one on another computer, such as `\\server\share`. If a rename would change a file outside the project, nothing is renamed.

After a call, the language servers keep running for 10 minutes, also when no tab needs them. So the next check does not wait for them to load the project again.

{% hint style="info" %}
A worktree that Feather loads this way needs its own language server, and for Rust its own `cargo check` and `target` folder. In a big repository that takes much memory and disk space, and the first check is slow.

Windows does not delete the folder of a worktree while Feather has it loaded. `git worktree remove` can then report an error and leave an empty folder behind. Feather lets go of it a moment later, and you can delete it.
{% endhint %}

## Private files

Files that your setting `private_files` names, such as `.env`, are refused by the tools that run without a question.

## Files that are not saved

Your unsaved edits are never overwritten or saved. The problems are then those of the text in the editor, and the answer says so. A file with unsaved edits is not formatted. A rename changes it in the editor, leaves it unsaved and names it. The same is true for what you type while a rename runs. If a file changes on the disk in the meantime, the tool undoes its change and says so.

## Who can use the tools

* **Only this computer.** There is no network port.
* **Only your Windows account.** The connection lies in a folder inside your profile, which other accounts cannot open.
* **Only the terminals that Feather started for Claude Code.** Each has its own key. Closing the terminal ends it.
* **Only trusted projects.** In a project that you have not trusted, every tool refuses. Once you trust it, the tools work without a restart. A worktree of the same repository inherits the trust of the project, also one that Claude Code made during the session.

The limit: another program that runs under your account could read a key. Such a program could also change your files directly.

## Turn them off

Open Settings (`Ctrl+Alt+S`) and turn off **Code Tools for Claude Code in a Terminal**, or set `agent.terminal_code_tools` to `false`. This ends the tools of the sessions that run, too. After you turn it on again, sessions that start from then on get them. Your own switch [**Keep Running When Closed**](closing.md#keep-an-idle-session) works either way.

Some companies manage Claude Code so that it does not start when Feather adds the tools. If Claude Code refuses to start and names `--mcp-config`, turn the setting off.

## What does not get the tools yet

* Agents in the chat view.
* Codex and the other agents.
* Claude Code sessions that Feather did not start.
* Projects on another computer.

## Tell Claude to use them

Claude uses the tools more reliably when you ask for it. You can put this into your own `CLAUDE.md`:

```markdown
## Feather code tools

When the `mcp__feather__*` tools are there:

- After you edit, check the changed files with `get_file_problems`. A file is fine only with the status `checked` and no problems.
- Rename a symbol with `rename_refactoring`, not with find and replace. Format with `reformat_file`.
- Give file paths in full.
- Before you end your turn to wait for something that Feather cannot see, such as a message from another session, call `keep_session_running`. Call `release_session` when the wait is over.
```
