use crate::{
    CellValue, Classification, ConnectionSettings, DatabaseError, Engine, ErrorKind, Location,
    ResultColumn, RowChange, ServerInfo, StatementKind, TransactionState,
    connection::{Canceller, ChangedRows, Driver, Flow, ResultSink, TextRow},
    edits::{self, EditTarget, Parameter, Query},
    error::Result,
    statements::{SelectedColumn, single_table_select},
    value::ColumnOrigin,
};
use futures::future::BoxFuture;
use rusqlite::{
    Batch, Connection, ErrorCode, OpenFlags, Statement, params_from_iter,
    types::{Value, ValueRef},
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long a statement waits for a lock of another program.
const LOCK_LIMIT: Duration = Duration::from_secs(5);
const LOCK_POLL: Duration = Duration::from_millis(25);
/// How many steps SQLite takes before it looks at the cancellation again.
const PROGRESS_STEPS: i32 = 1000;

/// Blocks the thread it runs on, which is why it has one of its own.
pub(crate) struct SqliteDriver {
    settings: ConnectionSettings,
    connection: Option<Connection>,
    server: ServerInfo,
}

impl SqliteDriver {
    pub fn open(settings: ConnectionSettings) -> Result<Self> {
        let connection = open(&settings)?;
        Ok(Self {
            settings,
            connection: Some(connection),
            server: ServerInfo {
                engine: Engine::Sqlite,
                version: rusqlite::version().to_string(),
                version_number: rusqlite::version_number().unsigned_abs(),
                default_schema: Some("main".to_string()),
                time_zone: None,
                is_encrypted: None,
            },
        })
    }

    fn connection(&self) -> Result<&Connection> {
        self.connection
            .as_ref()
            .ok_or_else(DatabaseError::connection_lost)
    }

    fn query(&self, query: &Query) -> Result<Vec<Vec<CellValue>>> {
        let connection = self.connection()?;
        retry_while_locked(None, || {
            let mut statement = connection.prepare(&query.sql)?;
            let count = statement.column_count();
            let mut rows =
                statement.query(params_from_iter(query.parameters.iter().map(value_of)))?;
            let mut result: Vec<Vec<CellValue>> = Vec::new();
            while let Some(row) = rows.next()? {
                result.push(
                    (0..count)
                        .map(|index| Ok(cell(row.get_ref(index)?, usize::MAX)))
                        .collect::<rusqlite::Result<_>>()?,
                );
            }
            Ok(result)
        })
        .map_err(|error| statement_error(error, &query.sql))
    }
}

fn open(settings: &ConnectionSettings) -> Result<Connection> {
    let path = match &settings.location {
        Location::File(path) => path,
        Location::Memory => {
            return Connection::open_in_memory().map_err(|error| statement_error(error, ""));
        }
        Location::Server { .. } => {
            return Err(DatabaseError::new(
                ErrorKind::Settings,
                "A SQLite data source needs a file.",
            ));
        }
    };
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => {
            return Err(DatabaseError::new(
                ErrorKind::NotADatabase,
                format!("{} is not a file.", path.display()),
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(DatabaseError::new(
                ErrorKind::FileMissing,
                format!(
                    "The file {} does not exist. Feather does not create a database by itself.",
                    path.display()
                ),
            ));
        }
        Err(error) => {
            return Err(DatabaseError::new(
                ErrorKind::AccessDenied,
                format!("The file {} cannot be read.", path.display()),
            )
            .with_detail(error));
        }
    }
    // Without SQLITE_OPEN_CREATE, so that a file that disappears just now is not made again empty.
    let access = if settings.read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let connection = Connection::open_with_flags(path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .map_err(|error| open_error(error, path))?;
    // Feather waits for a lock itself, because SQLite's own waiting cannot be cancelled.
    connection
        .busy_timeout(Duration::ZERO)
        .map_err(|error| open_error(error, path))?;
    // Opening reads nothing yet. This finds out whether the file is a database.
    retry_while_locked(None, || {
        connection.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
    })
    .map_err(|error| open_error(error, path))?;
    Ok(connection)
}

impl Driver for SqliteDriver {
    // Takes the lock for writing at the start. Two transactions that start by reading and then
    // want to write would wait for each other.
    const BEGIN_WRITING: &'static str = "BEGIN IMMEDIATE";

    fn delay(_: Duration) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }

    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn canceller(&self) -> Canceller {
        // The run looks at the flag of the cancellation itself.
        Arc::new(|| None)
    }

    async fn run(
        &mut self,
        statement: &str,
        classification: Classification,
        sink: &mut ResultSink,
    ) -> Result<()> {
        let connection = self.connection()?;
        let flag = sink.cancel_flag();
        connection.progress_handler(
            PROGRESS_STEPS,
            Some({
                let flag = flag.clone();
                move || flag.load(Ordering::SeqCst)
            }),
        );
        let result = run_statements(connection, statement, classification, sink, &flag).await;
        connection.progress_handler(0, None::<fn() -> bool>);
        // Waiting for a lock ends with the error of the lock.
        result.map_err(|error| {
            if sink.is_cancelled() {
                DatabaseError::cancelled()
            } else {
                error
            }
        })
    }

    async fn execute(&mut self, sql: &str) -> Result<()> {
        let connection = self.connection()?;
        retry_while_locked(None, || connection.execute_batch(sql))
            .map_err(|error| statement_error(error, sql))
    }

    async fn fetch(&mut self, sql: &str) -> Result<Vec<TextRow>> {
        let rows = self.query(&Query {
            sql: sql.to_string(),
            parameters: Vec::new(),
        })?;
        Ok(rows
            .into_iter()
            .map(|row| {
                TextRow(
                    row.iter()
                        .map(|value| value.display().map(|text| text.into_owned()))
                        .collect(),
                )
            })
            .collect())
    }

    async fn change(&mut self, target: &EditTarget, change: &RowChange) -> Result<ChangedRows> {
        let rows = self.query(&edits::change_query(target, change)?)?;
        Ok(ChangedRows {
            count: rows.len() as u64,
            row: rows
                .into_iter()
                .next()
                .filter(|_| !matches!(change, RowChange::Delete { .. }))
                .map(|row| edited_row(target, row)),
        })
    }

    async fn current_row(
        &mut self,
        target: &EditTarget,
        row: &[CellValue],
    ) -> Result<Option<Vec<(usize, CellValue)>>> {
        Ok(self
            .query(&edits::current_row_query(target, row)?)?
            .into_iter()
            .next()
            .map(|row| edited_row(target, row)))
    }

    fn transaction(&self) -> TransactionState {
        match &self.connection {
            Some(connection) if !connection.is_autocommit() => TransactionState::Open,
            _ => TransactionState::None,
        }
    }

    fn is_closed(&mut self) -> bool {
        self.connection.is_none()
    }

    async fn probe(&mut self) -> bool {
        self.connection.is_some()
    }

    async fn reconnect(&mut self) -> Result<()> {
        self.connection = None;
        self.connection = Some(open(&self.settings)?);
        Ok(())
    }

    async fn settle(&mut self) {}

    fn abandon(&mut self) {
        self.connection = None;
    }
}

async fn run_statements(
    connection: &Connection,
    source: &str,
    classification: Classification,
    sink: &mut ResultSink,
    cancel: &AtomicBool,
) -> Result<()> {
    let failure = |error| statement_error(error, source);
    // `prepare` reads one statement and ignores the text after it without a word.
    let mut batch = Batch::new(connection, source);
    while let Some(mut statement) =
        retry_while_locked(Some(cancel), || batch.next()).map_err(failure)?
    {
        let changes_before = connection.total_changes();
        let affected_rows = || {
            (classification.kind == StatementKind::Write).then(|| {
                if connection.total_changes() == changes_before {
                    0
                } else {
                    connection.changes()
                }
            })
        };
        if statement.column_count() == 0 {
            retry_while_locked(Some(cancel), || statement.execute([])).map_err(failure)?;
            sink.finish_result(affected_rows()).await;
            continue;
        }

        let columns = result_columns(&statement, source);
        let count = columns.len();
        let limit = sink.cell_limit();
        sink.columns(columns).await;
        let mut has_rows = false;
        let started = Instant::now();
        'attempts: loop {
            let mut rows = statement.query([]).map_err(failure)?;
            loop {
                match rows.next() {
                    Ok(Some(row)) => {
                        has_rows = true;
                        let values = (0..count)
                            .map(|index| Ok(cell(row.get_ref(index)?, limit)))
                            .collect::<rusqlite::Result<Vec<_>>>()
                            .map_err(failure)?;
                        if sink.row(values).await == Flow::Stop {
                            if sink.is_cancelled() {
                                return Err(DatabaseError::cancelled());
                            }
                            break 'attempts;
                        }
                    }
                    Ok(None) => break 'attempts,
                    // Before the first row nothing has happened, so the statement can start again.
                    Err(error)
                        if !has_rows
                            && is_locked(&error)
                            && started.elapsed() < LOCK_LIMIT
                            && !cancel.load(Ordering::SeqCst) =>
                    {
                        std::thread::sleep(LOCK_POLL);
                        continue 'attempts;
                    }
                    Err(error) => return Err(failure(error)),
                }
            }
        }
        sink.finish_result(affected_rows()).await;
    }
    Ok(())
}

fn retry_while_locked<T>(
    cancel: Option<&AtomicBool>,
    mut action: impl FnMut() -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let started = Instant::now();
    loop {
        match action() {
            Err(error)
                if is_locked(&error)
                    && started.elapsed() < LOCK_LIMIT
                    && !cancel.is_some_and(|cancel| cancel.load(Ordering::SeqCst)) =>
            {
                std::thread::sleep(LOCK_POLL);
            }
            result => return result,
        }
    }
}

fn is_locked(error: &rusqlite::Error) -> bool {
    matches!(
        error.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

fn result_columns(statement: &Statement<'_>, source: &str) -> Vec<ResultColumn> {
    let mut columns: Vec<ResultColumn> = statement
        .columns()
        .iter()
        .map(|column| ResultColumn {
            type_name: column.decl_type().map(Arc::from),
            is_numeric: column.decl_type().is_some_and(is_numeric),
            ..ResultColumn::new(column.name())
        })
        .collect();
    let Some(select) = single_table_select(source, Engine::Sqlite) else {
        return columns;
    };
    let stars = select
        .columns
        .iter()
        .filter(|column| **column == SelectedColumn::All)
        .count();
    let Some(columns_of_star) = columns
        .len()
        .checked_sub(select.columns.len() - stars)
        .filter(|_| stars <= 1)
    else {
        return columns;
    };
    let mut rest = columns.iter_mut();
    for selected in &select.columns {
        let count = if *selected == SelectedColumn::All {
            columns_of_star
        } else {
            1
        };
        for column in rest.by_ref().take(count) {
            let name: Arc<str> = match selected {
                SelectedColumn::All => column.name.clone(),
                SelectedColumn::Named(name) => name.as_str().into(),
                SelectedColumn::Computed => continue,
            };
            column.origin = Some(ColumnOrigin::Named {
                schema: select.schema.as_deref().map(Arc::from),
                table: select.table.as_str().into(),
                column: name,
            });
        }
    }
    columns
}

/// The rules by which SQLite gives a column its affinity, for the numbers among them.
pub(crate) fn is_numeric(declared: &str) -> bool {
    let declared = declared.to_ascii_uppercase();
    declared.contains("INT")
        || ["REAL", "FLOA", "DOUB", "NUM", "DEC"]
            .iter()
            .any(|part| declared.contains(part))
            && !["CHAR", "CLOB", "TEXT", "BLOB"]
                .iter()
                .any(|part| declared.contains(part))
}

fn edited_row(target: &EditTarget, row: Vec<CellValue>) -> Vec<(usize, CellValue)> {
    target
        .columns
        .iter()
        .map(|column| column.result_index)
        .zip(row)
        .collect()
}

fn cell(value: ValueRef<'_>, limit: usize) -> CellValue {
    match value {
        ValueRef::Null => CellValue::Null,
        ValueRef::Integer(number) => CellValue::Number(number.to_string().into()),
        ValueRef::Real(number) => CellValue::Number(real_text(number).into()),
        ValueRef::Text(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) => CellValue::from_text(text, limit),
            Err(_) => CellValue::from_bytes(bytes, limit),
        },
        ValueRef::Blob(bytes) => CellValue::from_bytes(bytes, limit),
    }
}

/// The shortest text that is this number again, and that SQL reads as a float.
fn real_text(number: f64) -> String {
    if number.is_infinite() {
        let text = if number > 0.0 { "9e999" } else { "-9e999" };
        text.to_string()
    } else {
        format!("{number:?}")
    }
}

fn value_of(parameter: &Parameter) -> Value {
    match parameter {
        Parameter::Null => Value::Null,
        Parameter::Text(text) => Value::Text(text.clone()),
        Parameter::Integer(number) => Value::Integer(*number),
        Parameter::Unsigned(number) => match i64::try_from(*number) {
            Ok(number) => Value::Integer(number),
            Err(_) => Value::Text(number.to_string()),
        },
        Parameter::Real(number) => Value::Real(*number),
        Parameter::Binary(bytes) => Value::Blob(bytes.clone()),
    }
}

fn open_error(error: rusqlite::Error, path: &Path) -> DatabaseError {
    let path = path.display();
    let (kind, message) = match error.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => (
            ErrorKind::FileLocked,
            format!("Another program has locked {path}. Close it there and try again."),
        ),
        Some(ErrorCode::NotADatabase) => (
            ErrorKind::NotADatabase,
            format!("{path} is not a SQLite database, or it is encrypted."),
        ),
        Some(ErrorCode::DatabaseCorrupt) => (
            ErrorKind::NotADatabase,
            format!("{path} is a damaged SQLite database."),
        ),
        Some(ErrorCode::PermissionDenied | ErrorCode::CannotOpen) => (
            ErrorKind::AccessDenied,
            format!(
                "{path} cannot be opened. SQLite needs to read the file and, for some databases, to write next to it."
            ),
        ),
        _ => (ErrorKind::Local, format!("{path} cannot be opened.")),
    };
    DatabaseError::new(kind, message).with_detail(error)
}

fn statement_error(error: rusqlite::Error, statement: &str) -> DatabaseError {
    match error {
        rusqlite::Error::SqlInputError {
            error,
            msg,
            sql,
            offset,
        } => {
            // `sql` is what was left of the text when this statement began.
            let start = statement.len().saturating_sub(sql.len());
            DatabaseError {
                code: Some(error.extended_code.to_string()),
                position: usize::try_from(offset).ok().map(|offset| start + offset),
                ..DatabaseError::new(ErrorKind::Statement, msg)
            }
        }
        rusqlite::Error::SqliteFailure(error, message) => {
            let message = message.unwrap_or_else(|| error.to_string());
            let (kind, message) = match error.code {
                ErrorCode::OperationInterrupted => return DatabaseError::cancelled(),
                ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked => (
                    ErrorKind::FileLocked,
                    "Another connection or program has locked the database.".to_string(),
                ),
                ErrorCode::ReadOnly => (ErrorKind::ReadOnly, message),
                ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt => {
                    (ErrorKind::NotADatabase, message)
                }
                ErrorCode::CannotOpen => (ErrorKind::AccessDenied, message),
                _ => (ErrorKind::Statement, message),
            };
            DatabaseError {
                code: Some(error.extended_code.to_string()),
                ..DatabaseError::new(kind, message)
            }
        }
        rusqlite::Error::InvalidParameterCount(..) => DatabaseError::new(
            ErrorKind::Unsupported,
            "The statement has parameters, and Feather cannot ask for their values yet.",
        ),
        error => DatabaseError::new(ErrorKind::Statement, error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_keep_every_digit() {
        assert_eq!(real_text(1.0), "1.0");
        assert_eq!(real_text(0.1), "0.1");
        assert_eq!(real_text(1e300), "1e300");
        assert_eq!(real_text(f64::NEG_INFINITY), "-9e999");
        assert_eq!(
            cell(ValueRef::Integer(i64::MAX), 1),
            CellValue::Number("9223372036854775807".into())
        );
    }

    #[test]
    fn columns_know_where_they_come_from() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch("CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT)")
            .unwrap();
        let columns = |sql: &str| {
            let statement = connection.prepare(sql).unwrap();
            result_columns(&statement, sql)
                .into_iter()
                .map(|column| match column.origin {
                    Some(ColumnOrigin::Named { column, .. }) => Some(column.to_string()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            columns("SELECT rowid, *, 1 + 1 FROM t"),
            [Some("rowid"), Some("id"), Some("name"), None].map(|name| name.map(str::to_string))
        );
        assert_eq!(
            columns("SELECT name AS id FROM t"),
            [Some("name".to_string())]
        );
        assert_eq!(columns("SELECT count(*) FROM t"), [None::<String>]);
    }

    #[test]
    fn affinity_of_numbers() {
        for declared in ["INTEGER", "bigint", "REAL", "DECIMAL(10,2)", "DOUBLE"] {
            assert!(is_numeric(declared), "{declared}");
        }
        for declared in ["TEXT", "VARCHAR(20)", "BLOB", "DATE"] {
            assert!(!is_numeric(declared), "{declared}");
        }
    }
}
