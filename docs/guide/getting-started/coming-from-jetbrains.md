---
description: Import your keymap, editor colors and UI density, and open the same projects.
---

# Coming from a JetBrains IDE

Feather reads the `.idea` folder of your projects. It also has the JetBrains keymap as its default.

## Import your settings

Feather can take over three things from a JetBrains IDE on this computer:

* the keymap,
* the editor color scheme,
* the UI density.

{% stepper %}
{% step %}
### Open the import

Click **JetBrains** under **Import Settings** on the **Customize** page of the welcome screen. Or press `Ctrl+Shift+A` and run **Import JetBrains Settings**.
{% endstep %}

{% step %}
### Choose the IDE

Feather lists the IDEs whose settings it finds in `%APPDATA%\JetBrains`, newest first.
{% endstep %}

{% step %}
### Check what changes

The dialog shows what will be taken over, and what has no counterpart in Feather. Nothing is written yet.

![The dialog Import JetBrains Settings with the IDE, what to import and what changes](../.gitbook/assets/jetbrains-import.png)

{% endstep %}

{% step %}
### Click **Import**

The base keymap is set to JetBrains. Your own keymap entries stay.
{% endstep %}
{% endstepper %}

## Your projects

Feather reads and writes these parts of `.idea`, among others: modules and excluded folders, code styles, interpreters, Git roots, run configurations, changelists, shelves, data sources and file templates. Feather keeps its own project settings in `.idea/feather.xml`. It leaves what it does not know as it is.

Run configurations of a type that Feather cannot run are listed but never changed.

## What is different

* There are no plugins.
* Not every JetBrains action exists. To check a shortcut, see [Keyboard shortcuts](../the-window/shortcuts.md).
* Code intelligence comes from language servers, not from a JetBrains engine. What works depends on the server of the language.

See [Known limits](../reference/known-limits.md) for the full list.
