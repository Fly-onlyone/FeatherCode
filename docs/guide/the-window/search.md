---
description: Find files, classes, symbols, actions and text from one place.
---

# Search Everywhere and actions

## Search Everywhere

Press `Shift` twice. Type what you are looking for. The tabs are **All**, **Classes**, **Files**, **Symbols**, **Actions**, **Text** and **Git**. Press `Tab` or `Shift+Tab` to change tabs.

* Press `Shift` twice again, or `Alt+N`, to turn on **Include non-project items**. It searches ignored files and symbols of libraries too.
* The filter button leaves out file types.
* The eye button shows a preview below the list. It stays on until you turn it off.
* **Open in Find Window** shows the matches of the text you typed in the Find tool window.
* **Actions** shows each command with its group, such as **Toggle Line Numbers** of **Editor**. It also lists the pages of Settings and every setting that is a switch, under its title. A title that several settings share has its section in front.
* **Git** finds branches, and commits by message or hash.

Text search starts after two characters. **Classes** and **Symbols** need a language server that supports them.

![Search Everywhere with its tabs and the results for a word](../.gitbook/assets/search-everywhere.png)

## Run an action

Every command has a name. Press `Ctrl+Shift+A`, type a part of the name and press `Enter`.

You can give a command a short name of your own. On the **Keymap** page, right-click the action and choose **Add Abbreviation…**. Search Everywhere then lists that action first when you type the abbreviation.

## Recent files and the Switcher

* `Ctrl+E` lists recent files and tool windows. Press `Ctrl+E` again to see edited files only. That choice is kept, over a restart too. `Delete` closes a file and removes it from the list.
* `Alt` and the letter or digit beside a tool window opens it. A digit is that of the `Alt` shortcut of the tool window.
* `Ctrl+Shift+E` lists places you visited, with the code around them. Type to filter. Press `Ctrl+Shift+E` again to see edited places only.
* Hold `Ctrl` and press `Tab` to switch between open tabs. Release `Ctrl` to open the selected one. `Delete` or `Backspace` closes it.

## Find in files

Press `Ctrl+Shift+F` to search the text of the project. Press `Ctrl+Shift+R` to replace across files.

Choose where to search: **In Project** (`Alt+P`), **Module** (`Alt+M`), **Directory** (`Alt+D`), **Open Files** (`Alt+O`) or **Changed Files** (`Alt+C`). **Module** appears when `.idea` names the module of the file you are in. Type in **File mask** to search only some file types.

The filter at the right of that row (`Alt+F`) keeps matches in comments, in string literals, or outside them. It needs a language that Feather can parse. `Alt+Down` lists your earlier searches.

Press `Ctrl+Enter` or click **Open in Find Window** to keep the results in the Find tool window.

The preview of a match hides when the window has no room for it, for example a small window at a large zoom. The results use the room.

![Find in Files with the matches of three files and a preview](../.gitbook/assets/find-in-files.png)

## Find usages

Put the caret on a name. Press `Alt+F7` to list its usages in the Find tool window. Press `Ctrl+Alt+F7` to list them in a small popup at the caret. `Ctrl+B` on a declaration opens the same popup. This needs a language server.

In the popup, type to filter the list, press `Enter` to go to a usage, or press `Ctrl+Enter` to move the list to the Find tool window. The same key moves the call hierarchy there.

## Go to

| To go to | Press |
| --- | --- |
| A file | `Ctrl+Shift+N` |
| A class or symbol in the project | `Ctrl+N` |
| A symbol in this file | `Ctrl+F12` |
| A line | `Ctrl+G` |

## Structure

In the list of `Ctrl+F12`, `Alt+A` sorts alphabetically, `Alt+V` sorts by visibility and `Alt+F` shows or hides fields. The Structure window has the same choices behind its filter button, and **Expand All** and **Collapse All**. Language servers do not report visibility, so it is read from the declaration, such as `pub` or `private`.

**Show Inherited Members**, in the filter button of the Structure window, lists below the symbols what the classes of the file take from their supertypes. It is off at first and needs a language server with a type hierarchy; Rust servers have none.

## Hierarchies

Put the cursor on a class or a method.

* `Ctrl+H` shows the type hierarchy, with **Class**, **Supertypes** and **Subtypes**.
* `Ctrl+Alt+H` shows the call hierarchy, with **Callers** and **Callees**.
* `Ctrl+Shift+H` shows where a method is overridden or implemented.

Open a node to load what is below it. Double click or press `Enter` to go there. **Pin Tab** keeps the hierarchy when you build the next one. The language server must offer the function. If it does not, the window says so. A server that is busy or does not answer is reported as that.

Where the server has no type hierarchy, as with Rust, `Ctrl+H` shows the trait or type under the cursor with its implementations below it. The window says that it is built from implementations.

![The file structure list opened with Ctrl+F12, with the symbols of a Rust file](../.gitbook/assets/file-structure.png)
