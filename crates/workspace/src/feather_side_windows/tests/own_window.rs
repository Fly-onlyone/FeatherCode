//! Tool windows with the view mode "Window".

use super::{closing::close_window_by_user, moving::dispatch, tool_windows::active_window, *};
use crate::{
    Panel as _, ToolWindowLayout, ToolWindowMode,
    dock::{DockPosition, PanelHandle as _, test::TestPanel},
    feather_side_windows::{DockTabs, offer_own_window, pass_on_to, side_windows_of, with_editors},
    item::test::TestItem,
};
use gpui::{
    AnyWindowHandle, AppContext as _, Focusable as _, Global, WeakEntity, actions, px, size,
};
use pretty_assertions::assert_eq;

actions!(
    test_own_windows,
    [
        /// Stands for an action of the tool window.
        UsePanel
    ]
);

struct Fixture {
    window: WindowHandle<MultiWorkspace>,
    main: Entity<Workspace>,
}

impl Fixture {
    /// A main window with the test panel, which can have its own window.
    async fn new(cx: &mut TestAppContext) -> Self {
        crate::tests::init_test(cx);
        cx.update(|cx| {
            offer_own_window(
                |workspace: WeakEntity<Workspace>, mut cx| async move {
                    workspace.update_in(&mut cx, |_, _, cx| {
                        cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx))
                    })
                },
                cx,
            )
        });
        let app_state = cx.update(AppState::test);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/shop"), json!({ "a.txt": "a" }))
            .await;
        let project = Project::test(app_state.fs.clone(), [path!("/shop").as_ref()], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        cx.run_until_parked();
        let main = window
            .read_with(cx, |window, _| window.workspace().clone())
            .unwrap();
        AnyWindowHandle::from(window)
            .update(cx, |_, window, cx| {
                main.update(cx, |main, cx| {
                    let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
                    main.add_panel(panel, window, cx);
                });
            })
            .unwrap();
        cx.run_until_parked();
        Self { window, main }
    }

    fn set_mode(&self, mode: ToolWindowMode, cx: &mut TestAppContext) {
        cx.update(|cx| {
            ToolWindowLayout::set(TestPanel::panel_key(), cx, |preferences| {
                preferences.mode = mode
            })
        });
        cx.run_until_parked();
    }

    fn toggle(&self, cx: &mut TestAppContext) -> bool {
        let is_shown = AnyWindowHandle::from(self.window)
            .update(cx, |_, window, cx| {
                self.main.update(cx, |main, cx| {
                    main.toggle_panel_focus::<TestPanel>(window, cx)
                })
            })
            .unwrap();
        cx.run_until_parked();
        is_shown
    }

    fn own_window(
        &self,
        cx: &mut TestAppContext,
    ) -> Option<(WindowHandle<MultiWorkspace>, Entity<Workspace>)> {
        let windows = cx.update(|cx| side_windows_of(self.window, cx));
        assert!(windows.len() <= 1);
        let window = *windows.first()?;
        let workspace = window
            .read_with(cx, |window, _| window.workspace().clone())
            .unwrap();
        Some((window, workspace))
    }

    fn is_shown(&self, cx: &TestAppContext) -> bool {
        self.main
            .read_with(cx, |main, cx| main.left_dock().read(cx).is_open())
    }
}

fn has_focused_panel(
    window: WindowHandle<MultiWorkspace>,
    workspace: &Entity<Workspace>,
    cx: &mut TestAppContext,
) -> bool {
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            window.draw(cx).clear(cx);
            let panel = workspace.read(cx).panel::<TestPanel>(cx).unwrap();
            panel.panel_focus_handle(cx).contains_focused(window, cx)
        })
        .unwrap()
}

#[gpui::test]
async fn a_tool_window_gets_its_own_window_and_comes_back(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx).await;
    fixture.toggle(cx);
    assert!(fixture.is_shown(cx));
    let in_dock = fixture
        .main
        .read_with(cx, |main, cx| main.panel::<TestPanel>(cx).unwrap());

    fixture.set_mode(ToolWindowMode::Window, cx);
    let (own_window, own) = fixture.own_window(cx).expect("it has a window");
    assert!(has_focused_panel(own_window, &own, cx));
    assert_eq!(active_window(cx), Some(own_window.into()));
    // Its button in the main window still says that it is open.
    assert!(fixture.is_shown(cx));
    let in_window = own.read_with(cx, |own, cx| own.panel::<TestPanel>(cx).unwrap());
    assert_ne!(in_window, in_dock);
    fixture.main.read_with(cx, |main, cx| {
        assert_eq!(
            main.panel_of_project::<TestPanel>(cx),
            Some(in_window.clone())
        );
    });

    dispatch(own_window, DockTabs, cx);
    assert!(fixture.own_window(cx).is_none());
    assert!(fixture.is_shown(cx));
    assert_eq!(active_window(cx), Some(fixture.window.into()));
    assert!(has_focused_panel(fixture.window, &fixture.main, cx));
    fixture.main.read_with(cx, |main, cx| {
        assert_eq!(main.left_dock().read(cx).panels_len(), 1);
    });
}

