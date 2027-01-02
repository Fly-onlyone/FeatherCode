use std::{
    ffi::{OsStr, OsString},
    io::Write as _,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        System::RestartManager::{
            CCH_RM_SESSION_KEY, RmEndSession, RmGetList, RmRegisterResources, RmShutdown,
            RmStartSession,
        },
        UI::WindowsAndMessaging::PostMessageW,
    },
    core::{PCWSTR, PWSTR},
};

use crate::windows_impl::WM_JOB_UPDATED;

/// How long a file may stay locked before the update is undone. A virus scanner needs some seconds
/// to read the new program.
const APPLY_LIMIT: Duration = Duration::from_secs(10);
/// Longer, because giving up here leaves files of two versions in place.
const UNDO_LIMIT: Duration = Duration::from_secs(30);
const RETRY_INTERVAL: Duration = Duration::from_millis(50);
const OTHER_UPDATE_LIMIT: Duration = Duration::from_secs(120);

pub(crate) const PROGRAM: &str = "feathercode.exe";
/// The access right `DELETE` of Windows, which moving a file needs.
const DELETE_ACCESS: u32 = 0x0001_0000;

/// How the messages about an update that left the old version in place begin.
const RESTORED: &str = "Feather was not updated. The version you had is back.";
const UNTOUCHED: &str = "Feather was not updated. Nothing was changed.";
const NOT_STARTED: &str = "Failed to launch Feather after update";

/// A step on a file that failed. The log has the whole step, the user reads the name of the file.
#[derive(Debug)]
struct FileStep {
    step: String,
    file: String,
}

impl FileStep {
    fn new(step: String, file: &Path) -> Self {
        let file = file.file_name().unwrap_or(file.as_os_str());
        Self {
            step,
            file: file.to_string_lossy().into_owned(),
        }
    }
}

impl std::fmt::Display for FileStep {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.step)
    }
}

/// What to tell the user about an update that failed. The error itself belongs into the log.
pub(crate) fn user_message(error: &anyhow::Error, log_file: &Path) -> String {
    let outermost = error.to_string();
    let message = if outermost == RESTORED || outermost == UNTOUCHED {
        format!(
            "Feather was not updated.\n\n{}\n\nThe version from before is in place and works.",
            reason(error)
        )
    } else if outermost == NOT_STARTED {
        "Feather was updated, but it did not start. Start it yourself.".to_string()
    } else if outermost.starts_with("Feather was not updated") {
        // These are written for the user.
        outermost
    } else {
        format!("Feather was not updated.\n\n{}", reason(error))
    };
    format!(
        "{message}\n\nDetails are in the log:\n{}",
        log_file.display()
    )
}

fn reason(error: &anyhow::Error) -> String {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    const HANDLE_DISK_FULL: i32 = 39;
    const DISK_FULL: i32 = 112;

    let code = error
        .downcast_ref::<std::io::Error>()
        .and_then(std::io::Error::raw_os_error);
    let file = error.downcast_ref::<FileStep>().map(|step| &step.file);
    match (code, file) {
        (Some(HANDLE_DISK_FULL | DISK_FULL), _) => {
            "The disk is full. Free some space, then try again.".to_string()
        }
        (Some(SHARING_VIOLATION | LOCK_VIOLATION), Some(file)) => {
            format!("Another program uses {file}. Close it, then try again.")
        }
        (Some(ACCESS_DENIED), Some(file)) => format!(
            "Windows did not allow to replace {file}. Close the programs that may use it, \
             then try again."
        ),
        (_, Some(file)) => {
            format!("{file} could not be replaced. Restart the computer, then try again.")
        }
        (_, None) => "Restart the computer, then try again.".to_string(),
    }
}

struct UpdatedFile {
    /// Where it is in the folder of the app, and below `install` and `old`.
    path: &'static str,
    /// Whether every version has it.
    is_required: bool,
}

/// Feather: the program is the last one, and is replaced in one move. When the helper is ended half
/// way, for example because Windows shuts down, there is a program that starts, and `updates` still
/// asks for the update.
static FILES: [UpdatedFile; 7] = [
    UpdatedFile::required("bin\\feathercode.exe"),
    UpdatedFile::required("bin\\feathercode"),
    // TODO: remove after a few weeks once everyone is on the new version and this file never exists
    UpdatedFile::optional("OpenConsole.exe"),
    UpdatedFile::optional("x64\\OpenConsole.exe"),
    UpdatedFile::optional("arm64\\OpenConsole.exe"),
    UpdatedFile::required("conpty.dll"),
    UpdatedFile::required(PROGRAM),
];

