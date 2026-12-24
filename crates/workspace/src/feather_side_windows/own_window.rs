//! The view mode "Window": a tool window in a window of its own. That is a side window without
//! tabs, whose workspace has the panel in one of its docks, so what happens in the panel works as
//! in a main window. The panel there is a new one, because much in a panel is bound to the window
//! it was made in.
//!
//! The dock of the main window keeps the panel from before. It stands for the tool window there:
//! its button, its place and whether it is open. `sync_own_windows` carries out what the dock says.

use super::{
    SideWindows,
    closing::{remove_window, workspace_and_context},
    tool_windows::{bring_to_front, main_of},
};
use crate::{
    MultiWorkspace, Panel, Toast, ToolWindowLayout, ToolWindowMode, Workspace, WorkspaceSettings,
    dock::{Dock, PanelHandle},
    feather_tool_window::OwnWindowPlace,
    notifications::NotificationId,
};
use anyhow::{Context as _, Result};
use collections::{HashMap, HashSet};
use futures::{FutureExt as _, future::LocalBoxFuture};
use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, AsyncApp, AsyncWindowContext, Bounds, Context,
    Entity, EntityId, InteractiveElement as _, IntoElement as _, ParentElement as _, Pixels,
    SharedString, Size, StyleRefinement, Styled as _, TaskExt as _, WeakEntity, Window,
    WindowBounds, WindowHandle, div, prelude::FluentBuilder as _, px,
};
use settings::Settings as _;
use std::{rc::Rc, sync::Arc};
use theme::ActiveTheme as _;
use util::ResultExt as _;

const DEFAULT_SIZE: Size<Pixels> = Size {
    width: px(520.),
    height: px(640.),
};

type LoadPanel =
    Rc<dyn Fn(Entity<Workspace>, AsyncWindowContext) -> LocalBoxFuture<'static, Result<EntityId>>>;
type WhenOpen = Box<dyn FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

#[derive(Default)]
pub(super) struct OwnWindows {
    loaders: HashMap<&'static str, LoadPanel>,
    /// The windows that open now, by main workspace and tool window.
    opening: HashSet<(EntityId, &'static str)>,
    /// What happens in a window as soon as its panel is there.
    when_open: HashMap<(EntityId, &'static str), Vec<WhenOpen>>,
}

/// The tool window that a side window shows.
pub(super) struct OwnToolWindow {
    pub panel_key: &'static str,
    /// Kept here so that nobody has to read the workspace of another window for it.
    panel: Option<AnyView>,
}

/// Offers the view mode "Window" for a tool window. `load` makes the panel of another window.
pub fn offer_own_window<P, F>(
    load: impl Fn(WeakEntity<Workspace>, AsyncWindowContext) -> F + 'static,
    cx: &mut App,
) where
    P: Panel,
    F: Future<Output = Result<Entity<P>>> + 'static,
{
    let load: LoadPanel = Rc::new(move |workspace, mut cx| {
        let panel = load(workspace.downgrade(), cx.clone());
        async move {
            let panel = panel.await?;
            cx.update(|window, cx| {
                workspace.update(cx, |workspace, cx| {
                    // The panel that stood for the tool window while it had its own window.
                    if let Some(old) = workspace.panel::<P>(cx) {
                        workspace.remove_panel(&old, window, cx);
                    }
                    let panel_id = panel.entity_id();
                    workspace.add_panel(panel, window, cx);
                    panel_id
                })
            })
        }
        .boxed_local()
    });
    SideWindows::state(cx)
        .own_windows
        .loaders
        .insert(P::panel_key(), load);
}

pub(crate) fn can_have_own_window(panel_key: &str, cx: &App) -> bool {
    cx.try_global::<SideWindows>()
        .is_some_and(|state| state.own_windows.loaders.contains_key(panel_key))
}

/// The window that shows a tool window of this main workspace, unless a dock shows it.
fn own_window_of(
    main: EntityId,
    panel_key: &str,
    cx: &App,
) -> Option<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let side_window = SideWindows::windows(cx).iter().find(|side_window| {
        side_window.main.entity_id() == main && side_window.shows_tool_window(panel_key)
    })?;
    Some((side_window.window, side_window.workspace.upgrade()?))
}

/// The panel of another window that the user sees in place of the one in the dock.
pub(super) fn own_panel<P: Panel>(main: EntityId, cx: &App) -> Option<Entity<P>> {
    SideWindows::windows(cx)
        .iter()
        .filter(|side_window| side_window.main.entity_id() == main)
        .filter_map(|side_window| side_window.tool_window.as_ref())
        .find(|tool_window| tool_window.panel_key == P::panel_key())?
        .panel
        .clone()?
        .downcast()
        .ok()
}

impl super::SideWindow {
    fn shows_tool_window(&self, panel_key: &str) -> bool {
        self.tool_window
            .as_ref()
            .is_some_and(|tool_window| tool_window.panel_key == panel_key)
    }
}

impl Workspace {
    /// The key of the tool window that this workspace shows in a window of its own.
    pub fn own_tool_window(&self) -> Option<&'static str> {
        self.own_tool_window
    }

