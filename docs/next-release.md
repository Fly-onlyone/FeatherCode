# Plan for the next release

What is still open after 1.0.1. Tick an item when its change is on `feather`, and move what does not fit to [Later](#later).

What Feather does not do at all is in the guide, in [Known limits](guide/reference/known-limits.md).

## Faults to repair

- [ ] **Closing a window with the keyboard can write two harmless error lines, "window not found".** Seen in the virtual machine.
  The cause is in the library: GPUI's `WindowsWindow` keeps its input callback while it is dropped, so the release of the key still arrives.
  - Where: the library GPUI 0.3.0, `WindowsWindow`.
- [ ] **Signing in to an MCP server can name the original editor.** Servers that take a client by its address get the one of the original project, `CIMD_URL` in `crates/context_server/src/oauth.rs`. Feather needs a page of its own for that, on a web host that serves it as JSON.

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
- **Projects on another computer:** SSH, WSL and dev containers. The code is there and switched off.
