use std::{path::Path, sync::Arc};

use editor::Editor;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use language::{Language, Point, rust_lang};
use project::Project;
use serde_json::json;
use settings::{SettingsStore, TodoPatternContent};
use util::path;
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
    app_state: Arc<AppState>,
    workspace: Entity<Workspace>,
    panel: Entity<TodoPanel>,
    cx: &'a mut VisualTestContext,
}

/// A project at `/root` with the panel added, and not yet shown.
async fn open_project(tree: serde_json::Value, cx: &mut TestAppContext) -> TestPanel<'_> {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), tree)
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/root").as_ref()], cx).await;
    project.read_with(cx, |project, _| {
        let languages = project.languages();
        languages.add(rust_lang());
        languages.add(Arc::new(Language::new(
            grammars::load_config("python"),
            Some(tree_sitter_python::LANGUAGE.into()),
        )));
        languages.add(Arc::new(Language::new(
            grammars::load_config("typescript"),
            Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        )));
    });
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = TodoPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        panel
    });
    cx.run_until_parked();
    TestPanel {
        app_state,
        workspace,
        panel,
        cx,
    }
}

impl TestPanel<'_> {
    fn show_panel(&mut self) {
        self.workspace.update_in(self.cx, |workspace, window, cx| {
            workspace.focus_panel::<TodoPanel>(window, cx);
        });
        self.settle();
    }

    fn settle(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.cx.executor().advance_clock(DEBOUNCE);
        }
        self.cx.run_until_parked();
    }

    /// The rows as the panel lists them: a file's path, then the lines below it.
    fn rows(&mut self) -> Vec<String> {
        self.panel.read_with(self.cx, |panel, _| {
            (0..panel.tree.len())
                .filter_map(|index| panel.tree.row(index))
                .filter_map(|(path, item)| match item {
                    None => Some(path.as_ref()?.path.as_unix_str().to_string()),
                    Some(item) => {
                        let line = panel.lines(path.as_ref())?.get(item)?;
                        Some(format!("  {}: {}", line.row + 1, line.text))
                    }
                })
                .collect()
        })
    }

    async fn write(&mut self, path: &str, content: &str) {
        self.app_state
            .fs
            .as_fake()
            .insert_file(path, content.as_bytes().to_vec())
            .await;
        self.settle();
    }

    async fn open_editor(&mut self, path: &str) -> Entity<Editor> {
        let editor = self
            .workspace
            .update_in(self.cx, |workspace, window, cx| {
                workspace.open_abs_path(path.into(), Default::default(), window, cx)
            })
            .await
            .expect("the file opens")
            .downcast::<Editor>()
            .expect("an editor");
        self.settle();
        editor
    }

    fn set_patterns(&mut self, patterns: Vec<TodoPatternContent>) {
        self.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.todo.get_or_insert_default().patterns = Some(patterns);
                });
            });
        });
        self.settle();
    }

    fn project_searches(&mut self) -> usize {
        self.panel
            .read_with(self.cx, |panel, _| panel.project_searches)
    }
}

#[gpui::test]
async fn test_patterns_count_only_in_comments(cx: &mut TestAppContext) {
    let mut test = open_project(
        json!({
            "app.ts": "const a = \"TODO\"; // TODO: typescript\n",
            "main.rs": "// TODO: rust\nfn main() {\n    let todo = \"TODO in a string\";\n    /* fixme: block */\n}\n// todos are not the word\n",
            "notes.txt": "TODO buy milk\nnothing\n\tremember: FixMe\n",
            "script.py": "# FIXME: python\nname = 'TODO'\n",
        }),
        cx,
    )
    .await;

    test.show_panel();

    assert_eq!(
        test.rows(),
        [
            "app.ts",
            "  1: const a = \"TODO\"; // TODO: typescript",
            "main.rs",
            "  1: // TODO: rust",
            "  4: /* fixme: block */",
            "notes.txt",
            "  1: TODO buy milk",
            "  3: remember: FixMe",
            "script.py",
            "  1: # FIXME: python",
        ]
    );
    // Only the match in the comment is emphasised.
    test.panel.read_with(test.cx, |panel, _| {
        let line = panel
            .files
            .values()
            .next()
            .and_then(|lines| lines.first())
            .expect("the line of app.ts");
        assert_eq!(line.highlights, [21..25]);
        assert_eq!(line.column, 21);
    });
}

