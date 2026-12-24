//! Feather: editor tabs in a window of their own. Such a side window has a reduced [`Workspace`] on
//! the project of its main window: the same buffers, breakpoints and repositories, but no tool
//! windows, and never another project. What a project asks or says once
//! is for its main window.
//!
//! The windows of a project find each other here and not through the other `Workspace`, which can
//! be in the middle of an update. Do not read an entity of another window while a window draws:
//! GPUI takes the window that drew an entity last for its window, and sends its events there.

mod closing;
mod dragging;
mod opening;
mod own_window;
mod passing_on;
mod saved;
mod tool_windows;

use crate::{
    AddFolderToProject, CloseActiveDock, CloseAllDocks, CloseProject, MaximizeToolWindow,
    MultiWorkspace, Open, Pane, ToggleAllDocks, ToggleBottomDock, ToggleLeftDock, ToggleRightDock,
    Workspace, project_window_title,
};
use anyhow::Result;
pub use closing::close_hidden_side_windows;
use closing::{AskingWindow, WindowPane};
pub(crate) use closing::{
    close, close_side_windows, close_side_windows_of, is_in_another_window, may_close_family,
    may_close_side_window, save_other_windows,
};
use collections::{HashMap, HashSet};
pub use dragging::{FindPlaceUnderPointer, PlaceUnderPointer};
pub(crate) use dragging::{drag_end_listener, tab_was_grabbed};
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Context, Entity, EntityId, Global,
    SharedString, WeakEntity, Window, WindowBounds, WindowHandle, WindowId, WindowOptions,
};
pub(crate) use opening::reason_to_stay;
pub use opening::{DockTabs, OpenInNewWindow};
pub(crate) use own_window::can_have_own_window;
use own_window::{OwnToolWindow, OwnWindows};
pub use own_window::{offer_own_window, with_editors};
pub(crate) use passing_on::{capture_passed_on, window_of_passed_on_action};
pub use passing_on::{pass_on, pass_on_behind, pass_on_to};
pub use saved::collect_garbage;
pub(crate) use saved::save_tabs;
pub(crate) use tool_windows::thread_status_of_project;
pub use tool_windows::{leave_side_window, update_in_main_window};
use util::ResultExt as _;

/// The actions of this crate that a side window leaves to its main window: those about projects,
/// and those about the docks, which it does not have.
pub(crate) fn init(cx: &mut App) {
    pass_on::<Open>(cx);
    pass_on::<AddFolderToProject>(cx);
    pass_on::<CloseProject>(cx);
    pass_on::<ToggleLeftDock>(cx);
    pass_on::<ToggleRightDock>(cx);
    pass_on::<ToggleBottomDock>(cx);
    pass_on::<ToggleAllDocks>(cx);
    pass_on::<CloseActiveDock>(cx);
    pass_on::<CloseAllDocks>(cx);
    pass_on::<MaximizeToolWindow>(cx);
}

struct SideWindow {
    window: WindowHandle<MultiWorkspace>,
    workspace: WeakEntity<Workspace>,
    main: WeakEntity<Workspace>,
    /// `None` when it closed, or let go of its workspace, before this side window closed.
    main_window: Option<WindowHandle<MultiWorkspace>>,
    /// `None` when it has tabs.
    tool_window: Option<OwnToolWindow>,
}

#[derive(Default)]
struct SideWindows {
    windows: Vec<SideWindow>,
    /// The panes of every workspace, which each workspace writes itself.
    panes: HashMap<EntityId, Vec<WeakEntity<Pane>>>,
    asking: HashMap<EntityId, AskingWindow>,
    /// The main workspaces that close next with their texts in the database.
    putting_away: HashSet<EntityId>,
    /// The tab that the user drags.
    in_hand: Option<dragging::TabInHand>,
    /// The window of each main workspace, or of one of its side windows, that was active last.
    last_active: HashMap<EntityId, WindowId>,
    own_windows: OwnWindows,
}

impl Global for SideWindows {}

impl SideWindows {
    fn state(cx: &mut App) -> &mut Self {
        if !cx.has_global::<Self>() {
            cx.set_global(Self::default());
            cx.on_window_closed(Self::window_was_closed).detach();
        }
        cx.global_mut::<Self>()
    }

