# Plan for the next release

What was found while 1.0.0 was tested and did not go into it. Planned as **1.0.1**, a release with repairs and a few small improvements. Tick an item when its change is on `feather`, and move what does not fit to [Later](#later).

What Feather does not do at all is in the guide, in [Known limits](guide/reference/known-limits.md).

## Faults to repair

- [ ] **An update that fails at its last files can leave no program behind.** The first one to repair.
  When one of the last three files stays locked for more than two seconds, for example by a virus scanner, the update is undone. That removes the folder `x64` or `arm64`, also when it was there before. The old `OpenConsole.exe` then has no place to go back to, the undoing stops, and `feathercode.exe` stays in the folder `old`. Feather has to be installed again. Read in the code, not seen; the same in the original editor.
  - Where: `Job::mkdir_if_exists` and `perform_update` in `crates/auto_update_helper/src/updater.rs`. The tests use a short list of steps of their own, so they do not cover it.
  - Done when: undoing removes only a folder that the update made, goes on after a step that fails, and a test with the real list of steps lets each step fail once and finds the old files in their places.
- [ ] **Accept Yours and Accept Theirs overwrite hand edits in a very long file without a question.** In files of normal size Feather asks first. Read in the code, not seen.
  - Where: `check_file` in `crates/feather_merge/src/conflicts_dialog.rs`. For a file that is too long to compare it answers "not edited".
  - Done when: such a file always gets the question, with a test.
- [ ] **The offer to restart for an update disappears** when the next automatic check fails, for example without a network. The same version is downloaded again later.
  - Where: `AutoUpdater::poll` in `crates/auto_update/src/auto_update.rs`. A failed automatic check sets the state to `Idle`, also after an update was installed.
  - Done when: an update that waits for the restart stays offered after a failed check, with a test.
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
- [ ] **A download of language support is checked only at its first address.** Feather asks for `https` and an allowed host, then follows redirects without asking again. The supported extensions come from Feather's own list, so the risk is small.
  - Where: `download_file` and `fetch` in `crates/extension_host/src/wasm_host/wit/since_v0_8_0.rs`; `feather_install.rs` beside it already follows redirects one by one.
  - Done when: each redirect of a confined extension must be `https` too, with a test that redirects to `http`. Release files of GitHub are redirected to another host and must still arrive.
- [ ] **Language support can get lost when its update fails twice**: the new folder cannot be moved into place, and the old one cannot be moved back. The only copy of the old version is then deleted, and Feather takes it for removed by you.
  - Where: `StagedExtension::swap_in` in `crates/extension_host/src/feather_install.rs`.
  - Done when: the staging folder stays as long as it holds the only copy, with a test.
- [ ] **A character that the encoding of a file does not know is changed without a word.** In a Windows-1252 file, `→` is saved as `&#8594;`. The same in the original editor.
  - Where: `encode_text` in `crates/file_content/src/file_content.rs` throws away the answer whether every character could be written.
  - Done when: saving asks first, with **Save as UTF-8** as one answer, and a test covers both answers.
- [ ] **Replace Selected and Exclude can act on a hit that a filter has hidden.** The selection stays on it although its row is gone.
  - Where: `Results::rebuild` and `under_selection` in `crates/feather_find/src/results.rs`.
  - Done when: a hidden hit loses the selection, with a test.
- [ ] **Comments of a review can go to another session of the same folder**, when both started from the same commit.
  - Where: `review_key` in `crates/feather_sessions/src/session_changes.rs` knows only the folder and the commit.
- [ ] **Vim mode: writing a part of a file crashes Feather in a window without a folder.** Type a line in a new file, then `:1w x.txt`. The text that was not saved is gone.
  - Where: `VimSave` with a range in `crates/vim/src/command.rs`, two `unwrap()` on the project and its first folder.
  - Done when: a message says why it cannot be written there, with a test.
- [ ] **The search in Settings opens the wrong option first.** Met by the owner: `zoom` opens **Zoomed Padding**, and **Mouse Wheel Zoom** is found but stands only behind **Scrolling** in the tree.
  - Where: `open_best_matching_nav_page` in `crates/settings_ui/src/settings_ui.rs` looks at the titles of the sections only. When none fits, it takes the first section of the tree with any hit.
  - The names of the options have to count too: a whole word before the start of a word, a name before a description. The tree has to show which rows hold hits and how many.
  - `zoom` should also find **Font Size**, so options need a few other words they are known by.
  - Done when: a test searches `zoom` and lands on **Mouse Wheel Zoom**.
- [ ] **Go to File misses files that are there.** Read in the code, not seen.
  - `cafe` does not find `café.txt`: a check of the letters drops the name before the search that ignores accents (`match_string_helper` in `crates/fuzzy_nucleo/src/strings.rs` and `path_match_helper` in `paths.rs`).
  - In a project with two folders, `backend/main` does not find `backend\main.rs`: the name of the folder is joined with `\`, the rest of the path with `/` (`path_match_helper`).
  - Done when: a test finds both.
- [ ] **Switching an exception breakpoint in the Breakpoints pane loses the choice at the next start**, also the one made in the Breakpoints dialog. The pane is shown only through **Pane Layout** of the Debug window.
  - Where: `serialize_exception_breakpoints` in `crates/debugger_ui/src/session/running/breakpoint_list.rs`. A `;` in the closure makes it save `null`.

### Smaller ones

| What happens | Where |
| --- | --- |
| New Project shows `cargo new` but runs `cargo init` when the folder exists already. | `render_preview` in `crates/feather_welcome/src/new_project.rs` |
| The list of line separators always starts on LF. `Enter` at once then converts a CRLF file. | `LineEndingSelectorDelegate::new` in `crates/line_ending_selector` |
| Switching between light and dark replaces one fixed theme by One Light and One Dark, and by the mode of Windows. | `set_mode` in `crates/theme_settings/src/settings.rs` |
| The snippets of a deleted snippet file stay until a restart. | `process_updates` in `crates/snippet_provider/src/lib.rs` |
| In the list of toolchains, the trash button takes the wrong row off the list while a search is typed. | `render_match` in `crates/toolchain_selector/src/toolchain_selector.rs` |
| In Feather's own question window, the keys for the first and the last button are swapped. | `select_first` and `select_last` in `crates/ui_prompt/src/ui_prompt.rs` |
| Debug console: accepting a completion for a name that is typed whole already doubles it, `countcount`. | `replace_range_for_completion` in `crates/debugger_ui/src/session/running/console.rs` |
| A data breakpoint set in the Memory View watches one byte less than selected. | `toggle_data_breakpoint` in `crates/debugger_ui/src/session/running/memory_view.rs` |
| Debug Adapter Logs keep the 9 oldest ended sessions and drop the newest. | `clean_sessions` in `crates/debugger_tools/src/dap_log.rs` |
| A web page given to an agent as `text/plain; charset=utf-8` is read as HTML: its lines are joined, and text in `<` `>` is lost. | `fetch_url_content` in `crates/agent_ui/src/mention_set.rs` |
| An Ollama model that is also in the settings, with only a name and a size, loses tools, images and thinking. | `merge_settings_into_models` in `crates/language_models/src/provider/ollama.rs` |
| Copilot Chat started without a network looks signed in, but shows no models until a restart. | `CopilotChat::new` in `crates/copilot_chat/src/copilot_chat.rs` |
| Links to Azure DevOps are wrong for the old address `vs-ssh.visualstudio.com`. | `parse_visualstudio_com_url` in `crates/git_hosting_providers/src/providers/azure.rs` |
| Markdown preview: escaped tags inside `<pre>` become real tags, and a link or style in HTML ends at the first inner tag. | `minify_node` in `crates/markdown/src/html/html_minifier.rs`, `parse_paragraph` in `html_parser.rs` |
| Vim mode: `dsb` and `dsB` remove the inner spaces, `ds)` and `ds}` keep them. | `delete_surrounds` in `crates/vim/src/surrounds.rs` |
| The SVG preview that follows the editor goes blank when the tab changes. | `subscribe_to_workspace` in `crates/svg_preview/src/svg_preview_view.rs` |
| Zooming out of an image more than 10 times as large as its tab makes it bigger. | `compute_fit_to_view_zoom` and `set_zoom` in `crates/image_viewer/src/image_viewer.rs` |
| "Clear current output" of the REPL leaves the results that stand in the line. | `clear_output_at_position` in `crates/repl/src/session.rs` |
| Closing the window with the keyboard can write two harmless error lines, "window not found". Seen in the virtual machine. | The library GPUI 0.3.0, `src/window.rs` |
| The list of licences is built without `--fail`, so a package without a known licence would go unnoticed. The log of the 1.0.0 build shows no complaint. | `$failFlag` in `script/generate-licenses.ps1`, the two values are swapped |

### Rare ones

Read in the code; each needs an unusual setup or another failure first.

| Area | What is wrong |
| --- | --- |
| Debugger | After an adapter died, a later request waits for ever (`TransportDelegate::connect` in `crates/dap/src/transport.rs`). |
| Debugger | Python: the old debugpy is deleted before the new one is downloaded, and attaching with only a port loses the port (`crates/dap_adapters/src/python.rs`). |
| Debugger | Go: Delve is installed although a running one is given. JavaScript: "up to date" is printed after a failed check (`go.rs`, `javascript.rs` there). |
| Debugger | Page Up below address 4096 jumps to the top of the memory; arrow keys stop on label rows of the frames and can leave a list that got shorter (`crates/debugger_ui/src/session/running`). |
| Models | A key that Windows could not store is shown as stored (`ApiKeyState::store` in `crates/language_model/src/api_key.rs`). |
| Models | Late refusals and error texts of the ChatGPT and Grok sign-ins, an unused setting for Grok, an untyped error of OpenCode, no streaming for names with `o1-` (`crates/openai_subscribed`, `x_ai_subscribed`, `x_ai`, `opencode`, `open_ai`). |
| Models | Reasoning entries after a repeated one are dropped (`crates/copilot_chat/src/model.rs`); marks of the inline assistant can be wrong while it writes (`crates/streaming_diff`). |
| Network | A proxy address that is refused goes into the log with its password (`proxy_user_agent_and_read_timeout` in `crates/reqwest_client/src/reqwest_client.rs`). |
| Network | The network rule `*.com` is accepted against its description (`HostPattern::parse` in `crates/http_proxy/src/allowlist.rs`). |
| Git | A failed `git init` says nothing (`crates/fs/src/fs.rs`); an error while saving hides what was pushed already (`push_commits` in `crates/git_ui/src/feather_push.rs`). |
| Git | A remote with a slash in its name is split wrongly (`crates/git_ui_core/src/worktree_service.rs`); no picture for a GitLab address with `+`. |
| Merge | Two quick clicks on a file with conflicts open two merge windows (`crates/feather_merge/src/merge_window.rs`). |
| Start page | After the saved groups could not be read, the next new group replaces them (`crates/feather_welcome/src/feather_welcome.rs`). |
| Python | A failed `venv` for PyLsp is taken for a good one; Pyrefly ignores a `pythonPath` from the settings (`crates/languages/src/python.rs`). |
| Files | A folder link inside another one is no longer watched when the outer one is deleted (`crates/fs/src/fs_watcher.rs`). |
| Crash reports | A full disk can replace a crash file by half a one (`crates/crashes/src/crashes.rs`). |
| Look | Sizes of the preview in search lists, icon theme pair after closing its list, tab list after closing a tab in it, dates in the future (`crates/picker`, `theme_selector`, `tab_switcher`, `time_format`). |

## Small improvements

- [ ] **A switch for the sessions of `claude -p`** in the list of agent sessions, wanted by the owner. Today they are left out, because Claude Code leaves them out of its own list and a script can make very many.
  - **View Options**, **Sessions of claude -p**, off by default, with a setting beside `agent.show_outside_sessions`. When it is on, these sessions are listed, opened and continued like the others.
  - Where: `ran_without_terminal` in `crates/feather_terminal_agents/src/claude_sessions.rs` drops them while the file is read. The entry of the list has to keep the mark instead, so that the switch works without reading all files again.
  - Many sessions must not bury the others: the number of rows for each project still holds.
  - Until then: with the environment variable `CLAUDE_CODE_ENTRYPOINT=sdk-ts`, `claude -p` marks its session like one of the Agent SDK, and Feather lists it (tried with Claude Code 2.1.358, not documented by Anthropic).
  - Done when: a test turns the switch on and off, and the page Agent sessions of the guide names it.
- [ ] **Open the guide on its own site**, <https://fly-3.gitbook.io/feather/>. The program still opens GitHub:
  - Pages of the guide: the Learn page (`GUIDE_URL` in `crates/feather_welcome/src/feather_welcome.rs`), the Debug window (`crates/debugger_ui/src/debugger_panel.rs`, line 68) and the edit prediction menu (`crates/edit_prediction_ui/src/edit_prediction_button.rs`, line 55).
  - The README instead of the guide: **Help**, **Documentation** (`crates/zed/src/zed/app_menus.rs`, `DOCS_URL` in `crates/zed/src/zed.rs`, `docs_url` in `crates/client/src/zed_urls.rs`, `ZED_DOCS_URL` in `crates/release_channel/src/lib.rs`).
  - Messages that say "for troubleshooting see": the page Troubleshooting of the guide fits better (`crates/zed/src/main.rs`, `crates/zed/src/zed.rs`, `crates/workspace/src/notifications.rs`).
  - The addresses of the site have no `.md`, and a `README.md` is the address of its folder. Keep the address in one place.
- [ ] **A background image**, missed by the owner. The JetBrains IDEs have it under **Appearance & Behavior**, **Appearance**, **Background Image**, described in [their help](https://www.jetbrains.com/help/idea/setting-background-image.html).
  - The dialog: the image (a file or a web address), the opacity from 0 to 100, one copy, scaled or tiled, the place of a single copy, mirrored or not, **This project only**, **Clear and Close**, and a preview.
  - Two images: one for the editor and the tool windows, one for the window without an open file.
  - Ways in: a button on the page Appearance, the command **Set Background Image**, and the right-click menu of an image in the Project window.
  - The image lies on the background colours and under the text. Every area paints a solid background today, so settle first where the image is drawn, and measure that scrolling and typing stay as fast as without one.
  - An image that cannot be read shows a message and no image. A web address is loaded only when the owner of the settings typed it, never from the settings of a project that is not trusted.
  - Done when: it is looked at in the virtual machine in a dark and a light theme, and the guide has a page for it.
- [ ] **Zoom the whole window**, wanted by the owner. **Zoom In** and the mouse wheel change only the code. The menus, tool windows and tabs follow the **UI Font** size, which stands in Settings only.
  - One zoom for everything, like the one of the JetBrains IDEs, in **View**, **Appearance**, with keys and with the size in percent while it changes. The menu entries of today have to say that they zoom the code.
  - The commands are there already: `IncreaseUiFontSize`, `DecreaseUiFontSize` and `ResetUiFontSize` in `crates/zed_actions/src/lib.rs`.
  - Done when: the text, the icons and the rows of every tool window grow with it, looked at in the virtual machine at 100, 125 and 150 percent.
- [ ] **Zoom with keys in the editor.** With the JetBrains keymap no key zooms in there: `Ctrl+=` and `Ctrl+-` unfold and fold, and `Ctrl+Shift+.` gives the selection to an agent, although `assets/keymaps/linux/jetbrains.json` wants to zoom with it.
  - Look up the keys that the JetBrains IDEs use on Windows today, bind them for the code and for the whole window, and show them in **View**, **Appearance**.
  - Decide whether `mouse_wheel_zoom` is on by default.
  - Done when: a test presses the keys in the editor, and the page Themes and density of the guide names them.
- [ ] **Status bar beside a Markdown preview.** When the preview has the focus, the status bar is nearly empty. Show the values of the file it belongs to.
- [ ] **Keymap page: say where a shortcut works in plain words.** It shows the raw text, such as `DatabaseGrid && not_editing`.
- [ ] **Command names with "Dock"**, such as "Toggle Left Dock". The rest of Feather says "tool window".
- [ ] **Texts in Settings with inner names**, such as "Whether invoking a panel's ToggleFocus action while it's already focused closes the panel". Say it in plain words, and "tool window" for "panel".
- [ ] **Agent Sessions in a narrow tool window:** the third number in its title is cut off.

## Not tested with the real thing yet

- [ ] **Codex.** Only Claude Code was tested with the real program.
- [ ] **A JetBrains IDE that opens what Feather wrote:** run configurations, changelists and shelves in RustRover.
- [ ] **Language servers and debug adapters in the virtual machine.** It has neither, so completion, usages and a debug session were tested only by the automatic tests.

## Later

- **Code-signed installers.** Until then Windows SmartScreen warns when the installer is run.
- **Screen reader support on by default.** It is experimental and off, see [Accessibility](guide/the-window/accessibility.md).
- **Projects on another computer:** SSH, WSL and dev containers. The code is there and switched off.
