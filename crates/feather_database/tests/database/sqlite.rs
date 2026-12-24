use crate::{block_on, confirmed, editable, read_only_reason, result, rows, run, start, submitted};
use feather_database::{
    CellValue, ConflictKind, Connection, ConnectionSettings, CsvOptions, DatabaseError, Engine,
    ErrorKind, ExecutionEvent, ExportFormat, Limit, Location, NewValue, RowChange, RunOptions,
    SchemaCache, SubmitError, TransactionMode, TransactionState, complete, export_to_file,
    schema::{SchemaObject, TableKind},
    test_connection,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};
use tokio::runtime::Handle;

struct Database {
    directory: tempfile::TempDir,
}

impl Database {
    fn new(sql: &str) -> Self {
        let database = Self {
            directory: tempfile::tempdir().unwrap(),
        };
        database.other_program().execute_batch(sql).unwrap();
        database
    }

    fn path(&self) -> std::path::PathBuf {
        self.directory.path().join("shop.db")
    }

    /// A connection that has nothing to do with Feather.
    fn other_program(&self) -> rusqlite::Connection {
        rusqlite::Connection::open(self.path()).unwrap()
    }

    async fn connect(&self) -> Connection {
        open(settings(&self.path())).await.unwrap()
    }
}

fn settings(path: &Path) -> ConnectionSettings {
    ConnectionSettings::new(Engine::Sqlite, Location::File(path.to_path_buf()))
}

async fn open(settings: ConnectionSettings) -> Result<Connection, DatabaseError> {
    Connection::open(settings, None, Handle::current()).await
}

const ENDLESS: &str =
    "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c";
const ITEMS: &str = "CREATE TABLE items (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL DEFAULT 'new',
    price REAL,
    note TEXT,
    size INTEGER GENERATED ALWAYS AS (length(name)) VIRTUAL
);
INSERT INTO items (id, name, price) VALUES (1, 'one', 1.5), (2, 'two', NULL);";

#[test]
fn a_missing_file_is_not_created() {
    block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("missing.db");
        let error = open(settings(&path)).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::FileMissing);
        assert!(error.message.contains("does not exist"));
        assert!(!path.exists());
        let error = open(settings(directory.path())).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::NotADatabase);
    });
}

#[test]
fn a_file_that_is_no_database_is_said_to_be_none() {
    block_on(async {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("text.db");
        let text = "not a database ".repeat(200);
        std::fs::write(&path, &text).unwrap();
        let error = open(settings(&path)).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::NotADatabase);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    });
}

#[test]
fn testing_a_connection_says_what_answered() {
    block_on(async {
        let database = Database::new(ITEMS);
        let (server, _) = test_connection(settings(&database.path()), None, Handle::current())
            .await
            .unwrap();
        assert_eq!(server.engine, Engine::Sqlite);
        assert!(server.version.starts_with("3."));
    });
}

#[test]
fn values_keep_their_type_and_their_digits() {
    block_on(async {
        let database = Database::new("");
        let connection = database.connect().await;
        let result = result(
            &connection,
            "SELECT 9223372036854775807, 0.1, 1.0, NULL, '', 'é', x'00ff'",
        )
        .await;
        assert_eq!(
            result.rows,
            [vec![
                CellValue::Number("9223372036854775807".into()),
                CellValue::Number("0.1".into()),
                CellValue::Number("1.0".into()),
                CellValue::Null,
                CellValue::text(""),
                CellValue::text("é"),
                CellValue::Binary([0, 255].as_slice().into()),
            ]]
        );
        assert_eq!(result.summary.affected_rows, None);
    });
}

