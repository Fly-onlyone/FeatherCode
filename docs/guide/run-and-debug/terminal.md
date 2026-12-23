---
description: Use a shell inside the Feather window.
---

# Terminal

To open or close the terminal, press `Alt+F12`.

| To | Press in the terminal |
| --- | --- |
| Open a new tab | `Ctrl+Shift+T` |
| Close the tab | `Ctrl+Shift+W` |
| Search the output | `Ctrl+Shift+F` |
| Copy | `Ctrl+Shift+C` |
| Paste | `Ctrl+V` |
| Clear | `Ctrl+Shift+L` |

A new terminal starts in the folder of the current project.

## Settings

The setting `terminal.shell` chooses the shell. The default, `"system"`, uses the shell of the system. `terminal.working_directory` chooses the start folder.

## When you close the window

Terminals end with their window. If a command still runs, Feather asks first. Claude Code and Codex, started with **New Session**, are different: they can finish their work. See [Closing the window while agents work](../agents/closing.md).
