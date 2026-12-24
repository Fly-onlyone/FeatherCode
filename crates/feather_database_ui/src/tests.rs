//! The windows against files of SQLite, which need no server. SQLite works on a thread of its own,
//! so these tests wait for it in real time.

use crate::{
    DataEditor, DatabasePanel, Execute, ResultsPanel,
    console::{self, Console, console_of},
    console_dialogs::{HistoryDialog, ParameterDialog},
    console_toolbar::ConsoleToolbar,
    copy_dialog::CopyDialog,
    data_source_dialog::{DataSourceDialog, TextField},
    database_panel::{Group, NodeKey},
    diagram_view::{DiagramView, offset_in_view},
    password_prompt::PasswordPrompt,
    result_grid::CellStyle,
    result_view::{Cell, ResultView},
    store::{DatabaseStore, NOT_TRUSTED, SourceId, TreeView},
    value_dialog::ValueDialog,
};
use collections::HashMap;
use credentials_provider::test_support::FakeCredentialsProvider;
use editor::{Editor, MultiBufferOffset, RunMarkState};
use feather_database::{
    CellValue, CsvOptions, Editability, Engine, ExportFormat, NewValue, Password, TransactionMode,
    TransactionState,
};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use project::{Project, trusted_worktrees};
use serde_json::json;
use settings::{KeymapFile, SettingsStore};
use std::{sync::Arc, time::Duration};
use workspace::{AppState, CloseActiveItem, CloseIntent, MultiWorkspace, Workspace};

const SHOP: &str = "
    CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT, note TEXT DEFAULT 'new');
    INSERT INTO customers VALUES (1, 'Anna', NULL), (2, 'Bob', ''), (3, 'Cleo', 'vip');
    CREATE TABLE log (message TEXT);
    INSERT INTO log VALUES ('first'), ('second');
    CREATE VIEW names AS SELECT name FROM customers;
";

/// As a JetBrains IDE writes it, with things that Feather does not know.
const DATA_SOURCES: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<project version="4">
  <component name="DataSourceManagerImpl" format="xml" multifile-model="true">
    <data-source source="LOCAL" name="shop" uuid="shop-id">
      <driver-ref>sqlite.xerial</driver-ref>
      <synchronize>true</synchronize>
      <!-- keep me -->
      <jdbc-driver>org.sqlite.JDBC</jdbc-driver>
      <jdbc-url>jdbc:sqlite:$PROJECT_DIR$/shop.db</jdbc-url>
      <working-dir>$ProjectFileDir$</working-dir>
      <unknown><inner a='1'/></unknown>
    </data-source>
    <data-source source="LOCAL" name="big" uuid="oracle-id">
      <driver-ref>oracle.19</driver-ref>
      <jdbc-url>jdbc:oracle:thin:@db.example.com:1521:XE</jdbc-url>
    </data-source>
  </component>
</project>
"#;

struct Fixture {
    directory: tempfile::TempDir,
    workspace: Entity<Workspace>,
    store: Entity<DatabaseStore>,
    panel: Entity<DatabasePanel>,
    results: Entity<ResultsPanel>,
    credentials: Arc<FakeCredentialsProvider>,
}

async fn open(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().unwrap();
    let database = rusqlite::Connection::open(directory.path().join("shop.db")).unwrap();
    database.execute_batch(SHOP).unwrap();
    std::fs::create_dir(directory.path().join(".idea")).unwrap();
    std::fs::write(directory.path().join(".idea/dataSources.xml"), DATA_SOURCES).unwrap();

    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        gpui_tokio::init(cx);
        editor::init(cx);
        crate::init(cx);
        for keymap in [
            settings::DEFAULT_KEYMAP_PATH,
            "keymaps/feather/database.json",
            "keymaps/feather/jetbrains.json",
        ] {
            cx.bind_keys(KeymapFile::load_asset_allow_partial_failure(keymap, cx).unwrap());
        }
        app_state
    });
    let fs = app_state.fs.as_fake();
    // The data sources are read from the disk, and the text of the editors from here.
    fs.insert_tree(
        directory.path(),
        json!({ ".idea": {}, "work.sql": "", "notes.txt": "" }),
    )
    .await;
    let project = Project::test(fs.clone(), [directory.path()], cx).await;
    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace =
        multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
    let store = cx.update(|_, cx| DatabaseStore::of_project(&project, cx));
    let credentials = Arc::new(FakeCredentialsProvider::default());
    store.update(cx, |store, _| store.set_credentials(credentials.clone()));
    let (panel, results) = workspace.update_in(cx, |workspace, window, cx| {
        let panel = DatabasePanel::new(workspace, window, cx);
        workspace.add_panel(panel.clone(), window, cx);
        let results = ResultsPanel::new(workspace, cx);
        workspace.add_panel(results.clone(), window, cx);
        let pane = workspace.active_pane().clone();
        let toolbar = pane.read(cx).toolbar().clone();
        let bar = cx.new(|_| ConsoleToolbar::new());
        toolbar.update(cx, |toolbar, cx| toolbar.add_item(bar, window, cx));
        (panel, results)
    });
    let fixture = Fixture {
        directory,
        workspace,
        store,
        panel,
        results,
        credentials,
    };
    wait_until(cx, "the data sources are read", |cx| {
        fixture
            .store
            .read_with(cx, |store, _| store.sources().count() == 2)
    });
    (fixture, cx)
}

fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    mut condition: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..3_000 {
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let prompt = cx.pending_prompt();
    panic!("this never happened: {what}; the open question is {prompt:?}");
}

impl Fixture {
    fn source(&self, id: &'static str, cx: &mut VisualTestContext) -> SourceId {
        self.store.read_with(cx, |store, _| {
            store
                .sources()
                .find(|source| source.data.id == id)
                .map(|source| source.id.clone())
                .expect("the data source is listed")
        })
    }

    fn shop(&self, cx: &mut VisualTestContext) -> SourceId {
        self.source("shop-id", cx)
    }

