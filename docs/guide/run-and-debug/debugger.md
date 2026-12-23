---
description: Set breakpoints, step through code and inspect values.
---

# Debugger

The debugger works with Cargo, Python, Node.js, npm and Go.

## Start

Select a run configuration and press `Shift+F9`. See [Run configurations](run-configurations.md).

To start a debug session without a run configuration, or to attach to a running process, press `Alt+Shift+F9`.

## Breakpoints

* To add or remove a breakpoint on a line, press `Ctrl+F8`.
* To add a log breakpoint, press `Ctrl+Shift+F8`.
* To set a condition or a hit count, right-click the gutter and choose **Set Condition Breakpoint** or **Set Hit Condition Breakpoint**.

Feather keeps your breakpoints after a restart. **Run > Clear All Breakpoints** removes them all.

## Control the program

| To | Press |
| --- | --- |
| Continue | `F9` |
| Step over | `F8` |
| Step into | `F7` |
| Step out | `Shift+F8` |
| Pause | `F6` |
| Stop | `Ctrl+F2` |
| Open or close the Debug window | `Alt+5` |

To run up to a line, put the cursor in it and press `Alt+F9`, or right-click it and choose **Run to Cursor**.

## Inspect values

* Type an expression in the console, which says **Evaluate an expression**.
* Right-click a variable to copy it or to choose **Watch Variable**. **Edit Value** appears when the debugger can change values.
