//! Side windows with the editors and the tool windows of the program.

use super::tests::init_test;
use editor::Editor;
use gpui::{AnyWindowHandle, Entity, TestAppContext, WindowHandle};
use project_panel::ProjectPanel;
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use util::path;
use workspace::{
    AppState, CloseWindow, MultiWorkspace, OpenMode, OpenOptions, Workspace,
    feather_side_windows::open_for_test,
};

struct Family {
    app_state: Arc<AppState>,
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
                    app_state.clone(),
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
            app_state,
            main_window,
            main,
            side_window,
            side,
        }
    }
}

impl Family {
    async fn open_file(
        &self,
        window: WindowHandle<MultiWorkspace>,
        workspace: &Entity<Workspace>,
        path: &str,
        cx: &mut TestAppContext,
    ) -> Entity<Editor> {
        let opened = window
            .update(cx, |_, window, cx| {
                workspace.update(cx, |workspace, cx| {
                    workspace.open_abs_path(PathBuf::from(path), OpenOptions::default(), window, cx)
                })
            })
            .unwrap();
        let editor = opened.await.unwrap().downcast::<Editor>().unwrap();
        cx.run_until_parked();
        editor
    }

    async fn on_disk(&self, path: &str) -> String {
        self.app_state.fs.load(path.as_ref()).await.unwrap()
    }
}

fn type_in(
    window: WindowHandle<MultiWorkspace>,
    editor: &Entity<Editor>,
    text: &str,
    cx: &mut TestAppContext,
) {
    AnyWindowHandle::from(window)
        .update(cx, |_, window, cx| {
            editor.update(cx, |editor, cx| editor.set_text(text, window, cx));
        })
        .unwrap();
    cx.run_until_parked();
}

fn text(editor: &Entity<Editor>, cx: &TestAppContext) -> String {
    editor.read_with(cx, |editor, cx| editor.text(cx))
}

fn is_dirty(editor: &Entity<Editor>, cx: &TestAppContext) -> bool {
    editor.read_with(cx, |editor, cx| editor.buffer().read(cx).is_dirty(cx))
}

fn close(window: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) {
    window
        .update(cx, |root, window, cx| {
            root.close_window(&CloseWindow, window, cx);
        })
        .unwrap();
    cx.run_until_parked();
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
        .open_file(family.side_window, &family.side, path!("/shop/a.txt"), cx)
        .await;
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
        .open_file(family.main_window, &family.main, path!("/shop/a.txt"), cx)
        .await;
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

#[gpui::test]
async fn both_windows_edit_one_text(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let in_main = family
        .open_file(family.main_window, &family.main, path!("/shop/a.txt"), cx)
        .await;
    let in_side = family
        .open_file(family.side_window, &family.side, path!("/shop/a.txt"), cx)
        .await;
    assert_ne!(in_main, in_side);
    type_in(family.side_window, &in_side, "new", cx);
    assert_eq!(text(&in_main, cx), "new");

    close(family.side_window, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 1);
    assert_eq!(text(&in_main, cx), "new");
    assert!(is_dirty(&in_main, cx));
    assert_eq!(family.on_disk(path!("/shop/a.txt")).await, "a");
}

#[gpui::test]
async fn a_side_window_saves_or_discards_its_file(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let saved = family
        .open_file(family.side_window, &family.side, path!("/shop/a.txt"), cx)
        .await;
    type_in(family.side_window, &saved, "new", cx);
    close(family.side_window, cx);
    cx.simulate_prompt_answer("Save");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert_eq!(family.on_disk(path!("/shop/a.txt")).await, "new");

    let (side_window, side) = open_for_test(family.main_window, cx);
    let discarded = family
        .open_file(side_window, &side, path!("/shop/b.txt"), cx)
        .await;
    type_in(side_window, &discarded, "new", cx);
    close(side_window, cx);
    cx.simulate_prompt_answer("Don't Save");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert_eq!(family.on_disk(path!("/shop/b.txt")).await, "b");
    let reopened = family
        .open_file(family.main_window, &family.main, path!("/shop/b.txt"), cx)
        .await;
    assert_eq!(text(&reopened, cx), "b");
}

#[gpui::test]
async fn a_file_that_changed_on_disk_is_not_overwritten_without_a_question(
    cx: &mut TestAppContext,
) {
    let family = Family::new(cx).await;
    let editor = family
        .open_file(family.side_window, &family.side, path!("/shop/a.txt"), cx)
        .await;
    type_in(family.side_window, &editor, "mine", cx);
    family
        .app_state
        .fs
        .as_fake()
        .insert_file(path!("/shop/a.txt"), b"theirs".to_vec())
        .await;
    cx.run_until_parked();
    assert_eq!(text(&editor, cx), "mine");

    close(family.side_window, cx);
    let (message, file) = cx.pending_prompt().unwrap();
    assert!(message.contains("changed on disk"));
    assert_eq!(file, "a.txt");
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 2);
    assert_eq!(text(&editor, cx), "mine");
    assert_eq!(family.on_disk(path!("/shop/a.txt")).await, "theirs");

    close(family.side_window, cx);
    cx.simulate_prompt_answer("Overwrite");
    cx.run_until_parked();
    assert_eq!(cx.windows().len(), 1);
    assert_eq!(family.on_disk(path!("/shop/a.txt")).await, "mine");
}

#[gpui::test]
async fn the_next_start_brings_back_what_only_a_side_window_showed(cx: &mut TestAppContext) {
    let family = Family::new(cx).await;
    let in_main = family
        .open_file(family.main_window, &family.main, path!("/shop/a.txt"), cx)
        .await;
    type_in(family.main_window, &in_main, "of main", cx);
    let in_side = family
        .open_file(family.side_window, &family.side, path!("/shop/b.txt"), cx)
        .await;
    type_in(family.side_window, &in_side, "of side", cx);

    close(family.main_window, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(family.on_disk(path!("/shop/b.txt")).await, "b");
    drop((in_main, in_side));

    let again = Family::open(family.app_state.clone(), cx).await;
    let mut texts = again.main.read_with(cx, |main, cx| {
        main.items_of_type::<Editor>(cx)
            .map(|editor| {
                (
                    editor.read(cx).text(cx),
                    editor.read(cx).buffer().read(cx).is_dirty(cx),
                )
            })
            .collect::<Vec<_>>()
    });
    texts.sort();
    assert_eq!(
        texts,
        [("of main".to_string(), true), ("of side".to_string(), true)]
    );
}
