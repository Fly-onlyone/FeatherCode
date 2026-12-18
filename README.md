> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.
# Feather IDE

Feather IDE is a fast IDE for every language, with a JetBrains-style layout. It is in early development and runs on Windows 11 only for now. It is not affiliated with or endorsed by JetBrains.

### Features

- Efficiency mode: lowers CPU priority and power use while the IDE is in the background

### Building on Windows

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

The installer is written to `target/`. Releases are not code signed unless a signing certificate is configured.

### Contributing

Issues and pull requests are welcome at <https://github.com/Fly-onlyone/FeatherCode>.

### Licensing

Feather IDE is licensed under GPL-3.0-or-later, see [LICENSE-GPL](./LICENSE-GPL). GPUI (`crates/gpui`) is licensed under Apache-2.0, see [LICENSE-APACHE](./LICENSE-APACHE). Third-party and origin notices are in [NOTICE-FEATHER.md](./NOTICE-FEATHER.md).
