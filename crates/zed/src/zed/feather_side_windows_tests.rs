//! Side windows with the editors and the tool windows of the program.

use super::tests::init_test;
use editor::Editor;
use gpui::{AnyWindowHandle, Entity, TestAppContext, WindowHandle};
use project_panel::ProjectPanel;
use serde_json::json;
use std::{path::PathBuf, sync::Arc};
use util::path;
use workspace::{
    AppState, CloseWindow, MultiWorkspace, OpenMode, OpenOptions, SplitDirection, ToolWindowLayout,
    ToolWindowMode, Workspace,
    feather_side_windows::{OpenInNewWindow, main_windows, open_for_test},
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

    /// What a file has, without the line end that saving adds.
    async fn on_disk(&self, path: &str) -> String {
        let content = self.app_state.fs.load(path.as_ref()).await.unwrap();
        content.trim_end().to_string()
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

struct OpenProject {
    window: WindowHandle<MultiWorkspace>,
    workspace: Entity<Workspace>,
}

impl OpenProject {
    async fn new(app_state: &Arc<AppState>, cx: &mut TestAppContext) -> Self {
        let paths = [PathBuf::from(path!("/shop"))];
        let window = cx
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
        settle(cx);
        let workspace = window
            .read_with(cx, |window, _| window.workspace().clone())
            .unwrap();
        Self { window, workspace }
    }

    async fn open(&self, path: &str, cx: &mut TestAppContext) -> Entity<Editor> {
        let opened = self
            .window
            .update(cx, |_, window, cx| {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.open_abs_path(PathBuf::from(path), OpenOptions::default(), window, cx)
                })
            })
            .unwrap();
        let editor = opened.await.unwrap().downcast::<Editor>().unwrap();
        settle(cx);
        editor
    }

    /// Moves the tab that is shown.
    fn to_new_window(&self, cx: &mut TestAppContext) -> OpenProject {
        let before = cx.windows();
        cx.dispatch_action(self.window.into(), OpenInNewWindow);
        settle(cx);
        side_windows(cx)
            .into_iter()
            .find(|side| !before.contains(&side.window.into()))
            .expect("the tab has a window of its own")
    }

    fn texts(&self, cx: &TestAppContext) -> Vec<(String, bool)> {
        let mut texts = self.workspace.read_with(cx, |workspace, cx| {
            workspace
                .items_of_type::<Editor>(cx)
                .map(|editor| {
                    let editor = editor.read(cx);
                    (editor.text(cx), editor.buffer().read(cx).is_dirty(cx))
                })
                .collect::<Vec<_>>()
        });
        texts.sort();
        texts
    }
}

/// Lets everything write to the database that waits before it does.
fn settle(cx: &mut TestAppContext) {
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
}

fn side_windows(cx: &mut TestAppContext) -> Vec<OpenProject> {
    let main_windows = cx.update(|cx| main_windows(cx));
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .filter(|window| !main_windows.contains(window))
        .map(|window| OpenProject {
            window,
            workspace: window
                .read_with(cx, |window, _| window.workspace().clone())
                .unwrap(),
        })
        .collect()
}

async fn shop(cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = init_test(cx);
    cx.update(super::init);
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/shop"),
            json!({ "a.txt": "a", "b.txt": "b", "c.txt": "c", "d.txt": "d" }),
        )
        .await;
    app_state
}

fn unsaved(text: &str) -> (String, bool) {
    (text.to_string(), true)
}

fn clean(text: &str) -> (String, bool) {
    (text.to_string(), false)
}

#[gpui::test]
async fn side_windows_come_back_with_their_project(cx: &mut TestAppContext) {
    let app_state = shop(cx).await;
    let project = OpenProject::new(&app_state, cx).await;
    project.open(path!("/shop/a.txt"), cx).await;
    let editor = project.open(path!("/shop/b.txt"), cx).await;
    type_in(project.window, &editor, "changed b", cx);
    let first = project.to_new_window(cx);
    assert_eq!(first.texts(cx), [unsaved("changed b")]);
    // It gets a split with another file.
    first.open(path!("/shop/c.txt"), cx).await;
    first
        .window
        .update(cx, |_, window, cx| {
            first.workspace.update(cx, |workspace, cx| {
                let pane = workspace.active_pane().clone();
                workspace.split_and_move(pane, SplitDirection::Right, window, cx);
            });
        })
        .unwrap();
    settle(cx);
    project.open(path!("/shop/d.txt"), cx).await;
    let second = project.to_new_window(cx);
    assert_eq!(second.texts(cx), [clean("d")]);
    assert_eq!(project.texts(cx), [clean("a")]);

    close(project.window, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    assert_eq!(
        app_state
            .fs
            .load(path!("/shop/b.txt").as_ref())
            .await
            .unwrap(),
        "b"
    );

    let project = OpenProject::new(&app_state, cx).await;
    assert_eq!(project.texts(cx), [clean("a")]);
    let mut windows = side_windows(cx);
    assert_eq!(windows.len(), 2);
    windows.sort_by_key(|side| side.texts(cx).len());
    assert_eq!(windows[0].texts(cx), [clean("d")]);
    assert_eq!(windows[1].texts(cx), [clean("c"), unsaved("changed b")]);
    windows[1].workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.panes().len(), 2);
        assert_eq!(workspace.main_workspace(), Some(project.workspace.clone()));
    });

    // The user closes one, and it stays away.
    let closed = windows.remove(0);
    close(closed.window, cx);
    settle(cx);
    close(project.window, cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);
    let _project = OpenProject::new(&app_state, cx).await;
    let windows = side_windows(cx);
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].texts(cx), [clean("c"), unsaved("changed b")]);
}

