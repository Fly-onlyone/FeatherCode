---
description: The icon in the notification area that opens projects, installs updates and shows agents that still work.
icon: inbox
---

# Tray application

The tray application is a small Feather icon in the notification area. You can use it while Feather is closed.

If you do not see the icon, click the arrow beside the clock. To start it again, open the Start menu and choose **Feather Tray**.

## The window

Click the icon. The window has these parts:

* **Open** starts Feather.
* **Working in the background** lists agents that still work after you closed their window. Click one to open it, or click **Stop**. See [Closing the window while agents work](agents/closing.md).
* **Update** installs a new version. **Older versions** lets you go back. See [Updating](getting-started/updating.md).
* **IDE Settings**, **Show in Explorer** and **Uninstall…**.

The **Projects** page lists recent projects. You can pin the ones you use most. The **Settings** page has **Start with Windows**.

## The menu

Right-click the icon.

| Item | What it does |
| --- | --- |
| **Open Feather** | Starts Feather. |
| **Settings** | Opens the settings of the tray application. |
| **Exit Feather** | Closes Feather. Shown only while it runs. |
| **Exit Tray Icon** | Removes the icon. |

## Notifications

The icon checks for a new release shortly after it starts and then every few hours, unless [automatic updates](getting-started/updating.md) are off. It tells you once about each new version. Click the notification to see it.

Every download is checked against its SHA-256 before it is installed.
