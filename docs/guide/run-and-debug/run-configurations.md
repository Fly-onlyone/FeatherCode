---
description: Run and debug your program with the configurations of your project.
---

# Run configurations

Feather reads and writes the same run configurations as JetBrains IDEs.

## Run and debug

Use the buttons in the main toolbar: the name of the configuration, **Run**, **Debug** and **Stop**.

**Stop** and `Ctrl+F2` stop the running program. If several programs run, Feather asks which one to stop.

| To | Press |
| --- | --- |
| Run the selected configuration | `Shift+F10` |
| Debug the selected configuration | `Shift+F9` |
| Choose from the list of configurations | `Alt+Shift+F10` |

In the list, `Enter` runs and `Ctrl+Enter` debugs. In the list that opens from the toolbar, `Enter` selects and `Ctrl+Enter` runs. **Run Task…** in the list starts a task.

The output of a run appears in a terminal tab. There is no separate Run tool window.

## What can run

| Type | Debugger |
| --- | --- |
| Cargo | Yes |
| Python | Yes |
| Node.js | Yes |
| npm | Yes |
| Go Build | Yes |
| Go Test | Yes |
| Shell Script | No |
| Compound | Yes, for the parts that have one |

A configuration of any other type, such as a Java application, is in the list but cannot run. Feather never changes it.

Feather also cannot run a configuration that needs administrator rights, reads its input from a file, or runs on another machine. It says why.

## Edit a configuration

![The Run Configurations dialog with two shell script configurations in the list and the fields of the selected one](../.gitbook/assets/run-configurations-dialog.png)

{% stepper %}
{% step %}
### Open the dialog

Open the list with `Alt+Shift+F10` and choose **Edit Configurations…**.
{% endstep %}

{% step %}
### Add or select

Press **Add** and choose a type, or select a configuration. **Remove** deletes it from its file.
{% endstep %}

{% step %}
### Save

Change the fields and press **OK** or **Apply**. Feather writes only the values that you changed.
{% endstep %}
{% endstepper %}

**Store As** decides where the configuration lives:

* **Only for me**: `.idea/workspace.xml`.
* **Project file**: `.idea/runConfigurations` or `.run`. You can commit these files to share them.

## Before launch

Feather can run another run configuration first. With Cargo, the build is part of the run. Other steps before launch are skipped, and Feather tells you which. The dialog shows the steps, but you cannot add them there.

## Projects that are not trusted

Feather starts nothing in a project that you have not trusted. A run configuration from a project file can hold any command, so read it before you trust the project.