    fn shows_only<P: Panel>(&self) -> bool {
        self.own_tool_window == Some(P::panel_key())
    }

    fn own_dock_and_panel(&self, cx: &App) -> Option<(Entity<Dock>, Arc<dyn PanelHandle>)> {
        let panel_key = self.own_tool_window?;
        self.all_docks().into_iter().find_map(|dock| {
            let panel = dock
                .read(cx)
                .panels()
                .find(|panel| panel.panel_key() == panel_key)?
                .clone();
            Some((dock.clone(), panel))
        })
    }

    /// What the title bar and the taskbar say.
    pub fn own_tool_window_title(&self, window: &Window, cx: &App) -> Option<SharedString> {
        let (_, panel) = self.own_dock_and_panel(cx)?;
        let title = panel
            .icon_tooltip(window, cx)
            .unwrap_or_else(|| panel.persistent_name());
        Some(title.into())
    }

    /// Opens and closes the windows of the tool windows, as the docks and the view modes say.
    pub(crate) fn sync_own_windows(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_side_window() || self.removing {
            return;
        }
        let main = cx.entity();
        // An observer can get the window that read this workspace last.
        if let Some(Some((main_window, _))) = main_of(window, cx) {
            cx.defer(move |cx| {
                AnyWindowHandle::from(main_window)
                    .update(cx, |_, window, cx| {
                        main.update(cx, |main, cx| main.sync_own_windows(window, cx));
                    })
                    .log_err();
            });
            return;
        }
        let main_id = main.entity_id();
        let mut in_docks: Vec<&'static str> = SideWindows::windows(cx)
            .iter()
            .filter(|side_window| side_window.main.entity_id() == main_id)
            .filter_map(|side_window| Some(side_window.tool_window.as_ref()?.panel_key))
            .collect();
        let mut tool_windows = Vec::new();
        for dock in self.all_docks() {
            let dock = dock.read(cx);
            for panel in dock.panels() {
                if ToolWindowMode::of(panel.panel_key(), cx) == ToolWindowMode::Window {
                    in_docks.retain(|panel_key| *panel_key != panel.panel_key());
                    let is_shown = dock.feather_is_shown(panel.panel_id());
                    tool_windows.push((panel.clone(), is_shown));
                }
            }
        }
        for panel_key in in_docks {
            back_to_dock(main.clone(), window, panel_key, cx);
        }

        for (panel, is_shown) in tool_windows {
            let panel_key = panel.panel_key();
            // The panel in the dock is not drawn, so it cannot keep the focus.
            let had_focus = panel.panel_focus_handle(cx).is_focused(window)
                || panel.activation_focus_handle(cx).is_focused(window);
            if had_focus {
                let focus_handle = self.fallback_focus_handle(window, cx);
                window.focus(&focus_handle, cx);
            }
            match own_window_of(main_id, panel_key, cx) {
                Some((own_window, side)) if is_shown => {
                    if had_focus {
                        cx.defer(move |cx| focus_own_window(own_window, &side, cx));
                    }
                }
                Some((own_window, _)) => {
                    let is_opening = SideWindows::state(cx)
                        .own_windows
                        .opening
                        .contains(&(main_id, panel_key));
                    // A window that is not ready yet looks again when it is.
                    if !is_opening {
                        cx.defer(move |cx| {
                            remove_window(own_window, cx).log_err();
                        });
                    }
                }
                None if is_shown => open(main.clone(), panel_key, had_focus, window, cx),
                None => {}
            }
        }
    }

