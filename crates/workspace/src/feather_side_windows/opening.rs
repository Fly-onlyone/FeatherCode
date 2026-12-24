//! Moving tabs between the windows of a project. A tab is never handed over: the other window gets
//! a tab of its own over the same text, and only when that tab is there the old one goes. So
//! nothing stays bound to the window it was made in, and a tab whose move fails stays where it was.

use super::{
    PlaceUnderPointer, SideWindows,
    closing::{Tab, context_of, copy_into, holds_text_of},
    saved,
};
use crate::{
    MultiWorkspace, Pane, Toast, ToolWindowLayout, ToolWindowMode, Workspace, item::ItemHandle,
    notifications::NotificationId,
};
use anyhow::{Context as _, Result};
use gpui::{
    AnyWindowHandle, App, AsyncApp, Bounds, Context, Entity, EntityId, Focusable as _, Pixels,
    Size, TaskExt as _, Window, WindowBounds, WindowHandle, actions, point, px, size,
};
use util::ResultExt as _;

actions!(
    feather_side_window,
    [
        /// Moves the current tab to a window of its own.
        OpenInNewWindow,
        /// Moves the tabs of this window back to the main window.
        DockTabs,
    ]
);

/// How far a new window is from the one its tab was in, so that both can be seen.
const OFFSET: Pixels = px(24.);
const SMALLEST_DROPPED_WINDOW: Size<Pixels> = Size {
    width: px(480.),
    height: px(320.),
};

/// Why no other window can show what is in this tab.
pub(super) fn reason_against_moving(item: &dyn ItemHandle, cx: &App) -> Option<&'static str> {
    if item.moves_between_windows(cx) {
        return None;
    }
    if !item.closes_at_tab_limit(cx) {
        return Some("A tab with a running program stays in its window.");
    }
    if !item.can_split(cx) {
        return Some("This tab can only be shown in the main window.");
    }
    None
}

/// Why a tab does not get a window of its own. `None` when it can move.
pub(crate) fn reason_to_stay(
    pane: &Pane,
    item: &dyn ItemHandle,
    window: &Window,
    cx: &App,
) -> Option<&'static str> {
    if let Some(reason) = reason_against_moving(item, cx) {
        return Some(reason);
    }
    // The Terminal window has panes of its own.
    let is_in_editor_area = SideWindows::panes_of(pane.workspace.entity_id(), cx)
        .iter()
        .any(|other| other.focus_handle(cx) == pane.focus_handle(cx));
    if item.moves_between_windows(cx) && !is_in_editor_area {
        return Some("Open it as an editor tab first.");
    }
    let is_alone = pane.items_len() == 1
        && super::is_side_window(window.window_handle().window_id(), cx)
        && SideWindows::panes_of(pane.workspace.entity_id(), cx).len() == 1;
    is_alone.then_some("This tab has a window of its own already.")
}

impl Workspace {
    pub(crate) fn open_in_new_window(
        &mut self,
        _: &OpenInNewWindow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let pane = self.active_pane.clone();
        let Some(item) = pane.read(cx).active_item() else {
            return;
        };
        self.move_to_new_window(pane, item.item_id(), None, window, cx);
    }

