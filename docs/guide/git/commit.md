---
description: Choose what to commit, use changelists and put changes on the shelf.
---

# Commit window

Press `Ctrl+K` or `Alt+0`. Changelists and the shelf are the same as in your JetBrains IDE, in both directions.

![The Commit window with two changelists, unticked files, the Amend box, the message field and the buttons Commit and Commit and Push](../.gitbook/assets/commit-window-changelists.png)

## Commit

{% stepper %}
{% step %}
### Tick the changes

Tick files, folders or changelists with `Space`. To commit only a part of a file, press `Ctrl+D` and tick chunks or single lines in the difference. New, deleted and binary files can only be chosen as a whole.
{% endstep %}

{% step %}
### Write the message

`Alt+Down` in the message shows earlier messages.
{% endstep %}

{% step %}
### Commit

Press `Ctrl+Enter`. To commit and push, press `Ctrl+Alt+K`. [Push Commits](push-and-update.md#push) then shows what goes to the remote.
{% endstep %}
{% endstepper %}

To change the last commit, press `Alt+M` for **Amend**. The list beside it offers the earlier commits that are not pushed. Git runs no hooks for an earlier commit.

**Commit Options** (`Alt+Shift+O`) has:

* **Author…**, **Sign Off** and **Skip Hooks This Time**,
* **Reformat Code** and **Optimize Imports**, which run before the commit. Files that you commit in part are left as they are,
* **Check TODO**, which stops the commit when your changes add a TODO comment. Your message stays. Press **Commit Anyway** to go on.

What you staged outside Feather stays staged.

### Fix an earlier commit

**Fixup…** and **Squash Into…** in the [log](log.md#change-commits-that-are-not-pushed) open the Commit window with a message for that commit. **Commit and Rebase…** then commits and puts the changes into that commit at once. A message offers **Undo**, which brings the separate commit back. If the changes do not fit there, Git stops at the conflict, and **Abort** leaves you with the separate commit.

## Several files at once

Select rows with `Ctrl` or `Shift`, with `Shift+Up` and `Shift+Down`, or all with `Ctrl+A`. `Space` ticks them, and the menu works on all of them: commit, roll back, move, shelve, delete, ignore, or create a patch.

## Differences

`Ctrl+D` opens the difference of the selected file. The left side is the last commit, the right side is your file, and you can edit it there. While the tab is visible, it follows the selection in the list.

The first checkbox of a chunk is for the whole chunk, the others are for single lines. They are the same ticks as in the list. When you edit a chunk, only that chunk loses its tick.

| To | Press in the difference |
| --- | --- |
| Next or previous difference | `F7` or `Shift+F7` |
| Next or previous file | `Alt+Shift+Right` or `Alt+Shift+Left` |
| Tick the selected lines | `Alt+I` |
| Tick the chunk | `Alt+Shift+I` |
| Open the file | `F4` |

At the last difference, press `F7` twice to go to the next file. The toolbar switches between one and two columns, ignores whitespace, and highlights words, characters or only lines. Feather remembers these choices.

![The difference of a file in a commit, with two lines that are not ticked](../.gitbook/assets/commit-diff-lines.png)

## Changelists

| To | Press in the list |
| --- | --- |
| New changelist | `Alt+Insert` |
| Add a new file to Git | `Ctrl+Alt+A` |
| Delete a file | `Delete` |
| Move a change to another list | `Alt+Shift+M` |
| Rename | `F2` |
| Show the difference | `Ctrl+D` |
| Open the file | `F4` |
| Roll back | `Ctrl+Alt+Z` |

{% hint style="warning" %}
**Roll Back** throws away the changes since the last commit. Feather asks first. New files that Git knows go to the recycle bin. Unversioned files stay.
{% endhint %}

**View Options** in the toolbar groups the files by directory, module or repository. The menu of a new file has **Git Ignore**.

A file with conflicts opens the [merge window](conflicts.md#merge-a-file).

## New and deleted files

When you make a file in Feather, in a Git repository, Feather asks whether to add it to Git. When you delete a file that Git has, it asks whether to remove it from Git as well. This is about **New File**, templates, pasted files and pasted pictures, and about deleting in the Project tool window or the list of changes. Files that agents or other programs make and ignored files get no question.

Choose **Remember, do not ask again** to keep your answer. To change it, open **Settings**, **Version Control**, **Confirmation**.

## Shelf

To put changes aside, right-click them and choose **Shelve Changes…**. `Ctrl+Shift+H` shelves the ticked changes without a question. Open the shelf with `Ctrl+2`, select an entry and press **Unshelve…** to choose a changelist. `Ctrl+Alt+U` puts the changes back without a question. `Ctrl+1` goes back to the changes.

You can unshelve single files or folders of an entry. Only what you did not unshelve stays in the entry. The rest is listed under **Already Unshelved**, which you show with **View Options**. There you also group the shelved files by directory, module or repository.

Shelved changes are kept in `.idea/shelf`, unless your project names another folder.

![The Shelf tab with one shelved change and the button Unshelve](../.gitbook/assets/shelf.png)

## Patches

The button **Patches** in the toolbar and **Git**, **Patch** in the main menu create a patch from your changes and apply a patch from a file or from the clipboard. Feather lists the files first. When one part of a patch has no place, nothing is changed.

## Stash

Press `Ctrl+3` for the stashes of Git. Open one to see its files, and press `Enter` for the difference. **Pop** brings the changes back and deletes the stash, **Apply** keeps it, and **Unstash As…** puts them on a new branch. **Drop** and **Clear** ask first. If a stash conflicts with your files, it is kept.

**Stash Changes…** makes a new stash. You can keep the index and include files that Git does not know yet.

## Use the simple Git tool window

You can replace the Commit window with a Git tool window that works with staging. In Settings, switch off **Commit Window**, or set `"git_panel": { "commit_window": false }`.
