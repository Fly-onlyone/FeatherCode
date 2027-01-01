//! What a user notices of the Feather additions to the Project tool window, and how they can lose
//! work.

use std::{cell::RefCell, path::Path, rc::Rc, sync::Arc, time::Duration};

use editor::Editor;
use fs::FakeFs;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
use language::{Capability, FakeLspAdapter, rust_lang};
use project::{Project, ProjectEntryId};
use serde_json::json;
use settings::{
    FolderIndicator, KeymapFile, ParseStatus, ProjectPanelTimeSort, Settings as _, SettingsContent,
    SettingsStore, SplicingVec,
};
use util::{path, rel_path::rel_path};
use workspace::{AppState, DraggedSelection, MultiWorkspace, Workspace};

use crate::{
    ContextMenuPlacement, MenuSlot, ProjectPanel, SafeDelete, SelectedEntry, SlotEntry,
    add_menu_provider,
    feather_dialog::TransferDialog,
    feather_nodes::{
        ConsoleFolder, ConsoleFolderProvider, NodeId, NodeKind, cargo_libraries, node_labels,
    },
    feather_speed_search::matched_positions,
    feather_transfer::{CopyFiles, MoveFiles},
    feather_views::ProjectView,
    project_panel_settings::ProjectPanelSettings,
};

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
        workspace::init(app_state, cx);
        for keymap in [
            settings::DEFAULT_KEYMAP_PATH,
            "keymaps/feather/tool_windows.json",
        ] {
            match KeymapFile::load_asset_allow_partial_failure(keymap, cx) {
                Ok(bindings) => cx.bind_keys(bindings),
                Err(error) => panic!("{keymap} does not load: {error:#}"),
            }
        }
    });
    set_setting(cx, |settings| {
        settings
            .project_panel
            .get_or_insert_default()
            .auto_fold_dirs = Some(false);
        settings.project.worktree.file_scan_exclusions = Some(SplicingVec::from(Vec::new()));
    });
}

fn set_setting(cx: &mut TestAppContext, change: impl FnOnce(&mut SettingsContent) + 'static) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, change);
        });
    });
}

struct Panel<'a> {
    fs: Arc<FakeFs>,
    workspace: Entity<Workspace>,
    panel: Entity<ProjectPanel>,
    cx: &'a mut VisualTestContext,
}

async fn open_panel(tree: serde_json::Value, cx: &mut TestAppContext) -> Panel<'_> {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), tree).await;
    open_panel_on(fs, cx).await
}

async fn open_panel_on(fs: Arc<FakeFs>, cx: &mut TestAppContext) -> Panel<'_> {
    let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    cx.simulate_resize(size(px(1000.), px(1600.)));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = ProjectPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        workspace.open_panel::<ProjectPanel>(window, cx);
        panel
    });
    cx.run_until_parked();
    Panel {
        fs,
        workspace,
        panel,
        cx,
    }
}