    /// The database behind the back of Feather.
    fn database(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.directory.path().join("shop.db")).unwrap()
    }

    fn count(&self, table: &str) -> i64 {
        self.database()
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn name_of(&self, id: i64) -> Option<String> {
        self.database()
            .query_row("SELECT name FROM customers WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .unwrap()
    }

    fn labels(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.panel.read_with(cx, |panel, _| panel.labels())
    }

    fn open_shop(&self, cx: &mut VisualTestContext) {
        let shop = self.shop(cx);
        self.panel.update_in(cx, |panel, window, cx| {
            panel.toggle(NodeKey::Source(shop), window, cx)
        });
        wait_until(cx, "the tables are listed", |cx| {
            self.labels(cx)
                .iter()
                .any(|label| label.trim() == "customers")
        });
    }

    fn open_table(&self, name: &str, cx: &mut VisualTestContext) -> Entity<ResultView> {
        let shop = self.shop(cx);
        self.panel.update_in(cx, |panel, window, cx| {
            panel.select(
                NodeKey::Table(shop, "main".to_string(), name.to_string()),
                cx,
            );
            panel.open_table(&crate::OpenTable, window, cx);
        });
        wait_until(cx, "the table is open", |cx| {
            self.active_tab(cx)
                .is_some_and(|view| view.read_with(cx, |view, _| view.title() == name))
        });
        let view = self.active_tab(cx).expect("the table is a tab");
        self.wait_for_rows(&view, cx);
        view
    }

    /// The result of the active tab of the editor area.
    fn active_tab(&self, cx: &mut VisualTestContext) -> Option<Entity<ResultView>> {
        self.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item(cx)?
                .downcast::<DataEditor>()
                .map(|tab| tab.read(cx).view().clone())
        })
    }

    fn tabs(&self, cx: &mut VisualTestContext) -> usize {
        self.workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<DataEditor>(cx).count()
        })
    }

    /// Selects a row of the tree and gives the tree the keyboard.
    fn select_in_tree(&self, key: NodeKey, cx: &mut VisualTestContext) {
        self.panel.update(cx, |panel, cx| panel.select(key, cx));
        let focus_handle = self.panel.read_with(cx, |panel, cx| panel.focus_handle(cx));
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_panel::<DatabasePanel>(window, cx);
            window.focus(&focus_handle, cx);
        });
        cx.run_until_parked();
    }

    fn active_result(&self, cx: &mut VisualTestContext) -> Entity<ResultView> {
        self.results
            .read_with(cx, |results, _| results.active_result().cloned())
            .expect("a result is shown")
    }

    fn wait_for_rows(&self, view: &Entity<ResultView>, cx: &mut VisualTestContext) {
        wait_until(cx, "the rows are there", |cx| {
            view.read_with(cx, |view, _| {
                !view.is_loading() && (view.editability().is_some() || view.error().is_some())
            })
        });
    }

    fn is_bar_shown(&self, cx: &mut VisualTestContext) -> bool {
        self.workspace.read_with(cx, |workspace, cx| {
            let toolbar = workspace.active_pane().read(cx).toolbar().read(cx);
            toolbar
                .item_of_type::<ConsoleToolbar>()
                .is_some_and(|bar| bar.read(cx).is_shown())
        })
    }

    /// Opens `work.sql` with this text, bound to the shop.
    async fn open_console(
        &self,
        text: &str,
        cx: &mut VisualTestContext,
    ) -> (Entity<Editor>, Entity<Console>) {
        let path = self.directory.path().join("work.sql");
        let shop = self.shop(cx);
        self.store
            .update(cx, |store, cx| store.bind(&path, &shop, None, cx));
        let item = self
            .workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(path, Default::default(), window, cx)
            })
            .await
            .unwrap();
        let editor = item.downcast::<Editor>().unwrap();
        editor.update_in(cx, |editor, window, cx| {
            editor.set_text(text, window, cx);
            window.focus(&editor.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        let console = editor
            .read_with(cx, |editor, _| console_of(editor))
            .expect("the file is a console");
        assert!(console.read_with(cx, |console, _| console.session().is_some()));
        (editor, console)
    }

    /// Puts the cursor at the start of `before` and runs the statement there.
    fn run_at(&self, editor: &Entity<Editor>, before: &str, cx: &mut VisualTestContext) {
        editor.update_in(cx, |editor, window, cx| {
            let offset = editor.text(cx).find(before).unwrap();
            let offset = MultiBufferOffset(offset);
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([offset..offset])
            });
            window.focus(&editor.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        cx.dispatch_action(Execute);
        cx.run_until_parked();
    }

    fn output(&self, cx: &mut VisualTestContext) -> String {
        self.results
            .read_with(cx, |results, _| results.output_text())
    }

    fn wait_for_output(&self, text: &str, cx: &mut VisualTestContext) {
        wait_until(cx, text, |cx| self.output(cx).contains(text));
    }

    fn transaction(
        &self,
        console: &Entity<Console>,
        cx: &mut VisualTestContext,
    ) -> TransactionState {
        console.read_with(cx, |console, cx| {
            console.session().unwrap().read(cx).transaction()
        })
    }

    /// Changes a row by hand and leaves the transaction open.
    async fn open_transaction(&self, cx: &mut VisualTestContext) -> Entity<Console> {
        let (editor, console) = self
            .open_console("UPDATE customers SET name = 'Zoe' WHERE id = 1", cx)
            .await;
        console.update_in(cx, |console, window, cx| {
            console.set_mode(TransactionMode::Manual, window, cx)
        });
        self.run_at(&editor, "UPDATE", cx);
        wait_until(cx, "a transaction is open", |cx| {
            self.transaction(&console, cx) == TransactionState::Open
        });
        assert_eq!(self.name_of(1).as_deref(), Some("Anna"));
        console
    }

    fn has_console(&self, cx: &mut VisualTestContext) -> bool {
        self.store
            .read_with(cx, |store, _| store.consoles().count() > 0)
    }

    fn close_tab(&self, cx: &mut VisualTestContext) {
        self.workspace.update_in(cx, |workspace, window, cx| {
            workspace.active_pane().update(cx, |pane, cx| {
                pane.close_active_item(
                    &CloseActiveItem {
                        save_intent: Some(workspace::SaveIntent::Skip),
                        close_pinned: false,
                    },
                    window,
                    cx,
                )
                .detach();
            })
        });
        cx.run_until_parked();
    }

    fn open_dialog(
        &self,
        source: Option<SourceId>,
        cx: &mut VisualTestContext,
    ) -> Entity<DataSourceDialog> {
        self.workspace.update_in(cx, |workspace, window, cx| {
            DataSourceDialog::open(workspace, &self.store, source, None, window, cx)
        });
        cx.run_until_parked();
        self.workspace
            .read_with(cx, |workspace, cx| {
                workspace.active_modal::<DataSourceDialog>(cx)
            })
            .expect("the dialog is open")
    }

    fn save_dialog(&self, dialog: &Entity<DataSourceDialog>, cx: &mut VisualTestContext) {
        dialog.update_in(cx, |dialog, window, cx| {
            dialog.save(&menu::SecondaryConfirm, window, cx)
        });
    }

    fn wait_for_closed_dialog(&self, cx: &mut VisualTestContext) {
        wait_until(cx, "the dialog is closed", |cx| {
            self.workspace.read_with(cx, |workspace, cx| {
                workspace.active_modal::<DataSourceDialog>(cx).is_none()
            })
        });
    }

    fn text_of_all_files(&self) -> String {
        let mut text = String::new();
        for name in ["dataSources.xml", "dataSources.local.xml", "sshConfigs.xml"] {
            let path = self.directory.path().join(".idea").join(name);
            text.push_str(&std::fs::read_to_string(path).unwrap_or_default());
        }
        text
    }
}

fn texts(view: &Entity<ResultView>, column: usize, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.rows()
            .iter()
            .map(|row| match row.get(column) {
                Some(CellValue::Null) | None => "NULL".to_string(),
                Some(value) => value.display().unwrap_or_default().into_owned(),
            })
            .collect()
    })
}

#[gpui::test]
async fn test_the_tree_loads_and_refreshes(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let labels = fixture.labels(cx);
    assert_eq!(labels.len(), 2, "nothing connects by itself: {labels:?}");
    assert_eq!(labels[0], "shop (SQLite)");
    assert!(labels[1].starts_with("big ("), "{labels:?}");
    assert!(!fixture.store.read_with(cx, |store, _| {
        store.sources().any(|source| source.is_connected())
    }));

    fixture.open_shop(cx);
    let shop = fixture.shop(cx);
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.toggle(
            NodeKey::Group(shop.clone(), "main".to_string(), Group::Views),
            window,
            cx,
        );
        panel.toggle(
            NodeKey::Table(shop.clone(), "main".to_string(), "customers".to_string()),
            window,
            cx,
        );
    });
    wait_until(cx, "the columns are listed", |cx| {
        fixture
            .labels(cx)
            .iter()
            .any(|label| label.trim_start().starts_with("id (key, "))
    });
    let labels = fixture.labels(cx);
    assert!(labels.iter().any(|label| label.trim() == "names"));

    fixture
        .database()
        .execute_batch("CREATE TABLE orders (id INTEGER PRIMARY KEY)")
        .unwrap();
    fixture
        .panel
        .update(cx, |panel, cx| panel.select(NodeKey::Source(shop), cx));
    let focus_handle = fixture
        .panel
        .read_with(cx, |panel, cx| panel.focus_handle(cx));
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_panel::<DatabasePanel>(window, cx);
        window.focus(&focus_handle, cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-f5");
    wait_until(cx, "the new table is listed", |cx| {
        fixture
            .labels(cx)
            .iter()
            .any(|label| label.trim() == "orders")
    });
}

