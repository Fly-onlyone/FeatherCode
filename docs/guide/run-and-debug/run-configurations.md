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

Every run has a tab in the Run window. Press `Alt+4` to open it. The output starts with the command line and ends with the exit code, which is red when it is not 0. The mark on the tab shows the state. Feather does not write the command line for a run in `cmd` or Nushell.

| Button | What it does |
| --- | --- |
| **Rerun** (`Ctrl+F5`) | Runs the same thing again. |
| **Stop** | Ends the program. |
| **Close Tab** (`Ctrl+Shift+F4`) | Closes the tab. Feather asks first if the program still runs. |
| **Soft-Wrap** | Wraps long lines, or shows them on one line. |
| **Scroll to the End** | Goes to the newest output. |
| **Clear All** | Empties the output. |
| **Up the Stack Trace**, **Down the Stack Trace** (`Ctrl+Alt+Up`, `Ctrl+Alt+Down`) | Opens the previous or next file and line that the output names. |
| **Pause Output** | Holds the output as it is while the program runs on. Press it again to see the rest. |

A new run of the same configuration takes over its old tab. To keep the old output, right-click the tab and choose **Pin Tab**.

If a configuration already runs and does not allow multiple instances, Feather asks before it stops the running one.

To see two tabs side by side, right-click a tab and choose **Split Right** or **Split Down**. **Unsplit** puts them back into one group.

For test runs, see [Tests](tests.md).

![The Run window with the command line, the output and the exit code](../.gitbook/assets/run-window.png)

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

{% stepper %}
{% step %}
### Open the dialog

Open the list with `Alt+Shift+F10` and choose **Edit Configurations…**.
{% endstep %}

{% step %}
### Add or select

Press **Add** and choose a type, or select a configuration. **Copy Configuration** makes a second one from it, and **Remove Configuration** deletes it from its file. The list is grouped by type. **Move into New Folder** puts the selected configuration into a folder.

![The dialog Run Configurations with the list at the left and the fields of one configuration](../.gitbook/assets/run-configurations-dialog.png)

{% endstep %}

{% step %}
### Save

Change the fields and press **OK** or **Apply**. **Run** and **Debug** save the changes and start the configuration. Feather writes only the values that you changed. A new configuration also gets all that its template holds, including what Feather does not know.
{% endstep %}
{% endstepper %}

## Modify options

**Modify options** (`Alt+M`) lists what a configuration can have and does not need. A check mark shows what is there.

| Option | What it does |
| --- | --- |
| **Channel**, **Backtrace**, **Use All Features in Tests and Benchmarks** | Cargo only. |
| **Interpreter Options**, **Add Content Roots to PYTHONPATH**, **Add Source Roots to PYTHONPATH** | Python only. |
| **Environment variables** | Shows the variables. |
| **Allow multiple instances** | Lets the configuration run several times at once. |
| **Add before launch task** | Shows the steps before the launch. |
| **Open run/debug tool window when started** | On at first. |
| **Focus run/debug tool window when started** | Also moves the keyboard there. |

If you uncheck a part that holds something, Feather names what you lose and asks first. A compound has no options.

**Store As** decides where the configuration lives:

* **Only for me**: `.idea/workspace.xml`.
* **Project file**: `.idea/runConfigurations` or `.run`. You can commit these files to share them.

**Edit configuration templates…** below the list sets the values that a new configuration of a type starts with.

## Before launch

Feather can run other run configurations and tasks first. Check **Add before launch task** under **Modify options**, then add, remove and order these steps under **Before Launch**. If a step fails, the configuration does not start.

With Cargo, the build is part of the run. Steps of any other kind are skipped, and Feather tells you which. They stay in the file. JetBrains IDEs do not know the steps that run a task.

## Projects that are not trusted

Feather starts nothing in a project that you have not trusted. A run configuration from a project file can hold any command, so read it before you trust the project.
