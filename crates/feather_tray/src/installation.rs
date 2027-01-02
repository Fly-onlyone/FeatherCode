//! The installed IDE: where its files are, which version it has, the programs it consists of,
//! and what can be seen and asked of it while it runs.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::process::CommandExt as _,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr, slice,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use feather_background::{BackgroundAgent, BackgroundRequest, BackgroundStatus, TRAY_PROGRAM};
use feather_update::DatabaseBackups;
use semver::Version;
use util::{ResultExt as _, command::new_std_command};
use windows::{
    Win32::{
        Foundation::HWND,
        Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW},
    },
    core::{HSTRING, w},
};

use crate::processes;

/// The link that `crates/zed/src/zed/open_listener.rs` opens the settings for.
const SETTINGS_LINK: &str = "feathercode://settings";

/// How long the IDE may take when a dialog waits for an answer or it is busy ending.
const CLOSE_LIMIT: Duration = Duration::from_secs(5 * 60);
/// How long its windows may stay open without a dialog, which is how a cancelled one looks.
const CLOSE_QUIET_LIMIT: Duration = Duration::from_secs(30);

/// A session whose agent works, waits for an answer, or left something running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningSession {
    pub agent: BackgroundAgent,
    /// Its window is closed, so closing Feather waits for it.
    pub is_window_closed: bool,
}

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

    /// The processes of the open IDE. The update helper is not one of them.
    pub fn ide_process_ids(&self) -> Result<Vec<u32>> {
        processes::running(&self.ide_program())
    }

    pub fn is_being_updated(&self) -> Result<bool> {
        Ok(!processes::running(&self.update_helper())?.is_empty())
    }

    /// Whether the IDE is open, or the helper that it starts when it ends is still at work.
    pub fn ide_is_running(&self) -> Result<bool> {
        Ok(!self.ide_process_ids()?.is_empty() || self.is_being_updated()?)
    }

    /// Does what a click on their close button does to the open windows of the IDE. It may ask
    /// about unsaved files, and it hides a window whose agent still works.
    pub fn close_ide_windows(&self) -> Result<()> {
        for window in visible_windows(&self.ide_process_ids()?)? {
            // It closes with its main window, and by itself it would not come back.
            if !processes::is_side_window(window) {
                processes::request_close(window);
            }
        }
        Ok(())
    }

    /// One look at the IDE, for a `CloseWait`.
    pub fn ide_state(&self) -> Result<IdeState> {
        let process_ids = self.ide_process_ids()?;
        let windows = visible_windows(&process_ids)?;
        let agents = agents_in_status_file(&feather_background::status_path(), || {
            Ok(process_ids.clone())
        });
        let hidden_agents = match agents {
            Ok(agents) => agents.len(),
            // The popup's own look at these agents reports this once, not at every step.
            Err(error) => {
                log::debug!("{error:#}");
                0
            }
        };
        Ok(IdeState {
            is_running: !process_ids.is_empty() || self.is_being_updated()?,
            has_window: !windows.is_empty(),
            is_asking: windows.iter().any(|window| !processes::is_enabled(*window)),
            hidden_agents,
        })
    }

    /// The agents that work in closed windows of the running IDE.
    pub fn background_agents(&self) -> Result<Vec<BackgroundAgent>> {
        agents_in_status_file(&feather_background::status_path(), || {
            self.ide_process_ids()
        })
    }

    /// The sessions that run in the IDE, in closed windows and in open ones.
    pub fn running_sessions(&self) -> Result<Vec<RunningSession>> {
        let status = status_of_running_ide(&feather_background::status_path(), || {
            self.ide_process_ids()
        })?;
        Ok(sessions_of_status(status))
    }

    pub fn send_to_ide(&self, request: BackgroundRequest) -> Result<()> {
        self.wake_ide()?;
        request.send()
    }

    /// Lets a running IDE answer the user at once, and show its answer in front.
    pub fn wake_ide(&self) -> Result<()> {
        // A window or a question of the IDE only comes to the front when the process that the
        // user worked with last allows it.
        processes::allow_foreground(processes::EVERY_PROCESS);
        for process_id in self.ide_process_ids()? {
            feather_efficiency::end_efficiency_mode_of(process_id).log_err();
        }
        Ok(())
    }

    /// Whether the update helper was ended, for example by a shutdown, between moving the program
    /// away and putting the new one in its place. It mostly replaces the program in one move, and
    /// needs two only when Windows refuses that.
    fn lost_its_program(&self) -> Result<bool> {
        Ok(!self.ide_program().try_exists()?
            && self
                .folder
                .join("old")
                .join("feathercode.exe")
                .try_exists()?)
    }

    /// Lets the update helper finish what it was ended in. Without the program the IDE cannot
    /// start it, and Windows only does at the next sign-in.
    pub fn repair_interrupted_update(&self) -> Result<()> {
        if !self.lost_its_program()? || self.is_being_updated()? {
            return Ok(());
        }
        log::warn!("the last update was ended half way, starting the update helper again");
        let mut command = new_std_command(self.update_helper());
        command.args(["--launch", "false"]);
        start(&mut command)?;
        Ok(())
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

    /// Without an input, so that the program never waits for an answer in a console that nobody
    /// sees.
    #[allow(
        clippy::disallowed_methods,
        reason = "the command stays one of the standard library"
    )]
    fn command_line(&self) -> Command {
        let mut command = new_std_command(self.command_line_program());
        command.stdin(Stdio::null());
        command
    }

    pub fn open_settings_command(&self) -> Command {
        let mut command = self.command_line();
        command.arg(SETTINGS_LINK);
        command
    }

    /// The command line program opens the folders in the running IDE, or starts it.
    pub fn open_project_command(&self, paths: &[PathBuf]) -> Command {
        let mut command = self.command_line();
        command.args(paths);
        command
    }

    pub fn open_in_new_window_command(&self, paths: &[PathBuf]) -> Command {
        let mut command = self.command_line();
        command.arg("--new").args(paths);
        command
    }

    pub fn show_folder_command(&self) -> Result<Command> {
        show_in_explorer_command(&self.folder)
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
            let mut option = OsString::from(name);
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

pub fn show_in_explorer_command(folder: &Path) -> Result<Command> {
    let windows_folder =
        std::env::var_os("SystemRoot").context("the Windows folder is not known")?;
    let mut command = new_std_command(PathBuf::from(windows_folder).join("explorer.exe"));
    // Explorer takes a comma for the start of another argument unless the path is quoted, and
    // Rust only quotes an argument that has a space.
    let mut quoted = OsString::from("\"");
    quoted.push(folder);
    quoted.push("\"");
    command.raw_arg(quoted);
    Ok(command)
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

fn visible_windows(process_ids: &[u32]) -> Result<Vec<HWND>> {
    let mut windows = processes::windows_of(process_ids, processes::GPUI_WINDOW_CLASS)?;
    windows.retain(|window| processes::is_visible(*window));
    Ok(windows)
}

/// The agents of closed windows that the status file names.
fn agents_in_status_file(
    path: &Path,
    ide_process_ids: impl FnOnce() -> Result<Vec<u32>>,
) -> Result<Vec<BackgroundAgent>> {
    Ok(status_of_running_ide(path, ide_process_ids)?.agents)
}

/// What the status file says, when the IDE that wrote it is still running. The processes are only
/// listed when the file names an agent.
fn status_of_running_ide(
    path: &Path,
    ide_process_ids: impl FnOnce() -> Result<Vec<u32>>,
) -> Result<BackgroundStatus> {
    let Some(status) = feather_background::read_status(path)? else {
        return Ok(BackgroundStatus::default());
    };
    if status.agents.is_empty() && status.open_agents.is_empty() {
        return Ok(BackgroundStatus::default());
    }
    ensure!(
        ide_process_ids()?.contains(&status.process_id),
        "{} is left from an IDE that has ended (process {})",
        path.display(),
        status.process_id
    );
    Ok(status)
}

fn sessions_of_status(status: BackgroundStatus) -> Vec<RunningSession> {
    let session = |is_window_closed: bool| {
        move |agent: BackgroundAgent| RunningSession {
            agent,
            is_window_closed,
        }
    };
    status
        .agents
        .into_iter()
        .map(session(true))
        .chain(status.open_agents.into_iter().map(session(false)))
        .collect()
}

/// What can be seen of the IDE from outside.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdeState {
    pub is_running: bool,
    /// A window is visible.
    pub has_window: bool,
    /// A visible window is disabled, which is how an open dialog looks.
    pub is_asking: bool,
    /// The number of agents that work in closed windows.
    pub hidden_agents: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseStep {
    Closing,
    /// The IDE stays without a window on purpose, for as long as these agents work.
    WaitingForAgents(usize),
    Closed,
    /// For example because the user cancelled the question about unsaved files.
    StayedOpen,
}

/// Decides, from one look at the IDE after the other, how its closing goes.
pub struct CloseWait {
    started: Instant,
    quiet_since: Instant,
    /// The user did not want to wait, so agents that are still listed no longer extend the wait.
    ends_agents: bool,
}

impl CloseWait {
    pub fn new(now: Instant) -> Self {
        Self {
            started: now,
            quiet_since: now,
            ends_agents: false,
        }
    }

    /// The IDE was asked to end its agents. From now on the usual limits apply, so that an IDE
    /// that does not know the request is not waited for without end.
    pub fn end_agents(&mut self, now: Instant) {
        self.restart_limits(now);
        self.ends_agents = true;
    }

    pub fn step(&mut self, now: Instant, ide: &IdeState) -> CloseStep {
        if !ide.is_running {
            return CloseStep::Closed;
        }
        if !self.ends_agents && !ide.has_window && ide.hidden_agents > 0 {
            self.restart_limits(now);
            return CloseStep::WaitingForAgents(ide.hidden_agents);
        }
        let is_making_progress = ide.is_asking || (!ide.has_window && ide.hidden_agents == 0);
        if is_making_progress {
            self.quiet_since = now;
        }
        if now.duration_since(self.started) >= CLOSE_LIMIT
            || now.duration_since(self.quiet_since) >= CLOSE_QUIET_LIMIT
        {
            CloseStep::StayedOpen
        } else {
            CloseStep::Closing
        }
    }

    fn restart_limits(&mut self, now: Instant) {
        self.started = now;
        self.quiet_since = now;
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
    use feather_background::BackgroundAgentState;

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
    fn a_new_window_is_asked_for_before_the_folders() {
        let command =
            installation().open_in_new_window_command(&[PathBuf::from(r"D:\My Projects\shop")]);
        assert_eq!(arguments(&command), ["--new", r"D:\My Projects\shop"]);
    }

    #[test]
    fn explorer_gets_a_folder_with_a_comma_as_one_path() -> Result<()> {
        let command = show_in_explorer_command(Path::new(r"D:\shop,old"))?;
        assert_eq!(arguments(&command), [r#""D:\shop,old""#]);
        Ok(())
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
    fn only_an_update_that_took_the_program_away_is_repaired() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let installation = Installation::at(folder.path());
        let program = folder.path().join("feathercode.exe");
        let old_program = folder.path().join("old").join("feathercode.exe");
        assert!(!installation.lost_its_program()?, "nothing to put back");
        installation.repair_interrupted_update()?;

        fs::write(&program, "")?;
        fs::create_dir_all(folder.path().join("old"))?;
        fs::write(&old_program, "")?;
        assert!(!installation.lost_its_program()?);

        fs::remove_file(&program)?;
        assert!(installation.lost_its_program()?);
        Ok(())
    }

    /// A look at an IDE that runs.
    fn open_ide(has_window: bool, is_asking: bool, hidden_agents: usize) -> IdeState {
        IdeState {
            is_running: true,
            has_window,
            is_asking,
            hidden_agents,
        }
    }

    /// A `CloseWait` with its start, and the times after that.
    fn close_wait() -> (CloseWait, impl Fn(u64) -> Instant) {
        let start = Instant::now();
        (CloseWait::new(start), move |seconds| {
            start + Duration::from_secs(seconds)
        })
    }

    #[test]
    fn waiting_ends_after_a_cancelled_dialog_and_not_during_one() {
        let asking = open_ide(true, true, 0);
        let ignoring = open_ide(true, false, 0);

        let (mut cancelled, after) = close_wait();
        assert_eq!(cancelled.step(after(60), &asking), CloseStep::Closing);
        assert_eq!(cancelled.step(after(89), &ignoring), CloseStep::Closing);
        assert_eq!(cancelled.step(after(90), &ignoring), CloseStep::StayedOpen);

        let (mut forgotten, after) = close_wait();
        assert_eq!(forgotten.step(after(299), &asking), CloseStep::Closing);
        assert_eq!(forgotten.step(after(300), &asking), CloseStep::StayedOpen);
    }

    #[test]
    fn hidden_agents_are_waited_for_until_they_finish() {
        let (mut wait, after) = close_wait();
        assert_eq!(
            wait.step(after(1), &open_ide(false, false, 2)),
            CloseStep::WaitingForAgents(2)
        );
        // Far longer than a closing may take.
        assert_eq!(
            wait.step(after(7200), &open_ide(false, false, 1)),
            CloseStep::WaitingForAgents(1)
        );
        // The IDE now has the usual time to end.
        assert_eq!(
            wait.step(after(7201), &open_ide(false, false, 0)),
            CloseStep::Closing
        );
        assert_eq!(
            wait.step(after(7202), &IdeState::default()),
            CloseStep::Closed
        );
    }

    #[test]
    fn an_ide_that_ends_by_itself_is_closed() {
        let (mut wait, after) = close_wait();
        assert_eq!(
            wait.step(after(1), &open_ide(false, false, 2)),
            CloseStep::WaitingForAgents(2)
        );
        assert_eq!(wait.step(after(2), &IdeState::default()), CloseStep::Closed);
    }

    #[test]
    fn a_question_in_another_window_comes_before_the_hidden_agents() {
        let (mut wait, after) = close_wait();
        assert_eq!(
            wait.step(after(10), &open_ide(true, true, 1)),
            CloseStep::Closing
        );
        // The user cancels it, and that window stays.
        assert_eq!(
            wait.step(after(40), &open_ide(true, false, 1)),
            CloseStep::StayedOpen
        );
    }

    #[test]
    fn an_ide_that_ends_its_agents_is_waited_for_as_usual() {
        let (mut wait, after) = close_wait();
        assert_eq!(
            wait.step(after(600), &open_ide(false, false, 2)),
            CloseStep::WaitingForAgents(2)
        );
        wait.end_agents(after(600));
        assert_eq!(
            wait.step(after(601), &open_ide(false, false, 2)),
            CloseStep::Closing
        );
        assert_eq!(
            wait.step(after(602), &IdeState::default()),
            CloseStep::Closed
        );
    }

    #[test]
    fn an_ide_that_does_not_know_the_request_is_not_waited_for_without_end() {
        let (mut wait, after) = close_wait();
        wait.end_agents(after(600));
        let unchanged = open_ide(false, false, 2);
        assert_eq!(wait.step(after(629), &unchanged), CloseStep::Closing);
        assert_eq!(wait.step(after(630), &unchanged), CloseStep::StayedOpen);
    }

    fn status(process_id: u32) -> BackgroundStatus {
        BackgroundStatus {
            process_id,
            agents: vec![BackgroundAgent {
                id: 1,
                agent: "Claude Code".into(),
                session: "Fix the build".into(),
                project: "shop".into(),
                state: BackgroundAgentState::Working,
            }],
            open_agents: Vec::new(),
        }
    }

    #[test]
    fn the_agents_of_a_running_ide_are_shown() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("background_agents.json");
        assert!(agents_in_status_file(&path, || bail!("nothing to check"))?.is_empty());

        feather_background::write_status(&path, &status(42))?;
        assert_eq!(
            agents_in_status_file(&path, || Ok(vec![7, 42]))?,
            status(42).agents
        );

        let empty = BackgroundStatus {
            process_id: 42,
            ..BackgroundStatus::default()
        };
        feather_background::write_status(&path, &empty)?;
        assert!(agents_in_status_file(&path, || bail!("nothing to check"))?.is_empty());
        Ok(())
    }

    #[test]
    fn sessions_of_open_windows_are_listed_and_not_waited_for() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("background_agents.json");
        let open = BackgroundStatus {
            process_id: 42,
            agents: Vec::new(),
            open_agents: status(42).agents,
        };
        feather_background::write_status(&path, &open)?;
        assert!(agents_in_status_file(&path, || Ok(vec![42]))?.is_empty());
        assert_eq!(
            sessions_of_status(status_of_running_ide(&path, || Ok(vec![42]))?),
            [RunningSession {
                agent: status(42).agents.remove(0),
                is_window_closed: false,
            }]
        );
        assert!(status_of_running_ide(&path, || Ok(vec![7])).is_err());
        Ok(())
    }

    #[test]
    fn a_stale_or_broken_status_shows_no_agents() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let path = folder.path().join("background_agents.json");
        feather_background::write_status(&path, &status(42))?;
        assert!(agents_in_status_file(&path, || Ok(vec![7])).is_err());
        assert!(agents_in_status_file(&path, || Ok(Vec::new())).is_err());

        fs::write(&path, "{ \"process_id\": 42, ")?;
        assert!(agents_in_status_file(&path, || Ok(vec![42])).is_err());
        Ok(())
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
