---
description: Find files, classes, symbols, actions and text from one place.
---

# Search Everywhere and actions

## Search Everywhere

Press `Shift` twice. Type what you are looking for. The tabs are **All**, **Classes**, **Files**, **Symbols**, **Actions** and **Text**. Press `Tab` or `Shift+Tab` to change tabs.

Text search starts after two characters. **Classes** and **Symbols** need a language server that supports them.

## Run an action

Every command has a name. Press `Ctrl+Shift+A`, type a part of the name and press `Enter`.

You can give a command a short name of your own. On the **Keymap** page, right-click the action and choose **Add Abbreviation…**. Search Everywhere then lists that action first when you type the abbreviation.

## Recent files and the Switcher

* `Ctrl+E` lists recent files and tool windows.
* `Ctrl+Shift+E` lists places you edited or visited recently.
* Hold `Ctrl` and press `Tab` to switch between open tabs. Release `Ctrl` to open the selected one. `Delete` or `Backspace` closes the tab of the selected file.

## Find in files

Press `Ctrl+Shift+F` to search the text of the project. Press `Ctrl+Shift+R` to replace across files.

Choose where to search: **In Project** (`Alt+P`), **Module** (`Alt+M`), **Directory** (`Alt+D`), **Open Files** (`Alt+O`) or **Changed Files** (`Alt+C`). **Module** appears when `.idea` names the module of the file you are in. Type in **File mask** to search only some file types.

The filter at the right of that row (`Alt+F`) keeps matches in comments, in string literals, or outside them. It needs a language that Feather can parse. `Alt+Down` lists your earlier searches.

Press `Ctrl+Enter` or click **Open in Find Window** to keep the results in the Find tool window.

## Find usages

Put the caret on a name. Press `Alt+F7` to list its usages in the Find tool window. Press `Ctrl+Alt+F7` to list them in a small popup. `Ctrl+B` on a declaration opens the same popup. This needs a language server.

In the popup, type to filter the list, press `Enter` to go to a usage, or press `Ctrl+Enter` to move the list to the Find tool window. The same key moves the call hierarchy there.

## Go to

| To go to | Press |
| --- | --- |
| A file | `Ctrl+Shift+N` |
| A class or symbol in the project | `Ctrl+N` |
| A symbol in this file | `Ctrl+F12` |
| A line | `Ctrl+G` |

![The file structure list opened with Ctrl+F12, with the symbols of a Rust file](../.gitbook/assets/file-structure.png)
