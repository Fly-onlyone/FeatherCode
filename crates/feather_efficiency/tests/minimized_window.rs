//! A real GPUI window goes on to draw after it was told twice in a row that it is minimized. The
//! test has a program of its own, because it runs a GPUI application.

#![cfg(windows)]

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicIsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, bail};
use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, IntoElement, Render, Window, WindowBounds,
    WindowHandle, WindowOptions, div, point, px, size,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    UI::WindowsAndMessaging::{
        CallWindowProcW, GWLP_WNDPROC, GetClientRect, GetWindowPlacement, SIZE_MINIMIZED,
        SIZE_RESTORED, SW_HIDE, SW_SHOW, SW_SHOWMINNOACTIVE, SW_SHOWNA, SW_SHOWNOACTIVATE,
        SendMessageW, SetWindowLongPtrW, SetWindowPlacement, ShowWindow, WINDOWPLACEMENT, WM_SIZE,
        WNDPROC,
    },
};

struct FrameCounter(Rc<Cell<usize>>);

impl Render for FrameCounter {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.set(self.0.get() + 1);
        div()
    }
}

#[derive(Debug)]
struct FramesDrawn {
    at_first: usize,
    after_hide_and_show: usize,
    /// The kinds of the `WM_SIZE` messages that Windows itself sent meanwhile.
    sizes_of_hide_and_show: Vec<u32>,
    after_two_minimized_messages: usize,
    after_many_with_hiding_and_showing: usize,
    state: String,
}

static SIZES: Mutex<Vec<u32>> = Mutex::new(Vec::new());
static PROCEDURE_BEFORE: AtomicIsize = AtomicIsize::new(0);

unsafe extern "system" fn note_sizes(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_SIZE {
        SIZES
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(wparam.0 as u32);
    }
    // SAFETY: the value is the one `SetWindowLongPtrW` returned for this window's procedure, and
    // the message is the one Windows called this procedure with.
    unsafe {
        let before: WNDPROC =
            std::mem::transmute::<isize, WNDPROC>(PROCEDURE_BEFORE.load(Ordering::Relaxed));
        CallWindowProcW(before, window, message, wparam, lparam)
    }
}

fn take_sizes() -> Vec<u32> {
    std::mem::take(&mut *SIZES.lock().unwrap_or_else(PoisonError::into_inner))
}

#[test]
fn test_a_window_draws_after_it_was_told_twice_that_it_is_minimized() -> Result<()> {
    feather_efficiency::keep_windows_drawing()?;
    let outcome = Rc::new(RefCell::new(None));
    gpui_platform::application().run({
        let outcome = outcome.clone();
        move |cx: &mut App| {
            let frames = Rc::new(Cell::new(0));
            let options = WindowOptions {
                focus: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(50.), px(50.)),
                    size(px(400.), px(300.)),
                ))),
                ..WindowOptions::default()
            };
            let opened = cx.open_window(options, {
                let frames = frames.clone();
                move |_, cx| cx.new(|_| FrameCounter(frames))
            });
            cx.spawn(async move |cx| {
                let drawn = match opened.await {
                    Ok(window) => minimize_and_restore(window, &frames, cx).await,
                    Err(error) => Err(error),
                };
                *outcome.borrow_mut() = Some(drawn);
                cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });

    let drawn = outcome
        .borrow_mut()
        .take()
        .context("the application ended before the window was checked")??;
    println!(
        "size messages of hide and show: {:?}",
        drawn.sizes_of_hide_and_show
    );
    assert!(
        drawn.at_first > 0
            && drawn.after_hide_and_show > 0
            && drawn.after_two_minimized_messages > 0
            && drawn.after_many_with_hiding_and_showing > 0,
        "the window stopped drawing: {drawn:?}"
    );
    // The report for the log has what was sent, also what GPUI never heard of.
    assert!(
        drawn.state.starts_with("minimized: false, visible: true")
            && drawn.state.contains("minimized, minimized, minimized"),
        "{}",
        drawn.state
    );
    Ok(())
}

