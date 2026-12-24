//! Tabs that are dragged out of their window.

use super::{
    closing::{
        Place::{Main, Side},
        state, write,
    },
    *,
};
use crate::{
    Pane, SplitDirection,
    feather_side_windows::{FindPlaceUnderPointer, PlaceUnderPointer},
    item::test::TestItem,
};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Global, Modifiers, MouseButton, Pixels, Point,
    VisualTestContext, Window, point, px, size,
};
use pretty_assertions::assert_eq;

/// What the system of the test says.
struct Under(PlaceUnderPointer);

impl Global for Under {}

fn set_place(
    other_window: Option<(WindowHandle<MultiWorkspace>, Point<Pixels>)>,
    on_screen: Point<Pixels>,
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        cx.set_global(Under(PlaceUnderPointer {
            other_window: other_window.map(|(window, position)| (window.into(), position)),
            on_screen,
            display: None,
        }));
        cx.set_global(FindPlaceUnderPointer(|_: &mut Window, cx: &mut App| {
            Some(cx.global::<Under>().0)
        }));
    });
}

const OUTSIDE: Point<Pixels> = Point {
    x: px(-50.),
    y: px(-60.),
};

/// Drags the first tab of a window, and lets go of it at `end` of that window.
fn drag_first_tab(
    window: WindowHandle<MultiWorkspace>,
    end: Point<Pixels>,
    before_release: impl FnOnce(&mut VisualTestContext),
    cx: &mut TestAppContext,
) {
    let mut window_cx = VisualTestContext::from_window(window.into(), cx);
    window_cx.update(|window, cx| window.draw(cx).clear(cx));
    let tab = window_cx
        .debug_bounds("TAB-0")
        .expect("the tab is drawn")
        .center();
    window_cx.simulate_mouse_down(tab, MouseButton::Left, Modifiers::default());
    window_cx.simulate_mouse_move(
        tab + point(px(10.), px(0.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    assert!(cx.update(|cx| cx.has_active_drag()));
    window_cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    before_release(&mut window_cx);
    window_cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(!cx.update(|cx| cx.has_active_drag()));
}

fn bounds_of(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) -> Bounds<Pixels> {
    window.update(cx, |_, window, _| window.bounds()).unwrap()
}

fn new_window(
    family: &Family,
    cx: &TestAppContext,
) -> Option<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
    let window = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .find(|window| *window != family.main_window && *window != family.side_window)?;
    let workspace = window
        .read_with(cx, |window, _| window.workspace().clone())
        .unwrap();
    Some((window, workspace))
}

#[gpui::test]
async fn a_tab_that_is_dropped_outside_gets_a_window_there(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Main], cx);
    family.file("b.txt", "b", &[Main], cx);
    family.file("c.txt", "c", &[Main], cx);

    set_place(None, point(px(300.), px(200.)), cx);
    drag_first_tab(family.main_window, OUTSIDE, |_| {}, cx);
    let (window, workspace) = new_window(&family, cx).expect("the tab has a window");
    let bounds = bounds_of(window, cx);
    assert_eq!(bounds.origin, point(px(300.), px(200.)));
    assert!(bounds.right() <= px(1920.) && bounds.bottom() <= px(1080.));
    assert_eq!(
        workspace.read_with(cx, |side, cx| side.items(cx).count()),
        1
    );
    assert_eq!(family.tabs(Main, cx), ["b", "c"]);
    assert!(!cx.has_pending_prompt());
    assert_eq!(
        state(&text, cx),
        ("new".to_string(), Some("old".to_string()))
    );
    write(&text, "old", cx);
    window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    // A window that starts in the corner of the screen would be outside of it.
    set_place(None, point(px(1900.), px(1070.)), cx);
    drag_first_tab(family.main_window, OUTSIDE, |_| {}, cx);
    let (window, _) = new_window(&family, cx).expect("the tab has a window");
    assert_eq!(
        bounds_of(window, cx),
        Bounds::new(point(px(1440.), px(760.)), size(px(480.), px(320.)))
    );
    assert_eq!(family.tabs(Main, cx), ["c"]);
}

#[gpui::test]
async fn a_tab_that_is_dropped_over_the_main_window_moves_into_the_pane_there(
    cx: &mut TestAppContext,
) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Side], cx);
    family.file("b.txt", "b", &[Main], cx);
    let (left, right) = family
        .main_window
        .update(cx, |_, window, cx| {
            family.main.update(cx, |main, cx| {
                let left = main.active_pane().clone();
                let right = main.split_pane(left.clone(), SplitDirection::Right, window, cx);
                (left, right)
            })
        })
        .unwrap();
    family.file("c.txt", "c", &[Main], cx);
    let labels = |pane: &Entity<Pane>, cx: &TestAppContext| {
        pane.read_with(cx, |pane, cx| {
            pane.items()
                .map(|item| item.tab_content_text(0, cx).to_string())
                .collect::<Vec<_>>()
        })
    };
    let (left_before, right_before) = (labels(&left, cx), labels(&right, cx));
    let main_size = bounds_of(family.main_window, cx).size;
    // The pane on the left is not the active one.
    AnyWindowHandle::from(family.main_window)
        .update(cx, |_, window, cx| {
            family
                .main
                .update(cx, |main, cx| main.set_active_pane(&right, window, cx));
            window.draw(cx).clear(cx);
        })
        .unwrap();

    // The side window is in front of the main window, and its mouse is inside of its own bounds.
    set_place(
        Some((
            family.main_window,
            point(main_size.width * 0.2, main_size.height * 0.5),
        )),
        point(px(300.), px(200.)),
        cx,
    );
    drag_first_tab(family.side_window, OUTSIDE, |_| {}, cx);
    assert_eq!(labels(&left, cx).len(), left_before.len() + 1);
    assert_eq!(labels(&right, cx), right_before);
    left.read_with(cx, |left, _| {
        assert_eq!(left.active_item_index(), left.items_len() - 1);
    });
    // The side window closed with its last tab.
    assert!(!is_open(family.side_window, cx));
    assert!(new_window(&family, cx).is_none());
    assert!(!cx.has_pending_prompt());
    assert_eq!(
        state(&text, cx),
        ("new".to_string(), Some("old".to_string()))
    );
    cx.update(|cx| {
        assert_eq!(
            cx.active_window(),
            Some(AnyWindowHandle::from(family.main_window))
        );
    });
}