#[gpui::test]
async fn test_nothing_is_searched_while_hidden(cx: &mut TestAppContext) {
    let mut test = open_project(json!({ "a.rs": "// TODO: a\n" }), cx).await;

    test.settle();
    assert_eq!(test.project_searches(), 0);

    test.show_panel();
    assert_eq!(test.project_searches(), 1);
    assert_eq!(test.rows(), ["a.rs", "  1: // TODO: a"]);

    test.workspace.update_in(test.cx, |workspace, window, cx| {
        workspace.close_panel::<TodoPanel>(window, cx);
    });
    test.write(path!("/root/b.rs"), "// TODO: b\n").await;
    assert_eq!(test.rows(), ["a.rs", "  1: // TODO: a"]);

    test.show_panel();
    assert_eq!(
        test.rows(),
        ["a.rs", "  1: // TODO: a", "b.rs", "  1: // TODO: b"]
    );
    assert_eq!(test.project_searches(), 1);
}

#[gpui::test]
async fn test_a_changed_file_updates_only_its_rows(cx: &mut TestAppContext) {
    let mut test = open_project(
        json!({ "a.rs": "// TODO: a\n", "b.rs": "// TODO: b\n" }),
        cx,
    )
    .await;
    test.show_panel();

    test.write(path!("/root/b.rs"), "\n// TODO: moved\n// FIXME: added\n")
        .await;
    assert_eq!(
        test.rows(),
        [
            "a.rs",
            "  1: // TODO: a",
            "b.rs",
            "  2: // TODO: moved",
            "  3: // FIXME: added",
        ]
    );

    test.app_state
        .fs
        .remove_file(Path::new(path!("/root/a.rs")), Default::default())
        .await
        .expect("the file is removed");
    test.settle();
    test.write(path!("/root/b.rs"), "fn nothing() {}\n").await;
    assert_eq!(test.rows(), Vec::<String>::new());
    assert_eq!(test.project_searches(), 1);
}

#[gpui::test]
async fn test_unsaved_edits_show(cx: &mut TestAppContext) {
    let mut test = open_project(json!({ "a.rs": "// TODO: a\n" }), cx).await;
    test.show_panel();
    let editor = test.open_editor(path!("/root/a.rs")).await;

    editor.update_in(test.cx, |editor, window, cx| {
        editor.set_text("// nothing\n// TODO: unsaved\n", window, cx);
    });
    test.settle();

    assert_eq!(test.rows(), ["a.rs", "  2: // TODO: unsaved"]);
}

#[gpui::test]
async fn test_the_limit_is_reported(cx: &mut TestAppContext) {
    let mut test = open_project(
        json!({
            "a.rs": "// TODO: 1\n// TODO: 2\n",
            "b.rs": "// TODO: 3\n// TODO: 4\n",
            "c.rs": "// TODO: 5\n",
        }),
        cx,
    )
    .await;
    test.panel.update(test.cx, |panel, _| panel.item_limit = 3);

    test.show_panel();

    assert_eq!(
        test.rows(),
        [
            "a.rs",
            "  1: // TODO: 1",
            "  2: // TODO: 2",
            "b.rs",
            "  1: // TODO: 3",
        ]
    );
    test.panel.read_with(test.cx, |panel, _| {
        assert!(panel.limit_reached);
        assert!(
            panel
                .notices()
                .iter()
                .any(|notice| notice.contains("stops at 3 items"))
        );
    });
}

#[gpui::test]
async fn test_ignored_and_excluded_files_are_left_out(cx: &mut TestAppContext) {
    let mut test = open_project(
        json!({
            ".git": {},
            ".gitignore": "target\n",
            ".svn": { "entry.rs": "// TODO: excluded\n" },
            "target": { "built.rs": "// TODO: ignored\n" },
            "a.rs": "// TODO: a\n",
        }),
        cx,
    )
    .await;

    test.show_panel();
    assert_eq!(test.rows(), ["a.rs", "  1: // TODO: a"]);

    test.write(path!("/root/target/built.rs"), "// TODO: rebuilt\n")
        .await;
    assert_eq!(test.rows(), ["a.rs", "  1: // TODO: a"]);
}

