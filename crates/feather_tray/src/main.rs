#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// The platform is created here and not in the library: it needs version 6 of the common controls,
// which only a program with a manifest gets, and the library's tests have none.
#[cfg(target_os = "windows")]
fn main() -> std::process::ExitCode {
    feather_tray::run(gpui_platform::application)
}

#[cfg(not(target_os = "windows"))]
fn main() {}
