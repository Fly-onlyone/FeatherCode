---
description: Find, open, move and delete files, and open other projects.
---

# Project window

Press `Alt+1` to open the Project window. It shows the files of your project.

## Views

Click the title of the window to choose what it lists:

| View | What it lists |
| --- | --- |
| Project | All files, then **External Libraries** and **Scratches and Consoles**. |
| Project Files | The files of the project, without those that Git ignores. |
| Open Files | The files that are open in tabs. |
| Changed Files | The files that Git reports as new or changed. Deleted files are not listed. |

`Alt+Left` and `Alt+Right` go from one view to the next. Feather remembers the view of each project.

**External Libraries** lists the packages of Cargo (`Cargo.lock`), of `node_modules` and of the Python environments `.venv` and `venv`, with their versions. A package is read when you open it. Its files cannot be changed. Packages that Cargo gets from a Git repository are listed too, once Cargo has fetched them. **Scratches and Consoles** lists your scratch files and, under **Database Consoles**, the consoles of your data sources.

## Search in the tree

Type while the tree has the focus. The selection moves to the first row that matches, and the letters that match are marked. Capital letters are not needed, and the first letters of words match too. `Up` and `Down` go to the other matches, `Enter` opens the row and `Escape` ends the search. Only rows that are shown are searched.

## Menu

Right-click a file or folder. **Undo** and **Redo** take back and repeat what you did in this window, such as a move or a rename. A folder also has **Expand All** and **Collapse All**.

| To | Press |
| --- | --- |
| Rename | `Shift+F6` |
| Move | `F6` |
| Copy under a new name or to another directory | `F5` |
| Delete after a search for usages (Safe Delete) | `Alt+Delete` |
| Find the usages of a file | `Alt+F7` |
| Find or replace in a directory | `Ctrl+Shift+F`, `Ctrl+Shift+R` |
| Copy the full path | `Ctrl+Shift+C` |
| Reformat, optimize imports | `Ctrl+Alt+L`, `Ctrl+Alt+O` |
| Open to the right | `Shift+Enter` |
| Read from disk again | `Ctrl+Alt+Y` |
| Compare with another file | `Ctrl+D` |

The keys are those of the JetBrains keymap.

**Override File Type** makes Feather treat one file as a file of another language. **Restore Default** in the same menu takes that back.

![The menu of a file in the Project window](../.gitbook/assets/project-menu.png)

## Move, copy and delete

Move and Copy show a dialog with the target directory. The dialog also opens after drag and drop. **Do not ask again** turns that off. **Search for references** is offered when a language server can update the places that name the file. A file is never written over another one.

Safe Delete asks the language server where the symbols of the files are used. You can view the usages, delete anyway or cancel. When there is no language server, or it is not ready, Feather says that it could not search. `Escape` stops a search that takes too long; nothing is deleted then.

It also looks for lines that import a deleted file by its name, such as `mod library;` or `from "./library"`. This is a text search: those lines are marked **(text search)**, and it can miss some or name an import of another file of the same name.

## Options

The gear in the header has the options: single click and preview tab, **Compact Middle Directories**, what to hide, **Sort By** (name, type or modification time) and **Folders Always on Top**.

## Open another project

Click the name of the project in the toolbar. The list starts with **New Project…**, **Open…** and **Clone Repository…**, then the open and the recent projects.

When the window already has a project, Feather asks **This Window** or **New Window**. It asks the same after **Clone Repository…**, for a folder that you drop on the editor, and for a folder that you open from the command line. To change the answer later, set **Open Project In** in Settings.

On the command line, a flag such as `--new` decides without the question. So does the setting `cli_default_open_behavior` once it is in your settings file.
