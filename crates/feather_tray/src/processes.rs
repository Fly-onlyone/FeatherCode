//! What the tray application does with other processes and their windows.

use std::{
    ffi::OsString,
    fs,
    os::windows::ffi::OsStringExt as _,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, ensure};
use util::ResultExt as _;
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
            WPARAM,
        },
        Security::{
            GetTokenInformation, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TokenElevationType,
            TokenElevationTypeFull,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                CreateMutexW, GetCurrentProcess, GetStartupInfoW, OpenMutexW, OpenProcess,
                OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW,
                STARTF_TITLEISLINKNAME, STARTUPINFOW, SYNCHRONIZATION_SYNCHRONIZE,
                TerminateProcess, WaitForSingleObject,
            },
        },
        UI::{
            Input::KeyboardAndMouse::IsWindowEnabled,
            WindowsAndMessaging::{
                ASFW_ANY, AllowSetForegroundWindow, EnumWindows, GetClassNameW, GetPropW,
                GetWindowThreadProcessId, IsWindowVisible, PostMessageW, SetForegroundWindow,
                WM_CLOSE,
            },
        },
    },
    core::{BOOL, HSTRING, PWSTR},
};

use crate::icon::ICON_WINDOW_CLASS;

/// The class of the windows that GPUI opens, in the IDE and in the popup of this program.
pub const GPUI_WINDOW_CLASS: &str = "Zed::Window";

const LONGEST_PATH: usize = 32 * 1024;
const LONGEST_CLASS_NAME: usize = 256;
const QUIT_LIMIT: Duration = Duration::from_secs(5);
const QUIT_INTERVAL: Duration = Duration::from_millis(100);
const TERMINATE_LIMIT: Duration = Duration::from_secs(5);

pub struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this value owns the handle, so nothing has closed it before.
        unsafe { CloseHandle(self.0) }.log_err();
    }
}

/// A named mutex that says that a process of one kind is running in this session.
pub struct SingleInstance {
    _mutex: OwnedHandle,
}

impl SingleInstance {
    /// Returns `None` when another process holds the name.
    pub fn acquire(name: &str) -> Result<Option<Self>> {
        let name = HSTRING::from(name);
        // SAFETY: `name` is a NUL-terminated string that outlives the call.
        let mutex = unsafe { CreateMutexW(None, false, &name) }
            .with_context(|| format!("failed to create the mutex {name}"))?;
        // SAFETY: reads the error value of this thread, which the call above has set.
        let already_exists = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        let mutex = OwnedHandle(mutex);
        Ok((!already_exists).then_some(Self { _mutex: mutex }))
    }

    pub fn is_held(name: &str) -> bool {
        // SAFETY: the name is a NUL-terminated string that lives until the end of the statement.
        let mutex = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(name)) };
        mutex.map(OwnedHandle).is_ok()
    }
}

/// Whether the user started this process with a shortcut. Windows starts the programs of the
/// sign-in without one.
pub fn is_started_by_shortcut() -> bool {
    let mut startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: the pointer is valid for writes.
    unsafe { GetStartupInfoW(&mut startup) };
    startup.dwFlags.contains(STARTF_TITLEISLINKNAME)
}

/// Whether the user gave this process more rights than their other programs have. Where every
/// program of an account has all rights, there is no difference to keep.
pub fn runs_as_administrator() -> Result<bool> {
    let mut token = HANDLE::default();
    // SAFETY: the pointer is valid for writes. The returned handle gets an owner that closes it.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
    let token = OwnedHandle(token);
    let mut elevation = TOKEN_ELEVATION_TYPE::default();
    let mut length = 0;
    // SAFETY: the token is open, and `elevation` has the type and the size of what is asked for.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenElevationType,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut length,
        )
    }?;
    Ok(elevation == TokenElevationTypeFull)
}