async fn minimize_and_restore(
    window: WindowHandle<FrameCounter>,
    frames: &Cell<usize>,
    cx: &mut AsyncApp,
) -> Result<FramesDrawn> {
    let handle = window.update(cx, |_, window, _| native_handle(window))??;
    // SAFETY: the window is this test's and was made on this thread. The procedure it had before is
    // stored before this thread handles its next message.
    let before = unsafe {
        SetWindowLongPtrW(
            handle,
            GWLP_WNDPROC,
            note_sizes as *const () as usize as isize,
        )
    };
    if before == 0 {
        bail!("the window procedure could not be replaced");
    }
    PROCEDURE_BEFORE.store(before, Ordering::Relaxed);
    let at_first = count_frames(window, frames, cx).await?;

    // What Feather does with a window that is closed while it is minimized and shown again later.
    // `ShowWindow` calls back into the window, so it runs while the application is not borrowed.
    take_sizes();
    // SAFETY: the window is this test's, and `placement` is writable and says its own length.
    unsafe {
        // The result is the window's visibility before the call, which is of no use here.
        let _ = ShowWindow(handle, SW_SHOWMINNOACTIVE);
        let _ = ShowWindow(handle, SW_HIDE);
        let mut placement = WINDOWPLACEMENT {
            length: size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        GetWindowPlacement(handle, &mut placement)?;
        SetWindowPlacement(handle, &placement)?;
        let _ = ShowWindow(handle, SW_SHOW);
        let _ = ShowWindow(handle, SW_SHOWNOACTIVATE);
    }
    let sizes_of_hide_and_show = take_sizes();
    let after_hide_and_show = count_frames(window, frames, cx).await?;

    let mut client = RECT::default();
    // SAFETY: `client` is writable for the whole call.
    unsafe { GetClientRect(handle, &mut client) }?;
    let restored_size = LPARAM(((client.bottom << 16) | client.right) as isize);
    send_size(handle, SIZE_MINIMIZED, LPARAM(0));
    send_size(handle, SIZE_MINIMIZED, LPARAM(0));
    send_size(handle, SIZE_RESTORED, restored_size);
    let after_two_minimized_messages = count_frames(window, frames, cx).await?;

    // Several in a row, mixed with hiding and showing, as a screen that turns off and on again can
    // send them while the user closes and opens the window.
    // SAFETY: the window is this test's. The results are its visibility before each call.
    unsafe {
        let _ = ShowWindow(handle, SW_SHOWMINNOACTIVE);
        for show in [SW_HIDE, SW_SHOWNA, SW_HIDE, SW_SHOWNA] {
            send_size(handle, SIZE_MINIMIZED, LPARAM(0));
            let _ = ShowWindow(handle, show);
            send_size(handle, SIZE_MINIMIZED, LPARAM(0));
        }
        let _ = ShowWindow(handle, SW_SHOWNOACTIVATE);
    }
    let after_many_with_hiding_and_showing = count_frames(window, frames, cx).await?;
    let state = window.update(cx, |_, window, _| feather_efficiency::window_state(window))??;

    Ok(FramesDrawn {
        at_first,
        after_hide_and_show,
        sizes_of_hide_and_show,
        after_two_minimized_messages,
        after_many_with_hiding_and_showing,
        state,
    })
}

fn send_size(window: HWND, kind: u32, new_size: LPARAM) {
    // SAFETY: the window is this test's, and the message holds numbers only.
    unsafe { SendMessageW(window, WM_SIZE, Some(WPARAM(kind as usize)), Some(new_size)) };
}

async fn count_frames(
    window: WindowHandle<FrameCounter>,
    frames: &Cell<usize>,
    cx: &mut AsyncApp,
) -> Result<usize> {
    let start = frames.get();
    for _ in 0..20 {
        window.update(cx, |_, _, cx| cx.notify())?;
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
    Ok(frames.get() - start)
}

fn native_handle(window: &Window) -> Result<HWND> {
    // `Window` has a method of the same name.
    let handle = HasWindowHandle::window_handle(window)
        .map_err(|error| anyhow::anyhow!("the window has no native handle: {error}"))?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as *mut _)),
        handle => bail!("unexpected native handle {handle:?}"),
    }
}
