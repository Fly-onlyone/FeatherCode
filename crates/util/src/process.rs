use anyhow::{Context as _, Result};
use std::process::Stdio;

/// A wrapper around `smol::process::Child` that attempts to clean up subprocess
/// trees: on Unix by using process groups, and on Windows by using job objects.
///
/// On Windows, if job setup and assignment succeed, dropping this struct
/// closes the job handle and terminates processes in the job. If either step
/// fails, the direct child remains usable but descendants are not tracked.
/// A descendant spawned before job assignment can also escape the job.
pub struct Child {
    process: smol::process::Child,
    #[cfg(windows)]
    job: Option<windows_job::JobObject>,
}

impl std::ops::Deref for Child {
    type Target = smol::process::Child;

    fn deref(&self) -> &Self::Target {
        &self.process
    }
}

impl std::ops::DerefMut for Child {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.process
    }
}

impl Child {
    #[cfg(not(windows))]
    pub fn spawn(
        mut command: std::process::Command,
        stdin: Stdio,
        stdout: Stdio,
        stderr: Stdio,
    ) -> Result<Self> {
        crate::set_pre_exec_to_start_new_session(&mut command);
        let mut command = smol::process::Command::from(command);
        let process = command
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .with_context(|| {
                format!(
                    "failed to spawn command {}",
                    crate::redact::redact_command(&format!("{command:?}"))
                )
            })?;
        Ok(Self { process })
    }

    #[cfg(windows)]
    pub fn spawn(
        command: std::process::Command,
        stdin: Stdio,
        stdout: Stdio,
        stderr: Stdio,
    ) -> Result<Self> {
        let mut command = smol::process::Command::from(command);
        let process = command
            .stdin(stdin)
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .with_context(|| {
                format!(
                    "failed to spawn command {}",
                    crate::redact::redact_command(&format!("{command:?}"))
                )
            })?;

        // Feather: before the job of its own, because a process can enter a job that is in use only
        // while that job is an ancestor of the ones it is in.
        end_with_this_process(process.id());

        Ok(Self::from(process))
    }

    /// Consumes the child, draining its stdout/stderr and waiting for it to
    /// exit, then returns the collected output.
    pub async fn output(self) -> Result<std::process::Output> {
        // NOTE: Keep `self` alive across this await, do not destructure it to
        // pull `process` out first. On Windows that drops the job object early,
        // which triggers `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` and kills the
        // child before `output()` finishes collecting its stdout/stderr.
        Ok(self.process.output().await?)
    }

    #[cfg(not(windows))]
    pub fn kill(&mut self) -> Result<()> {
        let pid = self.process.id();
        unsafe {
            libc::killpg(pid as i32, libc::SIGKILL);
        }
        Ok(())
    }

    #[cfg(windows)]
    pub fn kill(&mut self) -> Result<()> {
        if let Some(job) = &self.job {
            job.terminate()
        } else {
            self.process.kill()?;
            Ok(())
        }
    }

    /// Feather: the processes that the system counts to this one, itself included. They are the
    /// only trace of a program whose parent has ended. Empty when the system cannot tell.
    pub fn process_ids(&self) -> Vec<u32> {
        #[cfg(windows)]
        {
            use crate::ResultExt as _;
            self.job
                .as_ref()
                .and_then(|job| job.process_ids().log_err())
                .unwrap_or_default()
        }
        #[cfg(not(windows))]
        Vec::new()
    }

    /// Returns job activity, or `None` when descendant cleanup is unavailable.
    ///
    /// The count includes descendants after the direct child exits. `None`
    /// means job setup failed, not that the process tree is empty.
    ///
    /// # Errors
    ///
    /// Returns an error if Windows cannot query the owned job's activity.
    #[cfg(windows)]
    pub fn has_running_processes(&self) -> Result<Option<bool>> {
        self.job
            .as_ref()
            .map(windows_job::JobObject::has_running_processes)
            .transpose()
    }
}

