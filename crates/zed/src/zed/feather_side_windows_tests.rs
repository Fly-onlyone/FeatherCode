//! Side windows with the editors and the tool windows of the program.

use super::tests::init_test;
use editor::Editor;
use gpui::{Entity, TestAppContext, WindowHandle};
use project_panel::ProjectPanel;
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use util::path;
use workspace::{
    AppState, MultiWorkspace, OpenMode, OpenOptions, Workspace, feather_side_windows::open_for_test,
};

struct Family {
    main_window: WindowHandle<MultiWorkspace>,
    main: Entity<Workspace>,
    side_window: WindowHandle<MultiWorkspace>,
    side: Entity<Workspace>,
}

impl Family {
    async fn new(cx: &mut TestAppContext) -> Self {
        let app_state = init_test(cx);
        cx.update(super::init);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/shop"),
                json!({ "a.txt": "a", "b.txt": "b", "c.txt": "c" }),
            )
            .await;
        Self::open(app_state, cx).await
    }

    async fn open(app_state: Arc<AppState>, cx: &mut TestAppContext) -> Self {
        let paths = [PathBuf::from(path!("/shop"))];
        let main_window = cx
            .update(|cx| {
                workspace::open_paths(
                    &paths,
                    app_state,
                    OpenOptions {
                        open_mode: OpenMode::NewWindow,
                        ..OpenOptions::default()
                    },
                    cx,
                )
            })
            .await
            .unwrap()
            .window;
        cx.run_until_parked();
        let main = main_window
            .read_with(cx, |main_window, _| main_window.workspace().clone())
            .unwrap();
        let (side_window, side) = open_for_test(main_window, cx);
        Self {
            main_window,
            main,
            side_window,
            side,
        }
    }
}

#[gpui::test]
async fn a_side_window_has_tabs_and_no_tool_windows(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let panels = |workspace: &Entity<Workspace>, cx: &TestAppContext| {
        workspace.read_with(cx, |workspace, cx| {
            [
                workspace.left_dock(),
                workspace.bottom_dock(),
                workspace.right_dock(),
            ]
            .into_iter()
            .map(|dock| dock.read(cx).panels_len())
            .sum::<usize>()
        })
    };
    assert!(panels(&family.main, cx) > 0);
    assert_eq!(panels(&family.side, cx), 0);
    family.main.read_with(cx, |main, cx| {
        assert!(main.panel::<ProjectPanel>(cx).is_some());
        assert!(main.titlebar_item().is_some());
    });
    family
        .side
        .read_with(cx, |side, _| assert!(side.titlebar_item().is_none()));
    family
        .main_window
        .read_with(cx, |main_window, _| {
            assert!(main_window.sidebar().is_some())
        })
        .unwrap();
    family
        .side_window
        .read_with(cx, |side_window, _| {
            assert!(side_window.sidebar().is_none())
        })
        .unwrap();

    // Files open there, and its panes have the toolbar and the search bar of an editor.
    let editor = family
        .side_window
        .update(cx, |_, window, cx| {
            family.side.update(cx, |side, cx| {
                side.open_abs_path(
                    PathBuf::from(path!("/shop/a.txt")),
                    OpenOptions::default(),
                    window,
                    cx,
                )
            })
        })
        .unwrap()
        .await
        .unwrap()
        .downcast::<Editor>()
        .unwrap();
    cx.run_until_parked();
    editor.read_with(cx, |editor, cx| assert_eq!(editor.text(cx), "a"));
    family.side.read_with(cx, |side, cx| {
        assert_eq!(side.items(cx).count(), 1);
        let toolbar = side.active_pane().read(cx).toolbar().read(cx);
        assert!(toolbar.item_of_type::<search::BufferSearchBar>().is_some());
    });
    family
        .main
        .read_with(cx, |main, cx| assert_eq!(main.items(cx).count(), 0));
}

#[gpui::test]
async fn a_deleted_file_closes_in_the_main_window_after_a_side_window_closed(
    cx: &mut TestAppContext,
) {
    let family = Family::new(cx).await;
    family
        .main_window
        .update(cx, |_, window, cx| {
            family.main.update(cx, |main, cx| {
                main.open_abs_path(
                    PathBuf::from(path!("/shop/a.txt")),
                    OpenOptions::default(),
                    window,
                    cx,
                )
            })
        })
        .unwrap()
        .await
        .unwrap();
    family
        .side_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    let deleted = family.main.update(cx, |main, cx| {
        main.project().update(cx, |project, cx| {
            let path = project.find_project_path(path!("/shop/a.txt"), cx).unwrap();
            project.delete_file(path, cx).unwrap()
        })
    });
    deleted.await.unwrap();
    cx.run_until_parked();
    family
        .main
        .read_with(cx, |main, cx| assert_eq!(main.items(cx).count(), 0));
}
