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

In the list, `Enter` runs and `Ctrl+Enter` debugs. In the list that opens from the toolbar, `Enter` selects and `Ctrl+Enter` runs. Each row also has its own **Run** and **Debug** buttons. **Current File** runs the file in the editor. **Run Task…** in the list starts a task.

While the selected configuration runs, the **Run** button stops it and starts it again. The button with three dots edits or saves the selected configuration.

## Run what you look at

| To | Press |
| --- | --- |
| Run the test or program at the cursor, or the current file | `Ctrl+Shift+F10` |
| Debug it | `Ctrl+Shift+F9` |

The menu of the editor and the menu of the Project window have the same commands. A click on a run icon beside the code opens a menu with **Run**, **Debug** and **Modify Run Configuration…**.

Feather keeps such a run as a temporary configuration. To keep it for good, press **Save Configuration** in its row in the list.

A Python, JavaScript, TypeScript, Go or shell script file can run as a whole. So can a Rust file that is a program of its own, such as `src/main.rs` or a file in `examples`.

## The Run window

Every run has a tab in the Run window. Press `Alt+4` to open it. The tab shows the state of the program, and its exit code when it has ended.

| Button | What it does |
| --- | --- |
| **Rerun** (`Ctrl+F5`) | Runs the same thing again. |
| **Stop** | Ends the program. |
| **Close Tab** (`Ctrl+Shift+F4`) | Closes the tab. Feather asks first if the program still runs. |
| **Soft-Wrap** | Wraps long lines, or shows them on one line. |
| **Scroll to the End** | Goes to the newest output. |
| **Clear All** | Empties the output. |

A new run of the same configuration takes over its old tab. To keep the old output, right-click the tab and choose **Pin Tab**.

If a configuration already runs and does not allow parallel runs, Feather asks before it stops the running one.

For test runs, see [Tests](tests.md).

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

Press **Add** and choose a type, or select a configuration. **Copy Configuration** makes a second one from it, and **Remove Configuration** deletes it from its file. The list is grouped by type. **Move into New Folder** puts the selected configuration into a folder.
{% endstep %}

{% step %}
### Save

Change the fields and press **OK** or **Apply**. **Run** and **Debug** save the changes and start the configuration. Feather writes only the values that you changed.
{% endstep %}
{% endstepper %}

**Store As** decides where the configuration lives:

* **Only for me**: `.idea/workspace.xml`.
* **Project file**: `.idea/runConfigurations` or `.run`. You can commit these files to share them.

**Edit configuration templates…** below the list sets the values that a new configuration of a type starts with.

## Before launch

Feather can run other run configurations and tasks first. Add, remove and order these steps under **Before Launch** in the dialog. If a step fails, the configuration does not start.

With Cargo, the build is part of the run. Steps of any other kind are skipped, and Feather tells you which. They stay in the file. JetBrains IDEs do not know the steps that run a task.

## Projects that are not trusted

Feather starts nothing in a project that you have not trusted. A run configuration from a project file can hold any command, so read it before you trust the project.