/// Returns the ids of the processes that run the file `program`, without this process.
pub fn running(program: &Path) -> Result<Vec<u32>> {
    let file_name = program
        .file_name()
        .with_context(|| format!("{} is not a program", program.display()))?;
    // SAFETY: takes no pointers. The returned handle gets an owner that closes it.
    let snapshot = OwnedHandle(
        unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }
            .context("failed to list the running processes")?,
    );
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut process_ids = Vec::new();
    // SAFETY: `snapshot` is open and `entry` has its size set, as the function requires.
    let mut has_entry = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
    while has_entry {
        let process_id = entry.th32ProcessID;
        // The name is compared first, so that only few processes have to be opened.
        if process_id != std::process::id()
            && text_until_nul(&entry.szExeFile).eq_ignore_ascii_case(file_name)
        {
            match program_of(process_id) {
                Ok(other) if is_same_file(&other, program) => process_ids.push(process_id),
                Ok(_) => {}
                // It can have ended in the meantime.
                Err(error) => log::info!("skipping process {process_id}: {error:#}"),
            }
        }
        // SAFETY: as above.
        has_entry = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
    }
    Ok(process_ids)
}

fn program_of(process_id: u32) -> Result<PathBuf> {
    // SAFETY: takes no pointers. The returned handle gets an owner that closes it.
    let process =
        OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }?);
    let mut path = vec![0u16; LONGEST_PATH];
    let mut length = path.len() as u32;
    // SAFETY: `path` has room for `length` characters, and both live through the call.
    unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(path.as_mut_ptr()),
            &mut length,
        )
    }?;
    path.truncate(length as usize);
    Ok(PathBuf::from(OsString::from_wide(&path)))
}

fn is_same_file(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => left.as_os_str().eq_ignore_ascii_case(right),
    }
}

fn text_until_nul(text: &[u16]) -> OsString {
    let length = text
        .iter()
        .position(|character| *character == 0)
        .unwrap_or(text.len());
    OsString::from_wide(text.get(..length).unwrap_or(text))
}

struct WindowSearch<'a> {
    process_ids: &'a [u32],
    class_name: &'a str,
    found: Vec<HWND>,
}

/// Returns the top-level windows of the class `class_name` in the given processes, hidden ones
/// included.
pub fn windows_of(process_ids: &[u32], class_name: &str) -> Result<Vec<HWND>> {
    let mut search = WindowSearch {
        process_ids,
        class_name,
        found: Vec::new(),
    };
    let parameter = LPARAM(&raw mut search as isize);
    // SAFETY: `collect_window` gets the pointer to `search`, which lives until `EnumWindows`
    // returns and is used by nothing else until then.
    unsafe { EnumWindows(Some(collect_window), parameter) }
        .context("failed to list the open windows")?;
    Ok(search.found)
}

unsafe extern "system" fn collect_window(window: HWND, parameter: LPARAM) -> BOOL {
    // SAFETY: `windows_of` passes the only pointer to a live `WindowSearch`.
    let search = unsafe { &mut *(parameter.0 as *mut WindowSearch) };
    let mut process_id = 0;
    // SAFETY: the pointer is valid for the call, and a window that is gone gives the id 0.
    unsafe { GetWindowThreadProcessId(window, Some(&raw mut process_id)) };
    if search.process_ids.contains(&process_id) {
        let mut class_name = [0u16; LONGEST_CLASS_NAME];
        // SAFETY: writes at most the length of the slice.
        unsafe { GetClassNameW(window, &mut class_name) };
        if text_until_nul(&class_name) == search.class_name {
            search.found.push(window);
        }
    }
    true.into()
}

pub fn is_visible(window: HWND) -> bool {
    // SAFETY: takes no pointers, and returns false for a window that is gone.
    unsafe { IsWindowVisible(window) }.as_bool()
}

/// Whether the IDE says that this window only shows tabs of another one.
pub fn is_side_window(window: HWND) -> bool {
    let property = HSTRING::from(feather_background::SIDE_WINDOW_PROPERTY);
    // SAFETY: the name outlives the call, and a window that is gone has no property.
    !unsafe { GetPropW(window, &property) }.is_invalid()
}

/// A window that is not enabled has an open dialog that waits for an answer.
pub fn is_enabled(window: HWND) -> bool {
    // SAFETY: takes no pointers, and returns false for a window that is gone.
    unsafe { IsWindowEnabled(window) }.as_bool()
}

/// Does what a click on the close button does. The program may ask the user, and stay open.
pub fn request_close(window: HWND) {
    // SAFETY: the message carries no pointers.
    unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.log_err();
}