impl Panel<'_> {
    fn entry(&mut self, path: &str) -> ProjectEntryId {
        let path = rel_path(path);
        self.panel.update_in(self.cx, |panel, _, cx| {
            panel
                .project
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .and_then(|worktree| worktree.read(cx).entry_for_path(path).map(|entry| entry.id))
                .expect("the entry is in the project")
        })
    }

    fn select(&mut self, path: &str) {
        let entry_id = self.entry(path);
        self.panel.update_in(self.cx, |panel, window, cx| {
            let worktree_id = panel
                .project
                .read(cx)
                .worktree_id_for_entry(entry_id, cx)
                .expect("the entry has a worktree");
            panel.marked_entries.clear();
            panel.selection = Some(SelectedEntry {
                worktree_id,
                entry_id,
            });
            window.focus(&panel.focus_handle, cx);
        });
        self.cx.run_until_parked();
    }

    fn expand(&mut self, path: &str) {
        let entry_id = self.entry(path);
        self.panel.update_in(self.cx, |panel, window, cx| {
            panel.toggle_expanded(entry_id, window, cx)
        });
        self.cx.run_until_parked();
    }

    fn selected_path(&mut self) -> Option<String> {
        self.panel.update_in(self.cx, |panel, _, cx| {
            let (_, entry) = panel.selected_entry(cx)?;
            Some(entry.path.as_unix_str().to_string())
        })
    }

    fn rows(&mut self) -> Vec<String> {
        self.panel.update_in(self.cx, |panel, window, cx| {
            let mut rows = Vec::new();
            panel.for_each_visible_entry(0..100, window, cx, &mut |_, details, _, _| {
                rows.push(details.filename)
            });
            rows
        })
    }

    fn is_file(&mut self, path: &str) -> bool {
        let path = Path::new(path!("/root")).join(path);
        self.fs.files().contains(&path)
    }

    fn dialog(&mut self) -> Option<Entity<TransferDialog>> {
        self.workspace.update(self.cx, |workspace, cx| {
            workspace.active_modal::<TransferDialog>(cx)
        })
    }

    fn confirm_dialog(&mut self, name: Option<&str>, directory: &str) {
        let dialog = self.dialog().expect("the dialog is open");
        let directory = Path::new(path!("/root"))
            .join(directory)
            .to_string_lossy()
            .into_owned();
        dialog.update_in(self.cx, |dialog, window, cx| {
            dialog.set_values(name, &directory, window, cx);
            dialog.confirm(window, cx);
        });
        self.cx.run_until_parked();
    }

    /// Lets time pass until a question is asked.
    fn wait_for_question(&mut self) -> (String, String) {
        for _ in 0..300 {
            self.cx.run_until_parked();
            if let Some(question) = self.cx.pending_prompt() {
                return question;
            }
            self.cx.executor().advance_clock(Duration::from_millis(100));
        }
        panic!("no question was asked");
    }
}

#[test]
fn test_the_letters_that_a_speed_search_finds() {
    assert_eq!(matched_positions("ee", "needle.rs"), Some(vec![1, 2]));
    assert_eq!(
        matched_positions("NEED", "needle.rs"),
        Some(vec![0, 1, 2, 3])
    );
    // The first letters of the words.
    assert_eq!(
        matched_positions("pp", "project_panel.rs"),
        Some(vec![0, 8])
    );
    assert_eq!(matched_positions("pp", "ProjectPanel"), Some(vec![0, 7]));
    assert_eq!(
        matched_positions("pro pan", "project_panel.rs"),
        Some(vec![0, 1, 2, 8, 9, 10])
    );
    // Letters from the middle of two words are no match.
    assert_eq!(matched_positions("jp", "project_panel.rs"), None);
    assert_eq!(matched_positions("xyz", "needle.rs"), None);
}

#[gpui::test]
fn test_folders_have_arrows_unless_the_user_chose_otherwise(cx: &mut TestAppContext) {
    init(cx);
    let indicator = |cx: &mut TestAppContext| {
        cx.update(|cx| ProjectPanelSettings::get_global(cx).folder_indicator)
    };
    assert_eq!(indicator(cx), FolderIndicator::Both);

    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            let result = store
                .set_user_settings(r#"{ "project_panel": { "folder_indicator": "icon" } }"#, cx);
            assert!(result.parse_status == ParseStatus::Success, "{result:?}");
        });
    });
    assert_eq!(indicator(cx), FolderIndicator::Icon);
}

