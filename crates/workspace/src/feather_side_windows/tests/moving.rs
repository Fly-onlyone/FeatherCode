//! Tabs move between the windows of a project, and actions about projects run in the main window.

use super::{
    closing::{
        Place::{Main, Side},
        close_tab, state, write,
    },
    *,
};
use crate::{
    feather_side_windows::{DockTabs, OpenInNewWindow, main_window_of, pass_on},
    item::test::TestItem,
    with_active_or_new_workspace,
};
use gpui::{AnyWindowHandle, AppContext as _, Global, actions};
use pretty_assertions::assert_eq;

actions!(
    test_side_windows,
    [
        /// Stands for an action about projects.
        ChangeProjects,
        /// Stands for one that asks for the active window.
        AskForActiveWindow
    ]
);

#[derive(Default)]
struct RanIn(Vec<AnyWindowHandle>);

impl Global for RanIn {}

pub(super) fn dispatch(
    window: WindowHandle<MultiWorkspace>,
    action: impl gpui::Action,
    cx: &mut TestAppContext,
) {
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_action(Box::new(action), cx);
        })
        .unwrap();
    cx.run_until_parked();
}

impl Family {
    /// The side window that opened last.
    fn new_side_window(
        &self,
        cx: &mut TestAppContext,
    ) -> (WindowHandle<MultiWorkspace>, Entity<Workspace>) {
        let window = cx
            .windows()
            .into_iter()
            .filter_map(|window| window.downcast::<MultiWorkspace>())
            .find(|window| *window != self.main_window && *window != self.side_window)
            .expect("there is a new window");
        let workspace = window
            .read_with(cx, |window, _| window.workspace().clone())
            .unwrap();
        (window, workspace)
    }
}

fn count_tabs(workspace: &Entity<Workspace>, cx: &TestAppContext) -> usize {
    workspace.read_with(cx, |workspace, cx| workspace.items(cx).count())
}

#[gpui::test]
async fn a_tab_moves_to_a_window_of_its_own_with_its_changes(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let text = family.file("a.txt", "new", &[Main], cx);
    family.file("b.txt", "old", &[Main], cx);
    family
        .main_window
        .update(cx, |_, window, cx| {
            let pane = family.main.read(cx).active_pane().clone();
            pane.update(cx, |pane, cx| {
                pane.activate_item(0, true, true, window, cx);
                let item = pane.active_item().unwrap().item_id();
                pane.pin_item(item, window, cx);
            });
        })
        .unwrap();

    dispatch(family.main_window, OpenInNewWindow, cx);
    let (window, workspace) = family.new_side_window(cx);
    cx.update(|cx| {
        assert_eq!(
            main_window_of(window.window_id(), cx),
            Some(family.main_window)
        );
        assert_eq!(cx.active_window(), Some(window.into()));
    });
    assert_eq!(count_tabs(&workspace, cx), 1);
    assert_eq!(family.tabs(Main, cx), ["old"]);
    workspace.read_with(cx, |workspace, cx| {
        let pane = workspace.active_pane().read(cx);
        assert!(pane.is_item_pinned(pane.active_item().unwrap().item_id()));
        assert_eq!(pane.preview_item_id(), None);
    });
    assert!(!cx.has_pending_prompt());
    assert_eq!(
        state(&text, cx),
        ("new".to_string(), Some("old".to_string()))
    );

    // The tab was not closed, so "Reopen Closed Tab" does not bring it back.
    let reopened = family
        .main_window
        .update(cx, |_, window, cx| {
            family
                .main
                .update(cx, |main, cx| main.reopen_closed_item(window, cx))
        })
        .unwrap();
    reopened.await.unwrap();
    assert_eq!(family.tabs(Main, cx), ["old"]);

    // The only tab of a side window stays where it is.
    let windows = cx.windows().len();
    dispatch(window, OpenInNewWindow, cx);
    assert_eq!(cx.windows().len(), windows);
    assert_eq!(count_tabs(&workspace, cx), 1);
}

#[gpui::test]
async fn a_tab_that_cannot_move_stays(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let before = cx.windows().len();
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

    dispatch(family.main_window, OpenInNewWindow, cx);
    assert_eq!(cx.windows().len(), before);
    assert_eq!(count_tabs(&family.main, cx), 1);
    assert_eq!(notifications(&family.main, cx), messages + 1);

    // Such as a terminal: a second tab would start a second program.
    item.update(cx, |item, _| {
        item.is_dirty = false;
        item.closes_at_tab_limit = false;
    });
    dispatch(family.main_window, OpenInNewWindow, cx);
    assert_eq!(cx.windows().len(), before);
    assert_eq!(count_tabs(&family.main, cx), 1);
}

