---
description: Open, move and hide the panels around the editor.
---

# Tool windows

A tool window is a panel beside or below the editor. Click its button on an edge of the window to open or close it. The buttons of bottom tool windows are at the lower left. A bottom tool window spans the whole width of the window.

| Tool window | Shortcut | What it shows |
| --- | --- | --- |
| Project | `Alt+1` | The files of your project. |
| Commit | `Alt+0` | Your changes. See [Commit window](../git/commit.md). |
| Bookmarks | `Alt+2` | Your bookmarks by file. |
| Structure | `Alt+7` | The symbols of the current file. |
| Hierarchy | `Ctrl+H` | Types and calls. See [Search](search.md#hierarchies). |
| Terminal | `Alt+F12` | A shell. See [Terminal](../run-and-debug/terminal.md). |
| Debugger | `Alt+5` | The debug session. See [Debugger](../run-and-debug/debugger.md). |
| TODO | none | Comments with TODO or FIXME. |
| Git log | `Alt+9` | The commit history. See [Log and branches](../git/log.md). |
| Database | none | Data sources. See [Databases](../databases.md). |
| HTTP Client | none | Responses. See [HTTP client](../http-client.md). |
| Agent | none | AI agents. See [AI agents](../agents/README.md). |

For a tool window without a shortcut, click its button or search its name with `Ctrl+Shift+A`. `Alt+3` opens the search across the project, and `Alt+6` opens the list of problems.

![The TODO tool window below the editor, listing two TODO comments by file](../.gitbook/assets/todo-tool-window.png)

## Project

One click selects a file. A double click or `Enter` opens it. To change this, open the options menu of the Project window and turn on **Open Files with Single Click** or **Enable Preview Tab**.

## Move and hide

* To move a tool window, right-click its button and choose **Dock Left**, **Dock Right** or **Dock Bottom**. Only the places that the window supports are listed.
* To hide the tool window you are in, press `Shift+Escape`.
* To hide all tool windows, press `Ctrl+Shift+F12`. Press it again to bring them back.

## TODO

The TODO tool window has the tabs **Project**, **Current File**, **Scope Based** and **Current Changelist**. **Scope Based** lists the open files. Press `Alt+Left` or `Alt+Right` to change tabs. The header buttons go to the previous or next item, group by directory and show the source below the list. To search for other words, change `todo.patterns` in your settings.

## Bookmarks

Press `F11` to set or remove a bookmark on a line. Press `Ctrl+F11` and a digit or letter to give it a mnemonic. `Ctrl+Shift` and a digit does this at once, and `Ctrl` and the digit goes there. In the Project window, `Ctrl+F11` bookmarks a file or a folder. In the Bookmarks window, press `F2` to edit a description and `Delete` to remove a bookmark.

In both windows, `Ctrl+F` filters the list and `Space` shows the selected entry without leaving the list.
