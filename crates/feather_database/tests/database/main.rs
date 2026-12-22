//! Runs the engine against real databases. SQLite is always there. The others run when
//! `FEATHER_TEST_POSTGRES_URL` or `FEATHER_TEST_MYSQL_URL` hold a JDBC URL with `user` and
//! `password`; the MySQL tests work with MariaDB as well.

use feather_database::{
    CellValue, Connection, DatabaseError, EditTarget, Editability, Execution, ResultSet,
    RunOptions, SubmitError, SubmittedRow,
};
use std::sync::Arc;

mod mysql;
mod postgres;
mod sqlite;

fn block_on<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

fn confirmed() -> RunOptions {
    RunOptions {
        is_confirmed: true,
        ..RunOptions::default()
    }
}

fn start(connection: &Connection, statement: &str, options: RunOptions) -> Execution {
    connection
        .execute(vec![statement.to_string()], options)
        .unwrap()
}

async fn run(connection: &Connection, statement: &str) -> Result<Vec<ResultSet>, DatabaseError> {
    start(connection, statement, confirmed()).collect().await
}

/// The only result of a statement.
async fn result(connection: &Connection, statement: &str) -> ResultSet {
    let mut results = run(connection, statement).await.unwrap();
    assert_eq!(results.len(), 1, "{statement}");
    results.remove(0)
}

/// The rows of a statement as they are shown, with `NULL` for NULL.
async fn rows(connection: &Connection, statement: &str) -> Vec<Vec<String>> {
    result(connection, statement)
        .await
        .rows
        .iter()
        .map(|row| row.iter().map(shown).collect())
        .collect()
}

fn shown(value: &CellValue) -> String {
    match value.display() {
        Some(text) => text.into_owned(),
        None => "NULL".to_string(),
    }
}

async fn editable(connection: &Connection, statement: &str) -> (Arc<EditTarget>, ResultSet) {
    let result = result(connection, statement).await;
    match connection.edit_target(&result.columns).await.unwrap() {
        Editability::Editable(target) => (target, result),
        Editability::ReadOnly(reason) => panic!("{statement}: {reason}"),
    }
}

async fn read_only_reason(connection: &Connection, statement: &str) -> String {
    let result = result(connection, statement).await;
    match connection.edit_target(&result.columns).await.unwrap() {
        Editability::Editable(_) => panic!("{statement} can be edited"),
        Editability::ReadOnly(reason) => reason,
    }
}

fn submitted(result: Result<Vec<SubmittedRow>, SubmitError>) -> Vec<Vec<String>> {
    result
        .unwrap()
        .into_iter()
        .map(|row| {
            row.values
                .unwrap_or_default()
                .iter()
                .map(|(_, value)| shown(value))
                .collect()
        })
        .collect()
}
