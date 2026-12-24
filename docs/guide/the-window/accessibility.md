---
description: Screen reader support is experimental and off. How to turn it on, and what helps without it.
---

# Accessibility

{% hint style="warning" %}
Screen reader support is **experimental** and **off** in Feather 1.0.0. Do not count on every part of the window being read out.
{% endhint %}

## Turn on screen reader support

Feather turns it on only when the environment variable `ZED_EXPERIMENTAL_A11Y` is `1` at its start.

{% tabs %}
{% tab title="Windows settings" %}
{% stepper %}
{% step %}
### Open the variables

Open the Start menu, type **environment variables** and choose **Edit environment variables for your account**.
{% endstep %}

{% step %}
### Add the variable

Under your user variables, click **New...**. Enter `ZED_EXPERIMENTAL_A11Y` as the name and `1` as the value. Click **OK** twice.
{% endstep %}

{% step %}
### Start Feather again

Exit Feather with **File**, **Exit**. Then sign out of Windows and sign in again, so that the Start menu and the [tray icon](../tray.md) see the variable.
{% endstep %}
{% endstepper %}
{% endtab %}

{% tab title="PowerShell" %}
To set it for your account:

```powershell
[Environment]::SetEnvironmentVariable('ZED_EXPERIMENTAL_A11Y', '1', 'User')
```

Then exit Feather, sign out of Windows and sign in again.

To try it for one start only, exit Feather and run:

```powershell
$env:ZED_EXPERIMENTAL_A11Y = '1'
& "$env:LOCALAPPDATA\Programs\Feather\feathercode.exe"
```
{% endtab %}
{% endtabs %}

If Feather still runs, for example [in the background for an agent](../agents/closing.md), a new start only shows its window, and nothing changes.

To turn the support off, delete the variable and sign out and in again.

## Accessible Mode

A setting of its own keeps the main menu open beside the main toolbar, so that no control is folded away and each one is in reach of the keyboard. Press `Ctrl+Alt+S`, search for **Accessible Mode** and turn it on. It is under **Appearance & Behavior**, **System Settings**. It does not turn on screen reader support.

## Keyboard

| To | Press |
| --- | --- |
| Open the main menu | `F10` |
| Run any action by name | `Ctrl+Shift+A` |
| Move to the navigation bar | `Alt+Home` |
| Go to the tool windows and open files | `Ctrl+Tab` |
| Hide the current tool window | `Shift+Escape` |

See [Keyboard shortcuts](shortcuts.md).