#[gpui::test]
async fn a_docked_tab_does_not_come_back_in_a_window(cx: &mut TestAppContext) {
    let app_state = shop(cx).await;
    let project = OpenProject::new(&app_state, cx).await;
    project.open(path!("/shop/a.txt"), cx).await;
    let editor = project.open(path!("/shop/b.txt"), cx).await;
    type_in(project.window, &editor, "changed b", cx);
    let side = project.to_new_window(cx);
    cx.dispatch_action(
        side.window.into(),
        workspace::feather_side_windows::DockTabs,
    );
    settle(cx);
    assert!(side_windows(cx).is_empty());
    assert_eq!(project.texts(cx), [clean("a"), unsaved("changed b")]);

    close(project.window, cx);
    let project = OpenProject::new(&app_state, cx).await;
    assert_eq!(project.texts(cx), [clean("a"), unsaved("changed b")]);
    assert!(side_windows(cx).is_empty());
}

#[gpui::test]
async fn exit_keeps_a_file_that_both_windows_show(cx: &mut TestAppContext) {
    let app_state = shop(cx).await;
    let project = OpenProject::new(&app_state, cx).await;
    project.open(path!("/shop/a.txt"), cx).await;
    let side = project.to_new_window(cx);
    let editor = project.open(path!("/shop/a.txt"), cx).await;
    type_in(project.window, &editor, "changed a", cx);
    assert_eq!(side.texts(cx), [unsaved("changed a")]);

    let windows = [project.window];
    let prepared = cx.update(|cx| {
        cx.spawn(async move |cx| workspace::prepare_windows_to_quit(&windows, cx).await)
    });
    settle(cx);
    assert!(!cx.has_pending_prompt());
    assert!(prepared.await);
    // The program ends here.
    for window in cx.windows() {
        window
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    }
    // The side window lost its main window and asks. In the program nobody is left to ask.
    settle(cx);
    if cx.has_pending_prompt() {
        cx.simulate_prompt_answer("Cancel");
        settle(cx);
    }
    for window in cx.windows() {
        window
            .update(cx, |_, window, _| window.remove_window())
            .ok();
    }
    settle(cx);

    let project = OpenProject::new(&app_state, cx).await;
    assert_eq!(project.texts(cx), [unsaved("changed a")]);
    let windows = side_windows(cx);
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0].texts(cx), [unsaved("changed a")]);
}

/// Shows a tool window in the dock where it is, and gives its key.
fn show_in_dock(project: &OpenProject, name: &str, cx: &mut TestAppContext) -> &'static str {
    let panel_key = project
        .window
        .update(cx, |_, window, cx| {
            let docks = project
                .workspace
                .read(cx)
                .all_docks()
                .map(|dock| dock.clone());
            docks.into_iter().find_map(|dock| {
                dock.update(cx, |dock, cx| {
                    let index = dock
                        .panels()
                        .position(|panel| panel.persistent_name() == name)?;
                    let panel_key = dock.panels().nth(index)?.panel_key();
                    dock.activate_panel(index, window, cx);
                    dock.set_open(true, window, cx);
                    Some(panel_key)
                })
            })
        })
        .unwrap()
        .unwrap_or_else(|| panic!("there is no {name}"));
    settle(cx);
    panel_key
}

fn set_mode(panel_key: &str, mode: ToolWindowMode, cx: &mut TestAppContext) {
    cx.update(|cx| ToolWindowLayout::set(panel_key, cx, |preferences| preferences.mode = mode));
    settle(cx);
}