#[gpui::test]
async fn test_a_replaced_update_still_marks_its_file(cx: &mut TestAppContext) {
    init(cx);
    let mut panel = open_panel(json!({ "one.txt": "", "two.txt": "" }), cx).await;
    // Asks for `target`, lets `then` run, and replaces the update before it is through.
    let ask = |panel: &mut Panel, target: &str, then: fn(&mut ProjectPanel)| {
        let entry_id = panel.entry(target);
        panel.panel.update_in(panel.cx, |panel, window, cx| {
            let worktree_id = panel
                .project
                .read(cx)
                .worktree_id_for_entry(entry_id, cx)
                .expect("the entry has a worktree");
            panel.update_visible_entries(Some((worktree_id, entry_id)), false, false, window, cx);
            then(panel);
            panel.update_visible_entries(None, false, false, window, cx);
        });
        panel.cx.run_until_parked();
    };

    panel.select("one.txt");
    ask(&mut panel, "two.txt", |_| {});
    assert_eq!(panel.selected_path().as_deref(), Some("two.txt"));

    // What is selected after the request stays.
    panel.select("one.txt");
    ask(&mut panel, "two.txt", |panel| panel.selection = None);
    assert_eq!(panel.selected_path(), None);

    // The row for the name of a new file is gone after the file is made, and is not marked then.
    panel.select("one.txt");
    let entry_id = panel.entry("one.txt");
    panel.panel.update_in(panel.cx, |panel, window, cx| {
        let worktree_id = panel
            .project
            .read(cx)
            .worktree_id_for_entry(entry_id, cx)
            .expect("the entry has a worktree");
        let new_entry = Some((worktree_id, crate::NEW_ENTRY_ID));
        panel.update_visible_entries(new_entry, false, false, window, cx);
    });
    panel.cx.run_until_parked();
    assert_eq!(panel.selected_path().as_deref(), Some("one.txt"));
}

#[gpui::test]
async fn test_typing_in_the_tree_searches_it(cx: &mut TestAppContext) {
    init(cx);
    let mut test = open_panel(
        json!({ "src": { "main.rs": "", "needle.rs": "" }, "nothing.txt": "" }),
        cx,
    )
    .await;
    test.expand("src");
    test.select("nothing.txt");

    test.cx.simulate_input("need");
    assert_eq!(test.selected_path(), Some("src/needle.rs".to_string()));
    assert!(test.cx.debug_bounds("project-panel-speed-search").is_some());

    // Backspace takes a letter away and leaves the file alone.
    test.cx.simulate_keystrokes("backspace");
    assert!(!test.cx.has_pending_prompt());
    assert_eq!(test.selected_path(), Some("src/needle.rs".to_string()));

    test.cx.simulate_keystrokes("escape");
    assert!(test.cx.debug_bounds("project-panel-speed-search").is_none());
    assert_eq!(test.selected_path(), Some("src/needle.rs".to_string()));
    assert!(test.is_file("src/needle.rs"));
}

#[gpui::test]
async fn test_the_menu_of_an_entry(cx: &mut TestAppContext) {
    init(cx);
    let targets = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let targets = targets.clone();
        add_menu_provider(
            MenuSlot::Run,
            move |target, _, _| {
                targets.borrow_mut().push(target.name.clone());
                vec![SlotEntry::new("Run 'main.rs'", |_, _| {})]
            },
            cx,
        );
    });
    let mut test = open_panel(json!({ "src": { "main.rs": "" } }), cx).await;
    test.expand("src");
    let entry_id = test.entry("src/main.rs");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.deploy_context_menu(ContextMenuPlacement::AtEntry, entry_id, window, cx);
    });
    test.cx.run_until_parked();
    assert_eq!(targets.borrow().as_slice(), ["main.rs"]);

    let mut above = px(0.);
    for label in [
        "MENU_ITEM-Cut",
        "MENU_ITEM-Copy",
        "MENU_ITEM-Paste",
        "MENU_ITEM-Undo",
        "MENU_ITEM-Redo",
        "MENU_ITEM-Find Usages",
        "MENU_ITEM-Find in Files…",
        "MENU_ITEM-Replace in Files…",
        "MENU_ITEM-Reformat Code",
        "MENU_ITEM-Optimize Imports",
        "MENU_ITEM-Delete…",
        "MENU_ITEM-Run 'main.rs'",
        "MENU_ITEM-Reload from Disk",
        "MENU_ITEM-Compare With…",
    ] {
        let bounds = test
            .cx
            .debug_bounds(label)
            .unwrap_or_else(|| panic!("{label} is in the menu"));
        assert!(bounds.top() > above, "{label} is out of order");
        above = bounds.top();
    }
    // Renaming is one of the refactorings.
    assert!(test.cx.debug_bounds("MENU_ITEM-Rename").is_none());
    // A file has nothing to expand.
    assert!(test.cx.debug_bounds("MENU_ITEM-Expand All").is_none());

    let folder_id = test.entry("src");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.deploy_context_menu(ContextMenuPlacement::AtEntry, folder_id, window, cx);
    });
    test.cx.run_until_parked();
    assert!(test.cx.debug_bounds("MENU_ITEM-Expand All").is_some());
    assert!(test.cx.debug_bounds("MENU_ITEM-Collapse All").is_some());
}