    /// Moves a tab into a window of its own, at a place of the screen or beside its window.
    pub(crate) fn move_to_new_window(
        &mut self,
        pane: Entity<Pane>,
        item: EntityId,
        place: Option<PlaceUnderPointer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = pane
            .read(cx)
            .items()
            .find(|candidate| candidate.item_id() == item)
            .map(|item| item.boxed_clone())
        else {
            return;
        };
        if let Some(reason) = reason_to_stay(pane.read(cx), item.as_ref(), window, cx) {
            self.explain_side_window(reason, cx);
            return;
        }
        let main = if self.is_side_window() {
            self.main_workspace()
        } else {
            Some(cx.entity())
        };
        let main_window = super::window_for_projects(window.window_handle().downcast(), cx);
        let (Some(main), Some(main_window)) = (main, main_window) else {
            self.explain_side_window("The main window of this project is closed.", cx);
            return;
        };
        let window_bounds = window.bounds();
        let pane_size = self
            .center
            .bounding_box_for_pane(&pane)
            .map_or(window_bounds.size, |bounds| bounds.size);
        let display = place
            .and_then(|place| place.display)
            .and_then(|display| cx.find_display(display))
            .or_else(|| window.display(cx));
        let screen = display.as_ref().map(|display| display.visible_bounds());
        let bounds = match place {
            Some(place) => {
                let bounds = Bounds::new(place.on_screen, pane_size);
                screen.map_or(bounds, |screen| fit_into_screen(bounds, screen))
            }
            None => beside(
                window_bounds,
                pane_size,
                window.is_maximized() || window.is_fullscreen(),
                screen,
            ),
        };
        let display_uuid = display.as_ref().and_then(|display| display.uuid().ok());
        let mut options = (self.app_state.build_window_options)(display_uuid, cx);
        options.window_bounds = Some(WindowBounds::Windowed(bounds));
        if place.is_some() {
            options.display_id = display.map(|display| display.id());
        }
        let tab = Tab {
            window: window.window_handle(),
            pane,
            item,
        };
        cx.spawn(async move |workspace, cx| {
            let side_window =
                super::open_side_window(&main, main_window, None, options, true, cx).await;
            let moved = match side_window {
                Ok(side_window) => {
                    keep_place(side_window, cx).await.log_err();
                    let moved = move_into(tab, side_window, cx).await;
                    if moved.is_ok() {
                        side_window
                            .update(cx, |_, window, _| window.activate_window())
                            .log_err();
                    } else {
                        remove_when_empty(side_window, cx);
                    }
                    moved
                }
                Err(error) => Err(error),
            };
            if let Err(error) = moved {
                log::error!("a tab did not move to a window of its own: {error:#}");
                workspace.update(cx, |workspace, cx| {
                    workspace.explain_side_window(format!("The tab stays here: {error}"), cx);
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Moves a tab into another window of this project, which comes to the front.
    pub(super) fn move_to_window(
        &mut self,
        pane: Entity<Pane>,
        item: Box<dyn ItemHandle>,
        source: AnyWindowHandle,
        target_window: WindowHandle<MultiWorkspace>,
        target_pane: Option<Entity<Pane>>,
        cx: &mut Context<Self>,
    ) {
        let tab = Tab {
            window: source,
            pane,
            item,
        };
        cx.spawn(async move |workspace, cx| {
            let target = target_window.read_with(cx, |target, _| target.workspace().clone())?;
            match move_to(tab, target_window, &target, target_pane, cx).await {
                Ok(()) => {
                    target_window.update(cx, |_, window, _| window.activate_window())?;
                }
                Err(error) => {
                    log::error!("a tab did not move to another window: {error:#}");
                    workspace.update(cx, |workspace, cx| {
                        workspace.explain_side_window(format!("The tab stays here: {error}"), cx);
                    })?;
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    /// Moves the tabs of a side window into its main window. The side window closes with its last
    /// tab.
    pub fn dock_tabs(&mut self, _: &DockTabs, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_side_window() {
            return;
        }
        if let Some(panel_key) = self.own_tool_window() {
            // The main window sees the view mode and brings the tool window back.
            ToolWindowLayout::set(panel_key, cx, |preferences| {
                preferences.mode = ToolWindowMode::DockPinned
            });
            return;
        }
        let this_window = window.window_handle();
        let Some(main_window) = super::main_window_of(this_window.window_id(), cx) else {
            self.explain_side_window("The main window of this project is closed.", cx);
            return;
        };
        let active = self.active_item(cx).map(|item| item.item_id());
        let mut tabs = Vec::new();
        for pane in &self.panes {
            tabs.extend(pane.read(cx).items().map(|item| Tab {
                window: this_window,
                pane: pane.clone(),
                item: item.boxed_clone(),
            }));
        }
        // The last one that moves is shown.
        tabs.sort_by_key(|tab| Some(tab.item.item_id()) == active);
        let Some(main) = self.main_workspace() else {
            return;
        };
        cx.spawn(async move |workspace, cx| {
            main_window.update(cx, |main_window, window, cx| {
                window.activate_window();
                main_window.activate(main.clone(), None, window, cx);
            })?;
            for tab in tabs {
                if let Err(error) = move_to(tab, main_window, &main, None, cx).await {
                    log::error!("a tab did not move to the main window: {error:#}");
                    workspace.update(cx, |workspace, cx| {
                        workspace.explain_side_window(format!("A tab stays here: {error}"), cx);
                    })?;
                }
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    pub(super) fn explain_side_window(
        &mut self,
        message: impl Into<std::borrow::Cow<'static, str>>,
        cx: &mut Context<Self>,
    ) {
        struct SideWindowMessage;
        self.show_toast(
            Toast::new(NotificationId::unique::<SideWindowMessage>(), message).autohide(),
            cx,
        );
    }

    /// A side window without a tab has nothing to show.
    pub(crate) fn close_empty_side_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_side_window() || self.own_tool_window().is_some() {
            return;
        }
        // Later, because a tab that moves to another split is in none for a moment.
        cx.defer_in(window, |workspace, window, cx| {
            if workspace.items(cx).next().is_none() {
                let this = cx.entity();
                // This workspace is in an update.
                cx.defer(move |cx| saved::remove(&this, cx));
                SideWindows::forget(window.window_handle().window_id(), cx);
                window.remove_window();
            }
        });
    }
}

/// Where a window for a tab of `window` opens: a little beside it, and wholly on the screen without
/// the task bar. `fills_screen` is whether `window` is maximized or in full screen.
fn beside(
    window: Bounds<Pixels>,
    pane_size: Size<Pixels>,
    fills_screen: bool,
    screen: Option<Bounds<Pixels>>,
) -> Bounds<Pixels> {
    let bounds = Bounds::new(window.origin + point(OFFSET, OFFSET), pane_size);
    let Some(screen) = screen else {
        return bounds;
    };
    if !fills_screen && move_into_screen(bounds, screen) == bounds {
        return bounds;
    }
    let size = size(screen.size.width * (2. / 3.), screen.size.height * 0.75);
    move_into_screen(Bounds::new(bounds.origin, size), screen)
}

/// A window that is larger than the screen gets the size of the screen.
pub(super) fn move_into_screen(bounds: Bounds<Pixels>, screen: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = bounds.size.min(&screen.size);
    let last_origin = screen.bottom_right() - point(size.width, size.height);
    let origin = bounds.origin.min(&last_origin).max(&screen.origin);
    Bounds::new(origin, size)
}

/// Keeps the tab under the pointer where it was dropped. The window gets smaller when the screen
/// ends, and at the edge of the screen it moves.
fn fit_into_screen(mut bounds: Bounds<Pixels>, screen: Bounds<Pixels>) -> Bounds<Pixels> {
    let screen_end = screen.bottom_right();
    let room = size(
        screen_end.x - bounds.origin.x,
        screen_end.y - bounds.origin.y,
    );
    bounds.size = bounds.size.min(&room.max(&SMALLEST_DROPPED_WINDOW));
    move_into_screen(bounds, screen)
}

async fn keep_place(side_window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) -> Result<()> {
    let side = side_window.read_with(cx, |side_window, _| side_window.workspace().clone())?;
    saved::add(&side, cx).await
}

async fn move_into(
    tab: Tab,
    target_window: WindowHandle<MultiWorkspace>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let target = target_window.read_with(cx, |target, _| target.workspace().clone())?;
    move_to(tab, target_window, &target, None, cx).await
}

/// Shows the text of a tab in another window, looks whether it is there, and closes the tab.
pub(crate) async fn move_to(
    tab: Tab,
    target_window: WindowHandle<MultiWorkspace>,
    target: &Entity<Workspace>,
    target_pane: Option<Entity<Pane>>,
    cx: &mut AsyncApp,
) -> Result<()> {
    let item = tab.item.as_ref();
    let mut target_cx = context_of(AnyWindowHandle::from(target_window), cx)?;
    let (pane, copy) = copy_into(target, item, true, target_pane, &mut target_cx)
        .await?
        .context("it cannot be shown twice")?;
    let is_there = cx.update(|cx| {
        item.moves_between_windows(cx) || holds_text_of(&pane, copy.item_id(), item, cx)
    });
    if !is_there {
        target_cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.remove_item(copy.item_id(), false, false, window, cx);
            });
        })?;
        anyhow::bail!("it has changes that only this tab knows");
    }
    let is_pinned = tab
        .pane
        .read_with(cx, |pane, _| pane.is_item_pinned(item.item_id()));
    if is_pinned {
        target_cx
            .update(|window, cx| {
                pane.update(cx, |pane, cx| pane.pin_item(copy.item_id(), window, cx))
            })
            .log_err();
    }
    tab.window.update(cx, |_, window, cx| {
        tab.pane.update(cx, |pane, cx| {
            pane.remove_item(item.item_id(), false, true, window, cx);
            // "Reopen Closed Tab" is about tabs that the user closed.
            pane.nav_history_mut().remove_item(item.item_id());
        });
    })
}

fn remove_when_empty(side_window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) {
    cx.update(|cx| {
        side_window
            .update(cx, |side_window, window, cx| {
                let workspace = side_window.workspace().clone();
                if workspace.read(cx).items(cx).next().is_none() {
                    saved::remove(&workspace, cx);
                    SideWindows::forget(window.window_handle().window_id(), cx);
                    window.remove_window();
                }
            })
            .log_err();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    #[test]
    fn a_new_window_lies_on_the_screen() {
        // The task bar takes 48 pixels.
        let screen = bounds(0., 0., 1920., 1032.);
        let place = |window: Bounds<Pixels>, fills_screen, screen| {
            beside(window, window.size, fills_screen, Some(screen))
        };
        let window = bounds(100., 100., 900., 700.);
        assert_eq!(place(window, false, screen), bounds(124., 124., 900., 700.));
        assert_eq!(
            beside(window, window.size, false, None),
            bounds(124., 124., 900., 700.)
        );

        assert_eq!(place(screen, true, screen), bounds(24., 24., 1280., 774.));
        // A full screen covers the task bar.
        assert_eq!(
            place(bounds(0., 0., 1920., 1080.), true, screen),
            bounds(24., 24., 1280., 774.)
        );
        // Two panes side by side in a maximized window.
        assert_eq!(
            beside(screen, size(px(800.), px(900.)), true, Some(screen)),
            bounds(24., 24., 1280., 774.)
        );
        // At the edge of the screen it moves back.
        assert_eq!(
            place(bounds(1200., 400., 700., 600.), false, screen),
            bounds(640., 258., 1280., 774.)
        );

        let small = bounds(0., 0., 1020., 720.);
        assert_eq!(place(small, true, small), bounds(24., 24., 680., 540.));

        // Another screen at the left, a little higher.
        let left = bounds(-1920., -120., 1920., 1032.);
        assert_eq!(place(left, true, left), bounds(-1896., -96., 1280., 774.));
        assert_eq!(
            place(bounds(-1800., 0., 900., 700.), false, left),
            bounds(-1776., 24., 900., 700.)
        );
        assert_eq!(
            fit_into_screen(bounds(-100., 900., 900., 700.), left),
            bounds(-480., 592., 480., 320.)
        );
    }
}