#[gpui::test]
async fn test_the_speed_search_ends_with_the_focus_and_with_enter(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    // A window that is not active reports no change of the focus.
    cx.update(|window, _| window.activate_window());
    // The focus needs somewhere to go to.
    let notes = fixture.directory.path().join("notes.txt");
    fixture
        .workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(notes, Default::default(), window, cx)
        })
        .await
        .expect("the file opens");
    let search = |cx: &mut VisualTestContext| {
        fixture
            .panel
            .read_with(cx, |panel, _| panel.speed_search().map(str::to_string))
    };
    let type_in_panel = |cx: &mut VisualTestContext| {
        // Only a shown panel is drawn, and only what is drawn is told that it lost the focus.
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.focus_panel::<DatabasePanel>(window, cx);
        });
        cx.run_until_parked();
        fixture
            .panel
            .update(cx, |panel, cx| panel.search_for("shop", cx));
    };

    type_in_panel(cx);
    assert_eq!(search(cx).as_deref(), Some("shop"));
    fixture.workspace.update_in(cx, |workspace, window, cx| {
        workspace.focus_center_pane(window, cx);
    });
    cx.run_until_parked();
    assert_eq!(search(cx), None);

    type_in_panel(cx);
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert_eq!(search(cx), None);
}

#[gpui::test]
async fn test_escape_in_a_table_stays_in_the_table(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let notes = fixture.directory.path().join("notes.txt");
    fixture
        .workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(notes, Default::default(), window, cx)
        })
        .await
        .expect("the file opens");
    let view = fixture.open_table("customers", cx);
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();

    cx.dispatch_action(editor::actions::ToggleFocus);
    cx.run_until_parked();

    let is_table = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace.active_item_as::<DataEditor>(cx).is_some()
    });
    assert!(is_table);
}

#[gpui::test]
async fn test_a_project_without_trust_connects_to_nothing(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    cx.update(|_, cx| trusted_worktrees::init(HashMap::default(), cx));
    let shop = fixture.shop(cx);
    fixture.panel.update_in(cx, |panel, window, cx| {
        panel.toggle(NodeKey::Source(shop), window, cx)
    });
    wait_until(cx, "the window says why", |cx| {
        fixture
            .labels(cx)
            .iter()
            .any(|label| label.contains(NOT_TRUSTED))
    });

    let (editor, console) = fixture.open_console("SELECT 1", cx).await;
    fixture.run_at(&editor, "SELECT", cx);
    fixture.wait_for_output(NOT_TRUSTED, cx);
    assert!(!console.read_with(cx, |console, cx| {
        console.session().unwrap().read(cx).is_connected()
    }));
    assert!(!fixture.store.read_with(cx, |store, _| {
        store.sources().any(|source| source.is_connected())
    }));
}

#[gpui::test]
async fn test_a_console_of_the_project_has_its_bar_and_its_data_source(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let queries = fixture.directory.path().join(".idea").join("queries");
    let fs = fixture
        .workspace
        .read_with(cx, |workspace, _| workspace.app_state().fs.as_fake());
    fs.insert_tree(&queries, json!({ "shop.sql": "SELECT 1;" }))
        .await;
    assert!(!fixture.is_bar_shown(cx));

    let shop = fixture.shop(cx);
    cx.update(|window, cx| {
        console::open_console(&fixture.store, shop.clone(), None, false, window, cx)
    })
    .await
    .unwrap();
    assert!(fixture.is_bar_shown(cx));

    cx.run_until_parked();
    let editor = fixture.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| item.act_as::<Editor>(cx))
            .expect("the console is open")
    });
    let console = editor
        .read_with(cx, |editor, _| console_of(editor))
        .expect("the file is a console");
    let source = console.read_with(cx, |console, cx| {
        console
            .session()
            .map(|session| session.read(cx).source.clone())
    });
    assert_eq!(source, Some(shop));
}

#[gpui::test]
async fn test_a_console_runs_the_statement_at_the_cursor(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let long = "x".repeat(5_000);
    let text = format!(
        "SELECT 1;\n\nSELECT id, name, note, '{long}' AS long FROM customers ORDER BY id;\n\nSELECT 3;"
    );
    let (editor, _console) = fixture.open_console(&text, cx).await;
    editor.update_in(cx, |editor, window, cx| {
        let offset = MultiBufferOffset(text.find("name, note").unwrap());
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([offset..offset])
        });
    });
    cx.run_until_parked();
    // The chord of the keymap, which splits a line in other files.
    cx.simulate_keystrokes("ctrl-enter");
    assert_eq!(
        editor.read_with(cx, |editor, cx| editor.text(cx)),
        text,
        "the text stays"
    );
    wait_until(cx, "a result is shown", |cx| {
        fixture
            .results
            .read_with(cx, |results, _| results.active_result().is_some())
    });
    let view = fixture.active_result(cx);
    fixture.wait_for_rows(&view, cx);
    assert_eq!(
        fixture
            .results
            .read_with(cx, |results, _| results.results().len()),
        1
    );
    assert_eq!(texts(&view, 1, cx), ["Anna", "Bob", "Cleo"]);

    let (null, empty, long) = view.read_with(cx, |view, _| {
        (
            view.text_of(0, 2).unwrap(),
            view.text_of(1, 2).unwrap(),
            view.text_of(0, 3).unwrap(),
        )
    });
    assert_eq!(null.style, CellStyle::Null);
    assert_eq!((empty.style, empty.text.as_ref()), (CellStyle::Plain, ""));
    assert!(long.text.ends_with('…') && long.text.len() < 400);
    assert!(fixture.output(cx).contains("3 rows"));
}

#[gpui::test]
async fn test_an_error_leads_back_to_the_console(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, _console) = fixture
        .open_console("SELECT 1;\nSELECT * FROM nowhere;", cx)
        .await;
    fixture.run_at(&editor, "SELECT * FROM", cx);
    fixture.wait_for_output("nowhere", cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(0)])
        });
    });
    wait_until(cx, "the run is over", |cx| {
        !fixture.output(cx).is_empty()
            && fixture.store.read_with(cx, |store, cx| {
                store
                    .sessions()
                    .iter()
                    .all(|session| !session.read(cx).is_busy())
            })
    });
    fixture.results.update_in(cx, |results, window, cx| {
        results.go_to_last_error(window, cx)
    });
    cx.run_until_parked();
    let offset = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor
            .selections
            .newest::<MultiBufferOffset>(&snapshot)
            .head()
            .0
    });
    assert!(offset >= "SELECT 1;\n".len(), "the cursor is at {offset}");
}