    /// Runs `action` where the user sees a tool window, which comes to the front. When the tool
    /// window has its own window and that is closed, it opens first.
    pub fn show_tool_window<P: Panel>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    ) {
        if self.shows_only::<P>() {
            action(self, window, cx);
            return;
        }
        if ToolWindowMode::of(P::panel_key(), cx) != ToolWindowMode::Window {
            self.show_in_main_window(window, cx, action);
            return;
        }
        let main = self.main_id();
        if let Some((own_window, side)) = own_window_of(main, P::panel_key(), cx)
            && own_panel::<P>(main, cx).is_some()
        {
            cx.defer(move |cx| {
                AnyWindowHandle::from(own_window)
                    .update(cx, |_, window, cx| {
                        window.activate_window();
                        side.update(cx, |side, cx| action(side, window, cx));
                    })
                    .log_err();
            });
            return;
        }
        SideWindows::state(cx)
            .own_windows
            .when_open
            .entry((main, P::panel_key()))
            .or_default()
            .push(Box::new(action));
        self.show_in_main_window(window, cx, |main, window, cx| {
            main.focus_panel::<P>(window, cx);
        });
    }

    /// Hides the tool window of this window, as Hide in its header does. The main window closes
    /// this one then.
    pub(crate) fn hide_own_tool_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel_key) = self.own_tool_window else {
            return;
        };
        let Some(Some((main_window, main))) = main_of(window, cx) else {
            window.remove_window();
            return;
        };
        cx.defer(move |cx| hide_in_dock(main_window, &main, panel_key, cx));
    }

    /// Goes back to the main window, and leaves this one open.
    pub(crate) fn leave_own_tool_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_in_main_window(window, cx, |_, _, _| {});
    }

    /// The shortcut of the tool window in its own window. `None` for every other one.
    pub(crate) fn toggle_own_tool_window<P: Panel>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        if !self.shows_only::<P>() {
            return None;
        }
        let (_, panel) = self.own_dock_and_panel(cx)?;
        let is_focused = panel.panel_focus_handle(cx).contains_focused(window, cx);
        if !is_focused {
            panel.activation_focus_handle(cx).focus(window, cx);
        } else if WorkspaceSettings::get_global(cx).close_panel_on_toggle {
            self.hide_own_tool_window(window, cx);
        } else {
            self.leave_own_tool_window(window, cx);
        }
        Some(!is_focused)
    }

    fn show_own_panel(
        &mut self,
        panel_id: EntityId,
        takes_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((dock, panel)) = self.tool_window(panel_id, cx) else {
            return;
        };
        dock.update(cx, |dock, cx| {
            let index = dock.panels().position(|panel| panel.panel_id() == panel_id);
            if let Some(index) = index {
                dock.activate_panel(index, window, cx);
                dock.set_open(true, window, cx);
            }
        });
        if takes_focus {
            window.activate_window();
            panel.activation_focus_handle(cx).focus(window, cx);
        }
        self.update_window_title(window, cx);
        cx.notify();
    }

    /// The whole window: a title bar and the panel.
    pub(crate) fn render_own_tool_window(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        self.own_tool_window?;
        let panel = self.own_dock_and_panel(cx).map(|(_, panel)| panel.to_any());
        let ui_font = theme_settings::setup_ui_font(window, cx);
        let colors = cx.theme().colors();
        let (background, text) = (colors.panel_background, colors.text);
        Some(
            div()
                .size_full()
                .flex()
                .flex_col()
                .overflow_hidden()
                .font(ui_font)
                .text_color(text)
                .bg(background)
                .when_some(self.titlebar_item.clone(), |this, item| {
                    this.child(div().w_full().flex_none().child(item))
                })
                .child(
                    div()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .key_context(Dock::dispatch_context(cx))
                        .children(panel.map(|panel| {
                            panel.cached(StyleRefinement::default().flex().flex_col().size_full())
                        }))
                        .children(self.render_notifications(window, cx)),
                )
                .child(self.toast_layer.clone())
                .into_any_element(),
        )
    }

    /// Runs `action` with the editors of the project when this window only has a tool window. It
    /// happens at once, because the caller needs what comes out. `None` for every other window.
    pub(crate) fn in_editor_window<R>(
        &self,
        takes_focus: bool,
        window: &mut Window,
        cx: &mut App,
        action: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) -> R,
    ) -> Option<R> {
        self.own_tool_window?;
        let (main_window, main) = main_of(window, cx)??;
        AnyWindowHandle::from(main_window)
            .update(cx, |_, window, cx| {
                if takes_focus {
                    bring_to_front(&main, window, cx);
                }
                main.update(cx, |main, cx| action(main, window, cx))
            })
            .log_err()
    }

    /// This window shows nothing but its tool window, so a tab that something in it opened goes to
    /// the main window.
    pub(crate) fn pass_tabs_on(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.own_tool_window.is_none() {
            return;
        }
        let Some(Some((main_window, main))) = main_of(window, cx) else {
            return;
        };
        for pane in self.panes.clone() {
            let items: Vec<_> = pane
                .read(cx)
                .items()
                .map(|item| item.boxed_clone())
                .collect();
            for item in items {
                if super::opening::reason_against_moving(item.as_ref(), cx).is_none() {
                    let source = window.window_handle();
                    self.move_to_window(pane.clone(), item, source, main_window, None, cx);
                    continue;
                }
                // It cannot be made anew for the other window.
                pane.update(cx, |pane, cx| {
                    pane.remove_item(item.item_id(), false, false, window, cx);
                });
                AnyWindowHandle::from(main_window)
                    .update(cx, |_, window, cx| {
                        bring_to_front(&main, window, cx);
                        main.update(cx, |main, cx| {
                            main.add_item_to_active_pane(item, None, true, window, cx);
                        });
                    })
                    .log_err();
            }
        }
    }

    /// The workspace with the editors: the main one for a tool window in its own window. Its
    /// events say which file is active.
    pub fn editor_workspace(&self, cx: &Context<Self>) -> Entity<Workspace> {
        self.own_tool_window
            .and_then(|_| self.main_workspace())
            .unwrap_or_else(|| cx.entity())
    }

    /// Keeps where the window of the tool window is, for all projects.
    pub(crate) fn save_own_window_place(&self, window: &Window, cx: &mut App) {
        let Some(panel_key) = self.own_tool_window else {
            return;
        };
        let place = OwnWindowPlace::of(window.inner_window_bounds());
        ToolWindowLayout::set(panel_key, cx, |preferences| {
            preferences.own_window = Some(place)
        });
    }
}