/// For [`allow_foreground`]. Windows remembers only the last process that was allowed, and Feather
/// runs as more than one.
pub const EVERY_PROCESS: u32 = ASFW_ANY;

/// Lets another process bring its window to the front. Windows only allows it to the process
/// that the user worked with last, which is this one after a click on the icon or in the popup.
pub fn allow_foreground(process_id: u32) {
    // SAFETY: takes no pointers.
    if let Err(error) = unsafe { AllowSetForegroundWindow(process_id) } {
        log::info!("the window of process {process_id} may open behind others: {error}");
    }
}

/// Brings the window of an open popup to the front. Returns `false` when it has none yet.
pub fn bring_popup_to_front(process_ids: &[u32]) -> Result<bool> {
    let Some(window) = windows_of(process_ids, GPUI_WINDOW_CLASS)?
        .into_iter()
        .find(|window| is_visible(*window))
    else {
        return Ok(false);
    };
    // SAFETY: takes no pointers.
    if !unsafe { SetForegroundWindow(window) }.as_bool() {
        log::info!("Windows did not let the popup come to the front");
    }
    Ok(true)
}

/// Ends the icon and an open popup, and returns when they are gone, so that the installer can
/// replace or delete the program. Only processes that run the file of this process are ended:
/// the copy that installs an update runs from another folder.
pub fn quit_other_instances() -> Result<()> {
    let program = std::env::current_exe()?;
    let started = Instant::now();
    loop {
        let process_ids = running(&program)?;
        if process_ids.is_empty() {
            return Ok(());
        }
        if started.elapsed() > QUIT_LIMIT {
            for process_id in process_ids {
                terminate(process_id)?;
            }
            return Ok(());
        }
        // Repeated, because a popup that is just starting has no window yet.
        for class_name in [ICON_WINDOW_CLASS, GPUI_WINDOW_CLASS] {
            for window in windows_of(&process_ids, class_name)? {
                request_close(window);
            }
        }
        thread::sleep(QUIT_INTERVAL);
    }
}

fn terminate(process_id: u32) -> Result<()> {
    // SAFETY: takes no pointers. The returned handle gets an owner that closes it.
    let process =
        unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, process_id) };
    let process = match process {
        Ok(process) => OwnedHandle(process),
        Err(error) => {
            log::info!("process {process_id} has ended by itself: {error}");
            return Ok(());
        }
    };
    // SAFETY: the handle is open. A failure means that the process has already ended, which the
    // wait below finds out.
    unsafe { TerminateProcess(process.0, 1) }.log_err();
    // SAFETY: the handle is open and allows waiting.
    let result = unsafe { WaitForSingleObject(process.0, TERMINATE_LIMIT.as_millis() as u32) };
    ensure!(
        result == WAIT_OBJECT_0,
        "process {process_id} could not be ended"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mutex_is_held_until_its_owner_is_dropped() -> Result<()> {
        let name = format!("FeatherCode-Tray-Test-{}", std::process::id());
        assert!(!SingleInstance::is_held(&name));

        let first = SingleInstance::acquire(&name)?;
        assert!(first.is_some());
        assert!(SingleInstance::is_held(&name));
        assert!(SingleInstance::acquire(&name)?.is_none());
        assert!(SingleInstance::is_held(&name));

        drop(first);
        assert!(!SingleInstance::is_held(&name));
        Ok(())
    }

    #[test]
    fn the_rights_of_this_process_are_known() {
        assert!(runs_as_administrator().is_ok());
        assert!(!is_started_by_shortcut());
    }

    #[test]
    fn processes_are_found_by_their_whole_path() -> Result<()> {
        let program = std::env::current_exe()?;
        assert!(is_same_file(&program_of(std::process::id())?, &program));
        assert!(!running(&program)?.contains(&std::process::id()));

        let folder = tempfile::tempdir()?;
        let same_name = folder.path().join("explorer.exe");
        fs::write(&same_name, "")?;
        assert!(running(&same_name)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_name_ends_at_the_first_nul() {
        assert_eq!(text_until_nul(&[0x66, 0x65, 0, 0x78]), "fe");
        assert_eq!(text_until_nul(&[0x66, 0x65]), "fe");
        assert_eq!(text_until_nul(&[]), "");
    }
}
