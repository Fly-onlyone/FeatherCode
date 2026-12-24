use std::{collections::BTreeMap, path::Path, sync::Arc};

use db::kvp::KeyValueStore;
use editor::{Editor, display_map::DisplayRow};
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use language::Buffer;
use project::{Project, ProjectPath, bookmark_store::SerializedBookmark};
use project_panel::ProjectPanel;
use serde_json::json;
use text::Point;
use util::{path, rel_path::rel_path};
use workspace::{AppState, MultiWorkspace, Workspace};

use super::*;

fn init_test(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        // Every test has its own: the lists of a folder are saved under its path, which all share.
        cx.set_global(db::AppDatabase::test_new());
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
        self.panel.read_with(self.cx, |panel, cx| {
            panel
                .tree
                .rows
                .iter()
                .filter_map(|row| {
                    let indent = "  ".repeat(row.depth);
                    let name = |path: &Path| {
                        path.file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_default()
                    };
                    Some(match &row.node {
                        Node::List(list) => {
                            let is_default = panel.list(list, cx)?.is_default;
                            let marker = if is_default { " (default)" } else { "" };
                            format!("{list}{marker}")
                        }
                        Node::File(_, path) => format!("{indent}{}", name(path)),
                        Node::Line(_, path, line) => {
                            let bookmark = panel.line(path, *line)?;
                            // A row below its file does not repeat the name.
                            let file = if row.depth == 1 {
                                format!("{}:", name(path))
                            } else {
                                String::new()
                            };
                            format!(
                                "{indent}{file}{}: {} | {}",
                                line + 1,
                                bookmark.description,
                                bookmark.line
                            )
                        }
                    })
                })
                .collect()
        })
    }

    fn select(&mut self, index: usize) {
        self.panel
            .update(self.cx, |panel, _| panel.tree.select(index));
    }

    /// Fills the dialog that is open and presses Enter.
    fn answer_dialog(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.dispatch(Confirm);
    }

    fn open_file(&mut self, path: &str, row: u32) -> Entity<Editor> {
        let project_path = self.project.read_with(self.cx, |project, cx| {
            let worktree = project.worktrees(cx).next().expect("a worktree");
            ProjectPath {
                worktree_id: worktree.read(cx).id(),
                path: rel_path(path).into(),
            }
        });
        let task = self.workspace.update_in(self.cx, |workspace, window, cx| {
            workspace.open_path(project_path, None, true, window, cx)
        });
        task.detach();
        self.settle();
        let editor = self.workspace.read_with(self.cx, |workspace, cx| {
            workspace
                .active_item_as::<Editor>(cx)
                .expect("an active editor")
        });
        editor.update_in(self.cx, |editor, window, cx| {
            editor.go_to_singleton_buffer_point(Point::new(row, 0), window, cx);
        });
        editor
    }

    fn group_line_bookmarks(&mut self, grouped: bool) {
        self.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings
                        .bookmarks_panel
                        .get_or_insert_default()
                        .group_line_bookmarks = Some(grouped);
                });
            });
        });
        self.settle();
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

const ALL_ROWS: [&str; 6] = [
    "root (default)",
    "  a.txt",
    "    1: first | alpha",
    "    3: third | gamma",
    "  b.txt",
    "    2:  | epsilon",
];

#[gpui::test]
async fn test_bookmarks_are_listed_in_the_order_they_were_set(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    assert_eq!(test.rows(), Vec::<String>::new());

    test.show_panel();
    assert_eq!(test.rows(), ALL_ROWS);

    // A new bookmark goes to the top, and its file with it.
    test.add_bookmark("b.txt", 0, "added").await;
    assert_eq!(
        test.rows()[..4],
        [
            "root (default)",
            "  b.txt",
            "    1: added | delta",
            "    2:  | epsilon"
        ]
    );

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.filter_editor.update(cx, |editor, cx| {
            editor.set_text("THIRD", window, cx);
        });
    });
    test.settle();
    assert_eq!(
        test.rows(),
        ["root (default)", "  a.txt", "    3: third | gamma"]
    );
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
        test.rows()[..4],
        [
            "root (default)",
            "  a.txt",
            "    1: first | alpha",
            "    4: third | gamma"
        ]
    );
}

#[gpui::test]
async fn test_editing_a_description(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();
    test.select(2);

    test.dispatch(EditDescription);
    test.cx.simulate_input("renamed");
    test.dispatch(Confirm);

    assert_eq!(test.rows()[2], "    1: renamed | alpha");
    assert!(test.stored().contains(&(0, "renamed".to_string())));

    test.dispatch(EditDescription);
    test.cx.simulate_input("dropped");
    test.dispatch(Cancel);
    assert_eq!(test.rows()[2], "    1: renamed | alpha");
}