/// Feather: gives a process that was started another way, such as a language server, the same
/// cleanup of its descendants. What `kill_on_drop` was set to stays.
#[cfg(windows)]
impl From<smol::process::Child> for Child {
    fn from(process: smol::process::Child) -> Self {
        // Assign the child to a job object configured to kill the entire
        // process tree when the last job handle is closed, so descendants
        // (e.g. node workers and MCP servers spawned by agent servers) are
        // reaped even if the direct child doesn't clean them up. Any process
        // the child spawns after this assignment is automatically part of the
        // job.
        //
        // There is a small race: descendants the child spawns between the
        // `spawn()` call returning and the assignment below escape the job.
        // Closing it fully would require creating the process suspended
        // (`CREATE_SUSPENDED`), assigning it, then resuming it, which the
        // std/smol process APIs don't support without reimplementing process
        // creation. The window is normally short, but descendants created in
        // it are not tracked by the job.
        let job = windows_job::JobObject::new()
            .and_then(|job| {
                job.assign_process(process.id())?;
                Ok(job)
            })
            .map_err(|error| {
                log::error!("failed to assign spawned process to a job object: {error:#}");
            })
            .ok();

        Self { process, job }
    }
}

#[cfg(windows)]
static STARTED_PROCESSES: std::sync::OnceLock<windows_job::SharedJob> = std::sync::OnceLock::new();

/// Feather: from now on Windows ends every process given to [`end_with_this_process`] as soon as
/// this one ends, for whatever reason, a crash included.
///
/// Only the IDE calls this. The tray, the command-line program, the update helper and the remote
/// server share the code that starts processes, and some of theirs must survive them.
#[cfg(windows)]
pub fn end_started_processes_with_this_one() {
    match windows_job::SharedJob::new() {
        Ok(job) => {
            if STARTED_PROCESSES.set(job).is_err() {
                log::warn!("the job object for started processes exists already");
            }
        }
        Err(error) => {
            log::error!("programs that Feather starts will not end with it: {error:#}");
        }
    }
}

/// Feather: from now on Windows shows no box of its own when this process, or one that it starts
/// from now on, cannot do something, such as start a program whose library is missing. The start
/// fails instead, and the failure can be logged. A child takes over the error mode of its parent
/// unless it is started with `CREATE_DEFAULT_ERROR_MODE`.
#[cfg(windows)]
pub fn hide_system_error_boxes() {
    use windows::Win32::System::Diagnostics::Debug::{
        GetErrorMode, SEM_FAILCRITICALERRORS, SetErrorMode, THREAD_ERROR_MODE,
    };

    // SAFETY: both calls only read and write the error mode of this process.
    unsafe {
        SetErrorMode(THREAD_ERROR_MODE(GetErrorMode()) | SEM_FAILCRITICALERRORS);
    }
}

/// Feather: makes a process, and everything it starts from now on, end with this process. Does
/// nothing unless `end_started_processes_with_this_one` was called.
///
/// The caller must still hold the handle of the process, or its id could belong to another one.
/// Everything started through `command::Command` and [`Child`] is here already.
#[cfg(windows)]
pub fn end_with_this_process(process_id: u32) {
    static LOG_FIRST_FAILURE: std::sync::Once = std::sync::Once::new();

    let Some(job) = STARTED_PROCESSES.get() else {
        return;
    };
    if let Err(error) = job.add(process_id) {
        LOG_FIRST_FAILURE.call_once(|| {
            log::error!(
                "process {process_id} will not end with Feather (logged only once): {error:#}"
            );
        });
    }
}

#[cfg(not(windows))]
pub fn end_with_this_process(_process_id: u32) {}