    fn windows(cx: &App) -> &[SideWindow] {
        cx.try_global::<Self>()
            .map(|state| state.windows.as_slice())
            .unwrap_or_default()
    }

    fn find(window: WindowId, cx: &App) -> Option<&SideWindow> {
        Self::windows(cx)
            .iter()
            .find(|side_window| side_window.window.window_id() == window)
    }

    fn workspace_in(window: WindowId, cx: &App) -> Option<Entity<Workspace>> {
        Self::find(window, cx)?.workspace.upgrade()
    }

    fn forget(window: WindowId, cx: &mut App) -> Option<SideWindow> {
        let windows = &mut Self::state(cx).windows;
        let index = windows
            .iter()
            .position(|side_window| side_window.window.window_id() == window)?;
        let forgotten = windows.remove(index);
        let last_active = &mut Self::state(cx).last_active;
        let main = forgotten.main.entity_id();
        if last_active.get(&main) == Some(&window) {
            last_active.remove(&main);
            let main = forgotten.main.clone();
            // Later, because the main workspace can be in an update.
            cx.defer(move |cx| {
                if let Some(main) = main.upgrade() {
                    main.update(cx, |main, cx| main.publish_active_file(cx));
                }
            });
        }
        Some(forgotten)
    }

    fn panes_of(workspace: EntityId, cx: &App) -> Vec<Entity<Pane>> {
        cx.try_global::<Self>()
            .and_then(|state| state.panes.get(&workspace))
            .into_iter()
            .flatten()
            .filter_map(WeakEntity::upgrade)
            .collect()
    }

    /// The panes of a main window, unless it is closed, and then those of its side windows.
    fn panes_of_family(
        main: EntityId,
        main_window: Option<WindowHandle<MultiWorkspace>>,
        cx: &App,
    ) -> Vec<WindowPane> {
        let main_window = main_window.map(|window| (window, main));
        let side_windows = Self::windows(cx)
            .iter()
            .filter(|side_window| side_window.main.entity_id() == main)
            .map(|side_window| (side_window.window, side_window.workspace.entity_id()));
        main_window
            .into_iter()
            .chain(side_windows)
            .flat_map(|(window, workspace)| {
                Self::panes_of(workspace, cx)
                    .into_iter()
                    .map(move |pane| (window.into(), pane))
            })
            .collect()
    }

    /// The panes of the other windows of the same project. Empty without side windows.
    fn panes_of_other_windows(workspace: EntityId, cx: &App) -> Vec<WindowPane> {
        let Some(relative) = Self::windows(cx).iter().find(|side_window| {
            side_window.workspace.entity_id() == workspace
                || side_window.main.entity_id() == workspace
        }) else {
            return Vec::new();
        };
        let own = Self::panes_of(workspace, cx);
        let mut panes = Self::panes_of_family(relative.main.entity_id(), relative.main_window, cx);
        panes.retain(|(_, pane)| !own.contains(pane));
        panes
    }

    fn window_was_closed(cx: &mut App, closed: WindowId) {
        if let Some(side_window) = Self::forget(closed, cx) {
            let main = side_window.main_window.zip(side_window.main.upgrade());
            match (&side_window.tool_window, main) {
                (Some(tool_window), Some((main_window, main))) => {
                    let panel_key = tool_window.panel_key;
                    cx.defer(move |cx| own_window::hide_in_dock(main_window, &main, panel_key, cx));
                }
                (Some(_), None) => {}
                (None, _) => closing::bring_texts_back(side_window, cx),
            }
        }
        Self::main_is_gone(
            |side_window| {
                side_window
                    .main_window
                    .is_some_and(|main_window| main_window.window_id() == closed)
            },
            cx,
        );
    }

    fn main_is_gone(is_orphan: impl Fn(&SideWindow) -> bool, cx: &mut App) {
        let mut orphans = Vec::new();
        for side_window in &mut Self::state(cx).windows {
            if side_window.main_window.is_some() && is_orphan(side_window) {
                side_window.main_window = None;
                orphans.push(side_window.window);
            }
        }
        closing::close_orphans(orphans, cx);
    }
}

