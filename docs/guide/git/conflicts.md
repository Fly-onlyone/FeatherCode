---
description: Resolve the conflicts of a merge, a rebase, a cherry-pick, a stash or the shelf.
---

# Conflicts

When a merge, rebase, cherry-pick, revert, pull, stash or unshelve that you started in Feather stops at conflicts, the **Conflicts** dialog opens. It lists the files and says what each side did with them. **Yours** is your work, also during a rebase.

If a command in a terminal left conflicts, open the dialog from the Commit window: press **Resolve** beside **Merge Conflicts**.

![The Conflicts dialog with two files and the buttons Accept Yours, Accept Theirs and Merge](../.gitbook/assets/conflicts-dialog.png)

## Take one side

Select one or more files with `Ctrl` or `Shift` and press **Accept Yours** or **Accept Theirs**. This is the only way for binary files, very long files and files that one side deleted. If you edited the file after the conflict, or it is too long to check, Feather asks first.

## Resolve the simple ones

**Resolve All Simple Conflicts…** looks for files where both sides changed different words only. It first lists the files that it can resolve completely, and those that stay as they are. Nothing is written before you press **Resolve**. A file with a conflict that needs a decision is never touched, and neither is one that you edited after the conflict.

The dialog and the message afterwards offer **Undo**, which brings the conflicts back. A file that you changed since then stays as it is.

## Merge a file

Select a file and press **Merge…**, or double-click it. The window shows your version at the left, the result in the middle and their version at the right. You can edit the result.

* The arrow beside a change takes it into the result. The cross leaves it out.
* After you took one side of a conflict, the other side goes below it. `Ctrl`+click takes only that side.
* **Apply non-conflicting changes** takes everything that only one side changed.
* **Resolve Simple Conflicts** joins changes of different words in the same lines.
* **Ignore** leaves whitespace out when it looks for conflicts.

| To | Press |
| --- | --- |
| Next or previous difference | `F7` or `Shift+F7` |
| Accept the left or the right side of a change | `Ctrl+Alt+R` or `Ctrl+Alt+A` |
| Ignore the left or the right side of a change | `Ctrl+Alt+Shift+R` or `Ctrl+Alt+Shift+A` |
| Go to the next pane | `Ctrl+Shift+Tab` |
| Undo, also an accepted change | `Ctrl+Z` |
| Apply | `Ctrl+Enter` |

**Apply** writes the file and marks it as resolved in Git. If changes are still open, Feather asks. **Cancel** leaves the file and Git as they were.

![The merge window with your version, the result and their version](../.gitbook/assets/merge-window.png)

## Finish

When every file is resolved, the dialog offers to continue the merge, rebase, cherry-pick or revert. If the next commit of a rebase has conflicts too, they appear in the same dialog.

A stash stays in the list of stashes, and a shelved list stays on the shelf. Delete it when you no longer need it.
