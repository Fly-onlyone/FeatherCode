//! A tab that the user drags out of its window. The window where a drag began gets all of its mouse
//! events, also those outside of it, so the end of the drag is seen here and not in the window
//! under the pointer.

use super::{SideWindows, opening::reason_against_moving};
use crate::{DraggedTab, MultiWorkspace, Pane};
use gpui::{
    AnyWindowHandle, App, Bounds, DisplayId, EntityId, Global, IntoElement, MouseDownEvent,
    MouseUpEvent, Pixels, Point, Styled as _, Subscription, WeakEntity, Window, canvas,
};
use util::ResultExt as _;

/// What is under the pointer.
#[derive(Clone, Copy, Debug)]
pub struct PlaceUnderPointer {
    /// Another window of this program, and where the pointer is in it.
    pub other_window: Option<(AnyWindowHandle, Point<Pixels>)>,
    pub on_screen: Point<Pixels>,
    pub display: Option<DisplayId>,
}

/// Asks the system from the window where a drag ends. The system knows what covers a window and how
/// each screen is scaled. Without it the places of the windows are compared.
pub struct FindPlaceUnderPointer(pub fn(&mut Window, &mut App) -> Option<PlaceUnderPointer>);

impl Global for FindPlaceUnderPointer {}

pub(super) struct TabInHand {
    pane: WeakEntity<Pane>,
    item: EntityId,
    _escape: Subscription,
}

/// The user started to drag this tab.
pub(crate) fn tab_was_grabbed(tab: &DraggedTab, cx: &mut App) {
    // An editor uses Escape for other things first, such as its selections.
    let escape = cx.intercept_keystrokes(|event, window, cx| {
        if event.keystroke.key == "escape" && cx.stop_active_drag(window) {
            cx.stop_propagation();
        }
    });
    SideWindows::state(cx).in_hand = Some(TabInHand {
        pane: tab.pane.downgrade(),
        item: tab.item.item_id(),
        _escape: escape,
    });
}

/// Sees every release of the mouse before anything else in the window does.
pub(crate) fn drag_end_listener() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, _| {
            window.on_mouse_event(|_: &MouseDownEvent, phase, _, cx| {
                // The end of the last drag was never seen.
                if phase.capture() && cx.has_global::<SideWindows>() {
                    SideWindows::state(cx).in_hand = None;
                }
            });
            window.on_mouse_event(|event: &MouseUpEvent, phase, window, cx| {
                if phase.capture() && cx.has_global::<SideWindows>() {
                    release(event.position, window, cx);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

fn release(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let Some(tab) = SideWindows::state(cx).in_hand.take() else {
        return;
    };
    // Escape ended the drag, and the tab stays.
    if !cx.has_active_drag() {
        return;
    }
    let find = cx
        .try_global::<FindPlaceUnderPointer>()
        .map(|find_place| find_place.0);
    let place = find.and_then(|find| find(window, cx));
    let is_inside = Bounds::new(Point::default(), window.viewport_size()).contains(&position);
    // Another window can cover a part of this one.
    if is_inside && place.is_none_or(|place| place.other_window.is_none()) {
        return;
    }
    // Nothing in this window gets the tab.
    cx.stop_active_drag(window);
    let on_screen = window.bounds().origin + position;
    let source = window.window_handle();
    cx.defer(move |cx| {
        let place = place.unwrap_or_else(|| compare_places(source, on_screen, cx));
        drop_outside(tab, source, place, cx);
    });
}

fn drop_outside(tab: TabInHand, source: AnyWindowHandle, place: PlaceUnderPointer, cx: &mut App) {
    // The tab can have closed during the drag.
    let Some(pane) = tab.pane.upgrade() else {
        return;
    };
    let Some(item) = pane
        .read(cx)
        .items()
        .find(|item| item.item_id() == tab.item)
        .map(|item| item.boxed_clone())
    else {
        return;
    };
    let Some(workspace) = pane.read(cx).workspace.upgrade() else {
        return;
    };
    // A tool window can have tabs too, and those belong to it.
    if !workspace.read(cx).panes.contains(&pane) {
        return;
    }
    let Some((target, position)) = place.other_window else {
        // The only tab of a side window has a window of its own already.
        if workspace.read(cx).is_side_window() && workspace.read(cx).items(cx).count() == 1 {
            return;
        }
        source
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.move_to_new_window(pane, tab.item, Some(place), window, cx);
                });
            })
            .log_err();
        return;
    };
    let Some(target) = target
        .downcast::<MultiWorkspace>()
        .filter(|target| target.window_id() != source.window_id())
    else {
        return;
    };
    let Ok(target_workspace) = target
        .read(cx)
        .map(|target_window| target_window.workspace().clone())
    else {
        return;
    };
    // Another project has another copy of the file, or none.
    if target_workspace.read(cx).main_id() != workspace.read(cx).main_id() {
        return;
    }
    if let Some(reason) = reason_against_moving(item.as_ref(), cx) {
        workspace.update(cx, |workspace, cx| {
            workspace.explain_side_window(reason, cx);
        });
        return;
    }
    let target_pane = target_workspace
        .read(cx)
        .center
        .pane_at_pixel_position(position)
        .cloned();
    workspace.update(cx, |workspace, cx| {
        workspace.move_to_window(pane, item, source, target, target_pane, cx);
    });
}

/// The window in front comes first in the list of the system. Where the system has none, the window
/// that opened last is taken for the front.
fn compare_places(
    source: AnyWindowHandle,
    on_screen: Point<Pixels>,
    cx: &mut App,
) -> PlaceUnderPointer {
    let windows = cx.window_stack().unwrap_or_else(|| {
        let mut windows = cx.windows();
        windows.reverse();
        windows
    });
    let other_window = windows
        .into_iter()
        .filter(|window| window.window_id() != source.window_id())
        .find_map(|window| {
            if crate::feather_hidden_windows::is_hidden(window.window_id(), cx) {
                return None;
            }
            let bounds = window.update(cx, |_, window, _| window.bounds()).ok()?;
            bounds
                .contains(&on_screen)
                .then_some((window, on_screen - bounds.origin))
        });
    PlaceUnderPointer {
        other_window,
        on_screen,
        display: None,
    }
}
