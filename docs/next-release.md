# Plan for the next release

What was found while 1.0.0 was tested and did not go into it. Planned as **1.0.1**, a release with repairs only. Tick an item when its change is on `feather`, and move what does not fit to [Later](#later).

What Feather does not do at all is in the guide, in [Known limits](guide/reference/known-limits.md).

## Faults to repair

- [ ] **The Rebase dialog is 25 pixels too far to the left** in a window narrower than about 1,080 pixels.
  The dialog limits its own width, but the frame around it keeps the full 64 rem, and the dialog stands at the left of that frame.
  - Where: `crates/git_ui/src/feather_history_rebase.rs`, `.w(rems(64.)).max_w(vw(0.95, window))`. The frame is in `crates/workspace/src/modal_layer.rs`.
  - Look at the others with such a limit too: the breakpoints dialog, Evaluate, the full value of a variable (`crates/feather_debug`) and Run Configurations (`crates/feather_run`).
  - Done when: both margins are the same in a window of 1,024 pixels.
- [ ] **The Project window can keep the wrong file marked** when two updates of its list follow each other at once.
  Read in the code, not seen in a test.
  - Where: `update_visible_entries` in `crates/project_panel/src/project_panel.rs`. A replaced update hands over its focus and its scrolling, but not the file to select.
  - Done when: a test starts two updates in a row, the first one with a file to select, and that file is marked.
- [ ] **A label with a highlighted range that ends beyond its text never finishes**, and the window would freeze.
  Not reachable today: all six callers cut the range to the text first. It comes from the original editor.
  - Where: `HighlightedLabel::from_ranges` in `crates/ui/src/components/label/highlighted_label.rs`. At the end of the text the loop adds 0 and stays where it is.
  - Done when: the range is cut to the text there, and a test passes a range that is too long.

## Small improvements

- [ ] **Open the guide on its own site**, <https://fly-3.gitbook.io/feather/>. The program still opens GitHub:
  - Pages of the guide: the Learn page (`GUIDE_URL` in `crates/feather_welcome/src/feather_welcome.rs`), the Debug window (`crates/debugger_ui/src/debugger_panel.rs`, line 68) and the edit prediction menu (`crates/edit_prediction_ui/src/edit_prediction_button.rs`, line 55).
  - The README instead of the guide: **Help**, **Documentation** (`crates/zed/src/zed/app_menus.rs`, `DOCS_URL` in `crates/zed/src/zed.rs`, `docs_url` in `crates/client/src/zed_urls.rs`, `ZED_DOCS_URL` in `crates/release_channel/src/lib.rs`).
  - Messages that say "for troubleshooting see": the page Troubleshooting of the guide fits better (`crates/zed/src/main.rs`, `crates/zed/src/zed.rs`, `crates/workspace/src/notifications.rs`).
  - The addresses of the site have no `.md`, and a `README.md` is the address of its folder. Keep the address in one place.
- [ ] **Status bar beside a Markdown preview.** When the preview has the focus, the status bar is nearly empty. Show the values of the file it belongs to.
- [ ] **Keymap page: say where a shortcut works in plain words.** It shows the raw text, such as `DatabaseGrid && not_editing`.
- [ ] **Command names with "Dock"**, such as "Toggle Left Dock". The rest of Feather says "tool window".

## Not tested with the real thing yet

- [ ] **Codex.** Only Claude Code was tested with the real program.
- [ ] **A JetBrains IDE that opens what Feather wrote:** run configurations, changelists and shelves in RustRover.
- [ ] **Language servers and debug adapters in the virtual machine.** It has neither, so completion, usages and a debug session were tested only by the automatic tests.

## Tests

- [ ] **Bring the newest scripts of the virtual machine to `feather`.** They are on the branch `feather-vm`.
- [ ] **A short run without group T8 reports two errors that are its own.** `script/feather/vm/feature-groups.ps1` opens a folder before case H1 that only T8 makes.

## Later

- **Code-signed installers.** Until then Windows SmartScreen warns when the installer is run.
- **Screen reader support on by default.** It is experimental and off, see [Accessibility](guide/the-window/accessibility.md).
- **Projects on another computer:** SSH, WSL and dev containers. The code is there and switched off.
