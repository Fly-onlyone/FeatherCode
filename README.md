> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

<p align="center">
  <img src="crates/zed/resources/app-icon.png" alt="Feather icon" width="128" height="128">
</p>

<h1 align="center">Feather</h1>

<p align="center">A fast, lightweight IDE for every language, with the layout and workflows of JetBrains IDEs.</p>

Feather runs on 64-bit Windows 11. It is not affiliated with or endorsed by JetBrains.

**[User guide](docs/guide/README.md)**: install, first project, coming from a JetBrains IDE, databases, HTTP client, agents and troubleshooting.

## Contents

- [Install](#install)
- [Features](#features)
- [Roadmap](#roadmap)
- [Performance](#performance)
- [Building on Windows](#building-on-windows)
- [Contributing](#contributing)
- [Licensing](#licensing)

## Install

Download `FeatherCode-x86_64.exe` from the [latest release](https://github.com/Fly-onlyone/FeatherCode/releases/latest) and run it. It installs for your user only and needs no administrator. The installer is not code signed yet, so Windows SmartScreen warns about an unknown publisher: choose "More info", then "Run anyway". The release has the SHA-256 checksum, and [Building on Windows](#building-on-windows) shows how to check that the file was built from this repository.

Feather updates itself from later releases. The tray application can go back to an older version, after which Feather does not update itself until you update by hand or a new release is published.

## Features

- **Every language through language servers.** Highlighting, completion, navigation, diagnostics and formatting come from the Language Server Protocol, so no language needs its own edition of the IDE. Support for twenty more languages, from Java and C# to Vue and Terraform, installs itself when you open a file.
- **IntelliJ keymap by default.** The shortcuts of the default JetBrains Windows keymap work out of the box; other base keymaps stay selectable.
- **The window layout of JetBrains IDEs.** Tool-window stripes, a main toolbar, Search Everywhere, Recent Files, Find in Files and a Settings dialog, built from Material components. Stripe buttons can be dragged to another side or half, two tool windows share a side, unpinned ones hide by themselves, and a Notifications window keeps every message.
- **Welcome screen and New Project.** A window without a project lists the recent ones with their branches. "New Project" creates an empty, Rust, Python, Node.js, Go or shell project with the programs on your computer, shows each command before it runs, and never writes over a file.
- **`.idea` is the project format.** Modules, excluded folders, code styles, interpreters and Git roots come from the files your JetBrains IDE wrote. Feather keeps its own project settings in `.idea/feather.xml` and leaves every byte it does not own as it is.
- **File templates and scratch files.** "New" in the project tree (Alt+Insert) creates files from your templates and those in `.idea/fileTemplates`, with the variables and `#if` blocks of JetBrains templates; a settings page edits them. Scratch files (Ctrl+Alt+Shift+Insert) hold code that belongs to no project.
- **A Project window as in JetBrains IDEs.** The right-click menu in its order, search by typing, views for project, open and changed files, external libraries with their versions, Move, Copy and Safe Delete with dialogs, and the question "This Window" or "New Window" when you open another project. [More in the user guide](docs/guide/the-window/project-window.md).
- **Run configurations shared with JetBrains IDEs.** The configurations of `.idea/workspace.xml`, `.idea/runConfigurations` and `.run` run and debug from the toolbar: Cargo, Python, Node.js, npm, shell scripts, Go, and compounds of these. The dialog writes only the values you change, has Modify options, and a type Feather cannot run is listed and never touched.
- **Run window with a test tree.** Each run has a tab with its command line, output and exit code; tabs can stand side by side, and you step through the file links of a stack trace. The tests of `cargo test`, nextest, pytest, unittest, Node.js, Jest, Vitest, Mocha, bun and Go appear as a tree with the output of each test, also from npm scripts for the JavaScript tools. Results can be sorted, exported, imported and opened again from a history.
- **Your JetBrains keys and colors.** "Import JetBrains Settings" (welcome page, Settings dialog or command palette) takes over the keymap, the editor color scheme and the UI density of an IDE installed on the computer, shows what has no counterpart before anything changes, and keeps your own keymap entries.
- **A JetBrains look from the first start.** Material Oceanic theme, Inter for the interface, JetBrains Mono for code, the spacing of a JetBrains IDE and Material file icons, with nothing to configure. "UI Density" in the settings has the Compact mode as well.
- **Colors that show the structure.** Brackets and indentation levels have colors of their own, wrong indentation is marked, and Ctrl+right-click or Alt+right-click highlights the scope around the click.
- **Material themes.** Dark and light Material themes and a few other free palettes, each with a normal and a contrast variant where they differ. The `accent_color` setting recolors the accent of any theme. File and folder icons stay legible in one color; languages and tools get a letter badge instead of a logo.
- **Structure, TODO and Bookmarks tool windows.** Structure (Alt+7) shows the symbols of the current file. TODO lists the comments that contain TODO or FIXME, or the patterns you set, for the project or the current file. Bookmarks (Alt+2) lists your bookmarks by file, with descriptions you can edit.
- **The Git log as a tool window.** Alt+9 opens the graph with its branches, filters for text, author, date and path that Git itself applies, and the actions of the log: check out, cherry-pick, revert, reset, merge, rebase, compare and push up to a commit. Whatever can lose work asks first and names the files, and an operation that stops at a conflict can be continued, skipped or aborted. A project with several repositories has one log with all of them, and each action stays in the repository of its commit.
- **Branches, Push and Update as in JetBrains IDEs.** The branch widget lists recent, local and remote branches and tags, each with its actions and its incoming and outgoing commits. Ctrl+Shift+K shows the commits before they are pushed. Ctrl+T updates every repository of the project and keeps uncommitted changes in a stash or on the shelf. The Git menu has Merge, Rebase and Pull with their options.
- **History you can still change.** For commits that are not pushed the log edits messages, squashes, drops and undoes commits, takes files out into a commit of their own, and rebases interactively in a dialog with a preview. Uncommitted changes stay, and every edit can be taken back. The stashes are a tab of the Commit window.
- **Conflicts in three panes.** After a merge, rebase, cherry-pick, stash or unshelve with conflicts, a dialog lists the files. You take one side, or merge the file with yours, the result and theirs beside each other. The file keeps its encoding and its line separators.
- **A debugger laid out as in JetBrains IDEs.** Frames and variables side by side, Evaluate Expression, a Breakpoints dialog with conditions, logging and temporary breakpoints, and Run to Cursor from the gutter.
- **Debugger, terminal and Git built in.** Debugging runs on the Debug Adapter Protocol; the terminal and the Commit window are part of the window. The terminal opens a tab with any shell it finds on the computer. In PowerShell and Git Bash it offers commands, options, files and branches while you type.
- **Commits as in JetBrains IDEs.** Tick files, chunks or single lines, in the list or in the difference, commit them with hooks, checks, amend, sign-off and a message history, or put them on the shelf. Patches can be made and applied. Changelists and shelf are the ones of your JetBrains IDE, in both directions. What you staged elsewhere stays staged. `"git_panel": { "commit_window": false }` brings back the Git panel.
- **Database tools.** The data sources of `.idea/dataSources.xml` for PostgreSQL, MySQL, MariaDB and SQLite, with their tables and columns in a tree. Consoles run the statement at the cursor (Ctrl+Enter), complete names from the schema and can hold a transaction open. Results appear in a grid that you filter, sort, edit and export; Preview shows your changes as SQL, and nothing is written until you submit them. Explain Plan and Explain Analyse show a tree, Copy Table to shows its statements before it runs, and a diagram of tables and their foreign keys can be saved as SVG. Passwords stay in Windows Credential Manager, and nothing connects by itself or in a project you do not trust.
- **HTTP client.** Runs the `.http` and `.rest` files of JetBrains IDEs: requests with variables, environments, tests and scripts, GraphQL, WebSocket, gRPC and event streams. A mark beside each request sends it, and the HTTP Client window shows the formatted response with its headers, times, tests and redirects. Request files complete variables, headers and script functions, and a cURL command, an address in the code or an endpoint of an OpenAPI file becomes a request. Scripts cannot start programs or read your files, and nothing is sent from a project you do not trust.
- **AI agents, local only.** An agent panel that runs external agents through the Agent Client Protocol with the model provider you configure. An agent without work ends after ten minutes to free its memory, and your next message continues the same conversation.
- **Agents in a terminal.** Claude Code, Codex, Gemini CLI, GitHub Copilot CLI and OpenCode also start in a terminal of the agent panel when they are installed. Claude Code and Codex show there whether they work, wait for you or are done, with the same notifications, and continue their conversation after a restart.
- **Agent sessions with a way back.** "New Session" starts the agent you used last at once, or a preset with its model, mode and first text. "In a New Worktree…" gives an agent a task, a branch and a worktree of its own. Each session shows how many lines it changed. You review them as a diff, write comments on lines that go back to the agent, and merge, squash or apply the result. Conflicts and changes in the same files are found before anything happens.
- **Close the window, the agents finish.** Agents that still work go on without a window. When they and the commands they started are done, Feather ends them and itself, so no process stays behind. An agent with a scheduled job stays until you stop it. A notification brings you back when one needs an answer, and opening the project shows its window again with the live session.
- **Tray application.** An icon in the notification area opens recent and pinned projects, installs updates, goes back to an older version, and shows the agents that work without a window. Every download is checked against its SHA-256 digest. With automatic updates off, it asks GitHub only when you open its Tools tab.
- **Local History, also without Git.** Feather keeps the versions of your project files for five days: at each save, at each change from outside, and before a Git operation, an agent or a deletion can take work away. Compare and bring back a file, a folder, a selection or a single change. Secrets and ignored files are never kept, and it can be switched off.
- **Backup and Sync through one file.** Settings, keymap, themes, snippets and tasks stay the same on all your computers through a zip archive in a folder you choose, such as one that a cloud service keeps in sync. Off by default; passwords, API keys and connections are left out.
- **No account, no usage tracking.** There is no sign-in, and no usage data is collected. Crash reports are off until you turn them on; they then go to Sentry, which stores them in the United States. Updates are read from this repository's GitHub Releases.

## Roadmap

- Code-signed installers.

## Performance

Feather is built to start quickly and stay light. While it sits in the background it lowers its own CPU priority and power use, and returns to full speed the moment its window is focused.

## Building on Windows

Install these first:

- [Rust](https://rustup.rs/) through rustup (the toolchain version is pinned in `rust-toolchain.toml`).
- Visual Studio, or the Visual Studio Build Tools with the "Desktop development with C++" workload, including the components `MSVC Build Tools for x64/x86 (Latest)` and `C++ Spectre-mitigated libraries for x64/x86 (Latest MSVC)` (on Visual Studio 2022 and older: `MSVC v*** - VS YYYY C++ x64/x86 build tools` and the matching Spectre-mitigated libs). With the Build Tools only, start the build from the Developer shell in the Start menu.
- The Windows 11 or 10 SDK, at least version 10.0.20348.0.
- [CMake](https://cmake.org/download), on `PATH` (the one in Visual Studio's "C++ CMake tools for Windows" component also works if you add its `bin` folder to `PATH`).
- Git, with long paths enabled: `git config --system core.longpaths true`.

Do not set the `RUSTFLAGS` environment variable: it replaces the flags in `.cargo/config.toml` and breaks the build.

Run the IDE from source:

```
cargo run --release
```

Build the installer (needs [Inno Setup 6](https://jrsoftware.org/isinfo.php) and the Windows SDK):

```
script/bundle-windows.ps1
```

The installer is written to `target/`. Releases are not code signed unless a signing certificate is configured. Check that a downloaded installer was built by this repository's workflow with:

```
gh attestation verify FeatherCode-x86_64.exe --repo Fly-onlyone/FeatherCode
```

## Contributing

Issues and pull requests are welcome at <https://github.com/Fly-onlyone/FeatherCode>. A pull request must pass `cargo fmt --all -- --check`, `script/clippy.ps1`, the tests named in [checks.yml](./.github/workflows/checks.yml) and a secret scan.

## Licensing

Feather is licensed under GPL-3.0-or-later, see [LICENSE-GPL](./LICENSE-GPL). The GPUI framework it is built on is licensed under Apache-2.0, see [LICENSE-APACHE](./LICENSE-APACHE). Third-party and origin notices are in [NOTICE-FEATHER.md](./NOTICE-FEATHER.md).
