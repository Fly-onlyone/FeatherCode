//! The installed IDE: where its files are, which version it has, and the programs it consists of.

use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    ptr, slice, thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use feather_update::DatabaseBackups;
use semver::Version;
use util::command::new_std_command;
use windows::{
    Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
    core::{HSTRING, w},
};

use crate::processes;

pub const TRAY_PROGRAM: &str = "feathercode-tray.exe";

/// The link that `crates/zed/src/zed/open_listener.rs` opens the settings for.
const SETTINGS_LINK: &str = "feathercode://settings";

const CLOSE_INTERVAL: Duration = Duration::from_millis(250);
/// How long the IDE may take when a dialog waits for an answer or it is busy ending.
const CLOSE_LIMIT: Duration = Duration::from_secs(5 * 60);
/// How long its windows may stay open without a dialog, which is how a cancelled one looks.
const CLOSE_QUIET_LIMIT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installation {
    folder: PathBuf,
}

impl Installation {
    /// The installation whose `tools` folder this program runs from.
    pub fn of_this_program() -> Result<Self> {
        let program = std::env::current_exe()?;
        let folder = program
            .parent()
            .and_then(Path::parent)
            .with_context(|| format!("{} is not in an installation", program.display()))?;
        Ok(Self::at(folder))
    }

    pub fn at(folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    fn ide_program(&self) -> PathBuf {
        self.folder.join("feathercode.exe")
    }

    fn command_line_program(&self) -> PathBuf {
        self.folder.join("bin").join("feathercode.exe")
    }

    fn update_helper(&self) -> PathBuf {
        self.folder.join("tools").join("auto_update_helper.exe")
    }

    pub fn tray_program(&self) -> PathBuf {
        self.folder.join("tools").join(TRAY_PROGRAM)
    }

    pub fn installed_version(&self) -> Result<Version> {
        let program = self.ide_program();
        ensure!(
            program.is_file(),
            "Feather is not installed in {}",
            self.folder.display()
        );
        file_version(&program)?
            .parse()
            .with_context(|| format!("{} has no version", program.display()))
    }

    /// Whether the IDE is open, or the helper that it starts when it ends is still at work.
    pub fn ide_is_running(&self) -> Result<bool> {
        Ok(!processes::running(&self.ide_program())?.is_empty()
            || !processes::running(&self.update_helper())?.is_empty())
    }

    /// Closes the windows of the IDE the way a click on their close button does, and waits until
    /// it has ended. Returns `false` when it stays open, for example because the user cancelled
    /// the question about unsaved files.
    pub fn close_ide(&self) -> Result<bool> {
        let ide_windows = || -> Result<Vec<_>> {
            let process_ids = processes::running(&self.ide_program())?;
            let mut windows = processes::windows_of(&process_ids, processes::GPUI_WINDOW_CLASS)?;
            windows.retain(|window| processes::is_visible(*window));
            Ok(windows)
        };

        for window in ide_windows()? {
            processes::request_close(window);
        }
        let mut wait = CloseWait::new(Instant::now());
        while self.ide_is_running()? {
            let windows = ide_windows()?;
            let is_making_progress =
                windows.is_empty() || windows.iter().any(|window| !processes::is_enabled(*window));
            if wait.is_over(Instant::now(), is_making_progress) {
                return Ok(false);
            }
            thread::sleep(CLOSE_INTERVAL);
        }
        Ok(true)
    }

    /// Deletes an update that the IDE has downloaded and not yet applied. It would replace the
    /// version that is installed next.
    pub fn remove_pending_update(&self) -> Result<()> {
        for name in ["updates", "install"] {
            let folder = self.folder.join(name);
            match fs::remove_dir_all(&folder) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(error)
                        .with_context(|| format!("failed to delete {}", folder.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub fn open_command(&self) -> Command {
        let mut command = new_std_command(self.ide_program());
        command.current_dir(&self.folder);
        command
    }

    pub fn open_settings_command(&self) -> Command {
        let mut command = new_std_command(self.command_line_program());
        command.arg(SETTINGS_LINK);
        command
    }

    /// The command line program opens the folders in the running IDE, or starts it.
    pub fn open_project_command(&self, paths: &[PathBuf]) -> Command {
        let mut command = new_std_command(self.command_line_program());
        command.args(paths);
        command
    }

    pub fn show_folder_command(&self) -> Result<Command> {
        let windows_folder =
            std::env::var_os("SystemRoot").context("the Windows folder is not known")?;
        let mut command = new_std_command(PathBuf::from(windows_folder).join("explorer.exe"));
        command.arg(&self.folder);
        Ok(command)
    }

    /// The uninstaller asks before it removes anything.
    pub fn uninstall_command(&self) -> Result<Command> {
        let mut uninstallers = Vec::new();
        for entry in fs::read_dir(&self.folder)? {
            let entry = entry?;
            if is_uninstaller_name(&entry.file_name()) {
                uninstallers.push(entry.path());
            }
        }
        let Some(uninstaller) = uninstallers.into_iter().max() else {
            bail!("{} has no uninstaller", self.folder.display());
        };
        Ok(new_std_command(uninstaller))
    }

    /// Runs a downloaded installer over this installation. It shows its progress and asks
    /// nothing.
    pub fn installer_command(&self, installer: &Path, log_path: &Path) -> Command {
        let option = |name: &str, path: &Path| {
            let mut option = std::ffi::OsString::from(name);
            option.push(path);
            option
        };
        let mut command = new_std_command(installer);
        command
            .args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/NOCANCEL"])
            // As in the IDE's own update: an icon that the user deleted does not come back.
            .arg("/MERGETASKS=!desktopicon")
            .arg(option("/DIR=", &self.folder))
            .arg(option("/LOG=", log_path));
        command
    }
}

/// The copies of the IDE's database. They are shared with the IDE, which makes one before it
/// updates itself.
pub fn database_backups() -> DatabaseBackups {
    DatabaseBackups::new(paths::database_dir(), database_path())
}

pub fn database_path() -> PathBuf {
    db::db_path(paths::database_dir(), *release_channel::RELEASE_CHANNEL)
}

/// Starts a program that this one does not wait for.
pub fn start(command: &mut Command) -> Result<u32> {
    #[allow(
        clippy::disallowed_methods,
        reason = "called from a background thread, or in a process without an executor"
    )]
    let child = command.spawn();
    let child = child.with_context(|| {
        format!(
            "failed to start {}",
            Path::new(command.get_program()).display()
        )
    })?;
    Ok(child.id())
}

fn is_uninstaller_name(name: &OsStr) -> bool {
    let Some(name) = name.to_str().map(str::to_ascii_lowercase) else {
        return false;
    };
    name.strip_prefix("unins")
        .and_then(|rest| rest.strip_suffix(".exe"))
        .is_some_and(|number| number.len() == 3 && number.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Decides when a program that was asked to close is taken to stay open.
struct CloseWait {
    started: Instant,
    quiet_since: Instant,
}

impl CloseWait {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            quiet_since: now,
        }
    }

    fn is_over(&mut self, now: Instant, is_making_progress: bool) -> bool {
        if is_making_progress {
            self.quiet_since = now;
        }
        now.duration_since(self.started) >= CLOSE_LIMIT
            || now.duration_since(self.quiet_since) >= CLOSE_QUIET_LIMIT
    }
}

/// Reads the version string from the resources of a program, which has the pre-release part that
/// the four numbers of a Windows file version cannot hold.
fn file_version(program: &Path) -> Result<String> {
    let path = HSTRING::from(program.as_os_str());
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    let size = unsafe { GetFileVersionInfoSizeW(&path, None) };
    ensure!(size > 0, "{} has no version", program.display());
    // The block holds structures that start at multiples of four bytes.
    let mut block = vec![0u32; (size as usize).div_ceil(size_of::<u32>())];
    // SAFETY: `block` has room for `size` bytes.
    unsafe { GetFileVersionInfoW(&path, None, size, block.as_mut_ptr().cast()) }
        .with_context(|| format!("failed to read the version of {}", program.display()))?;

    let mut value = ptr::null_mut();
    let mut length = 0;
    // SAFETY: `block` was filled by the call above, and the other pointers are valid for writes.
    let found = unsafe {
        VerQueryValueW(
            block.as_ptr().cast(),
            // The language and character set that `crates/windows_resources` writes.
            w!("\\StringFileInfo\\040904b0\\FileVersion"),
            &mut value,
            &mut length,
        )
    };
    ensure!(
        found.as_bool() && !value.is_null() && length > 0,
        "{} has no version",
        program.display()
    );
    // SAFETY: for a string, `value` points to `length` UTF-16 characters inside `block`.
    let text = unsafe { slice::from_raw_parts(value.cast::<u16>(), length as usize) };
    Ok(String::from_utf16_lossy(text)
        .trim_end_matches('\0')
        .trim()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOLDER: &str = r"C:\Program Files\Feather (test)";

    fn installation() -> Installation {
        Installation::at(FOLDER)
    }

    fn arguments(command: &Command) -> Vec<&OsStr> {
        command.get_args().collect()
    }

    #[test]
    fn a_project_is_opened_with_one_argument_for_each_folder() {
        let command = installation().open_project_command(&[
            PathBuf::from(r"D:\My Projects\Größe & Co"),
            PathBuf::from(r"D:\other"),
        ]);
        assert_eq!(
            command.get_program(),
            r"C:\Program Files\Feather (test)\bin\feathercode.exe"
        );
        assert_eq!(
            arguments(&command),
            [r"D:\My Projects\Größe & Co", r"D:\other"]
        );
    }

    #[test]
    fn the_installer_runs_silently_over_the_same_folder() {
        let command = installation().installer_command(
            Path::new(r"C:\Users\Some One\tray\FeatherCode-1.0.0.exe"),
            Path::new(r"C:\Users\Some One\logs\installer.log"),
        );
        assert_eq!(
            command.get_program(),
            r"C:\Users\Some One\tray\FeatherCode-1.0.0.exe"
        );
        let arguments = arguments(&command);
        assert!(arguments.contains(&OsStr::new("/SILENT")));
        assert!(arguments.contains(&OsStr::new(r"/DIR=C:\Program Files\Feather (test)")));
        assert!(arguments.contains(&OsStr::new(r"/LOG=C:\Users\Some One\logs\installer.log")));
        // The installer would leave the files in the `install` folder for the update helper.
        assert!(!arguments.iter().any(|argument| {
            argument
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("update")
        }));
    }

    #[test]
    fn the_uninstaller_is_the_newest_one() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let installation = Installation::at(folder.path().join("Feather (test)"));
        fs::create_dir_all(installation.folder())?;
        assert!(installation.uninstall_command().is_err());

        for name in [
            "unins000.exe",
            "unins001.exe",
            "unins002.dat",
            "uninstall.exe",
        ] {
            fs::write(installation.folder().join(name), "")?;
        }
        let command = installation.uninstall_command()?;
        assert_eq!(
            Path::new(command.get_program()),
            installation.folder().join("unins001.exe")
        );
        assert_eq!(command.get_args().count(), 0);
        Ok(())
    }

    #[test]
    fn a_pending_update_is_removed() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let installation = Installation::at(folder.path());
        installation.remove_pending_update()?;

        fs::create_dir_all(folder.path().join("updates"))?;
        fs::write(folder.path().join("updates").join("versions.txt"), "1.0.0")?;
        fs::create_dir_all(folder.path().join("install").join("bin"))?;
        fs::create_dir_all(folder.path().join("tools"))?;
        installation.remove_pending_update()?;

        assert!(!folder.path().join("updates").exists());
        assert!(!folder.path().join("install").exists());
        assert!(folder.path().join("tools").exists());
        Ok(())
    }

    #[test]
    fn waiting_ends_after_a_cancelled_dialog_and_not_during_one() {
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);

        let mut cancelled = CloseWait::new(start);
        assert!(!cancelled.is_over(after(60), true));
        assert!(!cancelled.is_over(after(89), false));
        assert!(cancelled.is_over(after(90), false));

        let mut forgotten = CloseWait::new(start);
        assert!(!forgotten.is_over(after(299), true));
        assert!(forgotten.is_over(after(300), true));
    }

    #[test]
    fn the_version_comes_from_the_resources_of_the_program() -> Result<()> {
        let windows_folder = std::env::var_os("SystemRoot").context("no Windows folder")?;
        let library = PathBuf::from(windows_folder).join(r"System32\kernel32.dll");
        let version = file_version(&library)?;
        assert!(version.starts_with("10."), "{version}");

        let folder = tempfile::tempdir()?;
        assert!(Installation::at(folder.path()).installed_version().is_err());
        fs::write(folder.path().join("feathercode.exe"), "not a program")?;
        assert!(Installation::at(folder.path()).installed_version().is_err());
        Ok(())
    }
}
