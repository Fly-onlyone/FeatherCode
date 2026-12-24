use crate::{block_on, editable, read_only_reason, result, rows, run, start, submitted};
use feather_database::{
    CellValue, ConflictKind, Connection, ConnectionSettings, DatabaseError, Engine, ErrorKind,
    ExecutionEvent, HostAddress, JdbcUrl, Limit, Location, NewValue, Password, RowChange,
    RunOptions, SchemaCache, SubmitError, TlsMode, TransactionMode, TransactionState,
    schema::{ConstraintKind, RoutineKind, SchemaObject},
};
use std::time::Duration;
use tokio::runtime::Handle;

fn server() -> Option<(ConnectionSettings, Option<Password>)> {
    let Ok(url) = std::env::var("FEATHER_TEST_MYSQL_URL") else {
        eprintln!("skipped, because FEATHER_TEST_MYSQL_URL is not set");
        return None;
    };
    let url = JdbcUrl::parse(&url).unwrap();
    let mut settings = ConnectionSettings::new(url.engine(), url.location().clone());
    settings.user = url.user();
    settings.tls.mode = url.tls_mode().unwrap_or(TlsMode::Prefer);
    Some((settings, url.password()))
}

async fn open(
    settings: ConnectionSettings,
    password: Option<Password>,
) -> Result<Connection, DatabaseError> {
    Connection::open(settings, password, Handle::current()).await
}

fn in_database(settings: &ConnectionSettings, name: &str) -> ConnectionSettings {
    let Location::Server { hosts, .. } = &settings.location else {
        panic!("the test server has no host");
    };
    ConnectionSettings {
        location: Location::Server {
            hosts: hosts.clone(),
            database: Some(name.into()),
        },
        ..settings.clone()
    }
}

/// Runs a test in a database of its own, which nothing of the last run is left in.
fn with_database(
    name: &str,
    test: impl AsyncFnOnce(Connection, ConnectionSettings, Option<Password>),
) {
    let Some((settings, password)) = server() else {
        return;
    };
    block_on(async {
        let connection = open(settings.clone(), password.clone()).await.unwrap();
        run(&connection, &format!("DROP DATABASE IF EXISTS {name}"))
            .await
            .unwrap();
        run(&connection, &format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        let settings = in_database(&settings, name);
        let connection = open(settings.clone(), password.clone()).await.unwrap();
        test(connection, settings, password).await;
    });
}

#[test]
fn values_are_the_text_of_the_server() {
    with_database("feather_values", async |connection, _, _| {
        run(
            &connection,
            "CREATE TABLE t (
                a BIGINT UNSIGNED, b DECIMAL(40,10), c BIT(4), d VARBINARY(4), e VARCHAR(9),
                f DATETIME(6), g JSON, h ENUM('x','y'), i DOUBLE, j TEXT
            )",
        )
        .await
        .unwrap();
        run(
            &connection,
            "INSERT INTO t VALUES (18446744073709551615, 123456789012345678901234567890.0123456789,
                b'101', x'00ff', '', '2024-02-29 12:00:00.000001', '[1]', 'y', 0.1, NULL)",
        )
        .await
        .unwrap();
        let result = result(&connection, "SELECT * FROM t").await;
        assert_eq!(
            result.rows,
            [vec![
                CellValue::text("18446744073709551615"),
                CellValue::text("123456789012345678901234567890.0123456789"),
                CellValue::text("0101"),
                CellValue::Binary([0, 255].as_slice().into()),
                CellValue::text(""),
                CellValue::text("2024-02-29 12:00:00.000001"),
                CellValue::text("[1]"),
                CellValue::text("y"),
                CellValue::text("0.1"),
                CellValue::Null,
            ]]
        );
        let types: Vec<_> = result
            .columns
            .iter()
            .map(|column| column.type_name.as_deref().unwrap())
            .collect();
        assert_eq!(types[0], "bigint unsigned");
        assert_eq!(types[2..5], ["bit(4)", "varbinary(4)", "varchar(9)"]);
    });
}