#[test]
fn statements_report_what_they_did() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let mut execution = connection
            .execute(
                vec![
                    "INSERT INTO items (name) VALUES ('three'), ('four')".into(),
                    "CREATE TABLE other (a)".into(),
                    "SELECT id FROM items ORDER BY id".into(),
                    "SELECT * FROM missing".into(),
                    "INSERT INTO items (name) VALUES ('never')".into(),
                ],
                RunOptions::default(),
            )
            .unwrap();
        let mut affected = Vec::new();
        let mut row_count = 0;
        let mut failed = None;
        let mut finished = None;
        while let Some(event) = execution.next().await {
            match event {
                ExecutionEvent::ResultFinished { statement, summary } => {
                    affected.push((statement, summary.affected_rows));
                }
                ExecutionEvent::Rows { rows, .. } => row_count += rows.len(),
                ExecutionEvent::StatementFailed {
                    statement, error, ..
                } => failed = Some((statement, error)),
                ExecutionEvent::Finished {
                    transaction,
                    schema_changed,
                } => finished = Some((transaction, schema_changed)),
                _ => {}
            }
        }
        assert_eq!(affected, [(0, Some(2)), (1, None), (2, None)]);
        assert_eq!(row_count, 4);
        let (statement, error) = failed.unwrap();
        assert_eq!(statement, 3);
        assert_eq!(error.kind, ErrorKind::Statement);
        assert!(error.message.contains("missing"));
        assert_eq!(finished, Some((TransactionState::None, true)));
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["4"]]
        );
    });
}

#[test]
fn a_syntax_error_has_a_position() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let statement = "SELECT id FROM items WHERE WHERE id = 1";
        let error = run(&connection, statement).await.unwrap_err();
        assert_eq!(error.position, statement.rfind("WHERE"));
    });
}

#[test]
fn results_stop_at_the_limit() {
    block_on(async {
        let database = Database::new("");
        let connection = database.connect().await;
        let endless =
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c";
        let options = RunOptions {
            max_rows: 1200,
            ..RunOptions::default()
        };
        let results = start(&connection, endless, options)
            .collect()
            .await
            .unwrap();
        let result = results.first().unwrap();
        assert_eq!(result.rows.len(), 1200);
        assert_eq!(result.summary.limit, Some(Limit::Rows));

        let options = RunOptions {
            max_cell_bytes: 10,
            ..RunOptions::default()
        };
        let results = start(&connection, "SELECT hex(zeroblob(100))", options)
            .collect()
            .await
            .unwrap();
        assert_eq!(
            results.first().unwrap().rows,
            [[CellValue::Truncated {
                preview: "0000000000".into(),
                length: 200,
                is_binary: false,
            }]]
        );
    });
}

#[test]
fn dangerous_statements_wait_for_a_confirmation() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let refused = connection
            .execute(vec!["DELETE FROM items".into()], RunOptions::default())
            .err()
            .unwrap();
        assert_eq!(refused.0.len(), 1);
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["2"]]
        );
        run(&connection, "DELETE FROM items").await.unwrap();
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["0"]]
        );
    });
}

#[test]
fn a_read_only_data_source_cannot_write() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = open(ConnectionSettings {
            read_only: true,
            ..settings(&database.path())
        })
        .await
        .unwrap();
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["2"]]
        );
        for statement in [
            "INSERT INTO items (name) VALUES ('x')",
            "CREATE TABLE x (a)",
            "DELETE FROM items",
        ] {
            let error = run(&connection, statement).await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::ReadOnly, "{statement}");
        }
        assert!(
            read_only_reason(&connection, "SELECT * FROM items")
                .await
                .contains("read-only")
        );
    });
}

#[test]
fn a_running_statement_can_be_cancelled() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let execution = start(&connection, ENDLESS, RunOptions::default());
        let cancel = execution.cancel_handle();
        let collected = tokio::spawn(execution.collect());
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
        let error = collected.await.unwrap().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(rows(&connection, "SELECT 1").await, [["1"]]);

        drop(start(&connection, ENDLESS, RunOptions::default()));
        assert_eq!(rows(&connection, "SELECT 2").await, [["2"]]);
    });
}

#[test]
fn a_lock_is_waited_for_and_the_waiting_can_be_cancelled() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let other = database.other_program();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();

        let insert = "INSERT INTO items (name) VALUES ('x')";
        let execution = start(&connection, insert, RunOptions::default());
        let cancel = execution.cancel_handle();
        let collected = tokio::spawn(execution.collect());
        let started = Instant::now();
        tokio::time::sleep(Duration::from_millis(100)).await;
        cancel.cancel();
        let error = collected.await.unwrap().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert!(started.elapsed() < Duration::from_secs(3));

        let error = run(&connection, insert).await.unwrap_err();
        assert_eq!(error.kind, ErrorKind::FileLocked);

        let collected = tokio::spawn(start(&connection, insert, RunOptions::default()).collect());
        tokio::time::sleep(Duration::from_millis(200)).await;
        other.execute_batch("COMMIT").unwrap();
        collected.await.unwrap().unwrap();
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["3"]]
        );
    });
}

