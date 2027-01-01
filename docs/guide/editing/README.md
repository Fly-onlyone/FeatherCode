---
description: Language support, file templates, scratch files and Local History.
icon: pen-to-square
---

# Editing

The editor colors brackets and indentation levels, and marks wrong indentation. `Ctrl`+right-click or `Alt`+right-click highlights the scope around the click.

## What the editor shows

**View**, **Active Editor** switches **Soft-Wrap**, **Show Line Numbers**, **Show Whitespaces**, **Show Indent Guides** and **Show Inlay Hints**. Soft-wrap, indent guides and inlay hints change in the editor you are in. Line numbers change in all editors for now; the lasting switch is in Settings. Whitespaces are kept in your settings. A right-click on the line numbers has **Soft-Wrap**, **Show Line Numbers** and **Open Git Blame**.

## Saving

Feather saves your files by itself when you switch to another program. It also saves them before a run, a commit or a Git operation, and when you close a file or the window. These saves do not format your code. `Ctrl+S` saves and formats.

`Ctrl+S` also removes the spaces at the ends of the lines that you changed. Git says which lines those are; for a file that Git does not have, they are the lines changed since it was opened or last saved. The line with the caret keeps its spaces. To remove them on every line, or on none, open **Settings**, **Editor**, **Code Style**, **All Languages** and set **Remove Trailing Whitespace On Save**.

A file that changed on disk is not saved this way. Feather asks what to keep.

A file's encoding can lack a character that you typed. `Ctrl+S` then asks whether to **Save as UTF-8** or to **Save anyway**, which writes a code such as `&#8594;` in place of the character. An automatic save leaves the file unsaved and says why.

## Problems of the file

The right end of the tab bar counts the errors, warnings and weak warnings of the file. It says when a language server is still analyzing. A click opens the problems of the file. The arrows go to the previous and the next problem. The menu **Highlight** shows nothing, errors only (**Syntax**), errors and warnings (**Essential**) or everything, for this file until Feather closes.

Point at a mark on the scrollbar to read its problem. Click the mark to go there.

## Markdown

Three buttons at the right of the tab bar change what the tab of a Markdown file shows: **Editor**, **Editor and Preview** and **Preview**. `Ctrl`+`Shift`+`V` shows the preview, and `Ctrl`+`K` `V` puts it beside the editor. Press the same keys again for the editor alone. The text of the preview takes the full width; the setting `markdown_preview.limit_content_width` limits it.

## Code Vision and documentation

A line above each declaration shows its usages and the author of its last change. Click the usages to list them, and the author to annotate the file. To switch each off, open **Settings**, **Editor**, **Inlay Hints**, **Code Vision**.

| Keys | Action |
| --- | --- |
| `Ctrl`+`Shift`+`I` | Quick Definition: the source of the declaration in a popup |
| `Ctrl`+`Q` | Documentation. Its toolbar goes back, jumps to the source, opens a web link, changes the font size and keeps the text in a tab |

## Refactor and generate

Refactorings come from the language server. When it offers none, Feather says so.

| Keys | Action |
| --- | --- |
| `Ctrl`+`Alt`+`Shift`+`T` | Refactor This |
| `Ctrl`+`Alt`+`V` / `M` / `C` / `P` | Extract Variable, Method, Constant, Parameter |
| `Ctrl`+`Alt`+`N` | Inline |
| `Alt`+`Insert` | Generate |
| `Shift`+`F6` | Rename in place: type the new name in the code, press `Enter`. `Escape` gives the old name back |

## Moving and selecting

| Keys | Action |
| --- | --- |
| `Ctrl`+`Shift`+`Up` / `Down` | Move the statement or method |
| `Alt`+`Shift`+`Up` / `Down` | Move the line |
| `Alt`+`Shift`+`Insert` | Column selection mode |
| `Alt`+drag | Select a rectangle |
| `Alt`+click, `Alt`+`Shift`+click | Add a caret |

A file larger than 2.5 MB opens as plain text, without highlighting and language server.

## Pages

* [Languages](languages.md)
* [File templates and scratch files](templates-and-scratches.md)
* [Local History](local-history.md)
