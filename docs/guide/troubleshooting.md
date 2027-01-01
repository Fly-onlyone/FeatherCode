---
description: Fix common problems with installing, language support, shortcuts and updates.
icon: wrench
---

# Troubleshooting

## Windows blocks the installer

SmartScreen shows **Windows protected your PC**. Click **More info**, then **Run anyway**. See [Install](getting-started/install.md).

## No completion or navigation

Check these in order:

1. **Trust.** In Restricted Mode, language servers do not run. Click **Restricted Mode** in the title bar and trust the project.
2. **Tools.** Some languages need their own tools. See [Languages](editing/languages.md).
3. **Network.** The first use of a language can need a download. Connect and try again later.

## A shortcut does nothing

* Check that the base keymap is **JetBrains**. Press `Ctrl+Alt+S` and open **Keymap**.
* The place you are in can use the key for something else.
* Another program can take the key before Feather does.
* Not every JetBrains action exists. See [Keyboard shortcuts](the-window/shortcuts.md).

## I cannot find a plugin or a function

Feather has no plugin system. For other things that it does not do, see [Known limits](reference/known-limits.md).

## A run configuration cannot run

Feather runs configurations for Cargo, Python, Node.js, npm, shell scripts, Go, and compounds of these. Other types are listed and left as they are.

## Feather does not update

Open **Help**, then **Check for Updates**. GitHub limits how often one network can ask, so a shared network can be refused for up to an hour. You can also download the newest installer from the [releases page](https://github.com/Fly-onlyone/FeatherCode/releases/latest).

## Feather does not start after an update

Restart the computer. Feather finishes the update when you sign in to Windows. Then open Feather from the Start menu.

If it still does not start, install the newest version from the [releases page](https://github.com/Fly-onlyone/FeatherCode/releases/latest). Your settings and projects stay.

## I lost changes

Open [Local History](editing/local-history.md).

## The tray icon is gone

Click the arrow beside the clock, because Windows hides new icons there. If the icon is not there either, open Feather and choose **Help**, then **Show Tray Icon**.

With **Start with Windows** on, the icon also comes back each time you start Feather. The option is in the settings of the [tray application](tray.md).

## Report a problem

Look in the log first: `%LOCALAPPDATA%\FeatherCode\logs\FeatherCode.log`. Then open an issue on [GitHub](https://github.com/Fly-onlyone/FeatherCode/issues). Say your Feather version and what you did. Remove private text from the log before you share it.
