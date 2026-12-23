//! Feather: editor tabs in a window of their own. Such a side window has a reduced [`Workspace`] on
//! the project of its main window: the same buffers, breakpoints and repositories, but no tool
//! windows, no place in the database, and never another project. What a project asks or says once
//! is for its main window.
//!
//! The windows of a project find each other here and not through the other `Workspace`, which can
//! be in the middle of an update. Do not read an entity of another window while a window draws:
//! GPUI takes the window that drew an entity last for its window, and sends its events there.

use crate::{MultiWorkspace, Workspace};
use gpui::{App, Context, Entity, Global, WeakEntity, Window, WindowHandle, WindowId};

struct SideWindow {
    window: WindowHandle<MultiWorkspace>,
    /// `None` when it closed before its side window.
    main_window: Option<WindowHandle<MultiWorkspace>>,
}

#[derive(Default)]
struct SideWindows(Vec<SideWindow>);

impl Global for SideWindows {}

impl SideWindows {
    fn find(window: WindowId, cx: &App) -> Option<&SideWindow> {
        cx.try_global::<Self>()?
            .0
            .iter()
            .find(|side_window| side_window.window.window_id() == window)
    }

    fn add(side_window: SideWindow, cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
            cx.on_window_closed(Self::window_was_closed).detach();
        }
        cx.global_mut::<Self>().0.push(side_window);
    }

    fn window_was_closed(cx: &mut App, closed: WindowId) {
        let side_windows = &mut cx.global_mut::<Self>().0;
        side_windows.retain(|side_window| side_window.window.window_id() != closed);
        for side_window in side_windows {
            if side_window
                .main_window
                .is_some_and(|main_window| main_window.window_id() == closed)
            {
                side_window.main_window = None;
            }
        }
    }
}

pub fn is_side_window(window: WindowId, cx: &App) -> bool {
    SideWindows::find(window, cx).is_some()
}

/// `None` when this is not a side window, or when its main window is closed.
pub fn main_window_of(window: WindowId, cx: &App) -> Option<WindowHandle<MultiWorkspace>> {
    SideWindows::find(window, cx)?.main_window
}

/// Every window that holds projects, also a hidden one.
pub fn main_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.windows()
        .into_iter()
        .filter(|window| !is_side_window(window.window_id(), cx))
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect()
}

/// Where a project opens that was asked for in this window.
pub fn window_for_projects(
    window: Option<WindowHandle<MultiWorkspace>>,
    cx: &App,
) -> Option<WindowHandle<MultiWorkspace>> {
    let window = window?;
    if is_side_window(window.window_id(), cx) {
        main_window_of(window.window_id(), cx)
    } else {
        Some(window)
    }
}

/// The window with the project that the user works in, also while one of its side windows is active.
pub fn active_main_window(cx: &App) -> Option<WindowHandle<MultiWorkspace>> {
    window_for_projects(cx.active_window()?.downcast(), cx)
}

impl Workspace {
    /// A workspace for the root of a new window that shows tabs of `main`.
    pub fn new_side_window(
        main: &Entity<Workspace>,
        main_window: WindowHandle<MultiWorkspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (project, app_state) = {
            let main = main.read(cx);
            (main.project.clone(), main.app_state.clone())
        };
        let mut workspace = Self::new(None, project, app_state.clone(), window, cx);
        workspace.side_window_of = Some(main.downgrade());
        // Followers and settings look for one workspace of a project, and the session restores one.
        let this = cx.weak_entity();
        app_state.workspace_store.update(cx, |store, _| {
            store.workspaces.retain(|(_, workspace)| *workspace != this);
        });
        workspace.active_call = None;
        workspace.session_id = None;
        workspace.active_pane.update(cx, |pane, _| {
            pane.set_should_display_welcome_page(false);
        });
        match window.window_handle().downcast::<MultiWorkspace>() {
            Some(window) => SideWindows::add(
                SideWindow {
                    window,
                    main_window: Some(main_window),
                },
                cx,
            ),
            None => log::error!("a side window needs a MultiWorkspace as its root"),
        }
        workspace
    }

    /// Whether this workspace shows tabs of another one in a window of their own.
    pub fn is_side_window(&self) -> bool {
        self.side_window_of.is_some()
    }

    /// The workspace that this side window belongs to, while it is open.
    pub fn main_workspace(&self) -> Option<Entity<Workspace>> {
        self.side_window_of.as_ref().and_then(WeakEntity::upgrade)
    }

    /// Whether the main window deals with an event of the project that would be asked or said
    /// twice otherwise.
    pub(crate) fn main_window_answers(&self, event: &project::Event) -> bool {
        matches!(
            event,
            project::Event::Toast { .. }
                | project::Event::HideToast { .. }
                | project::Event::ResourceApproval(_)
                | project::Event::LanguageServerPrompt(_)
                | project::Event::AgentLocationChanged
        ) && self.main_workspace().is_some()
    }
}

/// Opens an empty side window for the displayed workspace of a window.
#[cfg(any(test, feature = "test-support"))]
pub fn open_for_test(
    main_window: WindowHandle<MultiWorkspace>,
    cx: &mut gpui::TestAppContext,
) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>) {
    use gpui::AppContext as _;

    let main = main_window
        .read_with(cx, |main_window, _| main_window.workspace().clone())
        .expect("the main window is open");
    let side_window = cx.add_window(|window, cx| {
        let workspace = cx.new(|cx| Workspace::new_side_window(&main, main_window, window, cx));
        MultiWorkspace::new(workspace, window, cx)
    });
    cx.run_until_parked();
    let workspace = side_window
        .read_with(cx, |side_window, _| side_window.workspace().clone())
        .expect("the side window is open");
    (side_window, workspace)
}

#[cfg(test)]
mod tests;