impl UpdatedFile {
    const fn required(path: &'static str) -> Self {
        Self {
            path,
            is_required: true,
        }
    }

    const fn optional(path: &'static str) -> Self {
        Self {
            path,
            is_required: false,
        }
    }

    fn current(&self, app_dir: &Path) -> PathBuf {
        app_dir.join(self.path)
    }

    fn new_version(&self, app_dir: &Path) -> PathBuf {
        app_dir.join("install").join(self.path)
    }

    fn old_version(&self, app_dir: &Path) -> PathBuf {
        app_dir.join("old").join(self.path)
    }

    /// The folder below the one of the app that holds the file, if there is one.
    fn folder(&self) -> Option<&'static str> {
        self.path.rsplit_once('\\').map(|(folder, _)| folder)
    }

    /// Not deleting because installing new files can fail
    fn move_old_away(&self, app_dir: &Path) -> Result<()> {
        let current = self.current(app_dir);
        if !current.try_exists()? {
            return Ok(());
        }
        move_file(&current, &self.old_version(app_dir))
    }

    fn move_new_in(&self, app_dir: &Path) -> Result<()> {
        let new_version = self.new_version(app_dir);
        if !self.is_required && !new_version.try_exists()? {
            return Ok(());
        }
        move_file(&new_version, &self.current(app_dir))
    }

    fn keep_beside(&self, app_dir: &Path) -> Result<()> {
        let current = self.current(app_dir);
        if !current.try_exists()? {
            return Ok(());
        }
        duplicate_file(&current, &self.old_version(app_dir), app_dir)
    }

    /// Puts the new version over the current one in one move, so that neither is ever missing.
    fn replace(&self, app_dir: &Path) -> Result<()> {
        let current = self.current(app_dir);
        let new_version = self.new_version(app_dir);
        let old_version = self.old_version(app_dir);
        let Err(error) = move_file(&new_version, &current) else {
            return Ok(());
        };
        // Windows does not replace a program that still runs when the file has no second name, but
        // lets it be moved away. That only helps when the new version can follow at once.
        let can_follow = std::fs::File::options()
            .access_mode(DELETE_ACCESS)
            .open(&new_version)
            .is_ok();
        if !can_follow || !current.try_exists()? {
            return Err(error);
        }
        log::warn!("moving the old version away first: {error:#}");
        move_file(&current, &old_version)?;
        move_file(&new_version, &current).inspect_err(|_| {
            if let Err(error) = move_file(&old_version, &current) {
                log::error!("{error:#}");
            }
        })
    }

    /// Can be repeated at every point where it can fail or be ended.
    fn undo(&self, app_dir: &Path, was_added: bool, limit: Duration) -> Result<()> {
        let current = self.current(app_dir);
        let new_version = self.new_version(app_dir);
        let old_version = self.old_version(app_dir);
        let has_old_version = old_version.try_exists()?;

        if current.try_exists()? {
            // With the new version still in `install`, the current one is the old one: nothing puts
            // a part of a file there. What is in `old` is then only a second name for it.
            if new_version.try_exists()? || !has_old_version && !was_added {
                return Ok(());
            }
            // The next try needs the new version.
            retry(limit, || move_file(&current, &new_version))?;
        }
        if !has_old_version {
            return Ok(());
        }
        let Err(error) = retry(limit, || move_file(&old_version, &current)) else {
            return Ok(());
        };
        // Who keeps a file from being moved mostly lets others read it.
        log::warn!("leaving the file in `old`: {error:#}");
        retry(limit, || duplicate_file(&old_version, &current, app_dir))
    }
}

pub(crate) struct Job {
    apply: Box<dyn Fn(&Path) -> Result<()> + Send + Sync>,
    /// The new version is complete before the first of these runs, so nothing is undone when it
    /// fails.
    is_cleanup: bool,
}

impl Job {
    fn new(apply: impl Fn(&Path) -> Result<()> + Send + Sync + 'static) -> Self {
        Job {
            apply: Box::new(apply),
            is_cleanup: false,
        }
    }

    fn remove_dir(name: &'static str) -> Self {
        Job {
            apply: Box::new(move |app_dir| remove_dir_if_exists(&app_dir.join(name))),
            is_cleanup: true,
        }
    }
}

pub(crate) static JOBS: LazyLock<Vec<Job>> = LazyLock::new(jobs);