#[gpui::test]
async fn test_patterns_come_from_the_settings(cx: &mut TestAppContext) {
    let mut test = open_project(
        json!({ "a.rs": "// TODO: a\n// HACK: b\n// hack: c\n" }),
        cx,
    )
    .await;
    test.show_panel();
    assert_eq!(test.rows(), ["a.rs", "  1: // TODO: a"]);

    test.set_patterns(vec![
        TodoPatternContent {
            pattern: "HACK".into(),
            case_sensitive: Some(true),
            ..Default::default()
        },
        TodoPatternContent {
            pattern: "(unclosed".into(),
            ..Default::default()
        },
    ]);

    assert_eq!(test.rows(), ["a.rs", "  2: // HACK: b"]);
    test.panel.read_with(test.cx, |panel, _| {
        assert!(
            panel
                .notices()
                .iter()
                .any(|notice| notice.contains("(unclosed"))
        );
    });
}

#[gpui::test]
async fn test_the_current_file_and_the_filter(cx: &mut TestAppContext) {
    let mut test = open_project(
        json!({
            "a.rs": "// TODO: first\n// TODO: second\n",
            "b.rs": "// TODO: other\n",
        }),
        cx,
    )
    .await;
    test.show_panel();
    test.open_editor(path!("/root/a.rs")).await;

    test.panel
        .update(test.cx, |panel, cx| panel.set_scope(Scope::CurrentFile, cx));
    test.settle();
    assert_eq!(
        test.rows(),
        ["a.rs", "  1: // TODO: first", "  2: // TODO: second"]
    );

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.filter_editor.update(cx, |editor, cx| {
            editor.set_text("SECOND", window, cx);
        });
    });
    test.settle();
    assert_eq!(test.rows(), ["a.rs", "  2: // TODO: second"]);
}

#[gpui::test]
async fn test_opening_a_row(cx: &mut TestAppContext) {
    let mut test = open_project(json!({ "a.rs": "fn main() {\n    // TODO: here\n}\n" }), cx).await;
    test.show_panel();

    // A preview keeps the focus in the panel.
    test.cx.dispatch_action(SelectNext);
    test.cx.dispatch_action(SelectNext);
    test.cx.dispatch_action(PreviewSelectedEntry);
    test.settle();
    test.panel.update_in(test.cx, |panel, window, cx| {
        assert!(panel.focus_handle.contains_focused(window, cx));
    });
    assert_cursor(&mut test, Point::new(1, 7));

    test.cx.dispatch_action(Confirm);
    test.settle();
    test.panel.update_in(test.cx, |panel, window, cx| {
        assert!(!panel.focus_handle.contains_focused(window, cx));
    });
    assert_cursor(&mut test, Point::new(1, 7));
}

fn assert_cursor(test: &mut TestPanel<'_>, expected: Point) {
    let editor = test.workspace.read_with(test.cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .expect("an active editor")
    });
    editor.update(test.cx, |editor, cx| {
        let selection = editor
            .selections
            .newest_adjusted(&editor.display_snapshot(cx));
        assert_eq!(selection.head(), expected);
    });
}

#[gpui::test]
async fn test_toggling_focuses_and_then_hides(cx: &mut TestAppContext) {
    let mut test = open_project(json!({ "a.rs": "" }), cx).await;
    let is_open = |test: &mut TestPanel<'_>| {
        test.workspace.read_with(test.cx, |workspace, cx| {
            workspace.bottom_dock().read(cx).is_open()
        })
    };

    test.cx.dispatch_action(ToggleFocus);
    test.settle();
    assert!(is_open(&mut test));

    test.cx.dispatch_action(ToggleFocus);
    test.settle();
    assert!(!is_open(&mut test));
}