#[gpui::test]
async fn test_a_running_statement_can_be_cancelled(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, console) = fixture
        .open_console(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT count(*) FROM n",
            cx,
        )
        .await;
    fixture.run_at(&editor, "WITH", cx);
    let session = console.read_with(cx, |console, _| console.session().unwrap().clone());
    wait_until(cx, "the statement runs", |cx| {
        fixture.output(cx).contains("WITH RECURSIVE")
    });
    assert!(session.read_with(cx, |session, _| session.is_busy()));
    session.update(cx, |session, _| session.cancel());
    wait_until(cx, "the statement has stopped", |cx| {
        !session.read_with(cx, |session, _| session.is_busy())
    });
    assert!(
        fixture.output(cx).contains("canceled"),
        "{}",
        fixture.output(cx)
    );

    // The connection still works.
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("SELECT 42", window, cx)
    });
    fixture.run_at(&editor, "SELECT", cx);
    wait_until(cx, "the next result is shown", |cx| {
        fixture
            .results
            .read_with(cx, |results, _| results.active_result().is_some())
    });
}

#[gpui::test]
async fn test_a_dangerous_statement_asks_first(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, console) = fixture.open_console("DELETE FROM customers", cx).await;
    for answer in ["Cancel", "Run"] {
        fixture.run_at(&editor, "DELETE", cx);
        wait_until(cx, "the question is asked", |cx| cx.has_pending_prompt());
        let (_, detail) = cx.pending_prompt().unwrap();
        assert!(detail.contains("DELETE FROM customers"), "{detail}");
        assert_eq!(fixture.count("customers"), 3);
        cx.simulate_prompt_answer(answer);
        wait_until(cx, "the answer is taken", |cx| {
            !console.read_with(cx, |console, cx| {
                console.session().unwrap().read(cx).is_busy()
            })
        });
    }
    assert_eq!(fixture.count("customers"), 0);
    assert!(fixture.output(cx).contains("3 rows affected"));
}

#[gpui::test]
async fn test_changes_are_written_only_on_submit(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let view = fixture.open_table("customers", cx);
    view.update_in(cx, |view, window, cx| {
        view.set_value(
            Cell { row: 0, column: 1 },
            NewValue::Text("Ann".to_string()),
            cx,
        );
        view.set_value(Cell { row: 2, column: 2 }, NewValue::Null, cx);
        view.select(Cell { row: 1, column: 0 }, false, cx);
        view.delete_rows(&crate::DeleteRows, window, cx);
        view.add_row(&crate::AddRow, window, cx);
        view.set_value(
            Cell { row: 3, column: 1 },
            NewValue::Text("Dora".to_string()),
            cx,
        );
    });
    assert!(view.read_with(cx, |view, _| view.has_changes()));
    assert_eq!(fixture.name_of(1).as_deref(), Some("Anna"));
    assert_eq!(fixture.count("customers"), 3);

    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::PreviewChanges);
    cx.run_until_parked();
    let preview = fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<ValueDialog>(cx)
        })
        .expect("the SQL is shown");
    let sql = preview.read_with(cx, |preview, cx| preview.text(cx));
    for part in ["UPDATE", "'Ann'", "DELETE FROM", "INSERT INTO", "'Dora'"] {
        assert!(sql.contains(part), "{part} in {sql}");
    }
    fixture
        .workspace
        .update_in(cx, |workspace, window, cx| workspace.hide_modal(window, cx));
    cx.run_until_parked();
    assert_eq!(fixture.count("customers"), 3);

    view.update_in(cx, |view, window, cx| {
        view.submit(&crate::SubmitChanges, window, cx)
    });
    wait_until(cx, "the changes are written", |cx| {
        view.read_with(cx, |view, _| !view.is_loading())
    });
    assert_eq!(
        view.read_with(cx, |view, _| view.error().map(str::to_string)),
        None
    );
    assert!(!view.read_with(cx, |view, _| view.has_changes()));
    // The default value of the new row was read back.
    assert_eq!(texts(&view, 1, cx), ["Ann", "Cleo", "Dora"]);
    assert_eq!(texts(&view, 2, cx), ["NULL", "NULL", "new"]);
    assert_eq!(fixture.name_of(1).as_deref(), Some("Ann"));
    assert_eq!(fixture.count("customers"), 3);
    assert_eq!(fixture.count("customers WHERE id = 2"), 0);
}

#[gpui::test]
async fn test_conflicts_and_revert(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let view = fixture.open_table("customers", cx);
    let change = |view: &Entity<ResultView>, name: &str, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.set_value(
                Cell { row: 0, column: 1 },
                NewValue::Text(name.to_string()),
                cx,
            )
        });
    };
    let submit = |view: &Entity<ResultView>, cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.submit(&crate::SubmitChanges, window, cx)
        });
        wait_until(cx, "the submission is over", |cx| {
            view.read_with(cx, |view, _| !view.is_loading())
        });
    };

    change(&view, "mine", cx);
    view.update_in(cx, |view, window, cx| {
        view.revert(&crate::RevertChanges, window, cx)
    });
    assert!(!view.read_with(cx, |view, _| view.has_changes()));

    change(&view, "mine", cx);
    fixture
        .database()
        .execute_batch("UPDATE customers SET name = 'theirs' WHERE id = 1")
        .unwrap();
    submit(&view, cx);
    let error = view.read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(
        error.is_some_and(|error| error.contains("changed by somebody else")),
        "a conflict is reported"
    );
    assert_eq!(fixture.name_of(1).as_deref(), Some("theirs"));
    assert!(view.read_with(cx, |view, _| view.has_changes()));

    view.update(cx, |view, cx| view.resolve_conflicts(false, cx));
    assert_eq!(texts(&view, 1, cx)[0], "theirs");
    assert!(!view.read_with(cx, |view, _| view.has_changes()));

    change(&view, "mine", cx);
    submit(&view, cx);
    assert_eq!(fixture.name_of(1).as_deref(), Some("mine"));
}

#[gpui::test]
async fn test_a_table_without_a_key_and_a_result_that_cannot_be_edited(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let view = fixture.open_table("log", cx);
    assert!(view.read_with(cx, |view, _| matches!(
        view.editability(),
        Some(Editability::Editable(_))
    )));
    view.update_in(cx, |view, window, cx| {
        view.set_value(
            Cell { row: 0, column: 1 },
            NewValue::Text("changed".to_string()),
            cx,
        );
        view.submit(&crate::SubmitChanges, window, cx)
    });
    wait_until(cx, "the change is written", |cx| {
        view.read_with(cx, |view, _| !view.is_loading())
    });
    assert_eq!(fixture.count("log WHERE message = 'changed'"), 1);

    let (editor, _console) = fixture
        .open_console("SELECT count(*) FROM customers", cx)
        .await;
    fixture.run_at(&editor, "SELECT", cx);
    wait_until(cx, "the result is shown", |cx| {
        fixture
            .results
            .read_with(cx, |results, _| results.active_result().is_some())
    });
    let counted = fixture.active_result(cx);
    fixture.wait_for_rows(&counted, cx);
    let reason = counted.read_with(cx, |view, _| match view.editability() {
        Some(Editability::ReadOnly(reason)) => reason.clone(),
        other => panic!("this is not a table: {other:?}"),
    });
    assert!(reason.ends_with('.'), "a sentence: {reason}");
}

