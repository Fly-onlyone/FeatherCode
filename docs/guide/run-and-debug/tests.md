---
description: Run tests and see which ones passed, failed or were ignored.
---

# Tests

Run a test from the icon beside it, with `Ctrl+Shift+F10` at the cursor, or with a run configuration. The [Run window](run-configurations.md#the-run-window) then shows a tree of the tests with their states and times, and how many passed and failed above the output. Select a test to see only its output. Select **Test Results** at the top to see all output.

![The tree of tests with three passed and one failed, and the output of the failure](../.gitbook/assets/test-tree.png)

## Buttons

| Button | What it does |
| --- | --- |
| **Rerun Failed Tests** | Runs only the tests that failed. |
| **Show Passed** | Shows or hides the tests that passed. They are hidden at first. |
| **Show Ignored** | Shows or hides the tests that were ignored. |
| **Previous Failed Test**, **Next Failed Test** | Goes to the test. In the tree, press `Ctrl+Alt+Up` or `Ctrl+Alt+Down`. |
| **Sort** | Sorts the tests by name or by duration. The longest come first. Duration is off when the tool reports no times. |
| **Test History** | Opens an earlier run of this project, or **Import Tests from File…**. |
| **Export Test Results** | Writes the results as HTML, XML or text. |

Double-click a test, or press `Enter`, to open its code. If the output says where the test failed, Feather opens that line. If the output has an expected and an actual value, Feather shows both in colors, one below the other.

## Which tests have a tree

Feather reads the output of these tools. You do not have to change your project: Feather adds the options in the last column to the command.

| Tool | Added to the command |
| --- | --- |
| `cargo test` | nothing |
| `cargo nextest run` | nothing |
| pytest | `-vv --durations=0` |
| Python `unittest` | `-v` |
| `node --test` | `--test-reporter=tap` |
| Jest | `--verbose` |
| Vitest | `run --reporter=verbose` |
| Mocha | `--reporter=json-stream --no-parallel` |
| `bun test` | `--reporter=junit --reporter-outfile=…` in the temporary folder |
| `go test` | `-json` |

An npm or `bun run` script also has a tree when the script is one plain command of Jest, Vitest, Mocha, `node --test` or `bun test`. For `node --test` in a script, Feather sets `NODE_OPTIONS`.

Any other test tool shows its plain output. The same is true for a command that sets its own output format, for a script with several commands, and for `yarn` and `pnpm` scripts.

`cargo test` does not report the time of a single test, so the tree shows none.

The tree of `bun test` appears when the run ends. **Rerun Failed Tests** is off for `bun test`, for `node --test` in a script, and for a script that filters its tests itself. Mocha does not name the tests that are pending.

## History, export and import

Feather keeps the last ten test runs of each configuration in its own data folder, not in your project. A kept run holds at most 1 MB of output.

**Import Tests from File…** reads an XML file in the form of JUnit, such as one that Feather exported. It is also in the list of commands. The file can be at most 32 MB. Feather reads nothing that the file names, and opens only files of the project from it.
