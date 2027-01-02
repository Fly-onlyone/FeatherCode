# Plan for the next release

What is still open after 1.1.0. Tick an item when its change is on `feather`, and move what does not fit to [Later](#later).

What Feather does not do at all is in the guide, in [Known limits](guide/reference/known-limits.md).

## Planned after the agent features: a Packages tool window

Feather only lists packages, under **External Libraries**, and completes versions in `package.json`. A tool window shall manage them, as Python Packages in PyCharm, NuGet in Rider and the Cargo window in RustRover do.

- [ ] **The list:** the packages of each project in the window, with the version that is installed, the newest one, and whether the project asks for it itself. A filter for those with an update.
- [ ] **Details:** what the package is, its license, its page and its source, and a list of versions to choose from.
- [ ] **Search in the registry,** then **Install**, also as a development dependency.
- [ ] **Update** one or all, and **Remove**. Each runs the command of the project's own package manager in the Run window, so that nothing is done which the user cannot see. Feather does not edit the files itself.
- [ ] **In the file:** a newer version is marked in the manifest, with a quick fix that updates it.
- [ ] **Four groups from the start:**

  | Group | Files | Commands | Registry |
  | --- | --- | --- | --- |
  | Cargo | `Cargo.toml`, `Cargo.lock`, workspaces | `cargo add`, `update`, `remove` | crates.io |
  | npm, pnpm, Yarn | `package.json` and the lock file, which names the manager | the manager's own | npm |
  | pip and uv | `pyproject.toml`, `requirements.txt`, the environment | `uv add`, `uv remove`, `pip install`, `pip uninstall` | PyPI, which has no search: look up by name |
  | NuGet and Go | `.csproj`, `Directory.Packages.props`, `go.mod` | `dotnet add package`, `go get` | nuget.org, the Go module proxy, which has no search |

- [ ] **Privacy:** Feather asks a registry only while the window or a manifest is open, and the page [Privacy](guide/reference/privacy.md) names the four hosts. Registries of a company from the settings of the package manager must work or be left out, never replaced by the public one.

## Faults to repair

- [ ] **First in 1.1.1: Feather asks before it ends a working agent, whatever way closes its project.** Another folder opened with **This Window** ends the agent at once and without a question. The session can be resumed, but the turn is lost. The same happens in 1.0.1.
  - Seen in the virtual machine, in 1.0.1 and in 1.1.0: This Window with an agent at work in a terminal.
  - Tried, and right: closing the window lets the agent go on, and **Exit** asks.
  - Not tried: **Close Project**, and closing a worktree in the worktree picker. By the code both go the same way without a question. Also not tried: a chat session instead of a terminal, and a session that is kept but idle, which once ended and once went on.
  - Where: `may_close` in `crates/workspace/src/feather_hidden_windows.rs` answers yes for `CloseIntent::ReplaceWindow`; `open_project_as` in `feather_open_project.rs` and `remove` in `multi_workspace.rs` take the project out of the window.
- [ ] **Closing a window with the keyboard can write two harmless error lines, "window not found".** Seen in the virtual machine.
  The cause is in the library: GPUI's `WindowsWindow` keeps its input callback while it is dropped, so the release of the key still arrives.
  - Where: the library GPUI 0.3.0, `WindowsWindow`.
- [ ] **View, Active Editor marks nothing.** Soft wrap, line numbers and the others hold for one editor, and the menus are made before one is chosen. JetBrains IDEs mark what is on.
- [ ] **Questions, messages and the count of Find have no name for UI Automation,** so a screen reader does not read them.
- [ ] **A large zoom in a low window** leaves little of the Commit window: the unversioned files can be out of sight.
- [ ] **Signing in to an MCP server can name the original editor.** Servers that take a client by its address get the one of the original project, `CIMD_URL` in `crates/context_server/src/oauth.rs`. Feather needs a page of its own for that, on a web host that serves it as JSON.
- [ ] **A session that a script started and that waits for the trust question does not count as needing attention,** so nobody sees in the list that it waits.
- [ ] **In a narrow list of sessions the time of a pause pushes the name out,** down to an ellipsis.
- [ ] **A refused `--new-session <folder> --worktree`** in a folder without Git leaves an empty project in the list of sessions.
- [ ] **The title bar leaves the branch name out too early** in a narrow window, where a short name still has room.
- [ ] **A long name in the status bar, such as that of a Python interpreter, pushes the icons at its end out of a narrow window.** The name has to give way first.
- [ ] **View, Appearance, Zoom names the older keys,** not `Ctrl+=`, `Ctrl+-` and `Ctrl+0`. Both work.
- [ ] **The Debug Console for Python offers the names with underscores first,** before the members of an object.
- [ ] **The message about projects on another computer names version 1.0.** It is `REMOTE_PROJECTS_UNAVAILABLE` in `crates/util/src/util.rs`, and needs no number.
- [ ] **An HTTP request in a project that is not trusted gives the wrong reason.** Nothing is sent, as it should be, but the notice says that Feather does not know how to run the file.
- [ ] **A long notice above a narrow editor is cut off** without a sign that it goes on, as the one about a large file.
- [ ] **The search in Customize Toolbar shows nothing at all** when no action fits.
- [ ] **A tool window can be dragged down to 6 pixels,** where nobody finds it any more.
- **Questions in the look of the theme.** Feather asks with the dialogs of Windows, which stay light beside a dark theme. The setting `use_system_prompts` set to `false` shows its own, in the colors of the theme. Before that becomes the default, every question has to be tried with them: keyboard, long texts, closing the window, and the tests in the virtual machine that press the buttons of the Windows dialogs.

## What the JetBrains IDEs have and Feather has not

Found by a comparison with their online help. The more a daily user would miss it, the higher it stands.

| Where in the JetBrains IDEs | What is missing |
| --- | --- |
| View, Appearance | Distraction Free Mode, Zen Mode and Presentation Mode. |
| Editor, General, Editor Tabs | Tabs at another side or in several rows, sorted by name, new ones at the end. |
| Appearance & Behavior, Notifications | For each group: a balloon, only the list, or nothing; a sound. |
| System Settings, Autosave | Saving when the window is left **and** after some idle seconds. |
| Editor, File Encodings | An encoding for the project and for a folder, and the BOM of new files. |
| Editor, General, Auto Import | Optimize imports while typing, add them on paste, exclude names. |
| Version Control, Confirmation | Restore the open files of a branch when it is checked out. |
| Tools, External Tools | A program with a shortcut and the current file as its argument. |
| Editor, General, Smart Keys | `Tab` jumps behind a closing bracket, reformat on paste, `CamelHumps` as a switch. |
| Editor, General, Code Folding | Fold imports, comments or bodies when a file is opened. |
| Editor, Inspections | Profiles, and a severity for each inspection. |
| Smaller ones | Method separators, rendered comments, case and order of the completion, a list of intentions, rich text copy, TODO over several lines, a bold weight, own menus, quick lists, path variables, a color for each project, a default folder for projects, the login of a proxy, external diff tools. |

## Not tested with the real thing yet

- [ ] **Codex.** Only Claude Code was tested with the real program.
- [ ] **A JetBrains IDE that opens what Feather wrote:** run configurations, changelists and shelves in RustRover.
- [ ] **Debugging JavaScript and TypeScript**, and Rust with the MSVC toolchain. TypeScript, JSON, Python and Rust were tried in the virtual machine with their real servers, Python and Rust with a real debugger.

## Later

- **Code-signed installers.** Until then Windows SmartScreen warns when the installer is run.
- **Screen reader support on by default.** It is experimental and off, see [Accessibility](guide/the-window/accessibility.md).
- **Projects on another computer:** SSH, WSL and dev containers. The code is there and switched off. The [code tools](guide/agents/code-tools.md) need it too.
- **Code tools for more agents:** the chat view, Codex and the other agents in a terminal. The same relay can serve them.
- **Code tools for Claude Code sessions that Feather did not start,** once they open as tabs of Feather.
- **Code tools after `/bg`.** A session sent to the background loses them when its terminal closes.
- **More code tools:** find references, and start a run configuration.
- **`keep_session_running` for agents in the chat view.** The switch of the user works there already.
- **A kept session from a script:** an option of `--new-session`.
- **The pause at a usage limit for more sessions.** Feather shows it, and keeps the computer awake for it, only for Claude Code in its own terminals. In the chat view the turn ends with an error that has the time of the reset (`data.resetsAt`), and nothing goes on by itself. A session outside Feather most likely shows as idle. Codex reports no limit.
- **Sleep, hibernate or shut down when all agents are done,** planned for 1.2.0. It builds on what Feather now knows about pauses.