#[test]
fn a_procedure_has_several_results() {
    with_database("feather_results", async |connection, _, _| {
        run(
            &connection,
            "CREATE PROCEDURE p() BEGIN SELECT 1 AS a; SELECT 2 AS b, 3 AS c; END",
        )
        .await
        .unwrap();
        let results = run(&connection, "CALL p()").await.unwrap();
        let shapes: Vec<_> = results
            .iter()
            .filter(|result| !result.columns.is_empty())
            .map(|result| (result.columns.len(), result.rows.len()))
            .collect();
        assert_eq!(shapes, [(1, 1), (2, 1)]);

        run(
            &connection,
            "CREATE PROCEDURE q() BEGIN SELECT 1; SELECT * FROM missing; END",
        )
        .await
        .unwrap();
        let error = run(&connection, "CALL q()").await.unwrap_err();
        assert_eq!(error.code.as_deref(), Some("1146"));
        assert_eq!(rows(&connection, "SELECT 1").await, [["1"]]);
    });
}

#[test]
fn warnings_come_with_the_statement() {
    with_database("feather_warnings", async |connection, _, _| {
        let mut execution = start(
            &connection,
            "DROP TABLE IF EXISTS missing",
            crate::confirmed(),
        );
        let mut notices = 0;
        while let Some(event) = execution.next().await {
            if matches!(event, ExecutionEvent::Notice { .. }) {
                notices += 1;
            }
        }
        assert_eq!(notices, 1);
    });
}

#[test]
fn a_cancellation_reaches_the_server() {
    with_database("feather_cancel", async |connection, settings, password| {
        let endless =
            "SELECT count(*) FROM information_schema.COLUMNS a, information_schema.COLUMNS b,
            information_schema.COLUMNS c /* feather_cancel */";
        let execution = start(&connection, endless, RunOptions::default());
        let cancel = execution.cancel_handle();
        let collected = tokio::spawn(execution.collect());
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
        let error = tokio::time::timeout(Duration::from_secs(20), collected)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(rows(&connection, "SELECT 1").await, [["1"]]);
        let other = open(settings, password).await.unwrap();
        assert_eq!(
            rows(
                &other,
                "SELECT count(*) FROM information_schema.PROCESSLIST
                    WHERE INFO LIKE '%feather_cancel%' AND ID <> CONNECTION_ID()"
            )
            .await,
            [["0"]]
        );
    });
}

#[test]
fn the_row_limit_does_not_end_a_transaction() {
    with_database("feather_limit", async |connection, _, _| {
        run(&connection, "CREATE TABLE t (a INT)").await.unwrap();
        connection
            .set_transaction_mode(TransactionMode::Manual)
            .await
            .unwrap();
        run(&connection, "INSERT INTO t VALUES (1)").await.unwrap();
        let results = start(
            &connection,
            "SELECT REPEAT('x', 1000) FROM information_schema.COLUMNS a, information_schema.COLUMNS b",
            RunOptions {
                max_rows: 10,
                ..RunOptions::default()
            },
        )
        .collect()
        .await
        .unwrap();
        let result = results.first().unwrap();
        assert_eq!(result.rows.len(), 10);
        assert_eq!(result.summary.limit, Some(Limit::Rows));
        assert_eq!(
            connection.transaction_state().await.unwrap(),
            TransactionState::Open
        );
        connection.roll_back().await.unwrap();
        assert_eq!(rows(&connection, "SELECT count(*) FROM t").await, [["0"]]);
    });
}

#[test]
fn a_read_only_data_source_cannot_write() {
    with_database(
        "feather_read_only",
        async |connection, settings, password| {
            run(&connection, "CREATE TABLE t (a INT PRIMARY KEY)")
                .await
                .unwrap();
            let read_only = open(
                ConnectionSettings {
                    read_only: true,
                    ..settings
                },
                password,
            )
            .await
            .unwrap();
            for statement in [
                "INSERT INTO t VALUES (1)",
                "DROP TABLE t",
                "START TRANSACTION READ WRITE",
                "/*!50700 SET SESSION transaction_read_only = 0 */",
            ] {
                let error = run(&read_only, statement).await.unwrap_err();
                assert_eq!(error.kind, ErrorKind::ReadOnly, "{statement}");
            }
            assert_eq!(rows(&read_only, "SELECT count(*) FROM t").await, [["0"]]);
        },
    );
}