#[gpui::test]
async fn test_the_view_of_a_project_is_kept(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| cx.set_global(db::AppDatabase::test_new()));
    let test = open_panel(json!({ "src": { "main.rs": "" } }), cx).await;
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.set_view(ProjectView::ProjectFiles, window, cx);
    });
    test.cx.run_until_parked();

    let again = test.workspace.update_in(test.cx, |workspace, window, cx| {
        ProjectPanel::new(workspace, window, cx)
    });
    again.read_with(test.cx, |panel, _| {
        assert_eq!(panel.feather.view, ProjectView::ProjectFiles);
    });
}

#[gpui::test]
async fn test_escape_stops_a_search_for_usages(cx: &mut TestAppContext) {
    init(cx);
    let mut test = open_panel(json!({ "src": { "main.rs": "" } }), cx).await;
    test.expand("src");
    test.select("src/main.rs");
    test.panel.update(test.cx, |panel, _| {
        panel.feather.usage_search = Some(gpui::Task::ready(()));
    });

    test.cx.simulate_keystrokes("escape");

    test.panel.read_with(test.cx, |panel, _| {
        assert!(panel.feather.usage_search.is_none());
    });
}

#[gpui::test]
async fn test_views_of_a_few_files(cx: &mut TestAppContext) {
    init(cx);
    let mut test = open_panel(
        json!({
            ".gitignore": "ignored.txt\n",
            "ignored.txt": "",
            "src": { "a.rs": "", "b.rs": "" },
        }),
        cx,
    )
    .await;
    let all = test.rows();
    test.expand("src");
    test.select("src/a.rs");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.open_internal(false, true, None, window, cx)
    });
    test.cx.run_until_parked();
    test.expand("src");

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.set_view(ProjectView::OpenFiles, window, cx)
    });
    test.cx.run_until_parked();
    assert_eq!(test.rows(), ["root", "src", "a.rs"]);

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.set_view(ProjectView::Project, window, cx)
    });
    test.cx.run_until_parked();
    // The folder that was closed in the Project view is closed again.
    assert_eq!(test.rows(), all);

    // Without a repository no file is changed, and the view says so.
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.set_view(ProjectView::ChangedFiles, window, cx)
    });
    test.cx.run_until_parked();
    let sentence = test.cx.debug_bounds("project-panel-empty-view");
    let window_size = test.cx.update(|window, _| window.viewport_size());
    assert!(
        sentence.is_some_and(|bounds| bounds.bottom() <= window_size.height),
        "{sentence:?}"
    );

    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.set_view(ProjectView::ProjectFiles, window, cx)
    });
    test.cx.run_until_parked();
    assert!(!test.rows().contains(&"ignored.txt".to_string()));
}

#[gpui::test]
async fn test_sorting_by_the_time_of_the_last_change(cx: &mut TestAppContext) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({})).await;
    fs.insert_file(path!("/root/a_old.txt"), Vec::new()).await;
    fs.insert_file(path!("/root/b_new.txt"), Vec::new()).await;
    set_setting(cx, |settings| {
        settings.project_panel.get_or_insert_default().sort_by_time =
            Some(ProjectPanelTimeSort::NewestFirst);
    });
    let mut test = open_panel_on(fs, cx).await;
    assert_eq!(test.rows(), ["root", "b_new.txt", "a_old.txt"]);
}