#[gpui::test]
async fn a_window_that_opens_by_itself_leaves_the_focus_alone(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx).await;
    fixture.toggle(cx);
    AnyWindowHandle::from(fixture.window)
        .update(cx, |_, window, cx| {
            let pane = fixture.main.read(cx).active_pane().clone();
            window.focus(&pane.focus_handle(cx), cx);
        })
        .unwrap();
    activate(fixture.window, cx);
    fixture.set_mode(ToolWindowMode::Window, cx);
    assert!(fixture.own_window(cx).is_some());
    assert_eq!(active_window(cx), Some(fixture.window.into()));
}

#[gpui::test]
async fn the_shortcut_shows_and_hides_the_window(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx).await;
    fixture.set_mode(ToolWindowMode::Window, cx);
    assert!(fixture.own_window(cx).is_none());
    assert!(fixture.toggle(cx));
    let (own_window, own) = fixture.own_window(cx).expect("it has a window");

    // From the main window it comes to the front again.
    activate(fixture.window, cx);
    assert!(fixture.toggle(cx));
    assert_eq!(active_window(cx), Some(own_window.into()));
    assert!(has_focused_panel(own_window, &own, cx));

    // The user closes the window. The mode stays, and the button opens it again.
    close_window_by_user(own_window, cx);
    assert!(fixture.own_window(cx).is_none());
    assert!(!fixture.is_shown(cx));
    assert!(fixture.toggle(cx));
    let (own_window, own) = fixture.own_window(cx).expect("it has a window again");

    // In the window itself, the shortcut that also closes hides it.
    AnyWindowHandle::from(own_window)
        .update(cx, |_, window, cx| {
            own.update(cx, |own, cx| {
                assert!(!own.toggle_panel_focus::<TestPanel>(window, cx));
                own.close_panel::<TestPanel>(window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    assert!(fixture.own_window(cx).is_none());
    assert!(!fixture.is_shown(cx));
}

#[gpui::test]
async fn the_window_comes_back_where_it_was_and_closes_with_the_main_window(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(cx).await;
    fixture.set_mode(ToolWindowMode::Window, cx);
    fixture.toggle(cx);
    let (own_window, _) = fixture.own_window(cx).expect("it has a window");
    activate(own_window, cx);
    cx.simulate_window_resize(own_window.into(), size(px(700.), px(400.)));
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    close_window_by_user(own_window, cx);
    fixture.toggle(cx);
    let (own_window, _) = fixture.own_window(cx).expect("it has a window again");
    let bounds = own_window
        .update(cx, |_, window, _| window.bounds())
        .unwrap();
    assert_eq!(bounds.size, size(px(700.), px(400.)));

    close_window_by_user(fixture.window, cx);
    assert_eq!(cx.windows().len(), 0);
}

#[gpui::test]
async fn what_the_window_opens_goes_to_the_main_window(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx).await;
    fixture.set_mode(ToolWindowMode::Window, cx);
    fixture.toggle(cx);
    let (own_window, own) = fixture.own_window(cx).expect("it has a window");
    AnyWindowHandle::from(own_window)
        .update(cx, |_, window, cx| {
            own.update(cx, |own, cx| {
                let item = cx.new(TestItem::new);
                own.add_item_to_active_pane(Box::new(item), None, true, window, cx);
            });
        })
        .unwrap();
    cx.run_until_parked();
    let tabs = |workspace: &Entity<Workspace>, cx: &TestAppContext| {
        workspace.read_with(cx, |workspace, cx| workspace.items(cx).count())
    };
    assert_eq!((tabs(&own, cx), tabs(&fixture.main, cx)), (0, 1));
    assert!(fixture.own_window(cx).is_some());

    let (window, workspace) = AnyWindowHandle::from(own_window)
        .update(cx, |_, window, cx| {
            with_editors(
                own.downgrade(),
                false,
                window,
                cx,
                |workspace, window, _| (window.window_handle(), workspace.upgrade()),
            )
            .unwrap()
        })
        .unwrap();
    assert_eq!(window, fixture.window.into());
    assert_eq!(workspace, Some(fixture.main));
}

#[derive(Default)]
struct Uses(Vec<AnyWindowHandle>);

impl Global for Uses {}

#[gpui::test]
async fn an_action_of_the_tool_window_runs_where_the_user_sees_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new(cx).await;
    cx.update(|cx| {
        pass_on_to::<TestPanel, UsePanel>(cx);
        cx.observe_new(|workspace: &mut Workspace, _, _| {
            workspace.register_action(|workspace, _: &UsePanel, window, cx| {
                if workspace.panel::<TestPanel>(cx).is_some() {
                    let window = window.window_handle();
                    cx.default_global::<Uses>().0.push(window);
                }
            });
        })
        .detach();
    });
    fixture.main.update(cx, |main, _| {
        main.register_action(|_, _: &UsePanel, window, cx| {
            let window = window.window_handle();
            cx.default_global::<Uses>().0.push(window);
        });
    });
    let uses = |cx: &mut TestAppContext| {
        cx.update(|cx| std::mem::take(&mut cx.default_global::<Uses>().0))
    };

    dispatch(fixture.window, UsePanel, cx);
    assert_eq!(uses(cx), [fixture.window.into()]);

    // It opens first.
    fixture.set_mode(ToolWindowMode::Window, cx);
    dispatch(fixture.window, UsePanel, cx);
    let (own_window, _) = fixture.own_window(cx).expect("it has a window");
    assert_eq!(uses(cx), [own_window.into()]);
    dispatch(own_window, UsePanel, cx);
    assert_eq!(uses(cx), [own_window.into()]);
}
