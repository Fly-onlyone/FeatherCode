use super::{active_main_window, main_windows, open_for_test, shown_options};
use crate::{
    AppState, CloseIntent, MultiWorkspace, OpenMode, OpenOptions, Workspace,
    feather_hidden_windows, notifications::NotificationId, open_paths,
};
use db::kvp::KeyValueStore;
use gpui::{Entity, TestAppContext, WindowHandle, WindowOptions};
use project::Project;
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use util::path;

mod closing;
mod dragging;
mod moving;
mod own_window;
mod tool_windows;

struct Family {
    app_state: Arc<AppState>,
    project: Entity<Project>,
    main_window: WindowHandle<MultiWorkspace>,
    main: Entity<Workspace>,
    side_window: WindowHandle<MultiWorkspace>,
    side: Entity<Workspace>,
}

impl Family {
    /// A project with two files in the main window, and one empty side window.
    async fn new(cx: &mut TestAppContext) -> Self {
        crate::tests::init_test(cx);
        let app_state = cx.update(AppState::test);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/shop"),
                json!({ "a.txt": "a", "b.txt": "b", "c.txt": "c" }),
            )
            .await;
        let project = Project::test(app_state.fs.clone(), [path!("/shop").as_ref()], cx).await;
        let main_window =
            cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        cx.run_until_parked();
        let main = main_window
            .read_with(cx, |main_window, _| main_window.workspace().clone())
            .unwrap();
        let (side_window, side) = open_for_test(main_window, cx);
        Self {
            app_state,
            project,
            main_window,
            main,
            side_window,
            side,
        }
    }
}

fn activate(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) {
    window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.run_until_parked();
}

fn is_open(window: WindowHandle<MultiWorkspace>, cx: &TestAppContext) -> bool {
    cx.windows().contains(&window.into())
}

fn notifications(workspace: &Entity<Workspace>, cx: &TestAppContext) -> usize {
    workspace.read_with(cx, |workspace, _| workspace.notifications.len())
}

#[gpui::test]
async fn a_side_window_counts_as_part_of_its_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    activate(family.side_window, cx);
    cx.update(|cx| {
        assert_eq!(cx.windows().len(), 2);
        assert_eq!(main_windows(cx), [family.main_window]);
        assert_eq!(
            feather_hidden_windows::visible_workspace_windows(cx),
            [family.main_window]
        );
        assert_eq!(
            cx.active_window().map(|window| window.window_id()),
            Some(family.side_window.window_id())
        );
        assert_eq!(active_main_window(cx), Some(family.main_window));
    });
    family.side.read_with(cx, |side, cx| {
        assert!(side.is_side_window());
        assert_eq!(side.main_workspace().as_ref(), Some(&family.main));
        assert_eq!(side.project(), &family.project);
        assert_eq!(side.database_id(), None);
        assert_eq!(side.session_id(), None);
        assert_eq!(
            side.app_state()
                .workspace_store
                .read(cx)
                .workspaces()
                .count(),
            1
        );
    });
    assert!(!family.main.read_with(cx, |main, _| main.is_side_window()));
}

#[gpui::test]
async fn the_main_window_is_the_last_one_while_a_side_window_is_open(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let may_close = family
        .main_window
        .update(cx, |_, window, cx| {
            family.main.update(cx, |main, cx| {
                main.prepare_to_close(CloseIntent::CloseWindow, window, cx)
            })
        })
        .unwrap();
    assert!(may_close.await.unwrap());
    // The next start brings the project back, as it does for a last window.
    assert_eq!(
        family
            .main
            .read_with(cx, |main, _| main.session_id())
            .is_some(),
        cfg!(not(target_os = "macos"))
    );
}