#[test]
fn a_locked_file_is_said_to_be_locked_when_it_is_opened() {
    block_on(async {
        let database = Database::new(ITEMS);
        let other = database.other_program();
        other.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let error = open(settings(&database.path())).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::FileLocked);
    });
}

#[test]
fn a_database_with_a_write_ahead_log() {
    block_on(async {
        let database = Database::new("PRAGMA journal_mode = WAL;");
        let other = database.other_program();
        other.execute_batch(ITEMS).unwrap();
        other
            .execute_batch("BEGIN IMMEDIATE; DELETE FROM items;")
            .unwrap();
        for read_only in [false, true] {
            let connection = open(ConnectionSettings {
                read_only,
                ..settings(&database.path())
            })
            .await
            .unwrap();
            // The writer has not committed, and it does not stop a reader.
            assert_eq!(
                rows(&connection, "SELECT count(*) FROM items").await,
                [["2"]]
            );
        }
        other.execute_batch("COMMIT").unwrap();
        let connection = database.connect().await;
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["0"]]
        );
    });
}

#[test]
fn a_manual_transaction_stays_open_until_it_is_ended() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let count = || {
            database
                .other_program()
                .query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
        };
        connection
            .set_transaction_mode(TransactionMode::Manual)
            .await
            .unwrap();
        let insert = "INSERT INTO items (name) VALUES ('x')";
        run(&connection, insert).await.unwrap();
        assert_eq!(
            connection.transaction_state().await.unwrap(),
            TransactionState::Open
        );
        assert_eq!(count().unwrap(), 2);
        assert!(
            connection
                .set_transaction_mode(TransactionMode::Automatic)
                .await
                .is_err()
        );
        connection.roll_back().await.unwrap();
        run(&connection, insert).await.unwrap();
        connection.commit().await.unwrap();
        assert_eq!(count().unwrap(), 3);

        connection
            .set_transaction_mode(TransactionMode::Automatic)
            .await
            .unwrap();
        run(&connection, "BEGIN").await.unwrap();
        run(&connection, insert).await.unwrap();
        run(&connection, "ROLLBACK").await.unwrap();
        assert_eq!(count().unwrap(), 3);
    });
}

#[test]
fn edits_are_written_and_read_back() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let (target, result) = editable(&connection, "SELECT * FROM items ORDER BY id").await;
        assert!(target.columns.iter().any(|column| column.is_generated));
        let changes = vec![
            RowChange::Update {
                row: result.rows[0].clone(),
                values: vec![
                    (1, NewValue::Text("first".into())),
                    (2, NewValue::Null),
                    (3, NewValue::Text(String::new())),
                ],
            },
            RowChange::Insert {
                values: vec![(2, NewValue::Text("2.5".into())), (1, NewValue::Default)],
            },
            RowChange::Delete {
                row: result.rows[1].clone(),
            },
        ];
        let written = submitted(connection.submit(target, changes).result().await);
        assert_eq!(
            written,
            [
                vec!["1", "first", "NULL", "", "5"],
                vec!["3", "new", "2.5", "NULL", "3"],
                vec![],
            ]
        );
        assert_eq!(
            rows(&connection, "SELECT id, name, note FROM items ORDER BY id").await,
            [["1", "first", ""], ["3", "new", "NULL"]]
        );
    });
}

#[test]
fn a_change_by_somebody_else_stops_all_changes() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let (target, result) = editable(&connection, "SELECT * FROM items ORDER BY id").await;
        let other = database.other_program();
        other
            .execute_batch("UPDATE items SET name = 'theirs' WHERE id = 1")
            .unwrap();
        let update = |row: usize| RowChange::Update {
            row: result.rows[row].clone(),
            values: vec![(1, NewValue::Text("mine".into()))],
        };
        let changes = vec![update(1), update(0)];
        let error = connection
            .submit(target.clone(), changes.clone())
            .result()
            .await
            .unwrap_err();
        let SubmitError::Conflicts(conflicts) = error else {
            panic!("the change was not a conflict");
        };
        let conflict = conflicts.first().unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!((conflict.change, conflict.kind), (1, ConflictKind::Changed));
        assert_eq!(
            conflict.current.as_ref().unwrap()[1],
            (1, CellValue::text("theirs"))
        );
        // The first change was fine, and still nothing is left of it.
        assert_eq!(
            rows(&connection, "SELECT name FROM items ORDER BY id").await,
            [["theirs"], ["two"]]
        );
        assert_eq!(
            connection.transaction_state().await.unwrap(),
            TransactionState::None
        );

        other
            .execute_batch("DELETE FROM items WHERE id = 1")
            .unwrap();
        let error = connection
            .submit(target, changes)
            .result()
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SubmitError::Conflicts(conflicts)
                if conflicts.iter().map(|conflict| conflict.kind).eq([ConflictKind::Deleted])
        ));
    });
}