/// The other windows of the project look for a text here before one of them closes a tab.
pub(crate) fn publish_panes(workspace: EntityId, panes: &[Entity<Pane>], cx: &mut App) {
    let all_panes = &mut SideWindows::state(cx).panes;
    all_panes.retain(|_, panes| panes.iter().any(|pane| pane.is_upgradable()));
    all_panes.insert(workspace, panes.iter().map(Entity::downgrade).collect());
}

pub(crate) fn other_windows_of(
    workspace: EntityId,
    cx: &App,
) -> Vec<(AnyWindowHandle, WeakEntity<Workspace>)> {
    let Some(relative) = SideWindows::windows(cx).iter().find(|side_window| {
        side_window.workspace.entity_id() == workspace || side_window.main.entity_id() == workspace
    }) else {
        return Vec::new();
    };
    let main = relative
        .main_window
        .map(|main_window| (main_window.into(), relative.main.clone()));
    SideWindows::windows(cx)
        .iter()
        .filter(|side_window| side_window.main == relative.main)
        .map(|side_window| (side_window.window.into(), side_window.workspace.clone()))
        .chain(main)
        .filter(|(_, other)| other.entity_id() != workspace)
        .collect()
}

pub(crate) fn has_side_windows(main: EntityId, cx: &App) -> bool {
    SideWindows::windows(cx)
        .iter()
        .any(|side_window| side_window.main.entity_id() == main)
}

/// Whether the file in front in this window is the one in front in the project: only one window of a
/// project says so, the one that was active last.
pub(crate) fn has_active_file(workspace: &Workspace, window: &Window, cx: &App) -> bool {
    let main = workspace.main_id();
    let last_active = cx
        .try_global::<SideWindows>()
        .and_then(|state| state.last_active.get(&main));
    match last_active {
        Some(last_active) => *last_active == window.window_handle().window_id(),
        None => !workspace.is_side_window() || window.is_window_active(),
    }
}

/// Says whether another window had the active file until now.
pub(crate) fn window_was_activated(workspace: &Workspace, window: &Window, cx: &mut App) -> bool {
    let main = workspace.main_id();
    if !workspace.is_side_window() && !has_side_windows(main, cx) {
        return false;
    }
    let this_window = window.window_handle().window_id();
    SideWindows::state(cx).last_active.insert(main, this_window) != Some(this_window)
}

/// The window lets go of a workspace without closing. Its side windows do not stay behind.
pub(crate) fn main_was_detached(main: EntityId, cx: &mut App) {
    if has_side_windows(main, cx) {
        SideWindows::main_is_gone(|side_window| side_window.main.entity_id() == main, cx);
    }
}

pub fn is_side_window(window: WindowId, cx: &App) -> bool {
    SideWindows::find(window, cx).is_some()
}

/// `None` when this is not a side window, or when its main window is closed.
pub fn main_window_of(window: WindowId, cx: &App) -> Option<WindowHandle<MultiWorkspace>> {
    SideWindows::find(window, cx)?.main_window
}

/// The workspace of a side window. `None` for every other window.
pub fn side_workspace_in(window: WindowId, cx: &App) -> Option<Entity<Workspace>> {
    SideWindows::workspace_in(window, cx)
}

/// Every window that holds projects, also a hidden one.
pub fn main_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.windows()
        .into_iter()
        .filter(|window| !is_side_window(window.window_id(), cx))
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect()
}

/// The side windows of a main window.
pub fn side_windows_of(
    main_window: WindowHandle<MultiWorkspace>,
    cx: &App,
) -> Vec<WindowHandle<MultiWorkspace>> {
    SideWindows::windows(cx)
        .iter()
        .filter(|side_window| side_window.main_window == Some(main_window))
        .map(|side_window| side_window.window)
        .collect()
}

