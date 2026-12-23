---
description: Create files from templates, and keep loose code in scratch files.
---

# File templates and scratch files

## New file from a template

In the project tree, press `Alt+Insert`. Choose **File**, **Scratch File**, **Directory**, **HTTP Request** or a template. Feather offers your own templates and those of the project in `.idea/fileTemplates`.

Templates use the variables of JetBrains templates, such as `${NAME}`, `${DATE}` and `${PACKAGE_NAME}`, and `#if` blocks. A template that creates several files does not work.

![The New menu with File, Folder, HTTP Request and file templates](../.gitbook/assets/new-menu.png)

## Make your own

* To save the open file as a template, open the menu button at the top left, then **File**, **Save File as Template…**.
* To edit templates, open Settings with `Ctrl+Alt+S` and go to **File Templates**.

Your templates are in `%APPDATA%\FeatherCode\fileTemplates`.

## Scratch files

A scratch file holds code that belongs to no project.

To create one, press `Ctrl+Alt+Shift+Insert` and choose a language. The language you used last is first.

To list them, open **File**, then **Scratch Files**. In the list:

| To | Press |
| --- | --- |
| Rename | `F2` or `Shift+F6` |
| Move to the Recycle Bin | `Shift+Delete` |

Scratch files are in `%LOCALAPPDATA%\FeatherCode\scratches`. They are kept on this computer, not on a remote one.
