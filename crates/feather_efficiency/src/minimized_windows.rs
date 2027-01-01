//! GPUI 0.3.0 puts its frame callback aside when a window is told that it is minimized, and takes
//! it back at the restore. Told so twice, it puts nothing aside in the callback's place and never
//! draws that window again (<https://github.com/zed-industries/gpui/issues/1089>). Windows tells a
//! minimized window so again, for example when the screens change. It also does not resize its
//! picture at the first size after a restore (<https://github.com/zed-industries/gpui/pull/492>).
//! A window procedure in front of GPUI's drops the repetition and tells the restored size twice.
//! Remove this with a GPUI that has both repairs.

use std::ffi::c_void;

use anyhow::{Context as _, Result, anyhow, bail};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use util::ResultExt as _;
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM},
        System::Threading::GetCurrentThreadId,
        UI::WindowsAndMessaging::{
            CallNextHookEx, CallWindowProcW, GWLP_WNDPROC, GetClassNameW, GetPropW,
            GetSystemMetrics, HCBT_CREATEWND, IsIconic, IsWindowVisible, RemovePropW,
            SIZE_MAXIMIZED, SIZE_MINIMIZED, SIZE_RESTORED, SM_CMONITORS, SetPropW,
            SetWindowLongPtrW, SetWindowsHookExW, WH_CBT, WM_NCDESTROY, WM_SIZE, WNDPROC,
        },
    },
    core::{PCWSTR, w},
};

const GPUI_WINDOW_CLASS: &str = "Zed::Window";
/// Holds GPUI's window procedure.
const PROCEDURE_BEHIND: PCWSTR = w!("FeatherProcedureBehind");
/// Present while the last size that GPUI was told is that of a minimized window.
const TOLD_MINIMIZED: PCWSTR = w!("FeatherToldMinimized");
/// The last `WM_SIZE` messages of a window, the newest in the lowest four bits, each as its kind
/// plus one.
const LAST_SIZES: PCWSTR = w!("FeatherLastSizes");

/// Covers every GPUI window that the calling thread makes from now on.
pub fn keep_windows_drawing() -> Result<()> {
    // SAFETY: a hook for the calling thread needs no module, and the procedure is part of the
    // program.
    unsafe { SetWindowsHookExW(WH_CBT, Some(watch_new_windows), None, GetCurrentThreadId()) }
        .context("failed to watch for new windows")?;
    Ok(())
}

/// What Windows knows of a window, for the log of one that stopped drawing.
pub fn window_state(window: &gpui::Window) -> Result<String> {
    // `gpui::Window` has a method of the same name.
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| anyhow!("the window has no native handle: {error}"))?;
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        bail!("the window has no Win32 handle");
    };
    let window = HWND(handle.hwnd.get() as *mut c_void);
    // SAFETY: the handle is that of a window which exists, and the calls only read.
    let (is_minimized, is_visible, screens, mut history) = unsafe {
        (
            IsIconic(window).as_bool(),
            IsWindowVisible(window).as_bool(),
            GetSystemMetrics(SM_CMONITORS),
            GetPropW(window, LAST_SIZES).0 as usize,
        )
    };
    let mut sizes = Vec::new();
    while history != 0 {
        sizes.push(match (history & 0xf) as u32 - 1 {
            SIZE_RESTORED => "restored",
            SIZE_MINIMIZED => "minimized",
            SIZE_MAXIMIZED => "maximized",
            _ => "other",
        });
        history >>= 4;
    }
    sizes.reverse();
    Ok(format!(
        "minimized: {is_minimized}, visible: {is_visible}, screens: {screens}, last size \
         messages: {}",
        sizes.join(", ")
    ))
}

unsafe extern "system" fn watch_new_windows(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HCBT_CREATEWND as i32 {
        let window = HWND(wparam.0 as *mut _);
        let mut class_name = [0; 32];
        // SAFETY: Windows passes the window that is being made.
        let length = unsafe { GetClassNameW(window, &mut class_name) };
        let is_gpui_window = class_name
            .get(..length.max(0) as usize)
            .is_some_and(|name| String::from_utf16_lossy(name) == GPUI_WINDOW_CLASS);
        if is_gpui_window {
            put_in_front(window);
        }
    }
    // SAFETY: the values are the ones Windows passed to this hook.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

fn put_in_front(window: HWND) {
    // SAFETY: the window is being made on this thread, which handles none of its messages until
    // this hook returns, so the new procedure finds the old one stored.
    unsafe {
        let procedure = window_procedure as *const () as usize as isize;
        let behind = SetWindowLongPtrW(window, GWLP_WNDPROC, procedure);
        if behind == 0 {
            log::error!("the window keeps GPUI's own answer to being minimized");
            return;
        }
        if SetPropW(window, PROCEDURE_BEHIND, Some(HANDLE(behind as *mut _)))
            .log_err()
            .is_none()
        {
            SetWindowLongPtrW(window, GWLP_WNDPROC, behind);
        }
    }
}

unsafe extern "system" fn window_procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `put_in_front` stored the window's former procedure before this one could be
    // called, and the message is the one Windows called this procedure with.
    unsafe {
        let behind =
            std::mem::transmute::<*mut c_void, WNDPROC>(GetPropW(window, PROCEDURE_BEHIND).0);
        let mut times = 1;
        if message == WM_SIZE {
            note_size(window, wparam.0 as u32);
            times = times_to_tell(window, wparam.0 as u32);
        } else if message == WM_NCDESTROY {
            // Windows asks for the properties of a window to be removed before it ends. Neither
            // call can fail in a way that matters then, and most windows were never minimized.
            let _ = RemovePropW(window, TOLD_MINIMIZED);
            let _ = RemovePropW(window, LAST_SIZES);
            let _ = RemovePropW(window, PROCEDURE_BEHIND);
        }
        let mut answer = LRESULT(0);
        for _ in 0..times {
            answer = CallWindowProcW(behind, window, message, wparam, lparam);
        }
        answer
    }
}

fn note_size(window: HWND, kind: u32) {
    // SAFETY: the window is the one whose procedure runs. The value is a number, never followed.
    unsafe {
        let history = GetPropW(window, LAST_SIZES).0 as usize;
        let history = (history << 4) | ((kind as usize + 1) & 0xf);
        SetPropW(window, LAST_SIZES, Some(HANDLE(history as *mut c_void))).log_err();
    }
}

/// How often GPUI hears of a size of the kind `kind`.
fn times_to_tell(window: HWND, kind: u32) -> usize {
    match kind {
        SIZE_MINIMIZED => {
            // SAFETY: the window is the one whose procedure runs.
            if !unsafe { GetPropW(window, TOLD_MINIMIZED) }.is_invalid() {
                return 0;
            }
            // SAFETY: as above. The value only has to be something.
            unsafe { SetPropW(window, TOLD_MINIMIZED, Some(HANDLE(1 as *mut _))) }.log_err();
            1
        }
        // GPUI only takes its callback back at the first, and resizes its picture at the next.
        // SAFETY: the window is the one whose procedure runs. Removing fails when it was not
        // minimized.
        SIZE_RESTORED | SIZE_MAXIMIZED
            if unsafe { RemovePropW(window, TOLD_MINIMIZED) }.is_ok() =>
        {
            2
        }
        _ => 1,
    }
}