#[test]
fn a_closed_connection_is_made_again_once() {
    with_database(
        "feather_reconnect",
        async |connection, settings, password| {
            let other = open(settings, password).await.unwrap();
            let id = rows(&connection, "SELECT CONNECTION_ID()").await;
            run(&other, &format!("KILL {}", id[0][0])).await.unwrap();
            tokio::time::sleep(Duration::from_millis(500)).await;
            // The first statement may be the one that finds out.
            let first = run(&connection, "SELECT 1").await;
            assert!(first.is_ok() || first.unwrap_err().kind == ErrorKind::ConnectionLost);
            assert_eq!(rows(&connection, "SELECT 1").await, [["1"]]);
        },
    );
}

#[test]
fn failures_to_connect_are_told_apart() {
    let Some((settings, password)) = server() else {
        return;
    };
    block_on(async {
        let error = open(settings.clone(), Some(Password::new("wrong")))
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, ErrorKind::WrongPassword);
        let error = open(in_database(&settings, "feather_missing"), password.clone())
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, ErrorKind::DatabaseNotFound);
        let nowhere = ConnectionSettings {
            location: Location::Server {
                hosts: vec![HostAddress::new("127.0.0.1", Some(1))],
                database: None,
            },
            ..settings.clone()
        };
        let error = open(nowhere, None).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::Unreachable);

        // The container signed its certificate itself, or it has none.
        let mut encrypted = settings;
        encrypted.tls.mode = TlsMode::VerifyFull;
        let error = open(encrypted.clone(), password.clone())
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, ErrorKind::Tls);
        encrypted.tls.mode = TlsMode::Require;
        match open(encrypted, password).await {
            Ok(connection) => assert_eq!(connection.server().is_encrypted, Some(true)),
            Err(error) => assert_eq!(error.kind, ErrorKind::Tls),
        }
    });
}

#[test]
fn edits_are_exact() {
    with_database("feather_edits", async |connection, _, _| {
        run(
            &connection,
            "CREATE TABLE t (
                id BIGINT AUTO_INCREMENT PRIMARY KEY, name VARCHAR(20), amount DECIMAL(12,4) DEFAULT 7,
                flags BIT(3), raw BLOB, at DATETIME, twice DECIMAL(13,4) AS (amount * 2) STORED
            )",
        )
        .await
        .unwrap();
        // Two keys that are the same number as a float.
        run(
            &connection,
            "INSERT INTO t (id, name, amount, flags, raw, at) VALUES
                (9007199254740992, 'a', 1.5, b'101', x'01', '2024-01-01 00:00:00'),
                (9007199254740993, 'b', NULL, NULL, NULL, NULL)",
        )
        .await
        .unwrap();
        let (target, result) = editable(&connection, "SELECT * FROM t ORDER BY id").await;
        let text = |text: &str| NewValue::Text(text.into());
        let first = RowChange::Update {
            row: result.rows[0].clone(),
            values: vec![
                (1, text("A")),
                (2, text("2.25")),
                (3, text("110")),
                (4, NewValue::Binary(vec![2, 3])),
                (5, NewValue::Null),
            ],
        };
        let changes = vec![
            first.clone(),
            RowChange::Insert {
                values: vec![(1, text("it's \\ new")), (2, NewValue::Default)],
            },
            RowChange::Delete {
                row: result.rows[1].clone(),
            },
        ];
        let written = submitted(connection.submit(target.clone(), changes).result().await);
        assert_eq!(
            written,
            [
                vec![
                    "9007199254740992",
                    "A",
                    "2.2500",
                    "110",
                    "0x0203",
                    "NULL",
                    "4.5000"
                ],
                vec![
                    "9007199254740994",
                    "it's \\ new",
                    "7.0000",
                    "NULL",
                    "NULL",
                    "NULL",
                    "14.0000"
                ],
                vec![],
            ]
        );

        let error = connection
            .submit(target.clone(), vec![first])
            .result()
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            SubmitError::Conflicts(conflicts)
                if conflicts.iter().map(|conflict| conflict.kind).eq([ConflictKind::Changed])
        ));

        // The same value again finds its row, although the server changes nothing.
        let result = crate::result(&connection, "SELECT * FROM t ORDER BY id").await;
        let same = RowChange::Update {
            row: result.rows[0].clone(),
            values: vec![(1, text("A"))],
        };
        submitted(connection.submit(target, vec![same]).result().await);
    });
}

