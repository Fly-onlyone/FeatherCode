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
| Paste | `Ctrl+V` |
| Clear | `Ctrl+Shift+L` |

A new terminal starts in the folder of the current project.

## Other shells

The arrow beside **+** lists the shells on your computer: Windows PowerShell, Command Prompt, PowerShell 7, Git Bash and your WSL distributions. The shell you choose is used for that tab only. It comes back after a restart.

## Tabs

The menu of a tab renames, pins, splits and closes it. **Split and Move Right** and **Split and Move Down** move it into a new group. **Open as Editor Tab** moves it into the editor area.

The bar of the window has **Find**, **Scroll to End** and **Clear Buffer**.

## Settings

The setting `terminal.shell` chooses the shell. The default, `"system"`, uses the shell of the system. `terminal.working_directory` chooses the start folder.

## When you close the window

Terminals end with their window. If a command still runs, Feather asks first. Claude Code and Codex, started with **New Session**, are different: they can finish their work. See [Closing the window while agents work](../agents/closing.md).