fn focus_own_window(
    own_window: WindowHandle<MultiWorkspace>,
    side: &Entity<Workspace>,
    cx: &mut App,
) {
    AnyWindowHandle::from(own_window)
        .update(cx, |_, window, cx| {
            window.activate_window();
            let panel = side.read(cx).own_dock_and_panel(cx).map(|(_, panel)| panel);
            if let Some(panel) = panel {
                panel.activation_focus_handle(cx).focus(window, cx);
            }
        })
        .log_err();
}

pub(super) fn hide_in_dock(
    main_window: WindowHandle<MultiWorkspace>,
    main: &Entity<Workspace>,
    panel_key: &'static str,
    cx: &mut App,
) {
    AnyWindowHandle::from(main_window)
        .update(cx, |_, window, cx| {
            main.update(cx, |main, cx| {
                let panel_id = main.all_docks().into_iter().find_map(|dock| {
                    dock.read(cx)
                        .panels()
                        .find(|panel| panel.panel_key() == panel_key)
                        .map(|panel| panel.panel_id())
                });
                if let Some(panel_id) = panel_id {
                    main.hide_tool_window(panel_id, window, cx);
                }
            });
        })
        .log_err();
}

fn open(
    main: Entity<Workspace>,
    panel_key: &'static str,
    takes_focus: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let key = (main.entity_id(), panel_key);
    let Some(main_window) = window.window_handle().downcast::<MultiWorkspace>() else {
        return;
    };
    if !SideWindows::state(cx).own_windows.opening.insert(key) {
        return;
    }
    let display = window.display(cx);
    let bounds = match ToolWindowLayout::preferences(panel_key, cx).own_window {
        Some(place) => {
            let screens: Vec<_> = cx
                .displays()
                .iter()
                .map(|display| display.visible_bounds())
                .collect();
            super::saved::into_view(place.bounds(), &screens)
        }
        None => {
            let bounds = Bounds::centered_at(window.bounds().center(), DEFAULT_SIZE);
            let screen = display.as_ref().map(|display| display.visible_bounds());
            WindowBounds::Windowed(screen.map_or(bounds, |screen| {
                super::opening::move_into_screen(bounds, screen)
            }))
        }
    };
    let display = display.and_then(|display| display.uuid().ok());
    cx.spawn(async move |workspace, cx| {
        let opened = open_and_load(
            &main,
            main_window,
            panel_key,
            bounds,
            display,
            takes_focus,
            cx,
        );
        let opened = opened.await;
        let when_open = cx.update(|cx| {
            let own_windows = &mut SideWindows::state(cx).own_windows;
            own_windows.opening.remove(&key);
            own_windows.when_open.remove(&key).unwrap_or_default()
        });
        match opened {
            Ok((own_window, side)) => {
                cx.update(|cx| {
                    AnyWindowHandle::from(own_window)
                        .update(cx, |_, window, cx| {
                            for action in when_open {
                                side.update(cx, |side, cx| action(side, window, cx));
                            }
                        })
                        .log_err();
                });
            }
            Err(error) => {
                log::error!("a tool window did not get a window of its own: {error:#}");
                cx.update(|cx| {
                    ToolWindowLayout::set(panel_key, cx, |preferences| {
                        preferences.mode = ToolWindowMode::DockPinned
                    });
                });
                workspace.update(cx, |workspace, cx| {
                    struct NoOwnWindow;
                    workspace.show_toast(
                        Toast::new(
                            NotificationId::unique::<NoOwnWindow>(),
                            format!("The tool window stays here: {error}"),
                        )
                        .autohide(),
                        cx,
                    );
                })?;
            }
        }
        // The user can have hidden it while it opened.
        AnyWindowHandle::from(main_window).update(cx, |_, window, cx| {
            main.update(cx, |main, cx| main.sync_own_windows(window, cx));
        })?;
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

async fn open_and_load(
    main: &Entity<Workspace>,
    main_window: WindowHandle<MultiWorkspace>,
    panel_key: &'static str,
    bounds: WindowBounds,
    display: Option<uuid::Uuid>,
    takes_focus: bool,
    cx: &mut AsyncApp,
) -> Result<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let load = cx
        .update(|cx| {
            SideWindows::state(cx)
                .own_windows
                .loaders
                .get(panel_key)
                .cloned()
        })
        .context("it cannot have a window of its own")?;
    let options = main.update(cx, |main, cx| {
        let mut options = (main.app_state.build_window_options)(display, cx);
        options.window_bounds = Some(bounds);
        options
    });
    let tool_window = OwnToolWindow {
        panel_key,
        panel: None,
    };
    let own_window = super::open_side_window(
        main,
        main_window,
        Some(tool_window),
        options,
        takes_focus,
        cx,
    )
    .await?;
    let loaded = async {
        let (side, mut window_cx) = workspace_and_context(own_window, cx)?;
        let panel_id = load(side.clone(), window_cx.clone()).await?;
        window_cx.update(|window, cx| {
            side.update(cx, |side, cx| {
                side.show_own_panel(panel_id, takes_focus, window, cx);
                let panel = side.own_dock_and_panel(cx).map(|(_, panel)| panel.to_any());
                let window_id = window.window_handle().window_id();
                for side_window in &mut SideWindows::state(cx).windows {
                    if side_window.window.window_id() == window_id
                        && let Some(tool_window) = &mut side_window.tool_window
                    {
                        tool_window.panel = panel.clone();
                    }
                }
            })
        })?;
        anyhow::Ok(side)
    }
    .await;
    match loaded {
        Ok(side) => Ok((own_window, side)),
        Err(error) => {
            cx.update(|cx| remove_window(own_window, cx).log_err());
            Err(error)
        }
    }
}

/// The user chose another view mode. The dock gets a panel that knows what the one in the window
/// knows, as far as it is saved, and after that the window goes.
fn back_to_dock(
    main: Entity<Workspace>,
    window: &mut Window,
    panel_key: &'static str,
    cx: &mut Context<Workspace>,
) {
    let key = (main.entity_id(), panel_key);
    let own_windows = &mut SideWindows::state(cx).own_windows;
    let Some(load) = own_windows.loaders.get(panel_key).cloned() else {
        return;
    };
    if !own_windows.opening.insert(key) {
        return;
    }
    cx.spawn_in(window, async move |_, cx| {
        let loaded = load(main.clone(), cx.clone()).await;
        cx.update(|window, cx| {
            SideWindows::state(cx).own_windows.opening.remove(&key);
            if let Some((own_window, _)) = own_window_of(key.0, panel_key, cx) {
                remove_window(own_window, cx).log_err();
            }
            // Without a new panel the one from before is still in the dock.
            if let Some(panel_id) = loaded.log_err() {
                main.update(cx, |main, cx| {
                    main.show_own_panel(panel_id, true, window, cx);
                });
            }
        })
    })
    .detach_and_log_err(cx);
}

/// Runs `action` with the workspace and the window of the editors: those that are given, unless
/// `window` only has a tool window. What `action` makes there is bound to the right window. It
/// must not be called while the main workspace is in an update.
pub fn with_editors<R>(
    workspace: WeakEntity<Workspace>,
    takes_focus: bool,
    window: &mut Window,
    cx: &mut App,
    action: impl FnOnce(WeakEntity<Workspace>, &mut Window, &mut App) -> R,
) -> Result<R> {
    let has_only_tool_window = SideWindows::find(window.window_handle().window_id(), cx)
        .is_some_and(|side_window| side_window.tool_window.is_some());
    if !has_only_tool_window {
        return Ok(action(workspace, window, cx));
    }
    let (main_window, main) = main_of(window, cx)
        .flatten()
        .context("The main window of this project is closed.")?;
    AnyWindowHandle::from(main_window).update(cx, |_, window, cx| {
        if takes_focus {
            bring_to_front(&main, window, cx);
        }
        action(main.downgrade(), window, cx)
    })
}