#[gpui::test]
async fn test_sorting_filtering_and_pages(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.database.get_or_insert_default().row_limit = Some(2);
            });
        });
    });
    let view = fixture.open_table("customers", cx);
    assert_eq!(texts(&view, 1, cx), ["Anna", "Bob"]);
    view.update_in(cx, |view, window, cx| view.page(true, window, cx));
    fixture.wait_for_rows(&view, cx);
    assert_eq!(texts(&view, 1, cx), ["Cleo"]);
    view.update_in(cx, |view, window, cx| view.page(false, window, cx));
    fixture.wait_for_rows(&view, cx);
    assert_eq!(texts(&view, 1, cx), ["Anna", "Bob"]);

    view.update_in(cx, |view, window, cx| view.count(false, window, cx));
    wait_until(cx, "the rows are counted", |cx| {
        view.read_with(cx, |view, _| view.total() == Some(3))
    });

    for _ in 0..2 {
        view.update_in(cx, |view, window, cx| view.sort(1, false, window, cx));
        fixture.wait_for_rows(&view, cx);
    }
    assert_eq!(texts(&view, 1, cx), ["Cleo", "Bob"]);
    assert_eq!(
        view.read_with(cx, |view, cx| view.order_field(cx)),
        "name DESC"
    );
    // With Alt, another column sorts after the first one.
    view.update_in(cx, |view, window, cx| view.sort(0, true, window, cx));
    fixture.wait_for_rows(&view, cx);
    assert_eq!(
        view.read_with(cx, |view, cx| view.order_field(cx)),
        "name DESC, id"
    );

    view.update_in(cx, |view, window, cx| {
        view.set_filter("name <> 'Bob' -- not him", window, cx)
    });
    fixture.wait_for_rows(&view, cx);
    assert_eq!(texts(&view, 1, cx), ["Cleo", "Anna"]);

    // A filter that is wrong leaves the rows on the screen.
    for filter in ["nonsense = 1", "1 = 1); DELETE FROM customers WHERE (1 = 1"] {
        view.update_in(cx, |view, window, cx| view.set_filter(filter, window, cx));
        wait_until(cx, "the error is shown", |cx| {
            view.read_with(cx, |view, _| !view.is_loading() && view.error().is_some())
        });
        assert_eq!(texts(&view, 1, cx), ["Cleo", "Anna"]);
    }
    assert_eq!(fixture.count("customers"), 3);
}

#[gpui::test]
async fn test_pasted_and_cloned_rows_are_written_only_on_submit(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let view = fixture.open_table("customers", cx);
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx);
        view.select(Cell { row: 2, column: 1 }, false, cx);
    });
    cx.run_until_parked();
    // Two rows of two columns, so one row of them is new.
    cx.write_to_clipboard(gpui::ClipboardItem::new_string(
        "Dora\tone\nEmil\ttwo\n".to_string(),
    ));
    cx.dispatch_action(crate::PasteCells);
    cx.run_until_parked();
    let shown = |cx: &mut VisualTestContext, row: usize| {
        view.read_with(cx, |view, _| view.text_of(row, 1).map(|cell| cell.text))
    };
    assert_eq!(shown(cx, 2).as_deref(), Some("Dora"));
    assert_eq!(shown(cx, 3).as_deref(), Some("Emil"));
    assert_eq!(fixture.name_of(3).as_deref(), Some("Cleo"), "nothing yet");

    cx.dispatch_action(crate::UndoChange);
    cx.run_until_parked();
    assert_eq!(shown(cx, 2).as_deref(), Some("Cleo"));
    assert!(!view.read_with(cx, |view, _| view.has_changes()));

    view.update(cx, |view, cx| {
        view.select(Cell { row: 0, column: 0 }, false, cx)
    });
    cx.dispatch_action(crate::CloneRow);
    cx.run_until_parked();
    // The key is left to the database.
    assert_eq!(shown(cx, 3).as_deref(), Some("Anna"));
    view.update_in(cx, |view, window, cx| {
        view.submit(&crate::SubmitChanges, window, cx)
    });
    wait_until(cx, "the copy is written", |cx| {
        view.read_with(cx, |view, _| !view.is_loading())
    });
    assert_eq!(fixture.count("customers WHERE name = 'Anna'"), 2);
}

#[gpui::test]
async fn test_a_tab_with_changes_asks_before_it_closes(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let view = fixture.open_table("customers", cx);
    // The same table opens in the tab that it has.
    fixture.open_table("customers", cx);
    assert_eq!(fixture.tabs(cx), 1);
    view.update(cx, |view, cx| {
        view.set_value(
            Cell { row: 0, column: 1 },
            NewValue::Text("Ann".to_string()),
            cx,
        )
    });
    fixture.close_tab(cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(fixture.tabs(cx), 1);
    fixture.close_tab(cx);
    cx.simulate_prompt_answer("Drop Changes");
    wait_until(cx, "the tab is closed", |cx| fixture.tabs(cx) == 0);
    assert_eq!(fixture.name_of(1).as_deref(), Some("Anna"));
}

#[gpui::test]
async fn test_drop_names_the_rows_and_asks(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let shop = fixture.shop(cx);
    let key = NodeKey::Table(shop, "main".to_string(), "log".to_string());
    for (answer, is_gone) in [("Cancel", false), ("Drop", true)] {
        fixture.select_in_tree(key.clone(), cx);
        cx.simulate_keystrokes("delete");
        wait_until(cx, "the question is asked", |cx| cx.has_pending_prompt());
        let (title, detail) = cx.pending_prompt().unwrap();
        assert!(title.contains("log"), "{title}");
        assert!(detail.contains("2 rows"), "{detail}");
        assert!(detail.contains("DROP TABLE \"main\".\"log\""), "{detail}");
        cx.simulate_prompt_answer(answer);
        let tables = |fixture: &Fixture| {
            fixture.count("sqlite_schema WHERE type = 'table' AND name = 'log'")
        };
        wait_until(cx, "the answer is taken", |cx| {
            !cx.has_pending_prompt() && (tables(&fixture) == 0) == is_gone
        });
    }
}

#[gpui::test]
async fn test_the_statement_of_a_table_opens_read_only(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let shop = fixture.shop(cx);
    fixture.select_in_tree(
        NodeKey::Table(shop, "main".to_string(), "customers".to_string()),
        cx,
    );
    cx.simulate_keystrokes("ctrl-b");
    wait_until(cx, "the statement is shown", |cx| {
        fixture.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.act_as::<Editor>(cx))
                .is_some_and(|editor| {
                    let editor = editor.read(cx);
                    editor.read_only(cx)
                        && editor
                            .buffer()
                            .read(cx)
                            .snapshot(cx)
                            .text()
                            .contains("CREATE TABLE customers")
                })
        })
    });
}

#[gpui::test]
async fn test_parameters_history_and_marks(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let statement = "SELECT name FROM customers WHERE id = :id";
    let (editor, console) = fixture.open_console(statement, cx).await;
    fixture.run_at(&editor, "SELECT", cx);
    let dialog = fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<ParameterDialog>(cx)
        })
        .expect("the values are asked for");
    dialog.update_in(cx, |dialog, window, cx| dialog.answer(&["2"], window, cx));
    wait_until(cx, "a result is shown", |cx| {
        fixture
            .results
            .read_with(cx, |results, _| results.active_result().is_some())
    });
    let view = fixture.active_result(cx);
    fixture.wait_for_rows(&view, cx);
    assert_eq!(texts(&view, 0, cx), ["Bob"]);
    wait_until(cx, "the statement is marked", |cx| {
        console.read_with(cx, |console, _| {
            console.marks() == [(statement.to_string(), RunMarkState::Passed)]
        })
    });

    editor.update_in(cx, |editor, window, cx| {
        window.focus(&editor.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::QueryHistory);
    cx.run_until_parked();
    let history = fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<HistoryDialog>(cx)
        })
        .expect("the history is shown");
    // The values of the parameters are not part of it.
    assert_eq!(
        history.read_with(cx, |history, _| history.statements().to_vec()),
        [statement.to_string()]
    );
    assert!(!fixture.text_of_all_files().contains(statement));
}

