---
description: Download the installer, pass the SmartScreen warning and start Feather.
---

# Install

Feather runs on Windows 11, 64-bit (x64). You need no account and no administrator rights. It installs for your Windows user only.

{% stepper %}
{% step %}
### Download the installer

Open the [latest release](https://github.com/Fly-onlyone/FeatherCode/releases/latest) and download `FeatherCode-x86_64.exe`.
{% endstep %}

{% step %}
### Check the file (optional)

The release page shows the SHA-256 of the file. To compare it, run this in PowerShell in your download folder:

```powershell
(Get-FileHash -Algorithm SHA256 .\FeatherCode-x86_64.exe).Hash
```

The letters can differ in case. The value must be the same. If it is not, delete the file.
{% endstep %}

{% step %}
### Run it

Double-click the file. Windows SmartScreen shows **Windows protected your PC**. Click **More info**, then **Run anyway**.

![The SmartScreen window Windows protected your PC, with the app, the unknown publisher and the button Run anyway](../.gitbook/assets/smartscreen-warning.png)

{% hint style="info" %}
The installer is not code signed yet. That is why Windows warns about an unknown publisher.
{% endhint %}
{% endstep %}

{% step %}
### Follow the wizard

Accept the license and choose the options you want:

| Option | On by default |
| --- | --- |
| Create a desktop icon | No |
| Add "Open with Feather" to the menu of files in File Explorer | Yes |
| Register Feather as an editor for supported file types | Yes |
| Add to PATH (restart your shell afterward) | Yes |
| Start the Feather tray icon with Windows | Yes |

![The page Select Additional Tasks of the setup wizard with its five options](../.gitbook/assets/setup-options.png)

{% endstep %}

{% step %}
### Start Feather

Leave the launch option checked on the last page, or open the Start menu and type **Feather**. The first start shows the welcome screen at **Customize**. Choose a theme and a keymap, then click **Done**.

![The welcome screen at Customize, with theme, base keymap, agent setup, import of settings and the Done button](../.gitbook/assets/first-start.png)
{% endstep %}
{% endstepper %}

## Uninstall

To remove Feather, open Windows **Settings**, go to **Apps**, and uninstall **Feather**. You can also use **Uninstall…** in the [tray application](../tray.md).

Your settings and data stay on the computer. To remove them too, delete the folders listed in [Settings and where files are kept](../reference/settings-and-files.md).
