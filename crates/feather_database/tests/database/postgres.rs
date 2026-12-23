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
    let Ok(url) = std::env::var("FEATHER_TEST_POSTGRES_URL") else {
        eprintln!("skipped, because FEATHER_TEST_POSTGRES_URL is not set");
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

/// Runs a test in a schema of its own, which nothing of the last run is left in.
fn with_schema(
    name: &str,
    test: impl AsyncFnOnce(Connection, ConnectionSettings, Option<Password>),
) {
    let Some((mut settings, password)) = server() else {
        return;
    };
    block_on(async {
        let connection = open(settings.clone(), password.clone()).await.unwrap();
        run(
            &connection,
            &format!("DROP SCHEMA IF EXISTS {name} CASCADE"),
        )
        .await
        .unwrap();
        run(&connection, &format!("CREATE SCHEMA {name}"))
            .await
            .unwrap();
        settings.search_path = vec![name.to_string()];
        let connection = open(settings.clone(), password.clone()).await.unwrap();
        test(connection, settings, password).await;
    });
}

#[test]
fn values_are_the_text_of_the_server() {
    with_schema("feather_values", async |connection, _, _| {
        let result = result(
            &connection,
            "SELECT 12345678901234567890.123456789::numeric(40,9) AS n, 0.1::float8, 'NaN'::float8,
                true, NULL::text, ''::text, '\\x00ff'::bytea, '{a,NULL}'::text[], '{\"a\": 1}'::jsonb,
                '2024-02-29 12:00:00+00'::timestamptz AT TIME ZONE 'UTC', 'ab'::char(4)",
        )
        .await;
        assert_eq!(
            result.rows,
            [vec![
                CellValue::text("12345678901234567890.123456789"),
                CellValue::text("0.1"),
                CellValue::text("NaN"),
                CellValue::text("t"),
                CellValue::Null,
                CellValue::text(""),
                CellValue::Binary([0, 255].as_slice().into()),
                CellValue::text("{a,NULL}"),
                CellValue::text("{\"a\": 1}"),
                CellValue::text("2024-02-29 12:00:00"),
                CellValue::text("ab  "),
            ]]
        );
        let types: Vec<_> = result
            .columns
            .iter()
            .map(|column| column.type_name.as_deref().unwrap())
            .collect();
        assert_eq!(types[..3], ["numeric(40,9)", "float8", "float8"]);
        assert_eq!(types[7], "text[]");
        assert!(result.columns[0].is_numeric && result.columns[8].is_json);
    });
}

#[test]
fn notices_come_with_the_statement() {
    with_schema("feather_notices", async |connection, _, _| {
        let mut execution = start(
            &connection,
            "DO $$ BEGIN RAISE NOTICE 'hello'; RAISE WARNING 'careful'; END $$",
            RunOptions::default(),
        );
        let mut notices = Vec::new();
        while let Some(event) = execution.next().await {
            if let ExecutionEvent::Notice { notice, .. } = event {
                notices.push((notice.message, notice.is_warning));
            }
        }
        assert_eq!(
            notices,
            [("hello".to_string(), false), ("careful".to_string(), true)]
        );
    });
}

#[test]
fn an_error_has_its_place_and_its_code() {
    with_schema("feather_errors", async |connection, _, _| {
        let statement = "SELECT 'é', missing FROM pg_class";
        let error = run(&connection, statement).await.unwrap_err();
        assert_eq!(error.code.as_deref(), Some("42703"));
        assert_eq!(error.position, statement.find("missing"));
        let error = run(&connection, "COPY pg_class TO STDOUT")
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Unsupported);
        assert_eq!(rows(&connection, "SELECT 1").await, [["1"]]);
    });
}

#[test]
fn a_cancellation_reaches_the_server() {
    with_schema("feather_cancel", async |connection, settings, password| {
        let execution = start(
            &connection,
            "SELECT pg_sleep(60) /* feather_cancel */",
            RunOptions::default(),
        );
        let cancel = execution.cancel_handle();
        let collected = tokio::spawn(execution.collect());
        tokio::time::sleep(Duration::from_millis(500)).await;
        cancel.cancel();
        let error = tokio::time::timeout(Duration::from_secs(10), collected)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);

        drop(start(
            &connection,
            "SELECT pg_sleep(60) /* feather_cancel */",
            RunOptions::default(),
        ));
        assert_eq!(rows(&connection, "SELECT 1").await, [["1"]]);
        let other = open(settings, password).await.unwrap();
        assert_eq!(
            rows(
                &other,
                "SELECT count(*) FROM pg_stat_activity WHERE state = 'active'
                    AND query LIKE '%pg_sleep(60)%' AND pid <> pg_backend_pid()"
            )
            .await,
            [["0"]]
        );
    });
}