#[gpui::test]
async fn test_the_plan_of_a_statement_is_a_tree(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, _console) = fixture.open_console("DELETE FROM customers", cx).await;
    editor.update_in(cx, |editor, window, cx| {
        window.focus(&editor.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::ExplainPlan);
    wait_until(cx, "the plan is shown", |cx| {
        fixture
            .results
            .read_with(cx, |results, _| results.plan_text().is_some())
    });
    assert_eq!(fixture.count("customers"), 3, "nothing ran");
}

#[gpui::test]
async fn test_results_of_a_console_can_go_below_it(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, console) = fixture.open_console("SELECT name FROM customers", cx).await;
    console.update(cx, |console, cx| console.toggle_results_in_editor(cx));
    fixture.run_at(&editor, "SELECT", cx);
    wait_until(cx, "the result is a tab", |cx| fixture.tabs(cx) == 1);
    assert!(
        fixture
            .results
            .read_with(cx, |results, _| results.results().is_empty())
    );
    // The next run takes the place of this result.
    fixture.run_at(&editor, "SELECT", cx);
    wait_until(cx, "the run is over", |cx| {
        fixture.store.read_with(cx, |store, cx| {
            store
                .sessions()
                .iter()
                .all(|session| !session.read(cx).is_busy())
        })
    });
    cx.run_until_parked();
    assert_eq!(fixture.tabs(cx), 1);
}

#[gpui::test]
async fn test_the_url_and_the_fields_follow_each_other(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let dialog = fixture.open_dialog(None, cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_text(
            TextField::Url,
            "jdbc:postgresql://db.example.com:6000/shop?ApplicationName=x",
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let text = |field, cx: &mut VisualTestContext| {
        dialog.read_with(cx, |dialog, cx| dialog.text_of(field, cx))
    };
    assert_eq!(text(TextField::Host, cx), "db.example.com");
    assert_eq!(text(TextField::Port, cx), "6000");
    assert_eq!(text(TextField::Database, cx), "shop");

    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_text(TextField::Port, "6001", window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        text(TextField::Url, cx),
        "jdbc:postgresql://db.example.com:6001/shop?ApplicationName=x"
    );
    fixture.save_dialog(&dialog, cx);
    fixture.wait_for_closed_dialog(cx);
    assert!(
        fixture
            .text_of_all_files()
            .contains("db.example.com:6001/shop?ApplicationName=x")
    );
}

#[gpui::test]
async fn test_a_data_source_can_be_duplicated(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let shop = fixture.shop(cx);
    let dialog = fixture.open_dialog(Some(shop), cx);
    dialog.update_in(cx, |dialog, window, cx| dialog.duplicate(window, cx));
    cx.run_until_parked();
    dialog.update_in(cx, |dialog, window, cx| dialog.apply(window, cx));
    wait_until(cx, "the copy is saved", |cx| {
        fixture
            .store
            .read_with(cx, |store, _| store.sources().count() == 3)
            && dialog.read_with(cx, |dialog, _| dialog.source_id().is_some())
    });
    let files = fixture.text_of_all_files();
    assert_eq!(
        files.matches("jdbc:sqlite:$PROJECT_DIR$/shop.db").count(),
        2
    );
    assert!(files.contains("shop copy"));
    assert!(files.contains("<!-- keep me -->"));
}

#[gpui::test]
async fn test_only_the_cells_on_the_screen_are_laid_out(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.database.get_or_insert_default().row_limit = Some(20_000);
            });
        });
    });
    let columns = (0..200)
        .map(|index| format!("i + {index} AS c{index}"))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 2000) SELECT {columns} FROM n"
    );
    let (editor, _console) = fixture.open_console(&text, cx).await;
    fixture.run_at(&editor, "WITH", cx);
    wait_until(cx, "the result is shown", |cx| {
        fixture
            .results
            .read_with(cx, |results, _| results.active_result().is_some())
    });
    let view = fixture.active_result(cx);
    fixture.wait_for_rows(&view, cx);
    assert_eq!(view.read_with(cx, |view, _| view.rows().len()), 2_000);

    view.update(cx, |view, cx| {
        view.rendered_cells = 0;
        cx.notify();
    });
    cx.run_until_parked();
    let rendered = view.read_with(cx, |view, _| view.rendered_cells);
    assert!(rendered > 0, "the grid was drawn");
    assert!(rendered < 10_000, "{rendered} of 400,000 cells were drawn");

    // The last column comes into view with the cursor.
    view.update(cx, |view, cx| {
        view.select(
            Cell {
                row: 1_999,
                column: 199,
            },
            false,
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |view, _| view.text_of(1_999, 199).unwrap().text),
        "2199"
    );
}

#[gpui::test]
async fn test_closing_a_console_with_an_open_transaction_asks(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let console = fixture.open_transaction(cx).await;

    fixture.close_tab(cx);
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(fixture.has_console(cx), "the tab stays");
    assert_eq!(fixture.transaction(&console, cx), TransactionState::Open);

    drop(console);
    fixture.close_tab(cx);
    cx.simulate_prompt_answer("Commit");
    wait_until(cx, "the change is committed", |_| {
        fixture.name_of(1).as_deref() == Some("Zoe")
    });
    wait_until(cx, "the tab is closed", |cx| {
        fixture
            .workspace
            .read_with(cx, |workspace, cx| workspace.active_item(cx).is_none())
    });
    // The workspace holds a changed editor in the queue that saves it for a restart. The editor can
    // get into the queue late, so the clock goes on with each try.
    wait_until(cx, "the console is closed", |cx| {
        cx.executor()
            .advance_clock(workspace::SERIALIZATION_THROTTLE_TIME);
        !fixture.has_console(cx)
    });
}

#[gpui::test]
async fn test_closing_the_window_with_an_open_transaction_asks(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let console = fixture.open_transaction(cx).await;
    for (answer, closes) in [("Cancel", false), ("Roll Back", true)] {
        let close = fixture.workspace.update_in(cx, |workspace, window, cx| {
            workspace.prepare_to_close(CloseIntent::CloseWindow, window, cx)
        });
        cx.run_until_parked();
        let (title, _) = cx.pending_prompt().expect("the question is asked");
        assert!(title.contains("transaction"), "{title}");
        cx.simulate_prompt_answer(answer);
        if closes {
            wait_until(cx, "the transaction has ended", |cx| {
                fixture.transaction(&console, cx) == TransactionState::None
            });
            close.detach();
        } else {
            assert!(!close.await.unwrap());
        }
    }
    assert_eq!(fixture.name_of(1).as_deref(), Some("Anna"));
}

