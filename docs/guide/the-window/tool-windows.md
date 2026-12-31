---
description: Open, move and hide the panels around the editor.
---

# Tool windows

A tool window is a panel beside or below the editor. Click its button on an edge of the window to open or close it. The buttons of bottom tool windows are at the lower left. A bottom tool window spans the whole width of the window.

| Tool window | Shortcut | What it shows |
| --- | --- | --- |
| Project | `Alt+1` | The files of your project. |
| Commit | `Alt+0` | Your changes. See [Commit window](../git/commit.md). |
| Bookmarks | `Alt+2` | Your bookmarks in lists. |
| Find | `Alt+3` | Results of Find Usages and Find in Files. |
| Problems | `Alt+6` | Errors and warnings. |
| Structure | `Alt+7` | The symbols of the current file. |
| Run | `Alt+4` | The output of your programs and tests. See [The Run window](../run-and-debug/run-configurations.md#the-run-window). |
| Hierarchy | `Ctrl+H` | Types and calls. See [Search](search.md#hierarchies). |
| Terminal | `Alt+F12` | A shell. See [Terminal](../run-and-debug/terminal.md). |
| Debug | `Alt+5` | The debug session. See [Debugger](../run-and-debug/debugger.md). |
| TODO | none | Comments with TODO or FIXME. |
| Git | `Alt+9` | The Git log: the commit history. See [Log and branches](../git/log.md). |
| Database | none | Data sources. See [Databases](../databases.md). |
| Database Results | none | Rows and messages of statements that you ran. |
| HTTP Client | none | Responses. See [HTTP client](../http-client.md). |
| Agent Sessions | none | The sessions of your AI agents. See [Agent sessions](../agents/sessions.md). |
| Notifications | none | Every message of the window. |

For a tool window without a shortcut, click its button or search its name with `Ctrl+Shift+A`.

## Project

One click selects a file. A double click or `Enter` opens it. To change this, open the options menu of the Project window and turn on **Open Files with Single Click** or **Enable Preview Tab**.

## Move and hide

* To move a tool window, drag its button, or right-click the button and choose **Move to**. Only the places that the window supports are listed.
* A side has an upper and a lower half. A window of each half can be open at the same time. The bottom has a left and a right half.
* To take a button off the edge, right-click it and choose **Hide**. The **…** button (More Tool Windows) brings it back. It also lists the buttons that have no room in a low window.
* In a narrow tool window the title gets shorter, and buttons that have no room are left out. Options and **Hide** always stay.
* To read the names under the buttons, right-click a button and choose **Show Tool Window Names**.
* To hide the tool window you are in, click **Hide** in its header or press `Shift+Escape`.
* To hide all tool windows, press `Ctrl+Shift+F12`. Press it again to bring them back.

## Options

The **Options** button in the header of a tool window has:

* **View Mode**: see below.
* **Move to**: another side or half.
* **Resize**: stretch the window by a step, or maximize it.

## View modes

| Mode | Where the window is | When it hides |
| --- | --- | --- |
| **Dock Pinned** | Beside or below the editor. | When you hide it. |
| **Dock Unpinned** | Beside or below the editor. | When you move to the editor or to another tool window. |
| **Undock** | Over the editor, at its side. The editor keeps its size. | When you move to the editor or to another tool window. |
| **Float** | Over the editor, where you put it. | When you hide it. |
| **Window** | In a window of its own, also on another monitor. | When you hide it or close its window. |

To move a floating window, drag its header. To resize it, drag an edge or a corner. It stays inside the main window. Feather remembers the place and the size as a share of the main window, for each tool window and for all projects.

![The Project window as a floating card over the editor](../.gitbook/assets/floating-tool-window.png)

**Window** is there for Project, Commit, Bookmarks, Problems, TODO, Git, Database and Notifications. The other tool windows work only in the main window. Files that you open from such a window show in the main window. To bring it back, click **Dock** in its title bar or choose another view mode. The window closes with the main window and comes back with it.

A menu, a popup or a dialog does not hide a window. The button on the edge and the shortcut of a tool window work in every mode.

## Maximize

Press `Ctrl+Shift+'` in a tool window to give it the largest size. Press it again to go back to the size before. A window over the editor fills the main window. After a restart, the window has the size before.

## Tabs

To give a tab a window of its own, press `Shift+F4`, right-click it and choose **Open in New Window**, or drag it out of the window. Such a window shows tabs of the same project. It opens a little beside the main window, as large as the part of the editor that the tab was in. When that does not fit on the screen, or the main window is maximized, it takes about two thirds of the screen width. A file that is open in two windows has one text.

* To bring the tabs back, click **Dock** in the title bar, or drag a tab over the main window.
* Tool windows, runs and projects open in the main window.
* Closing the window asks about unsaved changes that no other window shows. The window comes back when you open the project again.
* A terminal tab keeps its program when it moves. An agent session stays in the main window.

Right-click a tab of the editor to close all but the pinned ones, to reopen a closed tab, to split and move it, to move it to the other group, to copy its path or to show it in Explorer.

## Notifications

The bell on the right edge has a dot while there is something you have not seen. The window lists offers under **Suggestions** and events under **Timeline**, with the time and the buttons of each. **Clear all** empties the timeline. The list is kept in memory only, so it is empty after a restart.

## Find

Each search gets a tab. The button of this window appears with the first result. Results are grouped by kind of usage, directory and file. A preview is at the side.

| To | Press |
| --- | --- |
| Go to a result | `Enter` or `F4`, or double-click it |
| Go to the next or previous result from anywhere | `Ctrl+Alt+Down`, `Ctrl+Alt+Up` |
| Exclude a result or a group, or take it back | `Delete` |
| Search again | `Ctrl+F5` |
| Switch tabs or close one | `Alt+Left`, `Alt+Right`, `Ctrl+Shift+F4` |
| Expand or collapse all | `Ctrl+Alt+=`, `Ctrl+Alt+-` |

Pin a tab to keep it. Feather keeps ten tabs that are not pinned. A list stops at 10,000 results and says so.

After **Replace in Files**, type the replacement in the Find window and click **Replace All** (`Alt+D`) or **Replace Selected** (`Alt+L`). Feather asks first. Excluded results stay as they are. A file that had unsaved changes is changed but not saved.

## Problems

**File** lists the problems of the current file. **Project Errors** lists the errors and warnings that the language servers report for the project. The button shows the number of errors. The problem counts at the top right of the editor open the window on **File**.

Click a problem to see it in the preview. Press `Enter` or `F4` to go to it, `Alt+Enter` to see its quick fixes, and `Ctrl+C` to copy its message. The view options button hides errors, warnings or information.

To see all problems as code excerpts in an editor tab, run **diagnostics: deploy** with `Ctrl+Shift+A`.

## TODO

The TODO tool window has the tabs **Project**, **Current File**, **Scope Based** and **Current Changelist**. **Scope Based** lists the open files. **Current Changelist** lists the files of the changelist that new changes go to, and names it. Press `Alt+Left` or `Alt+Right` to change tabs. The header buttons go to the previous or next item, group by directory and show the source below the list.

The **Filter TODO Items** button lists the items of one filter. **Edit Filters…** in the same menu changes the patterns: each has a regular expression, a case option, a colour such as `#ff8800` and a name. Patterns with one name are one filter. Nothing is written until you click **OK**.

![The TODO tool window with the comments of the project](../.gitbook/assets/todo-window.png)

## Bookmarks

Press `F11` to set or remove a bookmark on a line. Press `Ctrl+F11` and a digit or letter to give it a mnemonic, which the mark beside the line shows. `Ctrl+Shift` and a digit does this at once, and `Ctrl` and the digit goes there. `Ctrl+0` zooms instead: go to the bookmark `0` from the list. In the Project window, `F11` bookmarks a file or a folder.

Bookmarks are kept in lists. New ones go to the top of the default list, which has the name of the project at first.

| In the Bookmarks window, to | Do this |
| --- | --- |
| Create a list | Click **Create Bookmark List** or press `Alt+Insert` |
| Rename a list or edit a description | `F2` |
| Delete a bookmark or a list | `Delete`. Feather asks before it removes several bookmarks. |
| Move a bookmark or a list up or down | `Ctrl+Alt+Up`, `Ctrl+Alt+Down` |
| Make a list the default, sort it, or move a bookmark to another list | Right-click, or press `Shift+F10` |

**Group Line Bookmarks by File**, in the options menu, is on at first. Turn it off to see each bookmark in its own place. A line bookmark is in one list.

In both windows, `Ctrl+F` filters the list and `Space` shows the selected entry without leaving the list.