#[gpui::test]
async fn a_side_window_that_covers_the_main_window_gets_the_tab(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family.file("a.txt", "a", &[Main], cx);
    family.file("b.txt", "b", &[Main], cx);
    family.file("c.txt", "c", &[Side], cx);
    let inside = point(px(600.), px(500.));
    set_place(Some((family.side_window, inside)), inside, cx);
    drag_first_tab(family.main_window, inside, |_| {}, cx);
    assert_eq!(family.tabs(Main, cx), ["b"]);
    assert_eq!(family.tabs(Side, cx), ["c", "a"]);

    // Nothing covers it here, so the tab stays in its window.
    set_place(None, inside, cx);
    drag_first_tab(family.main_window, inside, |_| {}, cx);
    assert_eq!(family.tabs(Main, cx), ["b"]);
    assert!(new_window(&family, cx).is_none());
}

#[gpui::test]
async fn a_tab_does_not_move_to_another_project(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family.file("a.txt", "a", &[Main], cx);
    family.file("b.txt", "b", &[Main], cx);
    let other_project =
        Project::test(family.app_state.fs.clone(), [path!("/shop").as_ref()], cx).await;
    let other =
        cx.add_window(|window, cx| MultiWorkspace::test_new(other_project.clone(), window, cx));
    cx.run_until_parked();
    let windows = cx.windows().len();
    let position = point(px(300.), px(200.));
    set_place(Some((other, position)), position, cx);
    drag_first_tab(family.main_window, OUTSIDE, |_| {}, cx);
    assert_eq!(cx.windows().len(), windows);
    assert_eq!(family.tabs(Main, cx), ["a", "b"]);
    other
        .read_with(cx, |other, cx| {
            assert_eq!(other.workspace().read(cx).items(cx).count(), 0);
        })
        .unwrap();
}

#[gpui::test]
async fn escape_ends_a_drag_and_the_tab_stays(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family.file("a.txt", "a", &[Main], cx);
    family.file("b.txt", "b", &[Main], cx);
    set_place(None, point(px(300.), px(200.)), cx);
    drag_first_tab(
        family.main_window,
        OUTSIDE,
        |cx| {
            cx.simulate_keystrokes("escape");
            assert!(!cx.update(|_, cx| cx.has_active_drag()));
        },
        cx,
    );
    assert_eq!(family.tabs(Main, cx), ["a", "b"]);
    assert!(new_window(&family, cx).is_none());
}

#[gpui::test]
async fn a_tab_that_closed_during_its_drag_does_not_come_back(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "old", &[Main], cx);
    family.file("b.txt", "b", &[Main], cx);
    set_place(None, point(px(300.), px(200.)), cx);
    drag_first_tab(
        family.main_window,
        OUTSIDE,
        |cx| {
            let pane = family
                .main
                .read_with(cx, |main, _| main.active_pane().clone());
            cx.update(|window, cx| {
                pane.update(cx, |pane, cx| {
                    let first = pane.items().next().unwrap().item_id();
                    pane.remove_item(first, false, false, window, cx);
                });
            });
        },
        cx,
    );
    assert_eq!(family.tabs(Main, cx), ["b"]);
    assert!(new_window(&family, cx).is_none());
    assert_eq!(
        state(&text, cx),
        ("old".to_string(), Some("old".to_string()))
    );
}

#[gpui::test]
async fn a_dragged_tab_that_cannot_move_stays(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    // It is dirty, and no project item knows the changes.
    let item = cx.update(|cx| cx.new(|cx| TestItem::new(cx).with_dirty(true)));
    family
        .main_window
        .update(cx, |_, window, cx| {
            family.main.update(cx, |main, cx| {
                main.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
            });
        })
        .unwrap();
    let messages = notifications(&family.main, cx);
    let position = point(px(300.), px(200.));
    for place in [None, Some((family.side_window, position))] {
        set_place(place, position, cx);
        drag_first_tab(family.main_window, OUTSIDE, |_| {}, cx);
        assert_eq!(
            family.main.read_with(cx, |main, cx| main.items(cx).count()),
            1
        );
        assert_eq!(
            family.side.read_with(cx, |side, cx| side.items(cx).count()),
            0
        );
        assert!(new_window(&family, cx).is_none());
    }
    assert!(notifications(&family.main, cx) > messages);
}

#[gpui::test]
async fn the_only_tab_of_a_side_window_stays_in_it(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "old", &[Side], cx);
    write(&text, "new", cx);
    set_place(None, point(px(300.), px(200.)), cx);
    drag_first_tab(family.side_window, OUTSIDE, |_| {}, cx);
    assert_eq!(family.tabs(Side, cx), ["new"]);
    assert!(new_window(&family, cx).is_none());
    assert_eq!(notifications(&family.side, cx), 0);
}