#[gpui::test]
async fn test_a_password_never_gets_into_a_file(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let dialog = fixture.open_dialog(None, cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_engine(Engine::PostgreSql, cx);
        for (field, text) in [
            (TextField::Name, "remote"),
            (TextField::Host, "db.example.com"),
            (TextField::Port, "5433"),
            (TextField::Database, "shop"),
            (TextField::User, "anna"),
            (TextField::Password, "made-up-secret"),
        ] {
            dialog.set_text(field, text, window, cx);
        }
        assert_eq!(
            dialog.url(cx).as_deref(),
            Some("jdbc:postgresql://db.example.com:5433/shop")
        );
    });
    fixture.save_dialog(&dialog, cx);
    fixture.wait_for_closed_dialog(cx);
    let files = fixture.text_of_all_files();
    assert!(files.contains("db.example.com:5433/shop"));
    assert!(files.contains("anna"));
    assert!(!files.contains("made-up-secret"));
    let stored = |fixture: &Fixture| {
        let state = fixture.credentials.state.lock();
        state
            .keys
            .iter()
            .map(|(key, password)| (key.clone(), password.clone()))
            .collect::<Vec<_>>()
    };
    let keys = stored(&fixture);
    assert_eq!(keys.len(), 1);
    assert!(keys[0].0.ends_with("/db.example.com:5433"));

    // Another server gets the password only after a question.
    let id = fixture.store.read_with(cx, |store, _| {
        store
            .sources()
            .find(|source| source.name() == "remote")
            .map(|source| source.id.clone())
            .unwrap()
    });
    let dialog = fixture.open_dialog(Some(id), cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_text(TextField::Host, "other.example.com", window, cx)
    });
    cx.run_until_parked();
    fixture.save_dialog(&dialog, cx);
    cx.run_until_parked();
    assert!(dialog.read_with(cx, |dialog, _| dialog.asks_about_password()));
    assert_eq!(stored(&fixture), keys);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.answer_password_question(true, window, cx)
    });
    fixture.wait_for_closed_dialog(cx);
    let moved = stored(&fixture);
    assert_eq!(moved.len(), 1);
    assert!(moved[0].0.ends_with("/other.example.com:5433"));
    assert_eq!(moved[0].1, b"made-up-secret");
}

#[gpui::test]
async fn test_the_dialog_leaves_unknown_content_alone(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let shop = fixture.shop(cx);
    let dialog = fixture.open_dialog(Some(shop.clone()), cx);
    // Without a change, not one byte of the file changes.
    fixture.save_dialog(&dialog, cx);
    fixture.wait_for_closed_dialog(cx);
    let read =
        || std::fs::read_to_string(fixture.directory.path().join(".idea/dataSources.xml")).unwrap();
    assert_eq!(read(), DATA_SOURCES);

    let dialog = fixture.open_dialog(Some(shop), cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_text(TextField::Name, "store", window, cx)
    });
    fixture.save_dialog(&dialog, cx);
    fixture.wait_for_closed_dialog(cx);
    assert_eq!(
        read(),
        DATA_SOURCES.replace("name=\"shop\"", "name=\"store\"")
    );
    assert!(fixture.labels(cx).contains(&"store (SQLite)".to_string()));
}

#[gpui::test]
async fn test_the_tree_comes_back_after_other_properties(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let copy = fixture.directory.path().join("copy.db");
    fixture
        .database()
        .execute_batch(&format!(
            "VACUUM INTO '{}'",
            copy.to_string_lossy().replace('\'', "''")
        ))
        .unwrap();

    let shop = fixture.shop(cx);
    let dialog = fixture.open_dialog(Some(shop.clone()), cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_text(TextField::File, "copy.db", window, cx)
    });
    fixture.save_dialog(&dialog, cx);
    fixture.wait_for_closed_dialog(cx);
    wait_until(cx, "the tables of the copy are listed", |cx| {
        fixture
            .labels(cx)
            .iter()
            .any(|label| label.trim() == "customers")
    });

    // One that was not open connects only when the user asks for it.
    fixture
        .store
        .update(cx, |store, cx| store.disconnect(&shop, cx));
    cx.run_until_parked();
    let labels = fixture.labels(cx);
    assert_eq!(labels.len(), 2, "nothing stands there empty: {labels:?}");
}

#[gpui::test]
async fn test_the_dialog_tests_a_connection(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let shop = fixture.shop(cx);
    let dialog = fixture.open_dialog(Some(shop), cx);
    dialog.update_in(cx, |dialog, window, cx| dialog.test(window, cx));
    wait_until(cx, "the test is over", |cx| {
        dialog.read_with(cx, |dialog, _| dialog.test_result().is_some())
    });
    let result = |cx: &mut VisualTestContext| {
        dialog.read_with(cx, |dialog, _| dialog.test_result().unwrap().to_string())
    };
    assert!(result(cx).starts_with("Connected to SQLite"));

    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_text(TextField::File, "missing.db", window, cx)
    });
    cx.run_until_parked();
    dialog.update_in(cx, |dialog, window, cx| dialog.test(window, cx));
    wait_until(cx, "the second test is over", |cx| {
        dialog.read_with(cx, |dialog, _| dialog.test_result().is_some())
    });
    assert!(!result(cx).starts_with("Connected"), "{}", result(cx));
    assert!(!fixture.directory.path().join("missing.db").exists());
}

#[gpui::test]
async fn test_the_password_prompt_answers_once(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let answer = fixture.workspace.update_in(cx, |workspace, window, cx| {
        PasswordPrompt::open(
            workspace,
            "shop".into(),
            "anna".to_string(),
            None,
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let prompt = fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<PasswordPrompt>(cx)
        })
        .unwrap();
    prompt.update_in(cx, |prompt, window, cx| {
        prompt.answer("made-up", true, window, cx)
    });
    let answer = answer.await.unwrap();
    assert!(answer.remembers);
    assert!(answer.password == Password::new("made-up"));
}

#[gpui::test]
async fn test_a_table_is_exported_into_a_file(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let view = fixture.open_table("customers", cx);
    let path = fixture.directory.path().join("customers.csv");
    let (statement, session) =
        view.read_with(cx, |view, cx| (view.query(cx), view.session().clone()));
    fixture.results.update_in(cx, |results, window, cx| {
        results.start_export(
            "customers".into(),
            statement,
            ExportFormat::Csv(CsvOptions::default()),
            path.clone(),
            session,
            window,
            cx,
        )
    });
    wait_until(cx, "the export is over", |cx| {
        fixture
            .results
            .read_with(cx, |results, _| results.export_message().is_some())
    });
    let message = fixture.results.read_with(cx, |results, _| {
        results.export_message().unwrap().to_string()
    });
    assert_eq!(message, "3 rows written to customers.csv.");
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        "id,name,note\r\n1,Anna,\r\n2,Bob,\"\"\r\n3,Cleo,vip\r\n"
    );
}

#[gpui::test]
async fn test_a_bound_file_completes_the_names_of_the_schema(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, _console) = fixture.open_console("SELECT * FROM customers", cx).await;
    fixture.run_at(&editor, "SELECT", cx);
    wait_until(cx, "the schema is read", |cx| {
        fixture.store.read_with(cx, |store, _| {
            store.sources().any(|source| {
                source
                    .cache
                    .snapshot()
                    .table(None, "customers")
                    .is_some_and(|(_, table)| table.columns.is_some())
            })
        })
    });
    let completions = editor.update_in(cx, |editor, window, cx| {
        editor.set_text("SELECT cus FROM customers cus WHERE cus.", window, cx);
        let buffer = editor.buffer().read(cx).as_singleton().unwrap();
        let position = buffer.read(cx).anchor_after(buffer.read(cx).len());
        editor.completion_provider().unwrap().completions(
            &buffer,
            position,
            editor::CompletionContext {
                trigger_kind: lsp::CompletionTriggerKind::TRIGGER_CHARACTER,
                trigger_character: Some(".".to_string()),
            },
            window,
            cx,
        )
    });
    let responses = completions.await.unwrap();
    let names: Vec<String> = responses
        .iter()
        .flat_map(|response| &response.completions)
        .map(|completion| completion.new_text.clone())
        .collect();
    for name in ["id", "name", "note"] {
        assert!(names.contains(&name.to_string()), "{names:?}");
    }
}