#[gpui::test]
async fn test_removing_bookmarks(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();

    test.select(2);
    test.dispatch(RemoveSelected);
    assert_eq!(
        test.rows(),
        [
            "root (default)",
            "  a.txt",
            "    3: third | gamma",
            "  b.txt",
            "    2:  | epsilon"
        ]
    );

    test.select(1);
    test.dispatch(RemoveSelected);
    test.cx.simulate_prompt_answer("Cancel");
    test.settle();
    assert_eq!(test.rows().len(), 5);

    test.dispatch(RemoveSelected);
    test.cx.simulate_prompt_answer("Remove All");
    test.settle();
    assert_eq!(
        test.rows(),
        ["root (default)", "  b.txt", "    2:  | epsilon"]
    );
    assert_eq!(test.stored(), [(1, String::new())]);
}

#[gpui::test]
async fn test_opening_a_bookmark(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();
    test.select(3);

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

#[gpui::test]
async fn test_lists_are_made_named_and_deleted(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();

    test.dispatch(CreateList);
    test.answer_dialog("Later");
    assert_eq!(test.rows().last().map(String::as_str), Some("Later"));

    // A taken name keeps the dialog open and changes nothing.
    test.dispatch(CreateList);
    test.answer_dialog("Later");
    test.dispatch(Cancel);
    assert_eq!(test.rows().len(), ALL_ROWS.len() + 1);

    test.select(ALL_ROWS.len());
    test.dispatch(EditDescription);
    test.answer_dialog("Soon");
    assert_eq!(test.rows().last().map(String::as_str), Some("Soon"));

    // The default list is the first one, and takes the new bookmarks.
    test.select(ALL_ROWS.len());
    test.dispatch(MarkListAsDefault);
    test.add_bookmark("b.txt", 0, "new").await;
    assert_eq!(
        test.rows()[..4],
        ["Soon (default)", "  b.txt", "    1: new | delta", "root"]
    );

    test.select(0);
    test.dispatch(RemoveSelected);
    test.cx.simulate_prompt_answer("Cancel");
    test.settle();
    assert_eq!(test.rows()[0], "Soon (default)");
    assert!(test.stored().contains(&(0, "new".to_string())));

    test.dispatch(RemoveSelected);
    test.cx.simulate_prompt_answer("Delete");
    test.settle();
    assert_eq!(test.rows(), ALL_ROWS);
    assert!(!test.stored().contains(&(0, "new".to_string())));
}

#[gpui::test]
async fn test_bookmarks_are_moved_sorted_and_shown_ungrouped(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();

    // Within its file.
    test.select(2);
    test.dispatch(MoveBookmarkDown);
    assert_eq!(
        test.rows()[1..4],
        ["  a.txt", "    3: third | gamma", "    1: first | alpha"]
    );

    // A file moves with all of its bookmarks.
    test.select(1);
    test.dispatch(MoveBookmarkDown);
    assert_eq!(test.rows()[1], "  b.txt");

    test.group_line_bookmarks(false);
    assert_eq!(
        test.rows(),
        [
            "root (default)",
            "  b.txt:2:  | epsilon",
            "  a.txt:3: third | gamma",
            "  a.txt:1: first | alpha"
        ]
    );

    // Ungrouped, removing the bookmark of a file leaves the bookmarks of its lines.
    let file = test.project.read_with(test.cx, |project, cx| {
        let worktree = project.worktrees(cx).next().expect("a worktree");
        worktree.read(cx).abs_path().join("a.txt")
    });
    test.panel.update(test.cx, |panel, cx| {
        panel.marks.update(cx, |marks, cx| {
            marks.set(&MarkTarget::Path(file), None, cx);
        });
    });
    test.settle();
    assert_eq!(test.rows()[1], "  a.txt");
    test.select(1);
    test.dispatch(RemoveSelected);
    assert_eq!(test.rows().len(), 4);

    test.select(1);
    test.dispatch(SortList);
    assert_eq!(
        test.rows(),
        [
            "root (default)",
            "  a.txt:1: first | alpha",
            "  a.txt:3: third | gamma",
            "  b.txt:2:  | epsilon"
        ]
    );
}

#[gpui::test]
async fn test_bookmarks_of_an_earlier_version_stay(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({ "a.txt": "alpha\nbeta\n", "b.txt": "delta\nepsilon\n" }),
        )
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;

    // What an earlier version saved: a mnemonic and a bookmarked file.
    let root = Path::new(path!("/root"));
    let marks = json!([
        { "path": root.join("b.txt"), "row": 1, "mnemonic": "1" },
        { "path": root.join("a.txt"), "row": null, "mnemonic": null },
    ])
    .to_string();
    let store = cx.update(|cx| KeyValueStore::global(cx));
    store
        .write_kvp(format!("feather_bookmarks:{}", root.display()), marks)
        .await
        .expect("the database takes it");
    let worktree_id = project.read_with(cx, |project, cx| {
        project
            .worktrees(cx)
            .next()
            .expect("a worktree")
            .read(cx)
            .id()
    });
    for (file, row) in [("b.txt", 1), ("a.txt", 1)] {
        let buffer = project
            .update(cx, |project, cx| {
                let path = ProjectPath {
                    worktree_id,
                    path: rel_path(file).into(),
                };
                project.open_buffer(path, cx)
            })
            .await
            .expect("the file opens");
        let bookmarks = project.read_with(cx, |project, _| project.bookmark_store());
        bookmarks.update(cx, |bookmarks, cx| {
            let anchor = buffer
                .read(cx)
                .text_snapshot()
                .anchor_before(Point::new(row, 0));
            bookmarks.toggle_bookmark(buffer.clone(), anchor, String::new(), cx);
        });
    }

    let marks = cx.update(|cx| Marks::of(&project, cx));
    cx.run_until_parked();
    marks.read_with(cx, |marks, cx| {
        let list = &marks.lists()[0];
        assert!(list.is_default);
        let places = list
            .marks
            .iter()
            .map(|mark| (mark.path.clone(), mark.row(cx), mark.mnemonic))
            .collect::<Vec<_>>();
        assert_eq!(places.len(), 3, "{places:?}");
        assert!(places.contains(&(root.join("a.txt"), None, None)));
        assert!(places.contains(&(root.join("a.txt"), Some(1), None)));
        assert!(places.contains(&(root.join("b.txt"), Some(1), Some('1'))));
    });
}