#[gpui::test]
async fn test_move_never_overwrites(cx: &mut TestAppContext) {
    init(cx);
    let mut test = open_panel(
        json!({ "a.txt": "one", "taken": { "a.txt": "two" }, "free": {} }),
        cx,
    )
    .await;
    test.select("a.txt");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.move_files(&MoveFiles, window, cx)
    });
    test.cx.run_until_parked();

    test.confirm_dialog(None, "taken");
    let error = test
        .dialog()
        .and_then(|dialog| dialog.read_with(test.cx, |dialog, _| dialog.error.clone()))
        .expect("the dialog stays and says why");
    assert!(error.contains("already exists"), "{error}");
    assert!(test.is_file("a.txt"));

    test.confirm_dialog(None, "free");
    assert!(test.dialog().is_none());
    assert!(test.is_file("free/a.txt"));
    assert!(!test.is_file("a.txt"));
}

#[gpui::test]
async fn test_copy_under_a_new_name(cx: &mut TestAppContext) {
    init(cx);
    let mut test = open_panel(json!({ "a.txt": "one", "b.txt": "two" }), cx).await;
    test.select("a.txt");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.copy_files(&CopyFiles, window, cx)
    });
    test.cx.run_until_parked();

    test.confirm_dialog(Some("b.txt"), "");
    assert!(test.dialog().is_some(), "another file has the name");

    test.confirm_dialog(Some("c.txt"), "made/for/it");
    assert!(test.is_file("made/for/it/c.txt"));
    assert!(test.is_file("a.txt"));
}

#[gpui::test]
async fn test_a_drop_asks_before_it_moves(cx: &mut TestAppContext) {
    init(cx);
    set_setting(cx, |settings| {
        settings.project_panel.get_or_insert_default().confirm_move = Some(true);
    });
    let mut test = open_panel(json!({ "a.txt": "one", "dir": {} }), cx).await;
    let file = test.entry("a.txt");
    let directory = test.entry("dir");
    let drag = |test: &mut Panel| {
        test.panel.update_in(test.cx, |panel, window, cx| {
            let worktree_id = panel
                .project
                .read(cx)
                .worktree_id_for_entry(file, cx)
                .expect("the file has a worktree");
            let dragged = SelectedEntry {
                worktree_id,
                entry_id: file,
            };
            let selections = DraggedSelection {
                active_selection: dragged,
                marked_selections: Arc::from([dragged]),
            };
            panel.drag_onto(&selections, directory, false, window, cx);
        });
        test.cx.run_until_parked();
    };

    drag(&mut test);
    assert!(test.dialog().is_some());
    assert!(test.is_file("a.txt"));
    test.cx.dispatch_action(menu::Cancel);
    test.cx.run_until_parked();
    assert!(test.dialog().is_none());
    assert!(test.is_file("a.txt"), "a cancelled drop changes nothing");

    drag(&mut test);
    test.confirm_dialog(None, "dir");
    assert!(test.is_file("dir/a.txt"));
}

#[gpui::test]
async fn test_safe_delete_without_a_language_server(cx: &mut TestAppContext) {
    init(cx);
    let mut test = open_panel(json!({ "notes.txt": "one" }), cx).await;
    test.select("notes.txt");
    let delete = |test: &mut Panel| {
        test.panel.update_in(test.cx, |panel, window, cx| {
            panel.safe_delete(&SafeDelete, window, cx)
        });
        test.wait_for_question()
    };

    let (message, detail) = delete(&mut test);
    assert_eq!(message, "Delete file notes.txt?");
    assert!(detail.contains("could not be searched"), "{detail}");
    assert!(!detail.contains("No usages were found"), "{detail}");
    test.cx.simulate_prompt_answer("Cancel");
    test.cx.run_until_parked();
    assert!(test.is_file("notes.txt"));

    delete(&mut test);
    test.cx.simulate_prompt_answer("Delete Anyway");
    test.cx.run_until_parked();
    assert!(!test.is_file("notes.txt"));
}