#[gpui::test]
async fn test_explain_analyse_of_sqlite_runs_nothing(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    let (editor, _console) = fixture.open_console("DELETE FROM customers", cx).await;
    editor.update_in(cx, |editor, window, cx| {
        window.focus(&editor.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    cx.dispatch_action(crate::ExplainAnalyse);
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert_eq!(fixture.count("customers"), 3);
}

#[gpui::test]
async fn test_the_rows_are_read_again_at_an_interval_without_losing_changes(
    cx: &mut TestAppContext,
) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let view = fixture.open_table("customers", cx);
    let interval = Duration::from_secs(5);
    view.update_in(cx, |view, window, cx| {
        view.set_update_interval(Some(interval), window, cx)
    });
    fixture
        .database()
        .execute_batch("UPDATE customers SET name = 'Dora' WHERE id = 1")
        .unwrap();
    cx.executor().advance_clock(interval);
    wait_until(cx, "the rows are read again", |cx| {
        texts(&view, 1, cx) == ["Dora", "Bob", "Cleo"]
    });
    fixture.wait_for_rows(&view, cx);

    view.update_in(cx, |view, window, cx| {
        view.add_row(&crate::AddRow, window, cx)
    });
    cx.run_until_parked();
    fixture
        .database()
        .execute_batch("UPDATE customers SET name = 'Emil' WHERE id = 1")
        .unwrap();
    cx.executor().advance_clock(interval);
    cx.run_until_parked();
    assert!(view.read_with(cx, |view, _| view.has_changes()));
    assert_eq!(texts(&view, 1, cx), ["Dora", "Bob", "Cleo"]);
    assert_eq!(
        view.read_with(cx, |view, _| view.update_interval()),
        Some(interval)
    );
}

#[gpui::test]
async fn test_the_tree_lists_without_folders_and_filters_kinds(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let flat = TreeView {
        groups_by_kind: false,
        hidden: ["views".to_string()].into(),
        ..TreeView::default()
    };
    fixture
        .store
        .update(cx, |store, cx| store.set_tree_view(&flat, cx));
    cx.run_until_parked();
    let labels = fixture.labels(cx);
    assert!(
        labels.iter().any(|label| label.trim() == "customers"),
        "{labels:?}"
    );
    assert!(
        !labels
            .iter()
            .any(|label| label.trim_start().starts_with("tables") || label.trim() == "names"),
        "{labels:?}"
    );
}

#[gpui::test]
async fn test_a_table_is_copied_after_a_preview_and_never_half(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let shop = fixture.shop(cx);
    let open_dialog = |cx: &mut VisualTestContext| {
        fixture.workspace.update_in(cx, |workspace, window, cx| {
            CopyDialog::open(
                workspace,
                fixture.store.clone(),
                shop.clone(),
                "main".to_string(),
                "customers".to_string(),
                window,
                cx,
            )
        });
        cx.run_until_parked();
        fixture
            .workspace
            .read_with(cx, |workspace, cx| workspace.active_modal::<CopyDialog>(cx))
            .expect("the dialog is open")
    };
    let preview = |dialog: &Entity<CopyDialog>, cx: &mut VisualTestContext| {
        dialog.update_in(cx, |dialog, window, cx| dialog.preview(window, cx));
        wait_until(cx, "the preview is there", |cx| {
            dialog.read_with(cx, |dialog, _| !dialog.is_working())
        });
    };

    let dialog = open_dialog(cx);
    preview(&dialog, cx);
    let text = dialog
        .read_with(cx, |dialog, _| dialog.preview_text())
        .expect("the statements are shown");
    assert!(
        text.contains("CREATE TABLE") && text.contains("INSERT INTO"),
        "{text}"
    );
    let exists: i64 = fixture
        .database()
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'customers_copy'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(exists, 0, "a preview changes nothing");
    dialog.update_in(cx, |dialog, window, cx| dialog.copy(window, cx));
    wait_until(cx, "the dialog is closed", |cx| {
        fixture.workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<CopyDialog>(cx).is_none()
        })
    });
    assert_eq!(fixture.count("customers_copy"), 3);

    // The third row is refused, and the two before it must not stay.
    fixture
        .database()
        .execute_batch("CREATE TABLE picky (id INTEGER, name TEXT CHECK (name <> 'Cleo'))")
        .unwrap();
    let dialog = open_dialog(cx);
    dialog.update_in(cx, |dialog, window, cx| {
        dialog.set_name("picky", window, cx)
    });
    cx.run_until_parked();
    preview(&dialog, cx);
    dialog.update_in(cx, |dialog, window, cx| dialog.copy(window, cx));
    wait_until(cx, "the copy failed", |cx| {
        dialog.read_with(cx, |dialog, _| {
            !dialog.is_working() && dialog.error().is_some()
        })
    });
    assert_eq!(fixture.count("picky"), 0);
}

#[gpui::test]
async fn test_a_diagram_is_drawn_and_saved_as_svg(cx: &mut TestAppContext) {
    let (fixture, cx) = open(cx).await;
    fixture.open_shop(cx);
    let shop = fixture.shop(cx);
    fixture.select_in_tree(NodeKey::Schema(shop, "main".to_string()), cx);
    cx.dispatch_action(crate::ShowDiagram);
    cx.run_until_parked();
    let diagram = fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_item(cx)?.downcast::<DiagramView>()
        })
        .expect("the diagram is a tab");
    wait_until(cx, "the tables are drawn", |cx| {
        diagram.read_with(cx, |diagram, _| diagram.diagram().tables.len() == 2)
    });
    cx.run_until_parked();
    assert!(diagram.read_with(cx, |diagram, _| diagram.is_all_in_view()));
    // A picture that is larger than the view is shrunk into it.
    diagram.update(cx, |diagram, cx| {
        diagram.move_table(0, 1500., 900., cx);
        diagram.fit_for_test(cx);
    });
    assert!(diagram.read_with(cx, |diagram, _| diagram.is_all_in_view()));
    diagram.update(cx, |diagram, cx| diagram.move_table(0, 400., 300., cx));
    let path = fixture.directory.path().join("shop.svg");
    diagram.update(cx, |diagram, cx| diagram.write_svg(path.clone(), cx));
    wait_until(cx, "the picture is written", |_| {
        std::fs::read_to_string(&path).is_ok_and(|svg| svg.ends_with("</svg>\n"))
    });
    let svg = std::fs::read_to_string(&path).unwrap();
    assert!(
        svg.contains("customers") && svg.contains("x=\"400\""),
        "{svg}"
    );
}

#[test]
fn a_moved_diagram_stays_in_view() {
    // The picture is 200 wide and the window 500.
    assert_eq!(offset_in_view(100., 0., 200., 500.), 100.);
    assert_eq!(offset_in_view(-1000., 0., 200., 500.), -136.);
    assert_eq!(offset_in_view(1000., 0., 200., 500.), 436.);
}

#[test]
fn one_thing_has_no_plural() {
    assert_eq!(crate::count_of("row", 1), "1 row");
    assert_eq!(crate::count_of("row", 0), "0 rows");
}
