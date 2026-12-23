---
description: Open a folder, trust it, find files and run your code.
---

# Your first project

A project is a folder. If the folder has an `.idea` folder from a JetBrains IDE, Feather reads it.

{% stepper %}
{% step %}
### Open a folder

On the welcome page, click **Open Project**. Or open the menu button at the top left and choose **File**, then **Open Folder...**. To get a repository from a server, click **Clone Repository**.
{% endstep %}

{% step %}
### Decide whether you trust it

Feather opens a new project in **Restricted Mode**. In this mode, language servers do not run and project settings are not applied. If you know where the code comes from, trust the project.
{% endstep %}

{% step %}
### Find your way

| To do this | Press |
| --- | --- |
| Search everything | `Shift` twice |
| Open a file by name | `Ctrl+Shift+N` |
| Go back to a recent file | `Ctrl+E` |
| Run any action by name | `Ctrl+Shift+A` |
| Show or hide the project tree | `Alt+1` |
{% endstep %}

{% step %}
### Run your code

Pick a run configuration in the toolbar at the top, then press `Shift+F10` to run it or `Shift+F9` to debug it. See [Run configurations](../run-and-debug/run-configurations.md).
{% endstep %}
{% endstepper %}

The first time you open a file of some languages, Feather downloads the support for it. See [Languages](../editing/languages.md).