fn jobs() -> Vec<Job> {
    let mut jobs = Vec::new();
    for file in &FILES {
        if file.path == PROGRAM {
            jobs.push(Job::new(move |app_dir| file.keep_beside(app_dir)));
            jobs.push(Job::new(move |app_dir| file.replace(app_dir)));
        } else {
            jobs.push(Job::new(move |app_dir| file.move_old_away(app_dir)));
            jobs.push(Job::new(move |app_dir| file.move_new_in(app_dir)));
        }
    }
    // `updates` first: without it, nothing asks for this update again.
    jobs.extend(["updates", "install", "old"].map(Job::remove_dir));
    jobs
}

fn move_file(source: &Path, target: &Path) -> Result<()> {
    log::info!("Moving file: {}->{}", source.display(), target.display());
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("Failed to create directory {}", folder.display()))?;
    }
    std::fs::rename(source, target).with_context(|| {
        let step = format!(
            "Failed to move file {}->{}",
            source.display(),
            target.display()
        );
        FileStep::new(step, source)
    })
}

/// Gives the file a second name, which also works while others use it. Copies it where the volume
/// has no hard links.
fn duplicate_file(source: &Path, target: &Path, app_dir: &Path) -> Result<()> {
    log::info!("Keeping file: {}->{}", source.display(), target.display());
    if let Some(folder) = target.parent() {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("Failed to create directory {}", folder.display()))?;
    }
    let Err(error) = std::fs::hard_link(source, target) else {
        return Ok(());
    };
    log::warn!("Copying the file, because it cannot be linked: {error}");
    copy_file(source, target, app_dir)
}

/// The target only appears when it is whole.
fn copy_file(source: &Path, target: &Path, app_dir: &Path) -> Result<()> {
    let partial = app_dir.join("old").join("partial");
    std::fs::copy(source, &partial).with_context(|| {
        FileStep::new(format!("Failed to copy file {}", source.display()), source)
    })?;
    move_file(&partial, target)
}

fn ignore_not_found(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn remove_dir_if_exists(folder: &Path) -> Result<()> {
    log::info!("Removing directory: {}", folder.display());
    ignore_not_found(std::fs::remove_dir_all(folder))
        .with_context(|| format!("Failed to remove directory {}", folder.display()))
}

fn remove_file_if_exists(file: &Path) -> Result<()> {
    ignore_not_found(std::fs::remove_file(file))
        .with_context(|| FileStep::new(format!("Failed to remove file {}", file.display()), file))
}

fn retry<T>(limit: Duration, operation: impl Fn() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    let mut is_first_failure = true;
    loop {
        let error = match operation() {
            Ok(value) => return Ok(value),
            Err(error) => error,
        };
        let is_missing = error
            .downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound);
        if is_missing || start.elapsed() >= limit {
            return Err(error);
        }
        if is_first_failure {
            log::warn!("Operation failed (retrying): {error:#}");
            is_first_failure = false;
        }
        std::thread::sleep(RETRY_INTERVAL);
    }
}

/// Exists from before the first file is moved until the update is complete or undone. It is in
/// `updates` because the next download and an installation by hand delete that folder, and make
/// what it says about `old` worthless.
fn started_file(app_dir: &Path) -> PathBuf {
    app_dir.join("updates").join("started")
}

/// Brings the folder into the state in which the first job can run. Returns whether there is
/// anything to install.
fn prepare(app_dir: &Path, limits: Limits) -> Result<bool> {
    let has_new_program = || app_dir.join("install").join(PROGRAM).try_exists();

    // Without a new program, every file was moved, and only the cleanup was missing.
    if started_file(app_dir).try_exists()? && has_new_program()? {
        log::warn!("The last update was ended half way, undoing it");
        undo(app_dir, limits.undo)?;
    }
    // Not what `undo` does: `old` can also be left from an update long ago.
    for file in &FILES {
        let old_version = file.old_version(app_dir);
        let current = file.current(app_dir);
        if !current.try_exists()? && old_version.try_exists()? {
            retry(limits.undo, || move_file(&old_version, &current))?;
        }
    }
    if !has_new_program()? {
        log::warn!("There is no new version to install");
        return Ok(false);
    }

    for file in &FILES {
        anyhow::ensure!(
            !file.is_required || file.new_version(app_dir).try_exists()?,
            "Feather was not updated, because {} is missing in the update. Nothing was changed.",
            file.path
        );
    }
    let mut added = Vec::new();
    for file in &FILES {
        retry(limits.apply, || {
            remove_file_if_exists(&file.old_version(app_dir))
        })
        .context(UNTOUCHED)?;
        for path in file.folder().into_iter().chain([file.path]) {
            if !added.contains(&path) && !app_dir.join(path).try_exists()? {
                added.push(path);
            }
        }
    }
    retry(limits.apply, || {
        write_started_file(&started_file(app_dir), &added)
    })
    .context(UNTOUCHED)?;
    Ok(true)
}

