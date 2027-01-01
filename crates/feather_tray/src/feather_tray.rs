//! The tray application of Feather: an icon in the notification area whose popup opens projects
//! and installs, updates and rolls back the IDE.
//!
//! One program has several modes. The icon stays alive the whole session, so it is plain Win32
//! and starts everything heavier, the popup first of all, as a process of its own.
#![cfg(target_os = "windows")]

mod backend;
mod icon;
mod install;
mod installation;
mod popup;
mod processes;
mod projects;
mod releases;
mod tray_settings;

use std::{ffi::OsString, fs, path::PathBuf, process::ExitCode};

use anyhow::{Context as _, Result, bail};
use feather_background::{TRAY_SHOW_ICON, TRAY_WITH_IDE};
use gpui::Application;

use icon::IconStart;
use popup::Page;

/// The installer checks this name to know whether to start the icon again. Keep it equal to
/// `TrayMutex` in `crates/zed/resources/windows/zed.iss`.
const ICON_MUTEX: &str = "FeatherCode-Tray-Instance-Mutex";
const POPUP_MUTEX: &str = "FeatherCode-Tray-Popup-Mutex";
const INSTALL_MUTEX: &str = "FeatherCode-Tray-Install-Mutex";

const LARGEST_LOG_BYTES: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// Shows the icon until the session ends.
    Icon(IconStart),
    Popup(Page),
    /// Ends every other process of this program, and returns when they are gone.
    Quit,
    /// Prints the version of a newer release, if there is one.
    Check,
    /// Runs the installer that the given file describes.
    Install(PathBuf),
}

impl Mode {
    fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Self> {
        let mut arguments = arguments.into_iter();
        let Some(first) = arguments.next() else {
            return Ok(Self::Icon(IconStart::Direct));
        };
        let second = arguments.next();
        anyhow::ensure!(arguments.next().is_none(), "too many arguments");
        match (first.to_str(), second) {
            (Some(TRAY_WITH_IDE), None) => Ok(Self::Icon(IconStart::WithIde)),
            (Some(TRAY_SHOW_ICON), None) => Ok(Self::Icon(IconStart::ByCommand)),
            (Some("--popup"), None) => Ok(Self::Popup(Page::Tools)),
            (Some("--popup"), Some(page)) if page == "settings" => Ok(Self::Popup(Page::Settings)),
            (Some("--quit"), None) => Ok(Self::Quit),
            (Some("--check"), None) => Ok(Self::Check),
            (Some("--install"), Some(request)) => Ok(Self::Install(request.into())),
            _ => bail!("unknown arguments, starting with {first:?}"),
        }
    }

    fn writes_log(&self) -> bool {
        match self {
            Self::Icon(_) | Self::Popup(_) | Self::Install(_) => true,
            // The uninstaller runs `--quit`, and the output of `--check` is read by the icon.
            Self::Quit | Self::Check => false,
        }
    }
}

/// Runs the program with the arguments of this process. `application` is called for the popup.
pub fn run(application: impl FnOnce() -> Application) -> ExitCode {
    match run_mode(application) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("{error:#}");
            eprintln!("{error:#}");
            ExitCode::FAILURE
        }
    }
}

fn run_mode(application: impl FnOnce() -> Application) -> Result<()> {
    let mode = Mode::parse(std::env::args_os().skip(1))?;
    if mode.writes_log()
        && let Err(error) = start_log()
    {
        eprintln!("failed to start the log: {error:#}");
    }
    match mode {
        Mode::Icon(start) => icon::run(start),
        Mode::Popup(page) => popup::run(application(), page),
        Mode::Quit => processes::quit_other_instances(),
        Mode::Check => releases::print_newer_version(),
        Mode::Install(request) => install::run(&request),
    }
}

fn start_log() -> Result<()> {
    let path = paths::logs_dir().join("tray.log");
    fs::create_dir_all(paths::logs_dir())?;
    let is_too_large = fs::metadata(&path).is_ok_and(|log| log.len() > LARGEST_LOG_BYTES);
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    if is_too_large {
        file.set_len(0)?;
    }
    simplelog::WriteLogger::init(
        simplelog::LevelFilter::Info,
        simplelog::Config::default(),
        file,
    )?;
    Ok(())
}

/// The folder for what an update needs for a short time.
fn work_folder() -> PathBuf {
    paths::data_dir().join("tray")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(arguments: &[&str]) -> Result<Mode> {
        Mode::parse(arguments.iter().map(OsString::from))
    }

    #[test]
    fn the_arguments_choose_the_mode() -> Result<()> {
        assert_eq!(parse(&[])?, Mode::Icon(IconStart::Direct));
        assert_eq!(parse(&["--with-ide"])?, Mode::Icon(IconStart::WithIde));
        assert_eq!(parse(&["--show-icon"])?, Mode::Icon(IconStart::ByCommand));
        assert_eq!(parse(&["--popup"])?, Mode::Popup(Page::Tools));
        assert_eq!(
            parse(&["--popup", "settings"])?,
            Mode::Popup(Page::Settings)
        );
        assert_eq!(parse(&["--quit"])?, Mode::Quit);
        assert_eq!(parse(&["--check"])?, Mode::Check);
        assert_eq!(
            parse(&["--install", r"C:\Some Folder\install.json"])?,
            Mode::Install(PathBuf::from(r"C:\Some Folder\install.json"))
        );
        for wrong in [
            &["--install"][..],
            &["--popup", "other"],
            &["--quit", "now"],
            &["--with-ide", "now"],
            &["C:\\project"],
            &["--install", "a", "b"],
        ] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
        Ok(())
    }

    /// The installer names the same things in a language that cannot share a constant.
    #[test]
    fn the_installer_uses_the_same_names() -> Result<()> {
        let script = fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../zed/resources/windows/zed.iss"),
        )?;
        for name in [
            ICON_MUTEX,
            tray_settings::RUN_KEY,
            tray_settings::RUN_VALUE,
            feather_background::TRAY_PROGRAM,
        ] {
            assert!(script.contains(name), "{name}");
        }
        Ok(())
    }
}
