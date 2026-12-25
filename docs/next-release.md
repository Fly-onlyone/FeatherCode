# Plan for the next release

What is still open after 1.0.1. Tick an item when its change is on `feather`, and move what does not fit to [Later](#later).

What Feather does not do at all is in the guide, in [Known limits](guide/reference/known-limits.md).

## Faults to repair

- [ ] **Closing a window with the keyboard can write two harmless error lines, "window not found".** Seen in the virtual machine.
  The cause is in the library: GPUI's `WindowsWindow` keeps its input callback while it is dropped, so the release of the key still arrives.
  - Where: the library GPUI 0.3.0, `WindowsWindow`.
- [ ] **Signing in to an MCP server can name the original editor.** Servers that take a client by its address get the one of the original project, `CIMD_URL` in `crates/context_server/src/oauth.rs`. Feather needs a page of its own for that, on a web host that serves it as JSON.

## Not tested with the real thing yet

- [ ] **Codex.** Only Claude Code was tested with the real program.
- [ ] **A JetBrains IDE that opens what Feather wrote:** run configurations, changelists and shelves in RustRover.
- [ ] **Language servers and debug adapters in the virtual machine.** It has neither, so completion, usages and a debug session were tested only by the automatic tests.

## Later

- **Code-signed installers.** Until then Windows SmartScreen warns when the installer is run.
- **Screen reader support on by default.** It is experimental and off, see [Accessibility](guide/the-window/accessibility.md).
- **Projects on another computer:** SSH, WSL and dev containers. The code is there and switched off.