#[gpui::test]
async fn another_project_opens_in_the_main_window(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let fs = family.app_state.fs.as_fake();
    fs.insert_tree(path!("/bank"), json!({ "d.txt": "d" }))
        .await;
    fs.insert_tree(path!("/farm"), json!({ "e.txt": "e" }))
        .await;
    fs.insert_tree(path!("/mill"), json!({ "f.txt": "f" }))
        .await;
    let projects = |window: WindowHandle<MultiWorkspace>, cx: &TestAppContext| {
        window
            .read_with(cx, |window, _| window.workspaces().count())
            .unwrap()
    };

    // From outside, such as from the command line, while the side window is active.
    activate(family.side_window, cx);
    let opened = cx
        .update(|cx| {
            open_paths(
                &[PathBuf::from(path!("/bank"))],
                family.app_state.clone(),
                OpenOptions::default(),
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(opened.window, family.main_window);

    // From the side window itself.
    let opened = cx
        .update(|cx| {
            open_paths(
                &[PathBuf::from(path!("/farm"))],
                family.app_state.clone(),
                OpenOptions {
                    requesting_window: Some(family.side_window),
                    open_mode: OpenMode::Activate,
                    ..OpenOptions::default()
                },
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(opened.window, family.main_window);

    let opened = family
        .side_window
        .update(cx, |side_window, window, cx| {
            side_window.open_project(
                vec![PathBuf::from(path!("/mill"))],
                OpenMode::Activate,
                window,
                cx,
            )
        })
        .unwrap()
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(projects(family.main_window, cx), 4);
    assert_eq!(projects(family.side_window, cx), 1);
    assert_eq!(cx.windows().len(), 2);

    // Nothing else puts a second workspace into the side window.
    family
        .side_window
        .update(cx, |side_window, window, cx| {
            assert!(!side_window.multi_workspace_enabled(cx));
            side_window.activate(opened.clone(), None, window, cx);
            side_window.add(opened, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(projects(family.side_window, cx), 1);
    family
        .side_window
        .read_with(cx, |side_window, _| {
            assert_eq!(side_window.workspace(), &family.side);
        })
        .unwrap();
}

#[gpui::test]
async fn a_project_says_things_once(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let say = |cx: &mut TestAppContext| {
        family.project.update(cx, |_, cx| {
            cx.emit(project::Event::Toast {
                notification_id: "saving".into(),
                message: "The file was not saved.".into(),
                link: None,
            });
        });
        cx.run_until_parked();
    };
    let before = notifications(&family.main, cx);
    say(cx);
    assert_eq!(notifications(&family.main, cx), before + 1);
    assert_eq!(notifications(&family.side, cx), 0);

    // The project goes on talking to the main window when the side window is gone.
    family
        .side_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert!(!is_open(family.side_window, cx));
    family
        .main_window
        .update(cx, |_, _, cx| {
            family.main.update(cx, |main, cx| {
                main.dismiss_notification(&NotificationId::named("saving".into()), cx);
            });
        })
        .unwrap();
    assert_eq!(notifications(&family.main, cx), before);
    say(cx);
    assert_eq!(notifications(&family.main, cx), before + 1);
}

#[gpui::test]
async fn a_side_window_saves_nothing(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let kvp = cx.update(|cx| KeyValueStore::global(cx));
    let default_bounds = crate::persistence::read_default_window_bounds(&kvp);
    let tasks = family
        .side_window
        .update(cx, |side_window, window, cx| {
            family.side.update(cx, |side, cx| {
                side.serialize_workspace(window, cx);
                assert!(side._schedule_serialize_workspace.is_none());
            });
            side_window.serialize(cx);
            side_window.flush_pending_serialization(window, cx)
        })
        .unwrap();
    futures::future::join_all(tasks).await;
    cx.run_until_parked();
    assert_eq!(
        crate::persistence::read_default_window_bounds(&kvp),
        default_bounds
    );
    let window_id = family.side_window.window_id().as_u64().to_string();
    let state = kvp
        .scoped("multi_workspace_state")
        .read(&window_id)
        .unwrap();
    assert_eq!(state, None);
}

/// The test platform shows every window, also one that its options hide. So this holds the rule
/// that all of them open in one place, and the rule of that place.
#[test]
fn every_side_window_is_shown() {
    let sources = [
        include_str!("closing.rs"),
        include_str!("dragging.rs"),
        include_str!("opening.rs"),
        include_str!("own_window.rs"),
        include_str!("passing_on.rs"),
        include_str!("saved.rs"),
        include_str!("tool_windows.rs"),
    ];
    for source in sources {
        assert!(!source.contains(".open_window("));
        assert!(!source.contains("build_side_window("));
    }
    let source = include_str!("../feather_side_windows.rs");
    assert_eq!(source.matches(".open_window(").count(), 1);

    // As the app builds the options of its windows.
    let options = || WindowOptions {
        show: false,
        focus: false,
        ..WindowOptions::default()
    };
    let asked_for = shown_options(options(), true, false);
    assert!(asked_for.show && asked_for.focus);
    let restored = shown_options(options(), false, false);
    assert!(restored.show && !restored.focus);
    // It hides and shows with its main window.
    let in_background = shown_options(options(), true, true);
    assert!(!in_background.show && !in_background.focus);
}