#[gpui::test]
async fn test_clearing_removes_the_bookmarks_of_closed_files_too(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({ "b.txt": "delta\nepsilon\n" }))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let root = Path::new(path!("/root"));
    let saved = json!([{ "path": root.join("b.txt"), "row": 1, "mnemonic": "1" }]).to_string();
    let store = cx.update(|cx| KeyValueStore::global(cx));
    store
        .write_kvp(format!("feather_bookmarks:{}", root.display()), saved)
        .await
        .expect("the database takes it");
    let marks = cx.update(|cx| Marks::of(&project, cx));
    cx.run_until_parked();
    marks.read_with(cx, |marks, _| assert!(marks.by_mnemonic('1').is_some()));

    let bookmarks = project.read_with(cx, |project, _| project.bookmark_store());
    bookmarks.update(cx, |bookmarks, cx| bookmarks.clear_bookmarks(cx));
    cx.run_until_parked();

    marks.read_with(cx, |marks, _| {
        assert!(marks.lists().iter().all(|list| list.marks.is_empty()));
    });
}

#[gpui::test]
async fn test_the_gutter_has_the_mnemonic(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    let editor = test.open_file("a.txt", 1);
    test.dispatch(ToggleMnemonic("7".into()));

    let shown = editor.update(test.cx, |editor, cx| {
        (
            editor.feather_bookmark_mnemonic(DisplayRow(1), cx),
            editor.feather_bookmark_mnemonic(DisplayRow(0), cx),
        )
    });
    assert_eq!(shown, (Some('7'), None));
}