/// Notes what is not in the folder of the app yet, for `undo`.
fn write_started_file(path: &Path, added: &[&str]) -> Result<()> {
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)
            .with_context(|| format!("Failed to create directory {}", folder.display()))?;
    }
    let write = || {
        let mut file = std::fs::File::create(path)?;
        file.write_all(added.join("\n").as_bytes())?;
        file.sync_all()
    };
    write().with_context(|| format!("Failed to write {}", path.display()))
}

/// Puts the files of the old version back, and the ones of the new version into `install`. Works
/// from what it finds on the disk, so that it also undoes an update of a helper that was ended.
fn undo(app_dir: &Path, limit: Duration) -> Result<()> {
    let started_file = started_file(app_dir);
    let added = match std::fs::read_to_string(&started_file) {
        Ok(added) => added,
        Err(error) => {
            log::error!("Failed to read {}: {error}", started_file.display());
            String::new()
        }
    };

    let mut left = Vec::new();
    // The program first, which the user needs most.
    for file in FILES.iter().rev() {
        let was_added = added.lines().any(|path| path == file.path);
        if let Err(error) = file.undo(app_dir, was_added, limit) {
            log::error!("Failed to undo the update of {}: {error:#}", file.path);
            left.push(file.path);
        }
    }
    for folder in FILES.iter().filter_map(UpdatedFile::folder) {
        // Only when it is empty.
        if added.lines().any(|path| path == folder)
            && let Err(error) = ignore_not_found(std::fs::remove_dir(app_dir.join(folder)))
        {
            log::warn!("Failed to remove the new directory {folder}: {error}");
        }
    }
    anyhow::ensure!(
        left.is_empty(),
        "Feather was not updated, and these files could not be put back: {}. \
         Restart the computer. If Feather does not start then, install it again.",
        left.join(", ")
    );

    for result in [
        remove_dir_if_exists(&app_dir.join("old")),
        remove_file_if_exists(&started_file),
    ] {
        if let Err(error) = result {
            log::warn!("{error:#}");
        }
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Limits {
    apply: Duration,
    undo: Duration,
}

/// Ends with all files of the new version in place, or with all files of the old one. Only when a
/// file stays locked against both can it be neither, and the next call goes on from there.
fn apply_update(
    app_dir: &Path,
    jobs: &[Job],
    limits: Limits,
    on_job_done: impl Fn(),
) -> Result<()> {
    let has_update = prepare(app_dir, limits)?;
    for job in jobs {
        if job.is_cleanup {
            if let Err(error) = (job.apply)(app_dir) {
                log::warn!("{error:#}");
            }
        } else if has_update && let Err(error) = retry(limits.apply, || (job.apply)(app_dir)) {
            log::error!("Operation failed, rolling back: {error:#}");
            undo(app_dir, limits.undo)?;
            return Err(error.context(RESTORED));
        }
        on_job_done();
    }
    Ok(())
}

/// Keeps two helpers from moving the same files. Windows unlocks the file when this one ends, in
/// whatever way.
fn lock_app_dir(app_dir: &Path, limit: Duration) -> Result<std::fs::File> {
    let path = app_dir.join("tools").join("auto_update_helper.lock");
    retry(limit, || {
        std::fs::File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(&path)
            .with_context(|| format!("Failed to open {}", path.display()))
    })
    .context("Feather was not updated, because another update is still running")
}

/// Attempts to use Windows Restart Manager to release file handles held by other processes
/// (e.g., Explorer.exe) on the files we need to move during the update.
///
/// This is a best-effort operation - if it fails, we'll still try the update and rely on
/// the retry logic.
fn release_file_handles(app_dir: &Path) -> Result<()> {
    // Files that commonly get locked by Explorer or other processes
    let files_to_release = [
        app_dir.join("feathercode.exe"),
        app_dir.join("bin\\feathercode.exe"),
        app_dir.join("bin\\feathercode"),
        app_dir.join("conpty.dll"),
    ];

    log::info!("Attempting to release file handles using Restart Manager...");

    let mut session: u32 = 0;
    let mut session_key = [0u16; CCH_RM_SESSION_KEY as usize + 1];

    // Start a Restart Manager session
    let err = unsafe {
        RmStartSession(
            &mut session,
            Some(0),
            PWSTR::from_raw(session_key.as_mut_ptr()),
        )
    };
    if err.is_err() {
        anyhow::bail!("RmStartSession failed: {err:?}");
    }

    // Ensure we end the session when done
    let _session_guard = scopeguard::guard(session, |s| {
        let _ = unsafe { RmEndSession(s) };
    });

    // Convert paths to wide strings for Windows API
    let wide_paths: Vec<Vec<u16>> = files_to_release
        .iter()
        .filter(|p| p.exists())
        .map(|p| {
            OsStr::new(p)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        })
        .collect();

    if wide_paths.is_empty() {
        log::info!("No files to release handles for");
        return Ok(());
    }

    let pcwstr_paths: Vec<PCWSTR> = wide_paths
        .iter()
        .map(|p| PCWSTR::from_raw(p.as_ptr()))
        .collect();

    // Register the files we want to modify
    let err = unsafe { RmRegisterResources(session, Some(&pcwstr_paths), None, None) };
    if err.is_err() {
        anyhow::bail!("RmRegisterResources failed: {err:?}");
    }

    // Check if any processes are using these files
    let mut needed: u32 = 0;
    let mut count: u32 = 0;
    let mut reboot_reasons: u32 = 0;
    let _ = unsafe { RmGetList(session, &mut needed, &mut count, None, &mut reboot_reasons) };

    if needed == 0 {
        log::info!("No processes are holding handles to the files");
        return Ok(());
    }

    log::info!(
        "{} process(es) are holding handles to the files, requesting release...",
        needed
    );

    // Request processes to release their handles
    // RmShutdown with flags=0 asks applications to release handles gracefully
    // For Explorer, this typically releases icon cache handles without closing Explorer
    let err = unsafe { RmShutdown(session, 0, None) };
    if err.is_err() {
        anyhow::bail!("RmShutdown failed: {:?}", err);
    }

    log::info!("Successfully requested handle release");
    Ok(())
}

#[allow(clippy::disallowed_methods, reason = "doesn't run in the main binary")]
fn zed_launch_command(app_dir: &Path, launch_arguments: &[OsString]) -> std::process::Command {
    let mut command = std::process::Command::new(app_dir.join("feathercode.exe"));
    command.args(launch_arguments);
    command
}

pub(crate) fn perform_update(
    app_dir: &Path,
    hwnd: Option<isize>,
    launch: bool,
    launch_arguments: &[OsString],
) -> Result<()> {
    let hwnd = hwnd.map(|ptr| HWND(ptr as _));
    let _lock = lock_app_dir(app_dir, OTHER_UPDATE_LIMIT)?;

    // Try to release file handles before starting the update
    if let Err(e) = release_file_handles(app_dir) {
        log::warn!("Restart Manager failed (will continue anyway): {}", e);
    }

    let limits = Limits {
        apply: APPLY_LIMIT,
        undo: UNDO_LIMIT,
    };
    apply_update(app_dir, &JOBS, limits, || {
        // Only the progress bar needs the message, so the update goes on without it.
        if let Err(error) = unsafe { PostMessageW(hwnd, WM_JOB_UPDATED, WPARAM(0), LPARAM(0)) } {
            log::warn!("Failed to show the progress: {error}");
        }
    })?;

    if launch {
        #[allow(clippy::disallowed_methods, reason = "doesn't run in the main binary")]
        let _child = zed_launch_command(app_dir, launch_arguments)
            .spawn()
            .context(NOT_STARTED)?;
    }
    log::info!("Update completed successfully");
    Ok(())
}

#[cfg(test)]
mod test {
    use std::{
        collections::BTreeMap,
        fs,
        os::windows::process::CommandExt as _,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
    };

    use super::*;

    #[test]
    fn test_zed_launch_command_preserves_arguments() {
        let arguments = vec![
            OsString::from("--user-data-dir"),
            OsString::from(r"C:\Feather Data"),
        ];
        let command = zed_launch_command(Path::new(r"C:\Program Files\Feather"), &arguments);

        assert_eq!(
            command.get_program(),
            Path::new(r"C:\Program Files\Feather\feathercode.exe").as_os_str()
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            arguments
                .iter()
                .map(OsString::as_os_str)
                .collect::<Vec<_>>()
        );
    }

    const NO_WAIT: Limits = Limits {
        apply: Duration::ZERO,
        undo: Duration::ZERO,
    };
    const FILE_SHARE_READ: u32 = 1;

    type Tree = BTreeMap<PathBuf, Option<String>>;

    /// Every folder and file below `folder`, with the contents of the files.
    fn tree(folder: &Path) -> Tree {
        let mut tree = Tree::new();
        let mut folders = vec![folder.to_path_buf()];
        while let Some(current) = folders.pop() {
            for entry in fs::read_dir(current).unwrap() {
                let path = entry.unwrap().path();
                let contents = if path.is_dir() {
                    folders.push(path.clone());
                    None
                } else {
                    Some(fs::read_to_string(&path).unwrap())
                };
                tree.insert(path.strip_prefix(folder).unwrap().to_path_buf(), contents);
            }
        }
        tree
    }

    fn write(path: PathBuf, contents: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    /// An installation with a downloaded update, as the installer leaves it.
    struct Installation {
        _folder: tempfile::TempDir,
        app_dir: PathBuf,
        before: Tree,
        after: Tree,
    }

    impl Installation {
        /// `only_new` is a file that the old version did not have yet.
        fn new(only_new: Option<&str>) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let app_dir = folder.path().join("Feather");
            write(app_dir.join("unins000.exe"), "uninstaller");
            write(app_dir.join("extensions\\index.json"), "extensions");
            write(app_dir.join("tools\\auto_update_helper.exe"), "helper");
            for file in shipped_files() {
                if only_new != Some(file.path) {
                    write(file.current(&app_dir), "old");
                }
            }
            write(app_dir.join("updates\\FeatherCode.exe"), "installer");
            write(app_dir.join("updates\\versions.txt"), "2.0.0");
            Self::stage(&app_dir, "new");

            let before = tree(&app_dir);
            let mut after = before.clone();
            after.retain(|path, _| !path.starts_with("updates") && !path.starts_with("install"));
            for file in shipped_files() {
                after.insert(file.path.into(), Some("new".into()));
                after.extend(file.folder().map(|folder| (folder.into(), None)));
            }
            Self {
                _folder: folder,
                app_dir,
                before,
                after,
            }
        }

        fn stage(app_dir: &Path, contents: &str) {
            for file in shipped_files() {
                write(file.new_version(app_dir), contents);
            }
        }

        /// Does what a helper does that is ended after `job_count` jobs.
        fn start_update(&self, job_count: usize) {
            assert!(prepare(&self.app_dir, NO_WAIT).unwrap());
            for job in jobs().iter().take(job_count) {
                (job.apply)(&self.app_dir).unwrap();
                self.assert_has_program();
            }
        }

        fn update(&self, jobs: &[Job]) -> Result<()> {
            let result = apply_update(&self.app_dir, jobs, NO_WAIT, || self.assert_has_program());
            self.assert_has_program();
            result
        }

        fn assert_has_program(&self) {
            assert!(self.app_dir.join(PROGRAM).is_file());
        }

        /// Opens a file as a virus scanner does: others can read it, and not move or delete it.
        fn hold(&self, path: &str) -> fs::File {
            hold(&self.app_dir.join(path))
        }
    }

    fn hold(path: &Path) -> fs::File {
        fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)
            .unwrap()
    }

    /// The builds have no `OpenConsole.exe` beside the program.
    fn shipped_files() -> impl Iterator<Item = &'static UpdatedFile> {
        FILES.iter().filter(|file| file.path != "OpenConsole.exe")
    }

    fn failing(job: usize) -> Vec<Job> {
        let mut jobs = jobs();
        jobs[job].apply = Box::new(|_| Err(std::io::Error::other("Simulated error").into()));
        jobs
    }

    const LAYOUTS: [Option<&str>; 2] = [None, Some("arm64\\OpenConsole.exe")];

    #[test]
    fn a_file_in_use_is_named_in_plain_words() {
        let installation = Installation::new(None);
        let held = installation.hold("conpty.dll");
        let error = installation.update(&jobs()).unwrap_err();
        drop(held);

        let message = user_message(&error, Path::new("helper.log"));
        assert_eq!(
            message,
            "Feather was not updated.\n\n\
             Another program uses conpty.dll. Close it, then try again.\n\n\
             The version from before is in place and works.\n\n\
             Details are in the log:\nhelper.log"
        );
        // The log still has the whole story.
        assert!(
            format!("{error:?}").contains("Failed to move file"),
            "{error:?}"
        );
    }

    #[test]
    fn an_update_replaces_all_files() {
        for only_new in LAYOUTS {
            let installation = Installation::new(only_new);
            installation.update(&jobs()).unwrap();
            assert_eq!(tree(&installation.app_dir), installation.after);
        }
    }

    #[test]
    fn a_step_that_fails_leaves_the_old_program() {
        for only_new in LAYOUTS {
            for (index, job) in jobs().iter().enumerate() {
                let installation = Installation::new(only_new);
                let result = installation.update(&failing(index));
                if job.is_cleanup {
                    result.unwrap();
                    let mut files = tree(&installation.app_dir);
                    files.retain(|path, _| installation.after.contains_key(path));
                    assert_eq!(files, installation.after, "cleanup {index}");
                } else {
                    assert!(result.is_err(), "step {index}");
                    assert_eq!(
                        tree(&installation.app_dir),
                        installation.before,
                        "step {index}, only new: {only_new:?}"
                    );
                }

                installation.update(&jobs()).unwrap();
                assert_eq!(tree(&installation.app_dir), installation.after);
            }
        }
    }

    #[test]
    fn a_step_that_fails_once_is_tried_again() {
        let limits = Limits {
            apply: Duration::from_secs(60),
            undo: Duration::ZERO,
        };
        let installation = Installation::new(None);
        let jobs = jobs()
            .into_iter()
            .map(|job| {
                let has_failed = AtomicBool::new(false);
                Job {
                    is_cleanup: job.is_cleanup,
                    apply: Box::new(move |app_dir| {
                        if !job.is_cleanup && !has_failed.swap(true, Ordering::SeqCst) {
                            return Err(std::io::Error::other("Simulated error").into());
                        }
                        (job.apply)(app_dir)
                    }),
                }
            })
            .collect::<Vec<_>>();
        apply_update(&installation.app_dir, &jobs, limits, || {}).unwrap();
        assert_eq!(tree(&installation.app_dir), installation.after);
    }

    #[test]
    fn a_locked_file_leaves_the_old_program() {
        for file in shipped_files() {
            for path in [file.path.to_string(), format!("install\\{}", file.path)] {
                let installation = Installation::new(None);
                let held = installation.hold(&path);
                assert!(installation.update(&jobs()).is_err(), "{path}");
                assert_eq!(tree(&installation.app_dir), installation.before, "{path}");

                drop(held);
                installation.update(&jobs()).unwrap();
                assert_eq!(tree(&installation.app_dir), installation.after);
            }
        }
    }

    #[test]
    fn a_locked_new_program_does_not_move_the_old_one() {
        let installation = Installation::new(None);
        let last_file = jobs().iter().rposition(|job| !job.is_cleanup).unwrap();
        installation.start_update(last_file);
        let _held = installation.hold("install\\feathercode.exe");
        assert!((jobs()[last_file].apply)(&installation.app_dir).is_err());
        installation.assert_has_program();
        assert!(installation.app_dir.join("old").join(PROGRAM).is_file());
    }

    /// Ends the process also when the test fails.
    struct RunningProgram(std::process::Child);

    impl Drop for RunningProgram {
        fn drop(&mut self) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }

    #[test]
    #[allow(clippy::disallowed_methods, reason = "the test has no executor")]
    fn a_program_that_runs_and_cannot_be_replaced_is_moved_away() {
        let installation = Installation::new(None);
        let app_dir = &installation.app_dir;
        let program = app_dir.join(PROGRAM);
        let old_program = app_dir.join("old").join(PROGRAM);
        let system_folder = std::env::var_os("SystemRoot").unwrap();
        let ping = Path::new(&system_folder).join("System32\\ping.exe");
        fs::copy(&ping, &program).unwrap();
        let last_file = jobs().iter().rposition(|job| !job.is_cleanup).unwrap();
        installation.start_update(last_file);
        // As on a volume without hard links. With a second name the file can be replaced.
        fs::remove_file(&old_program).unwrap();
        copy_file(&program, &old_program, app_dir).unwrap();

        let _running = RunningProgram(
            std::process::Command::new(&program)
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null())
                .creation_flags(0x0800_0000)
                .spawn()
                .unwrap(),
        );
        let other = app_dir.join("other");
        write(other.clone(), "other");
        assert!(fs::rename(&other, &program).is_err(), "not refused");

        (jobs()[last_file].apply)(app_dir).unwrap();
        assert_eq!(fs::read_to_string(&program).unwrap(), "new");
        assert_eq!(fs::read(&old_program).unwrap(), fs::read(&ping).unwrap());
        assert!(!app_dir.join("old\\partial").exists());
    }

    /// Runs the update up to its last file, whose step locks `path` and fails.
    fn fail_while_holding(installation: &Installation, path: PathBuf) -> (fs::File, Result<()>) {
        let held = Arc::new(Mutex::new(None));
        let mut jobs = jobs();
        let last_file = jobs.iter().rposition(|job| !job.is_cleanup).unwrap();
        jobs[last_file].apply = Box::new({
            let held = held.clone();
            move |_: &Path| {
                *held.lock().unwrap() = Some(hold(&path));
                Err(std::io::Error::other("Simulated error").into())
            }
        });
        let result = installation.update(&jobs);
        let held = held.lock().unwrap().take().unwrap();
        (held, result)
    }

    #[test]
    fn an_old_file_that_cannot_be_moved_back_is_copied() {
        for file in shipped_files() {
            let installation = Installation::new(None);
            let old_version = file.old_version(&installation.app_dir);
            let (held, result) = fail_while_holding(&installation, old_version);
            assert!(result.is_err());

            let mut files = tree(&installation.app_dir);
            files.retain(|path, _| !path.starts_with("old"));
            assert_eq!(files, installation.before, "{}", file.path);

            drop(held);
            installation.update(&jobs()).unwrap();
            assert_eq!(tree(&installation.app_dir), installation.after);
        }
    }

    #[test]
    fn undoing_goes_on_after_a_file_that_stays() {
        let stuck = "bin\\feathercode.exe";
        let installation = Installation::new(None);
        let (held, result) = fail_while_holding(&installation, installation.app_dir.join(stuck));
        let message = result.unwrap_err().to_string();
        assert!(message.contains(stuck), "{message}");

        for file in shipped_files() {
            let expected = if file.path == stuck { "new" } else { "old" };
            assert_eq!(
                fs::read_to_string(file.current(&installation.app_dir)).unwrap(),
                expected,
                "{}",
                file.path
            );
        }

        drop(held);
        assert!(installation.update(&failing(0)).is_err());
        assert_eq!(
            tree(&installation.app_dir),
            installation.before,
            "the next start undoes the rest"
        );
    }

    #[test]
    fn an_update_that_was_ended_half_way_is_undone_or_finished() {
        let steps = jobs();
        let last_file = steps.iter().rposition(|job| !job.is_cleanup).unwrap();
        for only_new in LAYOUTS {
            for job_count in 0..=steps.len() {
                let place = format!("ended after {job_count} jobs, only new: {only_new:?}");

                let installation = Installation::new(only_new);
                installation.start_update(job_count);
                installation.update(&jobs()).unwrap();
                assert_eq!(tree(&installation.app_dir), installation.after, "{place}");

                let installation = Installation::new(only_new);
                installation.start_update(job_count);
                let result = installation.update(&failing(last_file));
                if job_count > last_file {
                    result.unwrap();
                    assert_eq!(tree(&installation.app_dir), installation.after, "{place}");
                } else {
                    assert!(result.is_err());
                    assert_eq!(tree(&installation.app_dir), installation.before, "{place}");
                }

                // The app runs again and downloads the next version before it is closed.
                let installation = Installation::new(only_new);
                installation.start_update(job_count);
                remove_dir_if_exists(&installation.app_dir.join("updates")).unwrap();
                Installation::stage(&installation.app_dir, "newer");
                installation.update(&jobs()).unwrap();
                for file in shipped_files() {
                    assert_eq!(
                        fs::read_to_string(file.current(&installation.app_dir)).unwrap(),
                        "newer",
                        "{place}"
                    );
                }
            }
        }
    }

    #[test]
    fn files_of_an_update_long_ago_are_not_brought_back() {
        let installation = Installation::new(None);
        for file in shipped_files() {
            write(file.old_version(&installation.app_dir), "very old");
        }
        let last_file = jobs().iter().rposition(|job| !job.is_cleanup).unwrap();
        assert!(installation.update(&failing(last_file)).is_err());
        assert_eq!(tree(&installation.app_dir), installation.before);
    }

    #[test]
    fn an_update_that_is_not_whole_changes_nothing() {
        for file in shipped_files().filter(|file| file.is_required) {
            let installation = Installation::new(None);
            fs::remove_file(file.new_version(&installation.app_dir)).unwrap();
            let result = installation.update(&jobs());

            let mut files = tree(&installation.app_dir);
            if file.path == PROGRAM {
                // Looks like an update that only had to be cleaned up.
                result.unwrap();
            } else {
                assert!(result.is_err());
            }
            files.retain(|path, _| installation.after.contains_key(path));
            for file in shipped_files() {
                assert_eq!(files[Path::new(file.path)].as_deref(), Some("old"));
            }
        }
    }

    #[test]
    fn two_helpers_do_not_work_at_the_same_time() {
        let installation = Installation::new(None);
        let lock = lock_app_dir(&installation.app_dir, Duration::ZERO).unwrap();
        assert!(lock_app_dir(&installation.app_dir, Duration::ZERO).is_err());
        drop(lock);
        lock_app_dir(&installation.app_dir, Duration::ZERO).unwrap();
    }
}