fn draw_all(cx: &mut TestAppContext) {
    for window in cx.windows() {
        window
            .update(cx, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
    }
    settle(cx);
}

#[gpui::test]
async fn tool_windows_have_windows_of_their_own(cx: &mut TestAppContext) {
    let app_state = shop(cx).await;
    let project = OpenProject::new(&app_state, cx).await;
    project.open(path!("/shop/a.txt"), cx).await;
    for name in [
        "Project Panel",
        "Todo Panel",
        "Bookmarks Panel",
        "Problems Panel",
        "GitWindow",
        "CommitPanel",
        "Database Panel",
        "Notifications Panel",
    ] {
        let panel_key = show_in_dock(&project, name, cx);
        set_mode(panel_key, ToolWindowMode::Window, cx);
        draw_all(cx);
        let windows = side_windows(cx);
        assert_eq!(windows.len(), 1, "{name}");
        windows[0].workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.own_tool_window(), Some(panel_key));
        });
        assert_eq!(project.texts(cx), [clean("a")]);
        set_mode(panel_key, ToolWindowMode::DockPinned, cx);
        draw_all(cx);
        assert!(side_windows(cx).is_empty(), "{name}");
    }
}

#[gpui::test]
async fn a_tool_window_comes_back_in_its_window_after_a_restart(cx: &mut TestAppContext) {
    let app_state = shop(cx).await;
    let project = OpenProject::new(&app_state, cx).await;
    let panel_key = show_in_dock(&project, "Project Panel", cx);
    set_mode(panel_key, ToolWindowMode::Window, cx);
    let own = side_windows(cx).remove(0);
    own.window
        .update(cx, |_, window, _| window.activate_window())
        .unwrap();
    cx.simulate_window_resize(
        own.window.into(),
        gpui::size(gpui::px(640.), gpui::px(480.)),
    );
    settle(cx);

    // A file from the tree opens in the main window.
    let opened = own
        .window
        .update(cx, |_, window, cx| {
            own.workspace.update(cx, |workspace, cx| {
                workspace.open_abs_path(
                    PathBuf::from(path!("/shop/b.txt")),
                    OpenOptions::default(),
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    opened.await.unwrap();
    settle(cx);
    assert_eq!(project.texts(cx), [clean("b")]);
    assert!(own.texts(cx).is_empty());

    close(project.window, cx);
    settle(cx);
    assert_eq!(cx.windows().len(), 0);

    let project = OpenProject::new(&app_state, cx).await;
    settle(cx);
    let windows = side_windows(cx);
    assert_eq!(windows.len(), 1);
    windows[0].workspace.read_with(cx, |workspace, _| {
        assert_eq!(workspace.own_tool_window(), Some(panel_key));
        assert_eq!(workspace.main_workspace(), Some(project.workspace.clone()));
    });
    let size = windows[0]
        .window
        .update(cx, |_, window, _| window.bounds().size)
        .unwrap();
    assert_eq!(size, gpui::size(gpui::px(640.), gpui::px(480.)));
}

/// Exits right after a tab moved to a window of its own, while a tool window has one too, and
/// starts again.
async fn exit_and_start_again(quits_in_side_window: bool, cx: &mut TestAppContext) {
    let app_state = shop(cx).await;
    let project = OpenProject::new(&app_state, cx).await;
    let panel_key = show_in_dock(&project, "Project Panel", cx);
    set_mode(panel_key, ToolWindowMode::Window, cx);
    project.open(path!("/shop/a.txt"), cx).await;
    project.open(path!("/shop/b.txt"), cx).await;
    let before = cx.windows();
    cx.dispatch_action(project.window.into(), OpenInNewWindow);
    let side = side_windows(cx)
        .into_iter()
        .find(|side| !before.contains(&side.window.into()))
        .expect("the tab has a window of its own");
    let window = if quits_in_side_window {
        side.window
    } else {
        project.window
    };
    cx.dispatch_action(window.into(), zed_actions::Quit);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 3);

    // The test platform does not end the program.
    project
        .window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    settle(cx);
    assert!(!cx.has_pending_prompt());
    assert_eq!(cx.windows().len(), 0);

    let project = OpenProject::new(&app_state, cx).await;
    assert_eq!(project.texts(cx), [clean("a")]);
    let (tool_windows, with_tabs): (Vec<_>, Vec<_>) =
        side_windows(cx).into_iter().partition(|side| {
            side.workspace
                .read_with(cx, |workspace, _| workspace.own_tool_window().is_some())
        });
    assert_eq!(tool_windows.len(), 1);
    assert_eq!(with_tabs.len(), 1);
    assert_eq!(with_tabs[0].texts(cx), [clean("b")]);
}

#[gpui::test]
async fn every_window_comes_back_after_an_exit_in_a_side_window(cx: &mut TestAppContext) {
    exit_and_start_again(true, cx).await;
}

#[gpui::test]
async fn every_window_comes_back_after_an_exit_in_the_main_window(cx: &mut TestAppContext) {
    exit_and_start_again(false, cx).await;
}