#[gpui::test]
async fn test_safe_delete_finds_imports_by_their_text(cx: &mut TestAppContext) {
    init(cx);
    let mut test = open_panel(
        json!({
            "library.ts": "export const used = 1;\n",
            "main.ts": "import { used } from \"./library\";\nconst library = used;\n",
        }),
        cx,
    )
    .await;
    test.select("library.ts");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.safe_delete(&SafeDelete, window, cx)
    });

    let (message, detail) = test.wait_for_question();
    assert_eq!(message, "Usages Detected");
    assert!(detail.contains("main.ts:1"), "{detail}");
    assert!(!detail.contains("main.ts:2"), "{detail}");
    assert!(detail.contains("text search"), "{detail}");
    test.cx.simulate_prompt_answer("Cancel");
    test.cx.run_until_parked();
    assert!(test.is_file("library.ts"));
}

#[gpui::test]
async fn test_safe_delete_shows_the_usages(cx: &mut TestAppContext) {
    init(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "library.rs": "pub fn used() {}\n",
            "main.rs": "fn main() { used(); }\n",
        }),
    )
    .await;
    let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    languages.add(rust_lang());
    let _servers = languages.register_fake_lsp(
        "Rust",
        FakeLspAdapter {
            capabilities: lsp::ServerCapabilities {
                document_symbol_provider: Some(lsp::OneOf::Left(true)),
                references_provider: Some(lsp::OneOf::Left(true)),
                ..lsp::ServerCapabilities::default()
            },
            initializer: Some(Box::new(|server| {
                server.set_request_handler::<lsp::request::DocumentSymbolRequest, _, _>(
                    |_, _| async move {
                        let range =
                            lsp::Range::new(lsp::Position::new(0, 7), lsp::Position::new(0, 11));
                        #[allow(deprecated)]
                        let symbol = lsp::DocumentSymbol {
                            name: "used".to_string(),
                            detail: None,
                            kind: lsp::SymbolKind::FUNCTION,
                            tags: None,
                            deprecated: None,
                            range,
                            selection_range: range,
                            children: None,
                        };
                        Ok(Some(lsp::DocumentSymbolResponse::Nested(vec![symbol])))
                    },
                );
                server.set_request_handler::<lsp::request::References, _, _>(|_, _| async move {
                    Ok(lsp::Uri::from_file_path(path!("/root/main.rs"))
                        .ok()
                        .map(|uri| {
                            vec![lsp::Location {
                                uri,
                                range: lsp::Range::new(
                                    lsp::Position::new(0, 12),
                                    lsp::Position::new(0, 16),
                                ),
                            }]
                        }))
                });
            })),
            ..FakeLspAdapter::default()
        },
    );
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        let panel = ProjectPanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        workspace.open_panel::<ProjectPanel>(window, cx);
        panel
    });
    cx.run_until_parked();
    let mut test = Panel {
        fs,
        workspace,
        panel,
        cx,
    };
    test.select("library.rs");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.safe_delete(&SafeDelete, window, cx)
    });
    let (message, detail) = test.wait_for_question();
    assert_eq!(message, "Usages Detected");
    assert!(detail.contains("main.rs:1"), "{detail}");

    test.cx.simulate_prompt_answer("View Usages");
    test.cx.run_until_parked();
    assert!(test.is_file("library.rs"));
    let shows_usages = test.workspace.update(test.cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .is_some_and(|item| item.act_as::<Editor>(cx).is_some())
    });
    assert!(shows_usages);
}

#[gpui::test]
async fn test_a_git_package_is_found_in_its_checkout(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "Cargo.lock": concat!(
                "[[package]]\nname = \"widgets\"\nversion = \"0.2.0\"\n",
                "source = \"git+https://example.com/Toolkit.git?branch=main#0123456789abcdef\"\n",
            ),
        }),
    )
    .await;
    fs.insert_tree(
        path!("/cargo/git/checkouts"),
        json!({
            "toolkit-1a2b3c/0123456": {
                "Cargo.toml": "[workspace]\nmembers = [\"crates/*\"]\n",
                "crates": { "widgets": {
                    "Cargo.toml": "[package]\nname = \"widgets\"\n",
                    "lib.rs": "",
                } },
            },
            "toolkit-1a2b3c/fedcba9": {},
        }),
    )
    .await;
    let fs: Arc<dyn fs::Fs> = fs;

    let libraries = cargo_libraries(&fs, Path::new(path!("/root")), Path::new(path!("/cargo")))
        .await
        .expect("the libraries");

    let paths: Vec<_> = libraries.into_iter().map(|node| node.kind).collect();
    assert_eq!(
        paths,
        [NodeKind::Package(vec![
            Path::new(path!("/cargo/git/checkouts/toolkit-1a2b3c/0123456"))
                .join("crates")
                .join("widgets")
        ])]
    );
}

