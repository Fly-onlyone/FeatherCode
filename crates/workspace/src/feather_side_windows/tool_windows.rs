//! A side window has no tool windows. What the user does with one there happens in the main window
//! of the project, and the crate that owns the tool window says how: with [`pass_on`](super::pass_on)
//! when an action needs nothing from the side window, and with
//! [`show_in_main_window`](Workspace::show_in_main_window) when it does.

use super::{SideWindows, own_window::own_panel};
use crate::{DebuggerProvider, MultiWorkspace, Panel, Workspace};
use gpui::{AnyWindowHandle, App, Context, Entity, Window, WindowHandle};
use project::{Project, debugger::session::ThreadStatus};
use std::sync::Arc;
use util::ResultExt as _;

/// The main window and its workspace, when this is a side window. `None` in the inner option when
/// the main window is closed.
pub(super) fn main_of(
    window: &Window,
    cx: &App,
) -> Option<Option<(WindowHandle<MultiWorkspace>, Entity<Workspace>)>> {
    let side_window = SideWindows::find(window.window_handle().window_id(), cx)?;
    Some(side_window.main_window.zip(side_window.main.upgrade()))
}

pub(super) fn bring_to_front(main: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    window.activate_window();
    if let Some(Some(root)) = window.root::<MultiWorkspace>()
        && root.read(cx).workspace() != main
    {
        root.update(cx, |root, cx| root.activate(main.clone(), None, window, cx));
    }
}

/// A tool window shows what the user asked for in a side window, so its window comes to the front.
pub fn leave_side_window(window: &Window, cx: &App) {
    let is_in_side_window = cx
        .active_window()
        .and_then(|active| super::main_window_of(active.window_id(), cx))
        .is_some_and(|main_window| main_window.window_id() == window.window_handle().window_id());
    if is_in_side_window {
        window.activate_window();
    }
}

/// Runs `action` in the main window of `window`, which must be a side window. For the methods of a
/// tool window that are called from other windows.
pub fn update_in_main_window<T: 'static>(
    this: &Entity<T>,
    window: &Window,
    cx: &mut App,
    action: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static,
) {
    let this = this.clone();
    if let Some(Some((main_window, main))) = main_of(window, cx) {
        cx.defer(move |cx| {
            AnyWindowHandle::from(main_window)
                .update(cx, |_, window, cx| {
                    bring_to_front(&main, window, cx);
                    this.update(cx, |this, cx| action(this, window, cx));
                })
                .log_err();
        });
    }
}

impl Workspace {
    /// The panel of this project, also when it is in the main window. Only for what an action
    /// does: a panel that is read while a side window draws takes that window for its own.
    pub fn panel_of_project<T: Panel>(&self, cx: &App) -> Option<Entity<T>> {
        own_panel::<T>(self.main_id(), cx)
            .or_else(|| self.panel::<T>(cx))
            .or_else(|| self.main_workspace()?.read(cx).panel::<T>(cx))
    }

    /// Does something with the tool windows. From a side window it happens in the main window,
    /// which comes to the front, after what runs now. In the main window it happens at once.
    pub fn show_in_main_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        match main_of(window, cx) {
            None => action(self, window, cx),
            Some(None) => {
                self.explain_side_window("The main window of this project is closed.", cx);
            }
            Some(Some((main_window, main))) => cx.defer(move |cx| {
                AnyWindowHandle::from(main_window)
                    .update(cx, |_, window, cx| {
                        bring_to_front(&main, window, cx);
                        main.update(cx, |main, cx| action(main, window, cx));
                    })
                    .log_err();
            }),
        }
    }

    /// Like [`show_in_main_window`](Self::show_in_main_window), but at once also from a side
    /// window, for what has an answer. `None` when the main window is closed.
    pub fn ask_main_window<R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        comes_to_front: impl FnOnce(&R) -> bool,
        question: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> Option<R> {
        match main_of(window, cx) {
            None => Some(question(self, window, cx)),
            Some(None) => None,
            // The main workspace is in an update of its own.
            Some(Some((_, main))) if main.entity_id() == cx.entity_id() => {
                Some(question(self, window, cx))
            }
            Some(Some((main_window, main))) => AnyWindowHandle::from(main_window)
                .update(cx, |_, window, cx| {
                    let answer = main.update(cx, |main, cx| question(main, window, cx));
                    if comes_to_front(&answer) {
                        bring_to_front(&main, window, cx);
                    }
                    answer
                })
                .log_err(),
        }
    }

    /// Whether this is a side window whose main window has the panel. Then `action` runs there.
    pub(crate) fn leaves_panel_to_main_window<T: Panel>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) -> bool {
        let is_left = !matches!(main_of(window, cx), None | Some(None))
            && self.own_tool_window() != Some(T::panel_key())
            && self.panel_of_project::<T>(cx).is_some();
        if is_left {
            self.show_in_main_window(window, cx, action);
        }
        is_left
    }

    /// Who debugs for this project, also when that is the main window.
    pub fn debugger_provider_of_project(&self, cx: &App) -> Option<Arc<dyn DebuggerProvider>> {
        self.debugger_provider()
            .or_else(|| self.main_workspace()?.read(cx).debugger_provider())
    }

    /// Whether this project has a window that runs tasks.
    pub(crate) fn has_task_provider(&self, cx: &App) -> bool {
        let has_provider = |workspace: &Workspace| {
            workspace.terminal_provider.is_some() || workspace.run_provider.is_some()
        };
        has_provider(self)
            || self
                .main_workspace()
                .is_some_and(|main| has_provider(main.read(cx)))
    }
}

/// What the debugger does, for the shortcuts of a side window. The Debug window knows which session
/// is selected, but it must not be read while another window draws.
pub(crate) fn thread_status_of_project(
    project: &Entity<Project>,
    cx: &App,
) -> Option<ThreadStatus> {
    let dap_store = project.read(cx).dap_store();
    let mut status = None;
    for session in dap_store.read(cx).sessions() {
        let session = session.read(cx);
        if session.is_terminated() || session.is_building() {
            continue;
        }
        if session.any_stopped_thread() {
            return Some(ThreadStatus::Stopped);
        }
        status = Some(ThreadStatus::Running);
    }
    status
}
