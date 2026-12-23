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

Tick files with `Space`. To commit only a part of a file, open the file in the list and tick single changes. Some files can only be chosen as a whole.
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

To change the last commit, press `Alt+M` for **Amend**. **Commit Options** (`Alt+Shift+O`) has **Sign Off** and **Skip Hooks This Time**. Git hooks run as usual. There are no other checks before a commit, such as reformatting or code analysis.

What you staged outside Feather stays staged.

## Changelists

| To | Press in the list |
| --- | --- |
| New changelist | `Alt+Insert` |
| Move a change to another list | `Alt+Shift+M` |
| Rename | `F2` |
| Show the difference | `Ctrl+D` |
| Open the file | `F4` |
| Roll back | `Ctrl+Alt+Z` |

{% hint style="warning" %}
**Roll Back** throws away the changes since the last commit. Feather asks first. New files go to the recycle bin.
{% endhint %}

## Shelf

To put changes aside, tick them, right-click and choose **Shelve Ticked Changes…**. Open the shelf with `Ctrl+2`, select an entry and press **Unshelve**. `Ctrl+1` goes back to the changes. Shelved changes are kept in `.idea/shelf`, unless your project names another folder.

## Use the simple Git panel

Set `"git_panel": { "commit_window": false }` to replace the Commit window with a panel that works with staging. A project on another computer always uses that panel.