/// These windows and the side windows of those that are main windows, each one once.
pub(crate) fn with_side_windows(
    windows: &[WindowHandle<MultiWorkspace>],
    cx: &App,
) -> Vec<WindowHandle<MultiWorkspace>> {
    let mut all = windows.to_vec();
    for side_window in SideWindows::windows(cx) {
        if side_window
            .main_window
            .is_some_and(|main_window| windows.contains(&main_window))
            && !all.contains(&side_window.window)
        {
            all.push(side_window.window);
        }
    }
    all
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

/// Opens a side window, with tabs or with a tool window. Every one opens here: the app builds its
/// windows hidden, and Windows shows such a window only once it is activated. One that comes back by
/// itself, and so must not take the focus, would never be on the screen.
async fn open_side_window(
    main: &Entity<Workspace>,
    main_window: WindowHandle<MultiWorkspace>,
    tool_window: Option<OwnToolWindow>,
    options: WindowOptions,
    comes_to_front: bool,
    cx: &mut AsyncApp,
) -> Result<WindowHandle<MultiWorkspace>> {
    let is_large = matches!(
        options.window_bounds,
        Some(WindowBounds::Maximized(_) | WindowBounds::Fullscreen(_))
    );
    let (options, had_focus) = cx.update(|cx| {
        let is_hidden = crate::feather_hidden_windows::is_hidden(main_window.window_id(), cx);
        (
            shown_options(options, comes_to_front, is_hidden),
            cx.active_window() == Some(main_window.into()),
        )
    });
    let main = main.clone();
    let side_window = cx
        .open_window(options, move |window, cx| {
            build_side_window(&main, main_window, tool_window, window, cx)
        })
        .await?;
    // Windows has no way to show a maximized window without activating it.
    if is_large && had_focus && !comes_to_front {
        main_window
            .update(cx, |_, window, _| window.activate_window())
            .log_err();
    }
    Ok(side_window)
}

/// A side window is on the screen whenever its main window is.
fn shown_options(
    options: WindowOptions,
    comes_to_front: bool,
    is_main_window_hidden: bool,
) -> WindowOptions {
    WindowOptions {
        show: !is_main_window_hidden,
        focus: comes_to_front && !is_main_window_hidden,
        ..options
    }
}

fn build_side_window(
    main: &Entity<Workspace>,
    main_window: WindowHandle<MultiWorkspace>,
    tool_window: Option<OwnToolWindow>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MultiWorkspace> {
    let workspace =
        cx.new(|cx| Workspace::new_side_window(main, main_window, tool_window, window, cx));
    cx.new(|cx| MultiWorkspace::new(workspace, window, cx))
}

impl Workspace {
    /// A workspace for the root of a new window that shows tabs of `main`, or one of its tool
    /// windows.
    fn new_side_window(
        main: &Entity<Workspace>,
        main_window: WindowHandle<MultiWorkspace>,
        tool_window: Option<OwnToolWindow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (project, app_state) = {
            let main = main.read(cx);
            (main.project.clone(), main.app_state.clone())
        };
        let mut workspace = Self::new(None, project, app_state.clone(), window, cx);
        workspace.side_window_of = Some(main.downgrade());
        workspace.own_tool_window = tool_window
            .as_ref()
            .map(|tool_window| tool_window.panel_key);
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
            Some(window) => SideWindows::state(cx).windows.push(SideWindow {
                window,
                workspace: this,
                main: main.downgrade(),
                main_window: Some(main_window),
                tool_window,
            }),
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

    /// What the title bar of a side window says after the name of the file.
    pub fn side_window_project_name(&self, cx: &App) -> SharedString {
        project_window_title(self.project.read(cx), cx).into()
    }

    /// The workspace that keeps what is there once for a project, such as its notifications.
    pub(crate) fn main_id(&self) -> EntityId {
        self.side_window_of
            .as_ref()
            .map_or(self.weak_self.entity_id(), |main| main.entity_id())
    }

    pub(crate) fn publish_active_file(&mut self, cx: &mut Context<Self>) {
        let active_path = self.active_project_path(cx);
        self.project
            .update(cx, |project, cx| project.set_active_path(active_path, cx));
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
    let main = main_window
        .read_with(cx, |main_window, _| main_window.workspace().clone())
        .expect("the main window is open");
    let side_window = cx.add_window(|window, cx| {
        let workspace =
            cx.new(|cx| Workspace::new_side_window(&main, main_window, None, window, cx));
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
