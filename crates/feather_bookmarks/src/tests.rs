use std::sync::Arc;

use editor::Editor;
use gpui::{Entity, TestAppContext, VisualTestContext};
use language::Buffer;
use project::{Project, ProjectPath};
use serde_json::json;
use text::Point;
use util::{path, rel_path::rel_path};
use workspace::{AppState, MultiWorkspace, Workspace};

use super::*;

fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        super::init(cx);
        app_state
    })
}

struct TestPanel<'a> {
    project: Entity<Project>,
    workspace: Entity<Workspace>,
    panel: Entity<BookmarksPanel>,
    cx: &'a mut VisualTestContext,
}

/// A project at `/root` with two files, three bookmarks and the panel added but not yet shown.
async fn open_project(cx: &mut TestAppContext) -> TestPanel<'_> {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({
                "a.txt": "alpha\nbeta\ngamma\n",
                "b.txt": "delta\n    epsilon\nzeta\n",
            }),
        )
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = BookmarksPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    cx.run_until_parked();
    let mut test = TestPanel {
        project,
        workspace,
        panel,
        cx,
    };
    test.add_bookmark("b.txt", 1, "").await;
    test.add_bookmark("a.txt", 2, "third").await;
    test.add_bookmark("a.txt", 0, "first").await;
    test
}

impl TestPanel<'_> {
    async fn buffer(&mut self, path: &str) -> Entity<Buffer> {
        let project_path = self.project.read_with(self.cx, |project, cx| {
            let worktree = project.worktrees(cx).next().expect("a worktree");
            ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: rel_path(path).into(),
            }
        });
        self.project
            .update(self.cx, |project, cx| project.open_buffer(project_path, cx))
            .await
            .expect("the file opens")
    }

    async fn add_bookmark(&mut self, path: &str, row: u32, description: &str) {
        let buffer = self.buffer(path).await;
        let anchor = buffer.read_with(self.cx, |buffer, _| {
            buffer.text_snapshot().anchor_before(Point::new(row, 0))
        });
        let store = self
            .project
            .read_with(self.cx, |project, _| project.bookmark_store());
        store.update(self.cx, |store, cx| {
            store.toggle_bookmark(buffer, anchor, description.to_string(), cx);
        });
        self.settle();
    }

    fn show_panel(&mut self) {
        self.workspace.update_in(self.cx, |workspace, window, cx| {
            workspace.focus_panel::<BookmarksPanel>(window, cx);
        });
        self.settle();
    }

    fn settle(&mut self) {
        self.cx.run_until_parked();
        self.cx.executor().advance_clock(DEBOUNCE);
        self.cx.run_until_parked();
    }

    fn rows(&mut self) -> Vec<String> {
        self.panel.read_with(self.cx, |panel, _| {
            (0..panel.tree.len())
                .filter_map(|index| panel.tree.row(index))
                .filter_map(|(path, item)| match item {
                    None => Some(path.path.as_unix_str().to_string()),
                    Some(item) => {
                        let bookmark = panel.files.get(path)?.get(item)?;
                        Some(format!(
                            "  {}: {} | {}",
                            bookmark.row + 1,
                            bookmark.description,
                            bookmark.line
                        ))
                    }
                })
                .collect()
        })
    }

    fn select(&mut self, index: usize) {
        self.panel
            .update(self.cx, |panel, _| panel.tree.select(index));
    }

    fn dispatch(&mut self, action: impl Action) {
        self.cx.dispatch_action(action);
        self.settle();
    }

    /// The bookmarks as they are saved: the rows of each file, with their descriptions.
    fn stored(&mut self) -> Vec<(u32, String)> {
        self.project.read_with(self.cx, |project, cx| {
            project
                .bookmark_store()
                .read(cx)
                .all_serialized_bookmarks(cx)
                .into_values()
                .flatten()
                .map(|bookmark| (bookmark.row, bookmark.label))
                .collect()
        })
    }
}

const ALL_ROWS: [&str; 5] = [
    "a.txt",
    "  1: first | alpha",
    "  3: third | gamma",
    "b.txt",
    "  2:  | epsilon",
];

#[gpui::test]
async fn test_bookmarks_are_listed_by_file(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    assert_eq!(test.rows(), Vec::<String>::new());

    test.show_panel();
    assert_eq!(test.rows(), ALL_ROWS);

    test.add_bookmark("b.txt", 0, "added").await;
    assert_eq!(test.rows()[4], "  1: added | delta");

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.filter_editor.update(cx, |editor, cx| {
            editor.set_text("THIRD", window, cx);
        });
    });
    test.settle();
    assert_eq!(test.rows(), ["a.txt", "  3: third | gamma"]);
}

#[gpui::test]
async fn test_an_edit_above_moves_a_bookmark(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();

    let buffer = test.buffer("a.txt").await;
    buffer.update(test.cx, |buffer, cx| {
        buffer.edit([(Point::new(1, 0)..Point::new(1, 0), "new\n")], None, cx);
    });
    test.settle();

    assert_eq!(
        test.rows()[..3],
        ["a.txt", "  1: first | alpha", "  4: third | gamma"]
    );
}