/// Feather: call this at the end of a normal exit, while the tasks that own processes still exist.
///
/// Waits a moment for a git that runs, because ending it would leave its `index.lock` behind. When
/// an installer of Feather was started from here, nothing ends with this process anymore, so that
/// the update is not cut off in the middle.
#[cfg(windows)]
pub fn prepare_started_processes_for_exit() {
    use crate::ResultExt as _;
    use std::time::Duration;
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};

    let Some(job) = STARTED_PROCESSES.get() else {
        return;
    };
    // SAFETY: takes a constant and only returns a number.
    let windows_is_closing = unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) } != 0;
    // Windows ends git as well when it closes, and gives this process little time to save sessions.
    let time_limit = if windows_is_closing {
        Duration::ZERO
    } else {
        Duration::from_secs(5)
    };
    job.prepare_for_exit(time_limit).log_err();
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
struct ExitPlan {
    waits_for_git: bool,
    keeps_processes: bool,
}

#[cfg(windows)]
impl ExitPlan {
    fn for_programs(names: &[String]) -> Self {
        Self {
            waits_for_git: names
                .iter()
                .any(|name| name.eq_ignore_ascii_case("git.exe")),
            keeps_processes: names.iter().any(|name| is_feather_installer(name)),
        }
    }
}

/// The downloads are named `FeatherCode-<architecture or version>.exe`. Inno Setup goes on in a copy
/// with the ending `.tmp`, and the tray installs a version through `feathercode-tray-install.exe`.
#[cfg(windows)]
fn is_feather_installer(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name.starts_with("feathercode")
        && (name.ends_with(".exe") || name.ends_with(".tmp"))
        && !matches!(name.as_str(), "feathercode.exe" | "feathercode-tray.exe")
}

