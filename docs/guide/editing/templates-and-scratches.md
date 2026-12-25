---
description: Create files from templates, insert live templates, and keep loose code in scratch files.
---

# File templates and scratch files

## New file from a template

In the project tree, press `Alt+Insert`. Choose **File**, **Scratch File**, **Directory**, **HTTP Request** or a template. Feather offers your own templates and those of the project in `.idea/fileTemplates`.

Templates use the variables of JetBrains templates, such as `${NAME}`, `${DATE}` and `${PACKAGE_NAME}`, and `#if` blocks. A template that creates several files does not work.

![The menu New in the Project window with files and templates](../.gitbook/assets/new-file-menu.png)

## Make your own

* To save the open file as a template, open the menu button at the top left, then **Tools**, **Save File as Template…**.
* To edit templates, open Settings with `Ctrl+Alt+S` and go to **Editor**, **File and Code Templates**.

Your templates are in `%APPDATA%\FeatherCode\fileTemplates`.

## Live templates

Type an abbreviation, such as `fori`, `main` or `test`, and press `Tab`. The templates are also in the completion list and in the list of `Ctrl+J`. Feather comes with templates for Rust, Python, JavaScript, TypeScript, Go and HTML.

After an expression, type a dot and a name: `done.if`, `items.for`, `value.let`, `ready.not`, `result.dbg`. This works for Rust, Python, JavaScript, TypeScript and Go.

To add, change or switch off templates, open Settings and go to **Editor**, **Live Templates**. Your templates are in `%APPDATA%\FeatherCode\snippets`. A template of yours with the same abbreviation replaces a bundled one.

![The list of live templates for Rust](../.gitbook/assets/live-templates.png)

## Scratch files

A scratch file holds code that belongs to no project.

To create one, press `Ctrl+Alt+Shift+Insert` and choose a language. The language you used last is first.

To list them, open **File**, then **Scratch Files**. In the list:

| To | Press |
| --- | --- |
| Rename | `F2` or `Shift+F6` |
| Move to the Recycle Bin | `Shift+Delete` |

Scratch files are in `%LOCALAPPDATA%\FeatherCode\scratches`. They are kept on this computer.
