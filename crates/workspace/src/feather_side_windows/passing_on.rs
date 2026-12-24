//! What a side window leaves to its main window. The crate that owns an action about projects says
//! so with [`pass_on`]: used in a side window, the action runs in the main window instead, which
//! comes to the front.

use super::SideWindows;
use crate::{MultiWorkspace, Workspace};
use gpui::{Action, App, Div, Entity, Global, InteractiveElement as _, Window, WindowHandle};
use util::ResultExt as _;

#[derive(Default)]
struct PassedOn {
    captures: Vec<fn(Div) -> Div>,
    /// The main window, while it runs an action of a side window.
    running_in: Option<WindowHandle<MultiWorkspace>>,
}

impl Global for PassedOn {}

/// Runs this action in the main window when it is used in a side window.
pub fn pass_on<A: Action>(cx: &mut App) {
    cx.default_global::<PassedOn>()
        .captures
        .push(|div| div.capture_action(run_in_main_window::<A>));
}

/// Like [`pass_on`], but the main window stays where it is. For an action that shows nothing.
pub fn pass_on_behind<A: Action>(cx: &mut App) {
    cx.default_global::<PassedOn>()
        .captures
        .push(|div| div.capture_action(run_behind::<A>));
}

/// Takes the actions that a side window passes on before anything in the window gets them.
pub(crate) fn capture_passed_on(mut div: Div, cx: &App) -> Div {
    if let Some(passed_on) = cx.try_global::<PassedOn>() {
        for capture in &passed_on.captures {
            div = capture(div);
        }
    }
    div
}

/// The window for an action that asks for the active one. Windows activates a window later than the
/// action runs there.
pub(crate) fn window_of_passed_on_action(cx: &App) -> Option<WindowHandle<MultiWorkspace>> {
    cx.try_global::<PassedOn>()?.running_in
}

fn run_in_main_window<A: Action>(action: &A, window: &mut Window, cx: &mut App) {
    leave_to_main_window(action, true, window, cx);
}

fn run_behind<A: Action>(action: &A, window: &mut Window, cx: &mut App) {
    leave_to_main_window(action, false, window, cx);
}

fn leave_to_main_window(
    action: &dyn Action,
    comes_to_front: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some((main_window, main)) = SideWindows::find(window.window_handle().window_id(), cx)
        .and_then(|side_window| Some((side_window.main_window?, side_window.main.upgrade()?)))
    else {
        return;
    };
    cx.stop_propagation();
    dispatch_in_main_window(main_window, main, action.boxed_clone(), comes_to_front, cx);
}

fn dispatch_in_main_window(
    main_window: WindowHandle<MultiWorkspace>,
    main: Entity<Workspace>,
    action: Box<dyn Action>,
    comes_to_front: bool,
    cx: &mut App,
) {
    cx.defer(move |cx| {
        main_window
            .update(cx, |main_window, window, cx| {
                if comes_to_front {
                    window.activate_window();
                }
                if *main_window.workspace() == main {
                    dispatch(action, window, cx);
                } else {
                    // The window shows another project, which must not get the action. The next
                    // frame has the listeners of this one.
                    main_window.activate(main, None, window, cx);
                    window.on_next_frame(move |window, cx| dispatch(action, window, cx));
                    window.refresh();
                }
            })
            .log_err();
    });
}

fn dispatch(action: Box<dyn Action>, window: &mut Window, cx: &mut App) {
    cx.default_global::<PassedOn>().running_in = window.window_handle().downcast();
    window.dispatch_action(action, cx);
    // Runs right after the action.
    cx.defer(|cx| cx.default_global::<PassedOn>().running_in = None);
}