#[test]
fn only_what_can_be_taken_back_is_changed_together() {
    with_database("feather_engines", async |connection, _, _| {
        for statement in [
            "CREATE TABLE t (id INT PRIMARY KEY) ENGINE = MyISAM",
            "CREATE TABLE no_key (a INT)",
        ] {
            run(&connection, statement).await.unwrap();
        }
        let (target, _) = editable(&connection, "SELECT * FROM t").await;
        let insert = |id: &str| RowChange::Insert {
            values: vec![(0, NewValue::Text(id.into()))],
        };
        assert!(
            connection
                .submit(target.clone(), vec![insert("1"), insert("2")])
                .result()
                .await
                .is_err()
        );
        submitted(connection.submit(target, vec![insert("1")]).result().await);
        assert_eq!(rows(&connection, "SELECT count(*) FROM t").await, [["1"]]);
        assert!(
            read_only_reason(&connection, "SELECT * FROM no_key")
                .await
                .contains("no primary key")
        );
    });
}

#[test]
fn the_schema_with_its_details() {
    with_database("feather_schema", async |connection, _, _| {
        for statement in [
            "CREATE TABLE users (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL COMMENT 'who') COMMENT 'people'",
            "CREATE TABLE orders (
                id INT PRIMARY KEY, user_id INT, UNIQUE KEY by_user (user_id),
                CONSTRAINT f FOREIGN KEY (user_id) REFERENCES users (id)
            )",
            "CREATE FUNCTION twice(a INT) RETURNS INT DETERMINISTIC NO SQL RETURN a * 2",
        ] {
            run(&connection, statement).await.unwrap();
        }
        let schema = "feather_schema";
        let cache = SchemaCache::new(Engine::MySql);
        cache.load_schemas(&connection).await.unwrap();
        cache.load_objects(&connection, schema).await.unwrap();
        cache.load_columns(&connection, schema).await.unwrap();
        cache
            .load_table(&connection, schema, "orders")
            .await
            .unwrap();
        let snapshot = cache.snapshot();
        assert_eq!(snapshot.default_schema.as_deref(), Some(schema));
        let routine = &snapshot
            .schema(schema)
            .unwrap()
            .objects
            .as_ref()
            .unwrap()
            .routines[0];
        assert_eq!(
            (routine.name.as_str(), routine.kind),
            ("twice", RoutineKind::Function)
        );
        let (_, users) = snapshot.table(None, "users").unwrap();
        assert_eq!(users.comment.as_deref(), Some("people"));
        let name = &users.columns.as_ref().unwrap()[1];
        assert_eq!(name.type_name, "varchar(20)");
        assert_eq!(name.comment.as_deref(), Some("who"));
        let (_, orders) = snapshot.table(None, "orders").unwrap();
        let details = orders.details.as_ref().unwrap();
        assert!(details.constraints.iter().any(|constraint| {
            constraint.kind == ConstraintKind::ForeignKey
                && constraint.definition
                    == "FOREIGN KEY (user_id) REFERENCES feather_schema.users (id)"
        }));
        assert!(
            details
                .indexes
                .iter()
                .any(|index| index.name == "by_user" && index.is_unique)
        );
        for object in [
            SchemaObject::Table("orders".into()),
            SchemaObject::Routine {
                name: "twice".into(),
                kind: RoutineKind::Function,
                arguments: String::new(),
            },
        ] {
            let text = feather_database::schema::definition(&connection, schema, &object)
                .await
                .unwrap();
            assert!(text.contains("CREATE"));
        }
    });
}

#[test]
fn an_analysis_and_a_diagram() {
    with_database("feather_analysis", async |connection, _, _| {
        run(&connection, "CREATE TABLE a (id int PRIMARY KEY)")
            .await
            .unwrap();
        run(
            &connection,
            "CREATE TABLE b (id int PRIMARY KEY, a int, FOREIGN KEY (a) REFERENCES a (id))",
        )
        .await
        .unwrap();
        let server = connection.server();
        let statement =
            feather_database::analyze_statement(server, "SELECT * FROM b JOIN a ON a.id = b.a")
                .unwrap();
        let answer = result(&connection, &statement).await;
        let plan = feather_database::read_analysis(server.engine, &answer.rows).unwrap();
        assert!(!plan.is_empty());
        let cache = SchemaCache::new(server.engine);
        let diagram = feather_database::read_diagram(&connection, &cache, "feather_analysis", None)
            .await
            .unwrap();
        assert_eq!(diagram.tables.len(), 2);
        assert_eq!(diagram.relations.len(), 1);
    });
}