#[gpui::test]
async fn test_f11_in_the_project_window_bookmarks_the_file(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.cx.update(|_, cx| project_panel::init(cx));
    let panel = test
        .workspace
        .update_in(test.cx, |_, window, cx| {
            let workspace = cx.weak_entity();
            cx.spawn_in(window, async move |_, cx| {
                ProjectPanel::load(workspace, cx.clone()).await
            })
        })
        .await
        .expect("the panel loads");
    test.workspace.update_in(test.cx, |workspace, window, cx| {
        workspace.add_panel(panel, window, cx);
        workspace.focus_panel::<ProjectPanel>(window, cx);
    });
    test.settle();
    let lines = test.stored();

    // The folder of the project, and below it its first file.
    test.dispatch(menu::SelectFirst);
    test.dispatch(SelectNext);
    test.dispatch(project_panel::ToggleFileBookmark);
    // The file has a bookmark of its own, and no line got one.
    assert_eq!(test.stored(), lines);
    test.show_panel();
    let marked = test.panel.read_with(test.cx, |panel, cx| {
        panel
            .marks
            .read(cx)
            .lists()
            .iter()
            .flat_map(|list| &list.marks)
            .filter(|mark| mark.row(cx).is_none())
            .map(|mark| mark.path.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(marked, [Path::new(path!("/root")).join("a.txt")]);
}

/// The bookmarks of the default list, or of the list of that name.
fn places_of(
    marks: &Entity<Marks>,
    name: &str,
    cx: &mut TestAppContext,
) -> Vec<(Option<u32>, Option<char>)> {
    marks.read_with(cx, |marks, cx| {
        marks
            .lists()
            .iter()
            .filter(|list| list.name == name)
            .flat_map(|list| &list.marks)
            .map(|mark| (mark.row(cx), mark.mnemonic))
            .collect()
    })
}

async fn project_of_one_file(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> Entity<Project> {
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({ "a.txt": "alpha\nbeta\ngamma\ndelta\n" }),
        )
        .await;
    Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await
}

#[gpui::test]
async fn test_bookmarks_that_load_late_and_moved_lines_keep_their_marks(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let project = project_of_one_file(&app_state, cx).await;
    let root = Path::new(path!("/root"));
    let file = root.join("a.txt");

    // Saved for the first two lines. The file has got a line above them while it was closed.
    let saved_marks = json!([{ "path": file, "row": 0, "mnemonic": "1" }]).to_string();
    let saved_lists = json!([
        { "name": "root", "is_default": true, "marks": [] },
        { "name": "Later", "is_default": false, "marks": [
            { "path": file, "row": 0, "mnemonic": "1" },
            { "path": file, "row": 1, "mnemonic": null },
        ] },
    ])
    .to_string();
    let store = cx.update(|cx| KeyValueStore::global(cx));
    for (prefix, value) in [
        ("feather_bookmarks:", saved_marks),
        ("feather_bookmark_lists:", saved_lists),
    ] {
        store
            .write_kvp(format!("{prefix}{}", root.display()), value)
            .await
            .expect("the database takes it");
    }

    let marks = cx.update(|cx| Marks::of(&project, cx));
    cx.run_until_parked();
    assert_eq!(
        places_of(&marks, "Later", cx),
        [(Some(0), Some('1')), (Some(1), None)]
    );

    let rows = [1, 2]
        .into_iter()
        .map(|row| SerializedBookmark {
            row,
            label: String::new(),
        })
        .collect::<Vec<_>>();
    let bookmarks = project.read_with(cx, |project, _| project.bookmark_store());
    bookmarks
        .update(cx, |bookmarks, cx| {
            let saved = BTreeMap::from([(Arc::<Path>::from(file.as_path()), rows)]);
            bookmarks.load_serialized_bookmarks(saved, cx)
        })
        .await
        .expect("the store takes the rows");
    cx.run_until_parked();

    assert_eq!(
        places_of(&marks, "Later", cx),
        [(Some(1), Some('1')), (Some(2), None)]
    );
    assert!(places_of(&marks, "root", cx).is_empty());
}

#[gpui::test]
async fn test_a_project_opened_twice_keeps_what_both_windows_set(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    let first = project_of_one_file(&app_state, cx).await;
    let second = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    let file = Path::new(path!("/root")).join("a.txt");
    let first_marks = cx.update(|cx| Marks::of(&first, cx));
    let second_marks = cx.update(|cx| Marks::of(&second, cx));
    cx.run_until_parked();

    first_marks.update(cx, |marks, cx| marks.create_list("Later", false, cx));
    cx.run_until_parked();
    second_marks.update(cx, |marks, cx| {
        marks.set(&MarkTarget::Path(file.clone()), Some('2'), cx)
    });
    cx.run_until_parked();

    for marks in [&first_marks, &second_marks] {
        let names = marks.read_with(cx, |marks, _| {
            marks
                .lists()
                .iter()
                .map(|list| list.name.clone())
                .collect::<Vec<_>>()
        });
        assert_eq!(names, ["root", "Later"]);
        assert_eq!(places_of(marks, "root", cx), [(None, Some('2'))]);
    }
}

#[gpui::test]
async fn test_lines_that_become_one_keep_the_mnemonic(cx: &mut TestAppContext) {
    let mut test = open_project(cx).await;
    test.show_panel();
    let buffer = test.buffer("a.txt").await;
    let target = MarkTarget::Line {
        buffer: buffer.clone(),
        path: Path::new(path!("/root")).join("a.txt"),
        row: 2,
    };
    test.panel.update(test.cx, |panel, cx| {
        panel
            .marks
            .update(cx, |marks, cx| marks.set(&target, Some('3'), cx));
    });
    test.settle();

    // The first and the third line, both bookmarked, are one line afterwards.
    buffer.update(test.cx, |buffer, cx| {
        buffer.edit([(Point::new(0, 0)..Point::new(2, 0), "")], None, cx);
    });
    test.add_bookmark("b.txt", 0, "").await;

    let held = test.panel.read_with(test.cx, |panel, cx| {
        panel
            .marks
            .read(cx)
            .by_mnemonic('3')
            .map(|mark| mark.row(cx))
    });
    assert_eq!(held, Some(Some(0)));
}