#[gpui::test]
async fn a_side_window_closes_with_its_last_tab(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    family.file("a.txt", "old", &[Side], cx);
    let text = family.file("b.txt", "new", &[Side], cx);

    close_tab(&family, Side, cx);
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(family.is_open(Side, cx));
    write(&text, "old", cx);
    close_tab(&family, Side, cx);
    assert!(family.is_open(Side, cx));
    close_tab(&family, Side, cx);
    assert!(!family.is_open(Side, cx));
    assert!(!cx.has_pending_prompt());
    assert!(family.is_open(Main, cx));
}

#[gpui::test]
async fn dock_brings_the_tabs_back(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let shared = family.file("a.txt", "shared", &[Main, Side], cx);
    let own = family.file("b.txt", "own", &[Side], cx);
    let untitled = family.untitled("note", &[Side], cx);

    dispatch(family.side_window, DockTabs, cx);
    assert!(!cx.has_pending_prompt());
    assert!(!family.is_open(Side, cx));
    let mut tabs = family.tabs(Main, cx);
    tabs.sort();
    assert_eq!(tabs, ["note", "own", "shared"]);
    assert_eq!(state(&shared, cx).0, "shared");
    assert_eq!(state(&own, cx).0, "own");
    assert_eq!(state(&untitled, cx).0, "note");
    // The tab that the user looked at is shown.
    family.main.read_with(cx, |main, cx| {
        let active = main.active_item(cx).unwrap();
        assert_eq!(
            active.project_item_model_ids(cx).as_slice(),
            [untitled.entity_id()]
        );
    });
}

#[gpui::test]
async fn actions_about_projects_run_in_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    cx.update(|cx| {
        pass_on::<ChangeProjects>(cx);
        pass_on::<AskForActiveWindow>(cx);
        cx.on_action(|_: &AskForActiveWindow, cx| {
            with_active_or_new_workspace(cx, |_, window, cx| {
                let window = window.window_handle();
                cx.default_global::<RanIn>().0.push(window);
            });
        });
    });
    for (window, workspace) in [
        (family.main_window, &family.main),
        (family.side_window, &family.side),
    ] {
        window
            .update(cx, |_, _, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.register_action(|_, _: &ChangeProjects, window, cx| {
                        let window = window.window_handle();
                        cx.default_global::<RanIn>().0.push(window);
                    });
                    cx.notify();
                });
            })
            .unwrap();
    }
    cx.run_until_parked();
    let ran_in = |cx: &mut TestAppContext| {
        cx.update(|cx| std::mem::take(&mut cx.default_global::<RanIn>().0))
    };
    let main_window = AnyWindowHandle::from(family.main_window);

    dispatch(family.side_window, ChangeProjects, cx);
    assert_eq!(ran_in(cx), [main_window]);
    dispatch(family.main_window, ChangeProjects, cx);
    assert_eq!(ran_in(cx), [main_window]);

    activate(family.side_window, cx);
    dispatch(family.side_window, AskForActiveWindow, cx);
    assert_eq!(ran_in(cx), [main_window]);
}

#[gpui::test]
async fn an_action_never_reaches_another_project_of_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    cx.update(|cx| pass_on::<ChangeProjects>(cx));
    let other_project = Project::test(family.app_state.fs.clone(), [], cx).await;
    let other = family
        .main_window
        .update(cx, |main_window, window, cx| {
            main_window.open_sidebar(cx);
            main_window.test_add_workspace(other_project, window, cx)
        })
        .unwrap();
    #[derive(Default)]
    struct Projects(Vec<gpui::EntityId>);
    impl Global for Projects {}
    for workspace in [&family.main, &other] {
        workspace.update(cx, |workspace, _| {
            workspace.register_action(|_, _: &ChangeProjects, _, cx| {
                let id = cx.entity_id();
                cx.default_global::<Projects>().0.push(id);
            });
        });
    }
    cx.run_until_parked();

    dispatch(family.side_window, ChangeProjects, cx);
    AnyWindowHandle::from(family.main_window)
        .update(cx, |_, window, cx| window.draw(cx).clear(cx))
        .unwrap();
    cx.run_until_parked();
    family
        .main_window
        .read_with(cx, |main_window, _| {
            assert_eq!(main_window.workspace(), &family.main);
        })
        .unwrap();
    let ran_in = cx.update(|cx| std::mem::take(&mut cx.default_global::<Projects>().0));
    assert!(!ran_in.contains(&other.entity_id()));
}