#[gpui::test]
async fn test_editing_a_description(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();
    test.select(1);

    test.dispatch(EditDescription);
    test.cx.simulate_input("renamed");
    test.dispatch(Confirm);

    assert_eq!(test.rows()[1], "  1: renamed | alpha");
    assert!(test.stored().contains(&(0, "renamed".to_string())));

    test.dispatch(EditDescription);
    test.cx.simulate_input("dropped");
    test.dispatch(Cancel);
    assert_eq!(test.rows()[1], "  1: renamed | alpha");
}

#[gpui::test]
async fn test_removing_bookmarks(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();

    test.select(1);
    test.dispatch(RemoveSelected);
    assert_eq!(
        test.rows(),
        ["a.txt", "  3: third | gamma", "b.txt", "  2:  | epsilon"]
    );

    test.select(0);
    test.dispatch(RemoveSelected);
    test.cx.simulate_prompt_answer("Cancel");
    test.settle();
    assert_eq!(test.rows().len(), 4);

    test.dispatch(RemoveSelected);
    test.cx.simulate_prompt_answer("Remove All");
    test.settle();
    assert_eq!(test.rows(), ["b.txt", "  2:  | epsilon"]);
    assert_eq!(test.stored(), [(1, String::new())]);
}

#[gpui::test]
async fn test_opening_a_bookmark(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();
    test.select(2);

    test.dispatch(PreviewSelectedEntry);
    test.panel.update_in(test.cx, |panel, window, cx| {
        assert!(panel.focus_handle.contains_focused(window, cx));
    });

    test.dispatch(Confirm);
    test.panel.update_in(test.cx, |panel, window, cx| {
        assert!(!panel.focus_handle.contains_focused(window, cx));
    });
    let editor = test.workspace.read_with(test.cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .expect("an active editor")
    });
    editor.update(test.cx, |editor, cx| {
        let selection = editor
            .selections
            .newest_adjusted(&editor.display_snapshot(cx));
        assert_eq!(selection.head(), Point::new(2, 0));
    });
}

#[gpui::test]
async fn test_mnemonics_are_set_jumped_to_and_not_overwritten_unasked(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    let open = |test: &mut TestPanel<'_>, path: &str, row: u32| {
        let project_path = test.project.read_with(test.cx, |project, cx| {
            let worktree = project.worktrees(cx).next().expect("a worktree");
            ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: rel_path(path).into(),
            }
        });
        let task = test.workspace.update_in(test.cx, |workspace, window, cx| {
            workspace.open_path(project_path, None, true, window, cx)
        });
        task.detach();
        test.cx.run_until_parked();
        let editor = test.workspace.read_with(test.cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an active editor")
        });
        editor.update_in(test.cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(Point::new(row, 0), window, cx);
        });
    };
    let place = |test: &mut TestPanel<'_>| {
        let editor = test.workspace.read_with(test.cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an active editor")
        });
        editor.update(test.cx, |editor, cx| {
            let row = editor
                .selections
                .newest::<Point>(&editor.display_snapshot(cx))
                .head()
                .row;
            (editor.title(cx).to_string(), row)
        })
    };

    open(&mut test, "b.txt", 2);
    test.dispatch(ToggleMnemonic("1".into()));
    open(&mut test, "a.txt", 1);
    test.dispatch(GoToMnemonic("1".into()));
    assert_eq!(place(&mut test), ("b.txt".to_string(), 2));

    open(&mut test, "a.txt", 1);
    test.dispatch(ToggleMnemonic("1".into()));
    test.cx.simulate_prompt_answer("Cancel");
    test.settle();
    open(&mut test, "b.txt", 0);
    test.dispatch(GoToMnemonic("1".into()));
    assert_eq!(place(&mut test), ("b.txt".to_string(), 2));

    // On its own line the chord removes the bookmark.
    test.dispatch(ToggleMnemonic("1".into()));
    open(&mut test, "a.txt", 0);
    test.dispatch(GoToMnemonic("1".into()));
    assert_eq!(place(&mut test), ("a.txt".to_string(), 0));
}

#[gpui::test]
async fn test_the_mnemonic_popup_closes_when_it_loses_the_focus(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    // A window that is not active reports no change of the focus.
    test.cx.update(|window, _| window.activate_window());
    test.show_panel();
    test.select(2);
    test.dispatch(Confirm);
    let popup = |test: &mut TestPanel| {
        test.workspace.update(test.cx, |workspace, cx| {
            workspace.active_modal::<crate::marks::MnemonicPopup>(cx)
        })
    };

    test.dispatch(ChooseMnemonic);
    assert!(popup(&mut test).is_some());

    // As the shortcut of the Bookmarks window does.
    test.show_panel();
    test.settle();
    assert!(popup(&mut test).is_none());
}

#[gpui::test]
async fn test_marks_do_not_keep_a_closed_project(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    cx.update(|cx| crate::marks::Marks::of(&project, cx));
    let closed = project.downgrade();
    drop(project);
    cx.run_until_parked();
    assert!(closed.upgrade().is_none());
}
