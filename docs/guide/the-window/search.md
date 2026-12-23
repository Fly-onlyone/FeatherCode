---
description: Find files, classes, symbols, actions and text from one place.
---

# Search Everywhere and actions

## Search Everywhere

Press `Shift` twice. Type what you are looking for. The tabs are **All**, **Classes**, **Files**, **Symbols**, **Actions**, **Text** and **Git**. Press `Tab` or `Shift+Tab` to change tabs.

* Press `Shift` twice again, or `Alt+N`, to turn on **Include non-project items**. It searches ignored files and symbols of libraries too.
* The filter button leaves out file types.
* The eye button shows a preview below the list. It stays on until you turn it off.
* **Open in Find Window** takes the text you typed to the project search.
* **Actions** also lists settings pages, and switches such as **Show Line Numbers**.
* **Git** finds branches, and commits by message or hash.

Text search starts after two characters. **Classes** and **Symbols** need a language server that supports them.

## Run an action

Every command has a name. Press `Ctrl+Shift+A`, type a part of the name and press `Enter`.

## Recent files and the Switcher

* `Ctrl+E` lists recent files and tool windows. Press `Ctrl+E` again to see edited files only. `Delete` closes a file and removes it from the list.
* `Alt` and the letter or digit beside a tool window opens it.
* `Ctrl+Shift+E` lists places you visited, with the code around them. Type to filter. Press `Ctrl+Shift+E` again to see edited places only.
* Hold `Ctrl` and press `Tab` to switch between open tabs. Release `Ctrl` to open the selected one. `Delete` or `Backspace` closes it.

## Find in files

Press `Ctrl+Shift+F` to search the text of the project. Press `Ctrl+Shift+R` to replace across files.

## Go to

| To go to | Press |
| --- | --- |
| A file | `Ctrl+Shift+N` |
| A class or symbol in the project | `Ctrl+N` |
| A symbol in this file | `Ctrl+F12` |
| A line | `Ctrl+G` |

## Structure

In the list of `Ctrl+F12`, `Alt+A` sorts alphabetically, `Alt+V` sorts by visibility and `Alt+F` shows or hides fields. The Structure window has the same choices behind its filter button, and **Expand All** and **Collapse All**. Visibility is read from the declaration, such as `pub` or `private`.

## Hierarchies

Put the cursor on a class or a method.

* `Ctrl+H` shows the type hierarchy, with **Class**, **Supertypes** and **Subtypes**.
* `Ctrl+Alt+H` shows the call hierarchy, with **Callers** and **Callees**.
* `Ctrl+Shift+H` shows where a method is overridden or implemented.

Open a node to load what is below it. Double click or press `Enter` to go there. **Pin Tab** keeps the hierarchy when you build the next one. The language server must offer the function. If it does not, the window says so.

![The file structure list opened with Ctrl+F12, with the symbols of a Rust file](../.gitbook/assets/file-structure.png)
