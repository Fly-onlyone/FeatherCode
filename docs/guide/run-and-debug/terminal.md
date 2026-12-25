---
description: Use a shell inside the Feather window.
---

# Terminal

To open or close the terminal, press `Alt+F12`.

| To | Press in the terminal |
| --- | --- |
| Open a new tab | `Ctrl+Shift+T` |
| Rename the tab | Double-click it, or **Rename** in its right-click menu |
| Move the tab into the editor area | `Alt+Shift+Enter` |
| Close the tab | `Ctrl+Shift+W` |
| Search the output | `Ctrl+Shift+F` |
| Copy | `Ctrl+Shift+C` |
| Paste text, or give an agent the image of the clipboard | `Ctrl+V` |
| Clear | `Ctrl+Shift+L` |

A new terminal starts in the folder of the current project.

## Other shells

The arrow beside **+** lists the shells on your computer: Windows PowerShell, Command Prompt, PowerShell 7, Git Bash and your WSL distributions. The shell you choose is used for that tab only. It comes back after a restart.

## Command completion

While you type a command in Windows PowerShell, PowerShell 7 or Git Bash, a list shows what can follow:

* commands: the programs that the shell finds, and its own commands,
* subcommands and options of `git`, `cargo`, `npm`, `docker`, `dotnet`, `python`, `pip`, `uv`, `gh`, `go`, `kubectl`, `node`, `winget` and `code`,
* files and folders,
* branches, for example after `git switch`,
* commands that you ran in this tab before.

| To | Press |
| --- | --- |
| Open the list | `Ctrl+Space` |
| Choose | `Up`, `Down` |
| Insert | `Enter` or `Tab` |
| Close the list and keep the text | `Escape` |

Inserting never runs the command. When the word is complete, or nothing is chosen, `Enter` goes to the shell and runs the line. The list opens by itself again at the next word after `Escape`.

There is no list while a command runs, in a program that uses the full screen, in Command Prompt, in WSL, in a remote shell, and in a shell that you started inside another one. A shell that you set up with arguments of your own has none either.

To find the end of the prompt, Feather adds a small script to the start of the shell. Your profile still runs, your prompt looks the same, and Feather writes nothing into your files.

Earlier commands are remembered until the tab closes. A line that starts with a space, or that may hold a password or a token, is not remembered.

To turn the list off, right-click in the terminal and choose **Command Completion**, or change the setting `terminal.completion`. After you turn it on, open a new tab.

![The terminal with a list of branches after git switch](../.gitbook/assets/terminal-completion.png)

## Tabs

The menu of a tab renames, pins, splits and closes it. **Split and Move Right** and **Split and Move Down** move it into a new group. **Open as Editor Tab** moves it into the editor area.

The bar of the window has **Find**, **Scroll to End** and **Clear Buffer**.

## Settings

The setting `terminal.shell` chooses the shell. The default, `"system"`, uses the shell of the system. `terminal.working_directory` chooses the start folder.

## When you close the window

Terminals end with their window. If a command still runs, Feather asks first. Claude Code and Codex, started with **New Session**, are different: they can finish their work. See [Closing the window while agents work](../agents/closing.md).
