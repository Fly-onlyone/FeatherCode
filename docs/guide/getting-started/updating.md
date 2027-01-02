---
description: Feather updates itself. The tray application can also go back to an older version.
---

# Updating

## Automatic updates

Feather checks GitHub for a new release about once an hour while it runs. It downloads a new version and checks its SHA-256. When the update is ready, the title bar asks you to restart Feather. If an update cannot be finished, Feather keeps the version you had and offers the update again.

To check now, open the menu button at the top left and choose **Help**, then **Check for Updates**.

To turn automatic updates off, open Settings with `Ctrl+Alt+S` and switch off **Auto Update**. Or set this in your settings file:

```json
{
  "auto_update": false
}
```

The tray icon follows the same setting. When automatic updates are off, it looks for new versions only when you open its window.

## Update from the tray

The [tray application](../tray.md) shows when a new version is available. Click **Update**. If Feather is open, it closes first, asks about unsaved files, and opens again afterward.

## Go back to an older version

In the tray window, open the **⋮** menu of Feather, choose **Older Versions…** and click **Go Back to This** beside a version. The list of agent sessions, the recent projects and the window layouts go back to the copy that Feather made before the update. What came into them since then is missing. Your files and settings stay as they are. Feather keeps copies for the last few versions; without one, the older version may start without these lists.

Feather does not install the version you left by itself again. It waits for a release that is newer than that one. To get the version back earlier, choose **Check for Updates**, or click **Update** in the tray window.

![The list Older versions in the tray window, with Go Back to This beside each version](../.gitbook/assets/tray-older-versions.png)