#[gpui::test]
async fn test_consoles_are_listed_under_the_scratches(cx: &mut TestAppContext) {
    init(cx);
    set_setting(cx, |settings| {
        settings
            .project_panel
            .get_or_insert_default()
            .scratches_and_consoles = Some(true);
    });
    cx.update(|cx| {
        cx.set_global(ConsoleFolderProvider(|_, _| {
            vec![ConsoleFolder {
                data_source: None,
                path: path!("/consoles").into(),
            }]
        }));
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/root"), json!({ "main.rs": "" }))
        .await;
    fs.insert_tree(
        path!("/consoles"),
        json!({ "console.sql": "select 1", "notes.txt": "" }),
    )
    .await;
    let test = open_panel_on(fs, cx).await;

    test.panel.update(test.cx, |panel, cx| {
        panel.toggle_node(NodeId::Scratches, cx);
    });
    test.cx.run_until_parked();
    test.panel.update(test.cx, |panel, cx| {
        panel.toggle_node(NodeId::Consoles, cx);
    });
    test.cx.run_until_parked();

    let labels = test.panel.update(test.cx, |panel, _| node_labels(panel));
    assert!(
        labels.ends_with(&[
            "  Database Consoles".to_string(),
            "    console.sql".to_string()
        ]),
        "{labels:?}"
    );
}

#[gpui::test]
async fn test_external_libraries_are_read_when_opened(cx: &mut TestAppContext) {
    init(cx);
    set_setting(cx, |settings| {
        settings
            .project_panel
            .get_or_insert_default()
            .external_libraries = Some(true);
    });
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        path!("/root"),
        json!({
            "Cargo.lock": concat!(
                "[[package]]\nname = \"root\"\nversion = \"0.1.0\"\n\n",
                "[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n",
                "source = \"registry+https://github.com/rust-lang/crates.io-index\"\n",
            ),
        }),
    )
    .await;
    fs.insert_tree(
        path!("/cargo"),
        json!({ "registry": { "src": { "index": { "serde-1.0.0": { "lib.rs": "" } } } } }),
    )
    .await;
    let mut test = open_panel_on(fs, cx).await;
    test.panel.update_in(test.cx, |panel, _, _| {
        panel.feather.extra.cargo_home = Some(path!("/cargo").into());
    });
    assert_eq!(
        test.panel
            .update_in(test.cx, |panel, _, _| node_labels(panel)),
        ["External Libraries"]
    );

    // Down from the last file goes on to the node.
    test.select("Cargo.lock");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.select_next(&menu::SelectNext, window, cx);
        assert_eq!(panel.selected_node(), Some(&NodeId::Libraries));
        panel.toggle_node(NodeId::Libraries, cx);
    });
    test.cx.run_until_parked();
    test.panel.update_in(test.cx, |panel, _, cx| {
        panel.toggle_node(NodeId::Package("cargo:serde:1.0.0".to_string()), cx);
    });
    test.cx.run_until_parked();
    assert_eq!(
        test.panel
            .update_in(test.cx, |panel, _, _| node_labels(panel)),
        ["External Libraries", "  serde 1.0.0", "    lib.rs"]
    );

    let file = Path::new(path!("/cargo/registry/src/index/serde-1.0.0")).join("lib.rs");
    test.panel.update_in(test.cx, |panel, window, cx| {
        panel.select_node(NodeId::Path(file), cx);
        assert!(panel.open_selected_node(window, cx));
    });
    test.cx.run_until_parked();
    let is_read_only = test.workspace.update(test.cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| item.act_as::<Editor>(cx))
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
            .is_some_and(|buffer| buffer.read(cx).capability() == Capability::ReadOnly)
    });
    assert!(is_read_only);
}