#[cfg(windows)]
mod windows_job {
    use crate::ResultExt as _;
    use anyhow::{Context as _, Result};
    use std::{
        mem::offset_of,
        path::Path,
        sync::{Mutex, PoisonError},
        time::{Duration, Instant},
    };
    use windows::Win32::{
        Foundation::{CloseHandle, ERROR_MORE_DATA, HANDLE, WAIT_OBJECT_0},
        System::{
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT,
                JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
                JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
                QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
            },
            Threading::{
                OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
                QueryFullProcessImageNameW, WaitForSingleObject,
            },
        },
    };
    use windows::core::PWSTR;

    /// A Win32 job object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`:
    /// all processes assigned to the job (and their descendants) are terminated
    /// when the last handle to the job is closed, which happens when this struct
    /// is dropped, or when the OS closes the owning process's handles after it
    /// exits for any reason.
    pub(crate) struct JobObject(HANDLE);

    // SAFETY: Job object handles can be used from any thread.
    unsafe impl Send for JobObject {}
    unsafe impl Sync for JobObject {}

    impl JobObject {
        pub(crate) fn new() -> Result<Self> {
            unsafe {
                let job =
                    Self(CreateJobObjectW(None, None).context("failed to create job object")?);
                let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
                .context("failed to set job object limits")?;
                Ok(job)
            }
        }

        pub(crate) fn assign_process(&self, pid: u32) -> Result<()> {
            unsafe {
                let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, pid)
                    .context("failed to open process")?;
                let result = AssignProcessToJobObject(self.0, process)
                    .context("failed to assign process to job object");
                CloseHandle(process).log_err();
                result
            }
        }

        pub(crate) fn terminate(&self) -> Result<()> {
            unsafe { TerminateJobObject(self.0, 1).context("failed to terminate job object") }
        }

        pub(crate) fn has_running_processes(&self) -> Result<bool> {
            let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: self owns a valid job handle, and accounting is writable
            // for the exact buffer size passed to this synchronous query.
            unsafe {
                QueryInformationJobObject(
                    Some(self.0),
                    JobObjectBasicAccountingInformation,
                    &mut accounting as *mut _ as *mut _,
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )
                .context("failed to query active job processes")?;
            }
            Ok(accounting.ActiveProcesses > 0)
        }

        fn set_limits(&self, limits: JOB_OBJECT_LIMIT) -> Result<()> {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = limits;
            // SAFETY: self owns a valid job handle, and info has the type and the size that this
            // information class asks for.
            unsafe {
                SetInformationJobObject(
                    self.0,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            }
            .context("failed to set job object limits")
        }

        /// Includes the processes of the jobs that are nested in this one.
        pub(crate) fn process_ids(&self) -> Result<Vec<u32>> {
            // The structure ends in an array of any length. A buffer of usize is aligned for it.
            let mut buffer = vec![0usize; 256];
            loop {
                // SAFETY: self owns a valid job handle, and buffer is writable for the size passed.
                let result = unsafe {
                    QueryInformationJobObject(
                        Some(self.0),
                        JobObjectBasicProcessIdList,
                        buffer.as_mut_ptr().cast(),
                        size_of_val(buffer.as_slice()) as u32,
                        None,
                    )
                };
                match result {
                    Ok(()) => break,
                    Err(error) if error.code() == ERROR_MORE_DATA.to_hresult() => {
                        buffer.resize(buffer.len() * 2, 0);
                    }
                    Err(error) => {
                        return Err(error).context("failed to list the processes of a job");
                    }
                }
            }
            // SAFETY: buffer is aligned for the structure, larger than it, and was filled above.
            let list = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
            let first =
                offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList) / size_of::<usize>();
            Ok(buffer
                .iter()
                .skip(first)
                .take(list.NumberOfProcessIdsInList as usize)
                .map(|process_id| *process_id as u32)
                .collect())
        }

        /// Leaves out a process that has ended or that may not be asked.
        pub(crate) fn program_names(&self) -> Result<Vec<String>> {
            Ok(self
                .process_ids()?
                .into_iter()
                .filter_map(program_name)
                .collect())
        }
    }

    impl Drop for JobObject {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0).log_err();
            }
        }
    }

    /// Feather: ends any number of unrelated processes, with their descendants, when it is dropped
    /// or when the process that owns it ends.
    pub(crate) struct SharedJob {
        job: JobObject,
        /// For processes that Windows starts in a job of their own, such as packaged programs. They
        /// cannot enter a job that other processes are in, only an empty one.
        separate_jobs: Mutex<Vec<JobObject>>,
    }

    impl SharedJob {
        pub(crate) fn new() -> Result<Self> {
            Ok(Self {
                job: Self::new_job()?,
                separate_jobs: Mutex::new(Vec::new()),
            })
        }

        fn new_job() -> Result<JobObject> {
            let job = JobObject::new()?;
            // A program that asks on purpose to be independent of the job of its parent does not
            // start at all in a job that forbids it. It would work in every other terminal.
            job.set_limits(JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
            Ok(job)
        }

        pub(crate) fn add(&self, process_id: u32) -> Result<()> {
            let Err(shared_error) = self.job.assign_process(process_id) else {
                return Ok(());
            };
            if has_ended(process_id) {
                return Ok(());
            }

            let job = Self::new_job()?;
            job.assign_process(process_id).with_context(|| {
                format!("the shared job object refused the process as well: {shared_error:#}")
            })?;
            let mut separate_jobs = self
                .separate_jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            separate_jobs.retain(|job| job.has_running_processes().unwrap_or(true));
            separate_jobs.push(job);
            Ok(())
        }

        pub(crate) fn prepare_for_exit(&self, time_limit: Duration) -> Result<()> {
            let deadline = Instant::now() + time_limit;
            while self.follow_exit_plans()? {
                if Instant::now() >= deadline {
                    log::warn!("git still runs and ends with Feather");
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        }

        /// Returns whether a git runs that is worth waiting for.
        fn follow_exit_plans(&self) -> Result<bool> {
            let separate_jobs = self
                .separate_jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut waits_for_git = false;
            for job in std::iter::once(&self.job).chain(separate_jobs.iter()) {
                let plan = super::ExitPlan::for_programs(&job.program_names()?);
                if plan.keeps_processes {
                    job.set_limits(JOB_OBJECT_LIMIT_BREAKAWAY_OK)?;
                } else {
                    waits_for_git |= plan.waits_for_git;
                }
            }
            Ok(waits_for_git)
        }
    }

    fn program_name(process_id: u32) -> Option<String> {
        // SAFETY: OpenProcess has no memory-safety preconditions; failure is returned as an error.
        let process =
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
        let mut buffer = vec![0u16; 32_768];
        let mut length = buffer.len() as u32;
        // SAFETY: process is a valid handle opened above, and buffer is writable for length units.
        let result = unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut length,
            )
        };
        // SAFETY: process was opened above and is closed exactly once.
        unsafe { CloseHandle(process) }.log_err();
        result.ok()?;
        let path = String::from_utf16_lossy(buffer.get(..length as usize)?);
        let name = Path::new(&path).file_name()?;
        Some(name.to_string_lossy().into_owned())
    }

    fn has_ended(process_id: u32) -> bool {
        // SAFETY: OpenProcess has no memory-safety preconditions; failure is returned as an error.
        let Ok(process) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process_id) }) else {
            return false;
        };
        // SAFETY: process is a valid handle opened above with PROCESS_SYNCHRONIZE. The time limit of
        // zero makes this a query.
        let has_ended = unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0;
        // SAFETY: process was opened above and is closed exactly once.
        unsafe { CloseHandle(process) }.log_err();
        has_ended
    }
}

