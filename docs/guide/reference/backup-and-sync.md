---
description: Keep settings the same on your computers through one file in a folder you choose.
---

# Backup and Sync

Backup and Sync keeps your settings in one zip file, `feather-settings.zip`. Put it in a folder that a cloud service keeps in sync, and all your computers share it. Feather has no server for this. It is off by default.

## Turn it on

{% stepper %}
{% step %}
### Open the page

Press `Ctrl+Alt+S` and search for **Backup and Sync**.
{% endstep %}

{% step %}
### Choose the folder

Click **Choose Folder…**, or type the full path into **Archive Path**. Use the same file on every computer.
{% endstep %}

{% step %}
### Switch it on

Turn on **Enable Backup and Sync**. If an archive is already there, Feather asks which settings to keep: those in the archive or those of this computer. The other ones are replaced.

![The page Backup and Sync of Settings with the switch, the archive path and the status](../.gitbook/assets/backup-and-sync-page.png)

{% endstep %}
{% endstepper %}

Feather syncs after you change a setting and every half hour. To sync now, click **Sync Now**.

## What is synced

You can switch each group off.

| Group | Holds |
| --- | --- |
| User Interface | Themes, fonts, window layout, tabs and tool windows. |
| Keymap | The keymap and its copies, the base keymap, and Vim and Helix mode. |
| Code Editing | Indentation, formatting, completion, language settings and snippets. |
| Tools | Terminal, version control, debugger, AI and task settings. |
| Extensions | Which language support is installed and updated by itself. |
| System | Start, saving, updates, windows, and which files are scanned. |

For each group, the newest change wins.

## What is never synced

Passwords, API keys, connections, project files and paths of this computer are not written to the archive. Tasks and debug configurations that set environment variables stay on this computer. So does the choice of a [background image](../the-window/background-image.md).
