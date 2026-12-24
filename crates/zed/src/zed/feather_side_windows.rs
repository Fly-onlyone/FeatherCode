//! Which window is under the pointer at the end of a drag. GPUI knows the places of its own windows,
//! but not what covers them, and measures each of them in the scale of its own screen.

use gpui::{App, DisplayId, Pixels, Point, Window, point, px};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{HWND, POINT},
    Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint, ScreenToClient},
    UI::{
        HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        WindowsAndMessaging::{GA_ROOT, GetAncestor, GetCursorPos, WindowFromPoint},
    },
};
use workspace::feather_side_windows::{FindPlaceUnderPointer, PlaceUnderPointer};

/// The DPI of a screen that is not scaled.
const UNSCALED: f32 = 96.;

pub fn init(cx: &mut App) {
    cx.set_global(FindPlaceUnderPointer(place_under_pointer));
}

/// Called while `source` handles an event, so it is not among the windows that can be asked.
fn place_under_pointer(source: &mut Window, cx: &mut App) -> Option<PlaceUnderPointer> {
    let mut pointer = POINT::default();
    // SAFETY: the pointer is valid for the call.
    unsafe { GetCursorPos(&mut pointer) }.ok()?;
    // SAFETY: takes no pointers. The window can belong to any program.
    let under_pointer = unsafe { GetAncestor(WindowFromPoint(pointer), GA_ROOT) };

    // SAFETY: takes no pointers, and finds the nearest monitor for every point.
    let monitor = unsafe { MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST) };
    let (mut dpi, mut vertical_dpi) = (0, 0);
    // SAFETY: both pointers are valid for the call.
    let has_dpi =
        unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical_dpi) };
    let scale = match has_dpi {
        Ok(()) => dpi as f32 / UNSCALED,
        Err(error) => {
            log::warn!("the scale of a screen is unknown: {error}");
            1.
        }
    };

    let source = Window::window_handle(source);
    let other_window = cx
        .windows()
        .into_iter()
        .filter(|candidate| candidate.window_id() != source.window_id())
        .find_map(|candidate| {
            candidate
                .update(cx, |_, window, _| {
                    let handle = HasWindowHandle::window_handle(window).ok()?;
                    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                        return None;
                    };
                    let handle = HWND(handle.hwnd.get() as *mut _);
                    if handle != under_pointer {
                        return None;
                    }
                    let mut position = pointer;
                    // SAFETY: the window is alive here, and the pointer is valid for the call.
                    let is_known = unsafe { ScreenToClient(handle, &mut position) }.as_bool();
                    is_known.then(|| (candidate, logical(position, window.scale_factor())))
                })
                .ok()
                .flatten()
        });
    Some(PlaceUnderPointer {
        other_window,
        on_screen: logical(pointer, scale),
        display: Some(DisplayId::new(monitor.0 as u64)),
    })
}

fn logical(position: POINT, scale: f32) -> Point<Pixels> {
    point(px(position.x as f32 / scale), px(position.y as f32 / scale))
}