/// Gives a process started outside `command::new_command` normal priority, so it
/// does not keep the idle priority it inherits when Feather starts it in efficiency mode.
/// Failures are only logged: the process may already have exited.
#[cfg(windows)]
pub fn reset_to_normal_priority(process_id: u32) {
    use crate::ResultExt as _;
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{
            NORMAL_PRIORITY_CLASS, OpenProcess, PROCESS_SET_INFORMATION, SetPriorityClass,
        },
    };

    // SAFETY: OpenProcess has no memory-safety preconditions; failure is returned as an error.
    let process = match unsafe { OpenProcess(PROCESS_SET_INFORMATION, false, process_id) } {
        Ok(process) => process,
        Err(error) => {
            log::warn!("failed to open process {process_id} to reset its priority: {error}");
            return;
        }
    };
    // SAFETY: process is a valid handle opened above with PROCESS_SET_INFORMATION.
    unsafe { SetPriorityClass(process, NORMAL_PRIORITY_CLASS) }
        .with_context(|| format!("failed to reset the priority of process {process_id}"))
        .warn_on_err();
    // SAFETY: process was opened above and is closed exactly once.
    unsafe { CloseHandle(process) }.log_err();
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn test_unmanaged_child_reports_unavailable_job_activity() {
        let mut command = gpui_util::new_std_command("ping.exe");
        command.args(["-n", "60", "127.0.0.1"]);
        let process = smol::process::Command::from(command)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("failed to spawn unmanaged process");
        let mut child = Child { process, job: None };

        let pid = child.id();
        assert!(
            process_is_alive(pid),
            "direct child should still be running"
        );
        assert_eq!(
            child.has_running_processes().expect("failed to query job"),
            None
        );
        child
            .kill()
            .expect("failed to kill unassigned direct child");
        smol::block_on(child.status()).expect("failed to reap direct child");
        assert_process_exits(pid, "direct child should be terminated");
    }

    #[test]
    fn test_job_tracks_grandchild_after_direct_child_exits() {
        let temp_dir = tempfile::tempdir().unwrap();
        let pid_file = temp_dir.path().join("grandchild_pid");
        let mut command = gpui_util::new_std_command("powershell.exe");
        command.args(["-NoProfile", "-Command"]).arg(format!(
            "$p = Start-Process -FilePath ping.exe -ArgumentList @('-n','60','127.0.0.1') -PassThru -WindowStyle Hidden; \
             Set-Content -LiteralPath '{}' -Value $p.Id",
            pid_file.display()
        ));
        let mut child = Child::spawn(command, Stdio::null(), Stdio::null(), Stdio::null())
            .expect("failed to spawn powershell");
        let status = smol::block_on(child.status()).expect("failed to await powershell");
        assert!(status.success(), "powershell failed: {status}");

        let grandchild_pid = std::fs::read_to_string(&pid_file)
            .expect("powershell did not record grandchild pid")
            .trim()
            .parse::<u32>()
            .expect("invalid grandchild pid");
        assert!(process_is_alive(grandchild_pid));
        assert_eq!(
            child.has_running_processes().expect("failed to query job"),
            Some(true),
            "job should remain active after its direct child exits"
        );
        assert!(child.process_ids().contains(&grandchild_pid));

        child.kill().expect("failed to terminate job");
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.has_running_processes().expect("failed to query job") != Some(false) {
            assert!(Instant::now() < deadline, "job did not become inactive");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_process_exits(grandchild_pid, "job grandchild should be terminated");
    }

    /// Spawns a process tree `powershell -> ping` via `Child::spawn` and
    /// returns the `Child` along with the pid of the grandchild (`ping`).
    fn spawn_process_tree(temp_dir: &std::path::Path) -> (Child, u32) {
        let child = Child::spawn(
            process_tree_command(temp_dir),
            Stdio::null(),
            Stdio::null(),
            Stdio::null(),
        )
        .expect("failed to spawn powershell");
        (child, wait_for_grandchild(temp_dir))
    }

    fn process_tree_command(temp_dir: &std::path::Path) -> std::process::Command {
        let pid_file = temp_dir.join("grandchild_pid");
        let mut command = std::process::Command::new("powershell.exe");
        command.args(["-NoProfile", "-Command"]).arg(format!(
            "$p = Start-Process -FilePath ping.exe -ArgumentList @('-n','60','127.0.0.1') -PassThru -WindowStyle Hidden; \
             Set-Content -LiteralPath '{}' -Value $p.Id; \
             Wait-Process -Id $p.Id",
            pid_file.display()
        ));
        command
    }

    fn wait_for_grandchild(temp_dir: &std::path::Path) -> u32 {
        let pid_file = temp_dir.join("grandchild_pid");
        let deadline = Instant::now() + Duration::from_secs(20);
        let grandchild_pid = loop {
            if let Ok(contents) = std::fs::read_to_string(&pid_file)
                && let Ok(pid) = contents.trim().parse::<u32>()
            {
                break pid;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for grandchild pid file"
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            process_is_alive(grandchild_pid),
            "grandchild should be alive after spawning"
        );
        grandchild_pid
    }

    fn spawn_plain(command: std::process::Command) -> smol::process::Child {
        smol::process::Command::from(command)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("failed to spawn process")
    }

    fn ping_command() -> std::process::Command {
        let mut command = gpui_util::new_std_command("ping.exe");
        command.args(["-n", "60", "127.0.0.1"]);
        command
    }

    fn process_is_alive(pid: u32) -> bool {
        use windows::Win32::{
            Foundation::{CloseHandle, STILL_ACTIVE},
            System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        };

        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut exit_code = 0u32;
            let alive = GetExitCodeProcess(handle, &mut exit_code).is_ok()
                && exit_code == STILL_ACTIVE.0 as u32;
            CloseHandle(handle).expect("failed to close process handle");
            alive
        }
    }

    fn assert_process_exits(pid: u32, message: &str) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while process_is_alive(pid) {
            assert!(Instant::now() < deadline, "{message} (pid {pid})");
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    #[test]
    fn test_kill_terminates_grandchildren() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (mut child, grandchild_pid) = spawn_process_tree(temp_dir.path());

        child.kill().expect("failed to kill child");

        assert_process_exits(
            grandchild_pid,
            "grandchild should be terminated after killing the child",
        );
    }

    #[test]
    fn test_drop_terminates_grandchildren() {
        let temp_dir = tempfile::tempdir().unwrap();
        let (child, grandchild_pid) = spawn_process_tree(temp_dir.path());

        drop(child);

        assert_process_exits(
            grandchild_pid,
            "grandchild should be terminated after dropping the child",
        );
    }

    #[test]
    fn test_closing_a_shared_job_ends_its_process_trees_only() {
        let temp_dir = tempfile::tempdir().unwrap();
        let shared_job = windows_job::SharedJob::new().expect("failed to create the job");
        let parent = spawn_plain(process_tree_command(temp_dir.path()));
        shared_job
            .add(parent.id())
            .expect("failed to add the parent");
        let sibling = spawn_plain(ping_command());
        shared_job
            .add(sibling.id())
            .expect("failed to add the sibling");
        let unrelated = spawn_plain(ping_command());
        let grandchild_pid = wait_for_grandchild(temp_dir.path());

        drop(shared_job);

        assert_process_exits(parent.id(), "the parent should end with the job");
        assert_process_exits(sibling.id(), "the sibling should end with the job");
        assert_process_exits(grandchild_pid, "the grandchild should end with the job");
        assert!(
            process_is_alive(unrelated.id()),
            "a process that was not added should survive"
        );
    }

    #[test]
    fn test_a_job_of_its_own_nests_in_the_shared_job() {
        let shared_job = windows_job::SharedJob::new().expect("failed to create the job");
        let sibling = spawn_plain(ping_command());
        shared_job
            .add(sibling.id())
            .expect("failed to add the sibling");
        let [mut killed, survivor] = std::array::from_fn(|_| {
            let process = spawn_plain(ping_command());
            shared_job
                .add(process.id())
                .expect("failed to add a process");
            Child::from(process)
        });
        assert_eq!(
            survivor.has_running_processes().expect("failed to query"),
            Some(true),
            "a process in the shared job should get a job of its own"
        );

        killed.kill().expect("failed to kill the child");
        assert_process_exits(killed.id(), "the killed child should end");
        assert!(process_is_alive(survivor.id()));
        assert!(process_is_alive(sibling.id()));

        drop(shared_job);
        assert_process_exits(survivor.id(), "the child should end with the shared job");
        assert_process_exits(sibling.id(), "the sibling should end with the shared job");
    }

    #[test]
    fn test_a_process_that_is_in_another_job_ends_with_the_shared_job() {
        let shared_job = windows_job::SharedJob::new().expect("failed to create the job");
        let sibling = spawn_plain(ping_command());
        shared_job
            .add(sibling.id())
            .expect("failed to add the sibling");
        let child = Child::from(spawn_plain(ping_command()));
        assert_eq!(
            child.has_running_processes().expect("failed to query"),
            Some(true)
        );
        shared_job
            .add(child.id())
            .expect("failed to add a process that is in another job");

        drop(shared_job);

        assert_process_exits(child.id(), "the child should end with the shared job");
    }

    fn exit_plan(names: &[&str]) -> ExitPlan {
        ExitPlan::for_programs(
            &names
                .iter()
                .map(|name| name.to_string())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn test_system_error_boxes_are_switched_off_for_the_process() {
        use windows::Win32::System::Diagnostics::Debug::{GetErrorMode, SEM_FAILCRITICALERRORS};

        hide_system_error_boxes();

        // SAFETY: only reads the error mode of this process.
        let mode = unsafe { GetErrorMode() };
        assert_eq!(mode & SEM_FAILCRITICALERRORS.0, SEM_FAILCRITICALERRORS.0);
    }

    #[test]
    fn test_exit_waits_only_for_git() {
        assert!(exit_plan(&["pwsh.exe", "git.exe"]).waits_for_git);
        assert!(exit_plan(&["Git.EXE"]).waits_for_git);
        let without_git: [&[&str]; 3] = [
            &[],
            &["node.exe", "cmd.exe"],
            &["git-credential-manager.exe", "lazygit.exe"],
        ];
        for names in without_git {
            assert_eq!(
                exit_plan(names),
                ExitPlan {
                    waits_for_git: false,
                    keeps_processes: false
                },
                "{names:?}"
            );
        }
    }

    #[test]
    fn test_exit_keeps_processes_only_for_an_installer_of_feather() {
        for installer in [
            "FeatherCode-x86_64.exe",
            "FeatherCode-x86_64.tmp",
            "FeatherCode-x86_64 (1).exe",
            "FeatherCode-1.0.0.exe",
            "feathercode-tray-install.exe",
        ] {
            assert!(
                exit_plan(&["pwsh.exe", installer]).keeps_processes,
                "{installer}"
            );
        }
        for program in [
            "feathercode.exe",
            "FeatherCode.exe",
            "feathercode-tray.exe",
            "Setup.exe",
            "feathercode-notes.txt",
        ] {
            assert!(!exit_plan(&[program]).keeps_processes, "{program}");
        }
    }

    #[test]
    fn test_an_installer_survives_a_normal_exit() {
        const TEST_NAME: &str = "process::windows_tests::test_an_installer_survives_a_normal_exit";
        const IS_INSTALLER: &str = "FEATHER_EXIT_TEST_IS_INSTALLER";

        // The installer is a copy of this program that only waits.
        if std::env::var_os(IS_INSTALLER).is_some() {
            std::thread::sleep(Duration::from_secs(60));
            return;
        }

        let folder = tempfile::tempdir().unwrap();
        let installer = folder.path().join("FeatherCode-x86_64.exe");
        std::fs::copy(
            std::env::current_exe().expect("no test program"),
            &installer,
        )
        .expect("failed to copy the test program");
        let shared_job = windows_job::SharedJob::new().expect("failed to create the job");
        let mut command = gpui_util::new_std_command(&installer);
        command.args(["--exact", TEST_NAME]).env(IS_INSTALLER, "1");
        let mut child = spawn_plain(command);
        shared_job
            .add(child.id())
            .expect("failed to add the installer");

        shared_job
            .prepare_for_exit(Duration::ZERO)
            .expect("failed to prepare the exit");
        drop(shared_job);

        // Windows ends the processes of a job shortly after its last handle was closed.
        std::thread::sleep(Duration::from_millis(500));
        assert!(process_is_alive(child.id()), "the installer should go on");
        child.kill().expect("failed to end the installer");
        smol::block_on(child.status()).expect("failed to reap the installer");
    }

    #[test]
    fn test_a_process_can_break_away_from_the_shared_job() {
        use smol::process::windows::CommandExt as _;
        use windows::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;

        const TEST_NAME: &str =
            "process::windows_tests::test_a_process_can_break_away_from_the_shared_job";
        const START_FILE: &str = "FEATHER_BREAKAWAY_TEST_START_FILE";

        // This program again, because a process can only break away from the job of its parent.
        if let Some(start_file) = std::env::var_os(START_FILE) {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !std::path::Path::new(&start_file).exists() {
                assert!(Instant::now() < deadline, "the parent did not go on");
                std::thread::sleep(Duration::from_millis(50));
            }
            let status = smol::block_on(
                smol::process::Command::new("cmd.exe")
                    .args(["/C", "exit 0"])
                    .creation_flags(CREATE_BREAKAWAY_FROM_JOB.0)
                    .status(),
            )
            .expect("failed to start an independent process");
            assert!(status.success());
            return;
        }

        let folder = tempfile::tempdir().unwrap();
        let start_file = folder.path().join("start");
        let shared_job = windows_job::SharedJob::new().expect("failed to create the job");
        let mut command =
            gpui_util::new_std_command(std::env::current_exe().expect("no test program"));
        command
            .args(["--exact", TEST_NAME])
            .env(START_FILE, &start_file);
        let mut child = spawn_plain(command);
        shared_job
            .add(child.id())
            .expect("failed to add the process");
        std::fs::write(&start_file, "").expect("failed to let the process go on");

        let status = smol::block_on(child.status()).expect("failed to await the process");
        assert!(status.success(), "a process could not break away: {status}");
    }

    #[test]
    fn test_adding_a_process_that_has_ended_is_no_failure() {
        let shared_job = windows_job::SharedJob::new().expect("failed to create the job");
        let mut command = gpui_util::new_std_command("cmd.exe");
        command.args(["/C", "exit 0"]);
        let mut child = spawn_plain(command);
        smol::block_on(child.status()).expect("failed to await cmd");

        shared_job
            .add(child.id())
            .expect("a process that has ended should be ignored");
    }
}
