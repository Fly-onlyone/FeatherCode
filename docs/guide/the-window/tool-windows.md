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
| Terminal | `Alt+F12` | A shell. See [Terminal](../run-and-debug/terminal.md). |
| Debugger | `Alt+5` | The debug session. See [Debugger](../run-and-debug/debugger.md). |
| TODO | none | Comments with TODO or FIXME. |
| Git log | `Alt+9` | The commit history. See [Log and branches](../git/log.md). |
| Database | none | Data sources. See [Databases](../databases.md). |
| HTTP Client | none | Responses. See [HTTP client](../http-client.md). |
| Agent | none | AI agents. See [AI agents](../agents/README.md). |
| Notifications | none | Every message of the window. |

For a tool window without a shortcut, click its button or search its name with `Ctrl+Shift+A`. `Alt+3` opens the search across the project, and `Alt+6` opens the list of problems.

![The TODO tool window below the editor, listing two TODO comments by file](../.gitbook/assets/todo-tool-window.png)

## Project

One click selects a file. A double click or `Enter` opens it. To change this, open the options menu of the Project window and turn on **Open Files with Single Click** or **Enable Preview Tab**.

## Move and hide

* To move a tool window, drag its button, or right-click the button and choose **Move to**. Only the places that the window supports are listed.
* A side has an upper and a lower half. A window of each half can be open at the same time. The bottom has a left and a right half.
* To take a button off the edge, right-click it and choose **Hide**. The **…** button (More Tool Windows) brings it back.
* To read the names under the buttons, right-click a button and choose **Show Tool Window Names**.
* To hide the tool window you are in, click **Hide** in its header or press `Shift+Escape`.
* To hide all tool windows, press `Ctrl+Shift+F12`. Press it again to bring them back.

## Options

The **Options** button in the header of a tool window has:

* **View Mode**: **Dock Pinned** stays open. **Dock Unpinned** hides when you move to the editor or to another tool window.
* **Move to** and **Resize**.

## Tabs

Right-click a tab of the editor to close all but the pinned ones, to reopen a closed tab, to split and move it, to move it to the other group, to copy its path or to show it in Explorer.

## Notifications

The bell on the right edge has a dot while there is something you have not seen. The window lists offers under **Suggestions** and events under **Timeline**, with the time and the buttons of each. **Clear all** empties the timeline. The list is kept in memory only, so it is empty after a restart.

## TODO

The TODO tool window lists comments for the whole project or for the current file. Press `Alt+Left` or `Alt+Right` to switch between the two. To search for other words, change `todo.patterns` in your settings.

## Bookmarks

Press `F11` to set or remove a bookmark on a line. Press `Ctrl+F11` to add one with a description. In the Bookmarks window, press `F2` to edit a description and `Delete` to remove a bookmark.

In both windows, `Ctrl+F` filters the list and `Space` shows the selected entry without leaving the list.
