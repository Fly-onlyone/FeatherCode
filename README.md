> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

<p align="center">
  <img src="crates/zed/resources/app-icon.png" alt="Feather icon" width="128" height="128">
</p>

<h1 align="center">Feather</h1>

<p align="center">A fast, lightweight IDE for every language, with the layout and workflows of JetBrains IDEs.</p>

Feather runs on 64-bit Windows 11. It is not affiliated with or endorsed by JetBrains.

**[User guide](https://fly-3.gitbook.io/feather/)**, in [`docs/guide`](docs/guide): install, first project, coming from a JetBrains IDE, every area below, [known limits](https://fly-3.gitbook.io/feather/reference/known-limits) and troubleshooting.

## Contents

- [Install](#install)
- [Features](#features)
- [Roadmap](#roadmap)
- [Performance](#performance)
- [Building on Windows](#building-on-windows)
- [Contributing](#contributing)
- [Licensing](#licensing)

## Install

1. Download `FeatherCode-x86_64.exe` from the [latest release](https://github.com/Fly-onlyone/FeatherCode/releases/latest).
2. Run it. Windows SmartScreen warns about an unknown publisher, because the installer is not code signed yet: choose "More info", then "Run anyway".
3. Follow the wizard. Feather installs for your user only and needs no administrator.

The release page has the SHA-256 checksum, and [Building on Windows](#building-on-windows) shows how to check that the file was built from this repository. Feather updates itself from later releases. More in [Install](https://fly-3.gitbook.io/feather/getting-started/install) and [Updating](https://fly-3.gitbook.io/feather/getting-started/updating).

## Features

- **Your JetBrains projects and habits:** run configurations, changelists, shelves, data sources and file templates come from `.idea`, with the JetBrains keymap and an import of your settings. [Coming from a JetBrains IDE](https://fly-3.gitbook.io/feather/getting-started/coming-from-jetbrains)
- **Every language through language servers:** highlighting, completion, navigation, refactorings and formatting. [Languages](https://fly-3.gitbook.io/feather/editing/languages)
- **A window as in JetBrains IDEs:** tool windows that dock, float or get a window of their own, editor tabs in separate windows, Material themes, a background image, a zoom for the whole window and a Settings dialog. [The window](https://fly-3.gitbook.io/feather/the-window)
- **Find and navigate:** Search Everywhere, the Switcher, Find and Replace in Files, usages, hierarchies, structure, bookmarks, TODO and problems. [Search](https://fly-3.gitbook.io/feather/the-window/search)
- **Editing:** live templates, file templates, scratch files, and Local History that also works without Git. [Editing](https://fly-3.gitbook.io/feather/editing)
- **Run and debug:** run configurations, a test tree with history and export, and a debugger with a breakpoints dialog. [Run and debug](https://fly-3.gitbook.io/feather/run-and-debug)
- **Terminal:** every shell on the computer, with command completion in PowerShell and Git Bash. [Terminal](https://fly-3.gitbook.io/feather/run-and-debug/terminal)
- **Git:** commits of single lines, changelists, shelf and stash, one log for several repositories, interactive rebase, worktrees and conflicts in three panes. [Git](https://fly-3.gitbook.io/feather/git)
- **Databases:** PostgreSQL, MySQL, MariaDB and SQLite with consoles, editable tables, import, export and diagrams. [Databases](https://fly-3.gitbook.io/feather/databases)
- **HTTP client:** `.http` files with environments, scripts and tests, history, cookies, cURL and OpenAPI. [HTTP client](https://fly-3.gitbook.io/feather/http-client)
- **AI agents:** sessions in a chat view or a terminal, each on a branch of its own if you like, with review of the changes. They finish their work after you close the window, and Claude Code in a terminal can check, format and rename code through Feather. [AI agents](https://fly-3.gitbook.io/feather/agents)
- **Tray application:** recent projects, updates, the way back to an older version, and the agents that still work. [Tray application](https://fly-3.gitbook.io/feather/tray)
- **Private by default:** no account, no usage tracking, crash reports off until you turn them on, and optional [Backup and Sync](https://fly-3.gitbook.io/feather/reference/backup-and-sync) through one file. [Privacy](https://fly-3.gitbook.io/feather/reference/privacy)

## Roadmap

- After 1.1.0: [what is open for the next release](docs/next-release.md).
- Code-signed installers.

## Performance

Feather is built to start quickly and stay light. While it sits in the background it uses less power, and returns to full speed the moment its window is focused.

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
