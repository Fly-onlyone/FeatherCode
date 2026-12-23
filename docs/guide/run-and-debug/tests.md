---
description: Run tests and see which ones passed, failed or were ignored.
---

# Tests

Run a test from the icon beside it, with `Ctrl+Shift+F10` at the cursor, or with a run configuration. The [Run window](run-configurations.md#the-run-window) then shows a tree of the tests with their states and times. Select a test to see only its output. Select **Test Results** at the top to see all output.

## Buttons

| Button | What it does |
| --- | --- |
| **Rerun Failed Tests** | Runs only the tests that failed. |
| **Show Passed** | Shows or hides the tests that passed. They are hidden at first. |
| **Show Ignored** | Shows or hides the tests that were ignored. |
| **Previous Failed Test**, **Next Failed Test** | Goes to the test. Press `Ctrl+Alt+Up` or `Ctrl+Alt+Down`. |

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
| `go test` | `-json` |

Any other test tool shows its plain output. The same is true for a command that sets its own output format, for an npm script that starts the tests, and for projects on another machine.

`cargo test` does not report the time of a single test, so the tree shows none.
