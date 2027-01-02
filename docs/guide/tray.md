---
description: The icon in the notification area that opens projects, installs updates and shows the sessions that run.
icon: inbox
---

# Tray application

The tray application is a small Feather icon in the notification area. You can use it while Feather is closed.

If you do not see the icon, click the arrow beside the clock. Feather brings the icon back each time it starts, as long as **Start with Windows** is on. To show it at once, choose **Help**, then **Show Tray Icon**.

## The window

Click the icon. The window has two pages, **Tools** (`Ctrl+1`) and **Projects** (`Ctrl+2`). The magnifying glass (`Ctrl+F`) filters the page that you see. The gear at the top opens the settings of the tray application, which have **Start with Windows**.

![The tray window with the installed version of Feather](.gitbook/assets/tray-window.png)

### Tools

Click the Feather row to start Feather. A green dot on its icon shows that Feather runs.

* **Update** appears in the row when there is a new version. See [Updating](getting-started/updating.md).
* The **⋮** menu has **Open**, **IDE Settings**, **Show in Explorer**, **Check for Updates**, **Older Versions…** and **Uninstall…**.
* **Running Sessions** lists the sessions whose agent works or waits for your answer. It also lists those whose agent is done but left commands running, waits for a scheduled job or is [kept](agents/closing.md#keep-an-idle-session). Sessions that wait for your answer come first. **Window closed** marks a session whose window you closed. Click a session to open it, or click **Stop**. See [Closing the window while agents work](agents/closing.md).

![The tray window with the installed version and two running sessions](.gitbook/assets/tray-agents.png)

### Projects

The recent projects are under **Local**, which you can fold. Pinned projects come first. A folder that only an agent session opened, such as its worktree, is not in the list. Once you open it as a project, it is. Click a project to open it. Its **⋮** menu has **Open**, **Open in New Window**, **Pin** or **Unpin**, **Show in Explorer** and **Copy Path**.

![The page Projects of the tray window](.gitbook/assets/tray-projects.png)

### Keyboard

`Tab` moves between the controls, and the arrow keys move between the rows. `Enter` opens the row. The `Menu` key or `Shift+F10` opens its **⋮** menu. `Esc` closes the menu or the search first, then the window.

## The menu

Right-click the icon. The menu is dark or light, as Windows is.

| Item | What it does |
| --- | --- |
| **Open Feather** | Starts Feather. |
| **Settings** | Opens the settings of the tray application. |
| **Exit** | Closes Feather and removes the icon until Feather starts again. |

**Exit** asks about unsaved files and working agents first, as **File**, **Exit** does. If you cancel there, Feather and the icon stay. If you let the agents finish in the background, the icon goes when they are done.

## Notifications

The icon checks for a new release shortly after it starts and then every few hours, unless [automatic updates](getting-started/updating.md) are off. It tells you once about each new version. Click the notification to see it. The window shows the result of the last check. To look again at once, choose **Check for Updates** in the **⋮** menu.

Every download is checked against its SHA-256 before it is installed.
