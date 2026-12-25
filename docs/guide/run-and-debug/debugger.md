---
description: Set breakpoints, step through code and inspect values.
---

# Debugger

The debugger works with Cargo, Python, Node.js, npm and Go. To debug Node.js and npm configurations, Node.js must be on your computer. Without it, Feather says that Node.js was not found.

## Start

Select a run configuration and press `Shift+F9`. See [Run configurations](run-configurations.md).

To start a debug session without a run configuration, or to attach to a running process, press `Alt+Shift+F9`.

## The Debug window

`Alt+5` opens and closes it. Each session has a tab at the top. A session has two tabs of its own:

* **Threads & Variables** shows the threads and frames at the left, and the variables and watches at the right.
* **Console** shows what the program and the debugger write, with a line to type into.

The window switches to **Threads & Variables** when the program stops.

![The Debug window on a paused Python program, with the call stack, the variables and the values behind the lines](../.gitbook/assets/debug-window.png)

The toolbar has Rerun, Stop, Resume, Pause, Step Over, Step Into, Step Out, View Breakpoints and Mute Breakpoints. The **More** button holds the rest, with these switches:

* **Show Values Inline** shows values beside the code.
* **Pane Layout** shows panes that you can move, instead of the two tabs.

A button or an entry is grey when the debug adapter cannot do it. Its tooltip says why.

**Rerun** of a run configuration runs its steps before the launch again, such as a build.

## Breakpoints

| To | Do |
| --- | --- |
| Add or remove a breakpoint | Press `Ctrl+F8`, or click the line number |
| Set one that goes once hit | Press `Ctrl+Alt+Shift+F8`, or `Alt` and click the line number |
| Set one that logs and does not stop | `Shift` and click the dot that appears beside the line number |
| Turn one off and on | `Alt` and click its mark |
| Change one | Right-click its mark or its line number |
| See all of them | Press `Ctrl+Shift+F8` |

A drag over the line numbers selects lines, and so does a click with `Ctrl` or `Shift`. In files that no debugger can stop in, such as text and Markdown files, a click on a number selects the line. With a keymap other than JetBrains, a click on a number selects the line. Click the dot that appears beside it instead.

The small editor of a mark has **Enabled**, **Condition**, **Log message** and **Remove once hit**. **More** opens the dialog.

The **Breakpoints** dialog lists line and function breakpoints. While a program is debugged, it also lists exception and data breakpoints of the adapter. Each has its properties at the right: condition, hit count, log message, **Log and continue** and **Remove once hit**. A change counts at once. To add a function breakpoint, type the name of the function and press `Enter`. To add a data breakpoint, right-click a variable.

A breakpoint that goes once hit has a `1` in its mark. Muted breakpoints are grey in the gutter.

Feather keeps your line and function breakpoints after a restart. **Run > Clear All Breakpoints** removes them all.

![The Breakpoints dialog with two line breakpoints and the properties of one](../.gitbook/assets/breakpoints-dialog.png)

## Control the program

| To | Press |
| --- | --- |
| Continue | `F9` |
| Step over | `F8` |
| Step into | `F7` |
| Choose which call to step into | `Shift+F7` |
| Step out | `Shift+F8` |
| Pause | `F6` |
| Stop | `Ctrl+F2` |
| Show the line where the program stands | `Alt+F10` |

To run up to a line, press `Alt+F9` with the cursor in it, click the icon that appears before its line number, or right-click it and choose **Run to Cursor**. `Ctrl+Alt+F9` runs there and ignores all breakpoints. To run there with a click on the line number, turn on **Run to Cursor on Line Number Click** in the settings.

## Inspect values

While the program is paused, the values of the variables stand behind the lines of the current function, up to the line where the program stands.

At an exception, its name and message stand above the variables and behind the line. Keep the pointer there to read the whole message.

* Type an expression into the field above the variables. `Enter` evaluates it. `Ctrl+Shift+Enter` adds it to the watches.
* Press `Alt+F8` for the **Evaluate Expression** window. It takes an expression, which may have several lines, shows the result as a tree and keeps what you evaluated. With Python it also takes statements, such as `x = 5`. Type commands of the debugger into the **Console**. `Alt+Up` and `Alt+Down` go through that history.
* Press `Ctrl+Alt+F8`, or `Alt` and click an expression, to see its value in a popup.

In the list of variables:

| To | Press or choose |
| --- | --- |
| Change a value | `F2`, **Set Value** |
| Copy the value or the name | `Ctrl+C`, **Copy Value**, **Copy Name** |
| Watch a variable | **Add to Watches** |
| Open where it is declared | `F4`, **Jump to Source** |
| See a long value in full | **View Full Value** |

A value that the last step changed has another color. Watches stay for the next session of the window.