#[test]
fn a_failing_change_is_named_and_takes_back_the_others() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let (target, result) = editable(&connection, "SELECT * FROM items ORDER BY id").await;
        let change = |row: usize, value| RowChange::Update {
            row: result.rows[row].clone(),
            values: vec![(1, value)],
        };
        let changes = vec![
            change(0, NewValue::Text("fine".into())),
            change(1, NewValue::Null),
        ];
        let error = connection
            .submit(target, changes)
            .result()
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SubmitError::Failed {
                change: Some(1),
                ..
            }
        ));
        assert_eq!(
            rows(&connection, "SELECT name FROM items ORDER BY id").await,
            [["one"], ["two"]]
        );
    });
}

#[test]
fn a_trigger_that_blocks_is_not_called_a_conflict() {
    block_on(async {
        let database = Database::new(&format!(
            "{ITEMS} CREATE TRIGGER t BEFORE UPDATE ON items BEGIN SELECT RAISE(IGNORE); END;"
        ));
        let connection = database.connect().await;
        let (target, result) = editable(&connection, "SELECT * FROM items ORDER BY id").await;
        let change = RowChange::Update {
            row: result.rows[0].clone(),
            values: vec![(1, NewValue::Text("x".into()))],
        };
        let error = connection
            .submit(target, vec![change])
            .result()
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SubmitError::Conflicts(conflicts)
                if conflicts.iter().map(|conflict| conflict.kind).eq([ConflictKind::BlockedByServer])
        ));
    });
}

#[test]
fn a_table_without_a_key_is_edited_by_its_row_id() {
    block_on(async {
        let database = Database::new(
            "CREATE TABLE log (a, b TEXT); INSERT INTO log VALUES (1, 'x'), (1, 'x');
            CREATE VIEW v AS SELECT * FROM log;",
        );
        let connection = database.connect().await;
        assert!(
            read_only_reason(&connection, "SELECT * FROM log")
                .await
                .contains("no primary key")
        );
        assert!(
            read_only_reason(&connection, "SELECT * FROM v")
                .await
                .contains("view")
        );
        assert!(
            read_only_reason(&connection, "SELECT count(*) FROM log")
                .await
                .contains("columns of a table")
        );
        let (target, result) = editable(&connection, "SELECT rowid, * FROM log").await;
        let change = RowChange::Update {
            row: result.rows[1].clone(),
            values: vec![(1, NewValue::Text("7".into()))],
        };
        submitted(connection.submit(target, vec![change]).result().await);
        // The column has no type, and the number that was there stays a number.
        assert_eq!(
            rows(&connection, "SELECT a, typeof(a) FROM log ORDER BY rowid").await,
            [["1", "integer"], ["7", "integer"]]
        );
    });
}

#[test]
fn a_submission_in_a_manual_transaction_waits_for_the_commit() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        connection
            .set_transaction_mode(TransactionMode::Manual)
            .await
            .unwrap();
        let (target, _) = editable(&connection, "SELECT * FROM items").await;
        let change = RowChange::Insert { values: Vec::new() };
        submitted(connection.submit(target, vec![change]).result().await);
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["3"]]
        );
        connection.roll_back().await.unwrap();
        assert_eq!(
            rows(&connection, "SELECT count(*) FROM items").await,
            [["2"]]
        );
    });
}