#[gpui::test]
async fn test_scope_of_open_files_and_grouping_by_directory(cx: &mut TestAppContext) {
    let mut test = open_project(
        json!({
            "one": { "a.rs": "// TODO: in a\n" },
            "two": { "b.rs": "// TODO: in b\n" },
        }),
        cx,
    )
    .await;
    test.show_panel();
    test.open_editor(path!("/root/two/b.rs")).await;

    test.panel
        .update(test.cx, |panel, cx| panel.set_scope(Scope::ScopeBased, cx));
    test.settle();
    assert_eq!(test.rows(), ["two/b.rs", "  1: // TODO: in b"]);

    test.panel.update(test.cx, |panel, cx| {
        panel.set_scope(Scope::Project, cx);
        panel.group_by_directory = true;
        panel.show(cx);
    });
    test.settle();
    test.panel.read_with(test.cx, |panel, _| {
        let rows = (0..panel.tree.len())
            .filter_map(|index| panel.tree.row(index))
            .filter_map(|(key, item)| match item {
                None => Some(key.as_ref()?.path.as_unix_str().to_string()),
                Some(item) => {
                    let (file, line) = panel.item(key, item)?;
                    Some(format!("  {}: {}", file?.path.as_unix_str(), line.text))
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(
            rows,
            [
                "one",
                "  one/a.rs: // TODO: in a",
                "two",
                "  two/b.rs: // TODO: in b"
            ]
        );
    });
}

#[gpui::test]
async fn test_a_filter_lists_its_patterns_alone(cx: &mut TestAppContext) {
    let mut test = open_project(json!({ "a.rs": "// TODO: a\n// HACK: b\n" }), cx).await;
    test.show_panel();
    test.set_patterns(vec![
        TodoPatternContent {
            pattern: "TODO".into(),
            ..Default::default()
        },
        TodoPatternContent {
            pattern: "HACK".into(),
            name: Some("Debt".into()),
            color: Some("#ff8800".into()),
            ..Default::default()
        },
    ]);
    assert_eq!(test.rows(), ["a.rs", "  1: // TODO: a", "  2: // HACK: b"]);

    test.panel.update(test.cx, |panel, cx| {
        assert_eq!(panel.patterns.filters(), ["TODO", "Debt"]);
        panel.shown_filter = Some("Debt".into());
        panel.show(cx);
    });
    test.settle();
    assert_eq!(test.rows(), ["a.rs", "  2: // HACK: b"]);
}

#[gpui::test]
async fn test_the_filters_are_written_only_by_ok(cx: &mut TestAppContext) {
    let mut test = open_project(json!({ "a.rs": "// TODO: a\n" }), cx).await;
    test.show_panel();

    let open = |test: &mut TestPanel<'_>| {
        test.cx.dispatch_action(EditFilters);
        test.settle();
        test.workspace.read_with(test.cx, |workspace, cx| {
            workspace
                .active_modal::<FiltersDialog>(cx)
                .expect("the dialog is open")
        })
    };
    let set_pattern = |test: &mut TestPanel<'_>, dialog: &Entity<FiltersDialog>, pattern: &str| {
        dialog.update_in(test.cx, |dialog, window, cx| {
            let field = dialog.rows.first().expect("a pattern").pattern.clone();
            let editor = field.read(cx).editor().clone();
            editor.set_text(pattern, window, cx);
        });
    };

    let dialog = open(&mut test);
    set_pattern(&mut test, &dialog, "NOTE");
    test.cx.dispatch_action(menu::Cancel);
    test.settle();
    let written = test.app_state.fs.load(paths::settings_file()).await;
    assert!(!written.unwrap_or_default().contains("NOTE"));

    let dialog = open(&mut test);
    dialog.update_in(test.cx, |dialog, window, cx| {
        dialog.add_pattern(window, cx);
        let added = dialog.rows.last().expect("a new pattern").pattern.clone();
        assert!(added.focus_handle(cx).is_focused(window));
    });
    set_pattern(&mut test, &dialog, "(unclosed");
    dialog.update(test.cx, |dialog, cx| dialog.save(cx));
    test.settle();
    dialog.read_with(test.cx, |dialog, _| assert!(dialog.error.is_some()));

    set_pattern(&mut test, &dialog, "NOTE");
    dialog.update(test.cx, |dialog, cx| dialog.save(cx));
    test.settle();
    let written = test
        .app_state
        .fs
        .load(paths::settings_file())
        .await
        .expect("the settings are written");
    assert!(written.contains("NOTE"), "{written}");
}