#[test]
fn the_row_limit_does_not_end_a_transaction() {
    with_schema("feather_limit", async |connection, _, _| {
        run(&connection, "CREATE TABLE t (a int)").await.unwrap();
        connection
            .set_transaction_mode(TransactionMode::Manual)
            .await
            .unwrap();
        run(&connection, "INSERT INTO t VALUES (1)").await.unwrap();
        // More than can be read and forgotten within the grace period.
        let results = start(
            &connection,
            "SELECT repeat('x', 1000) FROM pg_class a, pg_class b, pg_class c",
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
        connection.commit().await.unwrap();
        assert_eq!(rows(&connection, "SELECT count(*) FROM t").await, [["1"]]);
    });
}

#[test]
fn a_failed_transaction_has_to_be_rolled_back() {
    with_schema("feather_failed", async |connection, _, _| {
        run(&connection, "CREATE TABLE t (a int PRIMARY KEY)")
            .await
            .unwrap();
        run(&connection, "BEGIN").await.unwrap();
        run(&connection, "INSERT INTO t VALUES (1)").await.unwrap();
        assert!(run(&connection, "INSERT INTO t VALUES (1)").await.is_err());
        assert_eq!(
            connection.transaction_state().await.unwrap(),
            TransactionState::Failed
        );
        assert!(connection.commit().await.is_err());
        connection.roll_back().await.unwrap();
        assert_eq!(rows(&connection, "SELECT count(*) FROM t").await, [["0"]]);
    });
}

#[test]
fn a_read_only_data_source_cannot_write() {
    with_schema(
        "feather_read_only",
        async |connection, settings, password| {
            run(&connection, "CREATE TABLE t (a int PRIMARY KEY)")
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
                "SET default_transaction_read_only = off",
                "BEGIN READ WRITE",
                "SELECT set_config('default_transaction_read_only', 'off', false)",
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
    with_schema(
        "feather_reconnect",
        async |connection, settings, password| {
            let other = open(settings, password).await.unwrap();
            let end = async |connection: &Connection| {
                let id = rows(connection, "SELECT pg_backend_pid()").await;
                run(
                    &other,
                    &format!("SELECT pg_terminate_backend({})", id[0][0]),
                )
                .await
                .unwrap();
                tokio::time::sleep(Duration::from_millis(500)).await;
            };
            end(&connection).await;
            let mut execution = start(&connection, "SELECT 1", RunOptions::default());
            let mut warnings = 0;
            let mut row_count = 0;
            while let Some(event) = execution.next().await {
                match event {
                    ExecutionEvent::Notice { notice, .. } if notice.is_warning => warnings += 1,
                    ExecutionEvent::Rows { rows, .. } => row_count += rows.len(),
                    _ => {}
                }
            }
            assert!(warnings >= 1);
            assert_eq!(row_count, 1);

            run(&connection, "BEGIN").await.unwrap();
            end(&connection).await;
            let error = run(&connection, "SELECT 1").await.unwrap_err();
            assert_eq!(error.kind, ErrorKind::ConnectionLost);
            assert_eq!(
                connection.transaction_state().await.unwrap(),
                TransactionState::None
            );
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

        let at = |host: &str, port: u16, database: &str| ConnectionSettings {
            location: Location::Server {
                hosts: vec![HostAddress::new(host, Some(port))],
                database: Some(database.into()),
            },
            ..settings.clone()
        };
        let Location::Server { hosts, .. } = &settings.location else {
            panic!("the test server has no host");
        };
        let host = hosts[0].clone();
        let port = host.port.unwrap_or(5432);
        let error = open(at(&host.host, port, "feather_missing"), password.clone())
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, ErrorKind::DatabaseNotFound);
        assert!(error.message.contains("feather_missing"));

        let error = open(at("127.0.0.1", 1, "x"), None).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::Unreachable);
        let error = open(at("feather.invalid", 5432, "x"), None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.kind, ErrorKind::HostNotFound);

        // The container has no certificate.
        let mut encrypted = settings.clone();
        encrypted.tls.mode = TlsMode::VerifyFull;
        let error = open(encrypted, password).await.err().unwrap();
        assert_eq!(error.kind, ErrorKind::Tls);
    });
}

#[test]
fn edits_of_every_kind_of_value() {
    with_schema("feather_edits", async |connection, settings, password| {
        for statement in [
            "CREATE TYPE mood AS ENUM ('good', 'bad')",
            "CREATE TABLE t (
                id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
                flag boolean, code char(5), amount numeric(12,4) DEFAULT 7, data jsonb, raw bytea,
                tags text[], feeling mood, plain json, twice numeric GENERATED ALWAYS AS (amount * 2) STORED
            )",
            "INSERT INTO t (flag, code, amount, data, raw, tags, feeling, plain)
                VALUES (true, 'ab', 1.5, '{\"a\": 1}', '\\x01', '{x}', 'good', '{ }')",
            "INSERT INTO t (flag) VALUES (NULL)",
        ] {
            run(&connection, statement).await.unwrap();
        }
        let (target, result) = editable(&connection, "SELECT *, 1 AS one FROM t ORDER BY id").await;
        let text = |text: &str| NewValue::Text(text.into());
        let first = RowChange::Update {
            row: result.rows[0].clone(),
            values: vec![
                (1, text("false")),
                (2, text("abc")),
                (3, text("2.25")),
                (4, text("[1]")),
                (5, NewValue::Binary(vec![2, 3])),
                (6, text("{a,b}")),
                (7, text("bad")),
                (8, text("[ ]")),
            ],
        };
        let changes = vec![
            first.clone(),
            RowChange::Insert {
                values: vec![(1, text("t")), (3, NewValue::Default)],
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
                    "1", "f", "abc  ", "2.2500", "[1]", "0x0203", "{a,b}", "bad", "[ ]", "4.5000"
                ],
                vec![
                    "3", "t", "NULL", "7.0000", "NULL", "NULL", "NULL", "NULL", "NULL", "14.0000"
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

        // A value that is too long is refused and not cut.
        let result = crate::result(&connection, "SELECT *, 1 AS one FROM t ORDER BY id").await;
        let too_long = RowChange::Update {
            row: result.rows[0].clone(),
            values: vec![(2, text("abcdefgh"))],
        };
        assert!(
            connection
                .submit(target.clone(), vec![too_long])
                .result()
                .await
                .is_err()
        );

        // Somebody holds the row, and the user does not want to wait for it.
        let other = open(settings, password).await.unwrap();
        run(&other, "BEGIN").await.unwrap();
        run(&other, "UPDATE t SET flag = flag WHERE id = 1")
            .await
            .unwrap();
        let blocked = RowChange::Update {
            row: result.rows[0].clone(),
            values: vec![(1, NewValue::Null)],
        };
        let mut submission = connection.submit(target, vec![blocked]);
        tokio::time::sleep(Duration::from_millis(300)).await;
        submission.cancel();
        assert!(matches!(
            submission.result().await.unwrap_err(),
            SubmitError::Failed { error, .. } if error.kind == ErrorKind::Cancelled
        ));
        assert_eq!(
            connection.transaction_state().await.unwrap(),
            TransactionState::None
        );
    });
}

#[test]
fn only_a_table_with_a_key_can_be_edited() {
    with_schema("feather_keys", async |connection, _, _| {
        for statement in [
            "CREATE TABLE no_key (a int)",
            "CREATE TABLE a (id int PRIMARY KEY, code int NOT NULL UNIQUE, name text)",
            "CREATE TABLE b (id int PRIMARY KEY)",
            "CREATE VIEW v AS SELECT * FROM a",
        ] {
            run(&connection, statement).await.unwrap();
        }
        for (statement, reason) in [
            ("SELECT * FROM no_key", "no primary key"),
            ("SELECT * FROM v", "view"),
            ("SELECT * FROM a, b", "more than one table"),
            ("SELECT name FROM a", "must show the key"),
            ("SELECT 1", "columns of a table"),
        ] {
            let actual = read_only_reason(&connection, statement).await;
            assert!(actual.contains(reason), "{statement}: {actual}");
        }
        let (target, _) = editable(&connection, "SELECT name AS x, code FROM a").await;
        let key: Vec<_> = target
            .columns
            .iter()
            .filter(|column| column.is_key)
            .map(|column| column.name.as_str())
            .collect();
        assert_eq!(key, ["code"]);
    });
}

#[test]
fn the_schema_with_its_details() {
    with_schema("feather_schema", async |connection, _, _| {
        for statement in [
            "CREATE TABLE users (id int PRIMARY KEY, name varchar(20) NOT NULL DEFAULT 'x')",
            "COMMENT ON TABLE users IS 'people'",
            "CREATE TABLE orders (
                id int PRIMARY KEY, user_id int REFERENCES users (id), CHECK (id > 0)
            )",
            "CREATE INDEX by_user ON orders (user_id)",
            "CREATE FUNCTION twice(a int) RETURNS int LANGUAGE sql AS 'SELECT a * 2'",
            "CREATE TYPE mood AS ENUM ('good', 'bad')",
            "CREATE SEQUENCE counter",
        ] {
            run(&connection, statement).await.unwrap();
        }
        let schema = "feather_schema";
        let cache = SchemaCache::new(Engine::PostgreSql);
        cache.load_schemas(&connection).await.unwrap();
        cache.load_objects(&connection, schema).await.unwrap();
        cache.load_columns(&connection, schema).await.unwrap();
        cache
            .load_table(&connection, schema, "orders")
            .await
            .unwrap();
        let snapshot = cache.snapshot();
        assert_eq!(snapshot.default_schema.as_deref(), Some(schema));
        let objects = snapshot.schema(schema).unwrap().objects.clone().unwrap();
        assert_eq!(objects.sequences, ["counter"]);
        assert_eq!(
            objects.enums,
            [(
                "mood".to_string(),
                vec!["good".to_string(), "bad".to_string()]
            )]
        );
        let routine = &objects.routines[0];
        assert_eq!(
            (
                routine.name.as_str(),
                routine.kind,
                routine.arguments.as_str()
            ),
            ("twice", RoutineKind::Function, "a integer")
        );
        let (_, users) = snapshot.table(None, "users").unwrap();
        assert_eq!(users.comment.as_deref(), Some("people"));
        let name = &users.columns.as_ref().unwrap()[1];
        assert_eq!(name.type_name, "character varying(20)");
        assert!(!name.is_nullable && name.default.is_some());
        let (_, orders) = snapshot.table(None, "orders").unwrap();
        let details = orders.details.as_ref().unwrap();
        let kinds: Vec<_> = details
            .constraints
            .iter()
            .map(|constraint| constraint.kind)
            .collect();
        assert_eq!(kinds[0], ConstraintKind::PrimaryKey);
        assert!(
            kinds.contains(&ConstraintKind::ForeignKey) && kinds.contains(&ConstraintKind::Check)
        );
        assert!(details.indexes.iter().any(|index| index.name == "by_user"));

        let definition = async |object| {
            feather_database::schema::definition(&connection, schema, &object)
                .await
                .unwrap()
        };
        let text = definition(SchemaObject::Table("orders".into())).await;
        assert!(text.contains("FOREIGN KEY (user_id)") && text.contains("CREATE INDEX by_user"));
        let text = definition(SchemaObject::Routine {
            name: "twice".into(),
            kind: RoutineKind::Function,
            arguments: "a integer".into(),
        })
        .await;
        assert!(text.contains("SELECT a * 2"));
    });
}

#[test]
fn an_analysis_runs_the_statement_unless_the_source_is_read_only() {
    with_schema(
        "feather_analysis",
        async |connection, settings, password| {
            run(&connection, "CREATE TABLE t (id int PRIMARY KEY)")
                .await
                .unwrap();
            run(&connection, "INSERT INTO t VALUES (1), (2)")
                .await
                .unwrap();
            let statement = feather_database::analyze_statement(
                connection.server(),
                "DELETE FROM t WHERE id = 1",
            )
            .unwrap();
            let mut read_only = settings.clone();
            read_only.read_only = true;
            let read_only = open(read_only, password).await.unwrap();
            assert!(run(&read_only, &statement).await.is_err());
            let answer = result(&connection, &statement).await;
            let plan = feather_database::read_analysis(Engine::PostgreSql, &answer.rows).unwrap();
            assert!(
                plan[0]
                    .details
                    .iter()
                    .any(|(name, _)| name == "execution time (ms)"),
                "{plan:?}"
            );
            assert_eq!(rows(&connection, "SELECT id FROM t").await, [["2"]]);
        },
    );
}

#[test]
fn a_diagram_has_the_keys_of_the_whole_schema() {
    with_schema("feather_diagram", async |connection, _, _| {
        run(&connection, "CREATE TABLE a (id int PRIMARY KEY)")
            .await
            .unwrap();
        run(
            &connection,
            "CREATE TABLE b (id int PRIMARY KEY, a int REFERENCES a)",
        )
        .await
        .unwrap();
        let cache = SchemaCache::new(Engine::PostgreSql);
        let diagram = feather_database::read_diagram(&connection, &cache, "feather_diagram", None)
            .await
            .unwrap();
        assert_eq!(diagram.tables.len(), 2);
        assert_eq!(diagram.relations.len(), 1);
    });
}