#[test]
fn the_schema_is_read_level_by_level() {
    block_on(async {
        let database = Database::new(&format!(
            "{ITEMS} CREATE TABLE parts (
                item INTEGER REFERENCES items (id), number INTEGER, PRIMARY KEY (item, number)
            );
            CREATE UNIQUE INDEX by_name ON items (name);
            CREATE TRIGGER t AFTER INSERT ON items BEGIN SELECT 1; END;
            CREATE VIEW v AS SELECT id FROM items;"
        ));
        let connection = database.connect().await;
        let cache = SchemaCache::new(Engine::Sqlite);
        cache.load_schemas(&connection).await.unwrap();
        assert!(cache.snapshot().schema("main").unwrap().objects.is_none());
        cache.load_objects(&connection, "main").await.unwrap();
        let snapshot = cache.snapshot();
        let names: Vec<_> = snapshot
            .schema("main")
            .unwrap()
            .objects
            .as_ref()
            .unwrap()
            .tables
            .iter()
            .map(|table| (table.name.clone(), table.kind))
            .collect();
        assert_eq!(
            names,
            [
                ("items".to_string(), TableKind::Table),
                ("parts".to_string(), TableKind::Table),
                ("v".to_string(), TableKind::View),
            ]
        );

        cache
            .load_table(&connection, "main", "items")
            .await
            .unwrap();
        let snapshot = cache.snapshot();
        let (_, items) = snapshot.table(None, "items").unwrap();
        let columns = items.columns.as_ref().unwrap();
        assert_eq!(columns.len(), 5);
        assert!(columns[0].is_primary_key && columns[4].is_generated);
        let details = items.details.as_ref().unwrap();
        assert_eq!(details.triggers, ["t"]);
        assert!(
            details
                .indexes
                .iter()
                .any(|index| index.name == "by_name" && index.is_unique)
        );

        cache.load_columns(&connection, "main").await.unwrap();
        let statement = "ALTER TABLE items ADD COLUMN extra TEXT";
        run(&connection, statement).await.unwrap();
        assert!(cache.note_statement(statement));
        cache.refresh(&connection).await.unwrap();
        assert!(!cache.is_stale());
        let source = "SELECT ex FROM items";
        let completions = complete(source, 9, &cache.snapshot());
        assert_eq!(
            completions.items.first().map(|item| item.label.as_str()),
            Some("extra")
        );

        let definition = feather_database::schema::definition(
            &connection,
            "main",
            &SchemaObject::Table("v".into()),
        )
        .await
        .unwrap();
        assert_eq!(definition, "CREATE VIEW v AS SELECT id FROM items");
    });
}

#[test]
fn an_export_is_complete_or_not_there() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("items.csv");
        let format = ExportFormat::Csv(CsvOptions::default());
        let mut progress = 0;
        let many = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 3000) SELECT x FROM c";
        let count = export_to_file(&connection, many.into(), &format, &path, |rows| {
            progress = rows;
        })
        .await
        .unwrap();
        assert_eq!((count, progress), (3000, 3000));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.lines().count(), 3001);

        for statement in [
            "SELECT x FROM missing",
            "CREATE TABLE y (a)",
            "DELETE FROM items",
        ] {
            assert!(
                export_to_file(&connection, statement.into(), &format, &path, |_| {})
                    .await
                    .is_err()
            );
        }
        let endless =
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT x FROM c";
        let export = export_to_file(&connection, endless.into(), &format, &path, |_| {});
        assert!(
            tokio::time::timeout(Duration::from_millis(200), export)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        assert_eq!(rows(&connection, "SELECT 1").await, [["1"]]);
    });
}

#[test]
fn statements_with_parameters_are_explained() {
    block_on(async {
        let database = Database::new(ITEMS);
        let connection = database.connect().await;
        let error = start(&connection, "SELECT ?", confirmed())
            .collect()
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
    });
}

#[test]
fn a_diagram_has_the_tables_and_their_keys() {
    block_on(async {
        let database = Database::new(
            "CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT);
            CREATE TABLE orders (id INTEGER PRIMARY KEY, customer INTEGER REFERENCES Customers);
            CREATE VIEW names AS SELECT name FROM customers;",
        );
        let connection = database.connect().await;
        let cache = SchemaCache::new(Engine::Sqlite);
        let diagram = feather_database::read_diagram(&connection, &cache, "main", None)
            .await
            .unwrap();
        let titles: Vec<&str> = diagram
            .tables
            .iter()
            .map(|table| table.title.as_str())
            .collect();
        assert_eq!(titles, ["customers", "orders"]);
        let relation = &diagram.relations[0];
        assert_eq!((relation.from, relation.to), (1, 0));
        assert_eq!(relation.to_columns, ["id"]);
    });
}
