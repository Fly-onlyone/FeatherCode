use crate::{
    CellValue, Classification, ConnectionSettings, DatabaseError, Engine, ErrorKind, Password,
    ResultColumn, RowChange, ServerInfo, StatementKind, TlsMode, TransactionState,
    connection::{Canceller, ChangedRows, Driver, Flow, Notice, ResultSink, TextRow},
    edits::{self, EditTarget, Parameter},
    error::Result,
    network::{Route, describe_hosts, is_worth_another_host},
    ssh::SshTunnel,
    statements::{TransactionAction, classify},
    tls,
    value::ColumnOrigin,
};
use futures::{FutureExt as _, future::BoxFuture};
use mysql_async::{
    Column, Conn, DriverError, IoError, Opts, OptsBuilder, QueryResult, TextProtocol, TlsError,
    Value,
    consts::{ColumnFlags, ColumnType, StatusFlags},
    prelude::Queryable as _,
};
use std::{sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    time::{Instant, timeout},
};

const PROBE_LIMIT: Duration = Duration::from_secs(5);
const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(60);
/// How long Feather reads and forgets the rows above the limit before it cancels the query, which
/// most queries do not need.
const DRAIN_LIMIT: Duration = Duration::from_secs(1);
const QUERY_INTERRUPTED: u16 = 1317;
/// The number of the `binary` character set, which marks bytes that are no text.
const BINARY_CHARACTER_SET: u16 = 63;

pub(crate) struct MySqlDriver {
    settings: ConnectionSettings,
    password: Option<Password>,
    session: Option<MySqlSession>,
    server: ServerInfo,
    transaction: TransactionState,
}

struct MySqlSession {
    connection: Conn,
    tunnel: Option<SshTunnel>,
}

impl MySqlDriver {
    pub async fn open(settings: ConnectionSettings, password: Option<Password>) -> Result<Self> {
        let (session, server) = connect(&settings, password.as_ref()).await?;
        Ok(Self {
            settings,
            password,
            session: Some(session),
            server,
            transaction: TransactionState::None,
        })
    }

    fn connection(&mut self) -> Result<&mut Conn> {
        match &mut self.session {
            Some(session) => Ok(&mut session.connection),
            None => Err(DatabaseError::connection_lost()),
        }
    }

    /// The server says in each answer whether a transaction is open, but not in an error.
    fn follow_transaction(&mut self, kind: StatementKind, error: Option<&DatabaseError>) {
        let status = self
            .session
            .as_ref()
            .and_then(|session| session.connection.last_ok_packet())
            .map(|packet| packet.status_flags());
        self.transaction = match (error, status) {
            // A deadlock: the server has rolled everything back.
            (Some(error), _) if error.code.as_deref() == Some("1213") => TransactionState::None,
            (Some(_), _) => self.transaction,
            (None, Some(status)) if status.contains(StatusFlags::SERVER_STATUS_IN_TRANS) => {
                TransactionState::Open
            }
            (None, Some(_)) => TransactionState::None,
            // After a query that Feather stopped at the row limit there is no answer to look at.
            (None, None) => match kind {
                StatementKind::Transaction(TransactionAction::End) => TransactionState::None,
                _ => self.transaction,
            },
        };
    }

    async fn run_statement(
        &mut self,
        statement: &str,
        classification: Classification,
        sink: &mut ResultSink,
    ) -> Result<()> {
        let opts = self.connection()?.opts().clone();
        let connection = self.connection()?;
        let connection_id = connection.id();
        let mut result = connection
            .query_iter(statement)
            .await
            .map_err(statement_error)?;
        let mut warnings = 0;
        while let Some(columns) = result.columns() {
            if columns.is_empty() {
                let affected = result.affected_rows();
                warnings += u32::from(result.warnings());
                let info = result.info().into_owned();
                if !info.is_empty() {
                    sink.notice(Notice {
                        is_warning: false,
                        message: info,
                        detail: None,
                    })
                    .await;
                }
                let changes = matches!(
                    classification.kind,
                    StatementKind::Write | StatementKind::Other
                );
                sink.finish_result(changes.then_some(affected)).await;
                // Goes on to the next result, because this one has no rows.
                result.next().await.map_err(statement_error)?;
                continue;
            }
            sink.columns(columns.iter().map(result_column).collect())
                .await;
            let limit = sink.cell_limit();
            while let Some(row) = result.next().await.map_err(statement_error)? {
                let values = columns
                    .iter()
                    .zip(row.unwrap_raw())
                    .map(|(column, value)| cell(column, value.unwrap_or(Value::NULL), limit))
                    .collect();
                if sink.row(values).await == Flow::Stop {
                    let stopped = drain(&mut result, &opts, connection_id, classification).await;
                    drop(result);
                    if sink.is_cancelled() {
                        return Err(DatabaseError::cancelled());
                    }
                    if stopped? {
                        // The query ended first, so the cancellation may still be on its way.
                        self.settle().await;
                    }
                    sink.finish_result(None).await;
                    return Ok(());
                }
            }
            warnings += u32::from(result.warnings());
            sink.finish_result(None).await;
        }
        // An error in place of a later result waits here.
        result.next().await.map_err(statement_error)?;
        drop(result);
        if warnings > 0 {
            for row in fetch(self.connection()?, "SHOW WARNINGS").await? {
                sink.notice(Notice {
                    is_warning: row.text(0) != "Note",
                    message: row.text(2),
                    detail: row.optional(1).map(|code| format!("Code {code}")),
                })
                .await;
            }
        }
        Ok(())
    }

    /// Reads a row in the text protocol, so that it looks like the rows of the grid.
    async fn read_row(&mut self, sql: &str) -> Result<Option<Vec<CellValue>>> {
        let mut result = self
            .connection()?
            .query_iter(sql)
            .await
            .map_err(statement_error)?;
        let columns = result.columns().unwrap_or_default();
        let row = result.next().await.map_err(statement_error)?;
        result.drop_result().await.map_err(statement_error)?;
        Ok(row.map(|row| {
            columns
                .iter()
                .zip(row.unwrap_raw())
                .map(|(column, value)| cell(column, value.unwrap_or(Value::NULL), usize::MAX))
                .collect()
        }))
    }
}

impl Driver for MySqlDriver {
    const BEGIN_WRITING: &'static str = "BEGIN";

    fn delay(duration: Duration) -> BoxFuture<'static, ()> {
        async move { tokio::time::sleep(duration).await }.boxed()
    }

    fn server(&self) -> &ServerInfo {
        &self.server
    }

    fn canceller(&self) -> Canceller {
        let target = self
            .session
            .as_ref()
            .map(|session| (session.connection.opts().clone(), session.connection.id()));
        let runtime = Handle::current();
        Arc::new(move || {
            let (opts, connection_id) = target.clone()?;
            Some(runtime.spawn(async move {
                // When this fails, the server does not react either, and the caller handles that.
                kill_query(opts, connection_id).await.ok();
            }))
        })
    }

    async fn run(
        &mut self,
        statement: &str,
        classification: Classification,
        sink: &mut ResultSink,
    ) -> Result<()> {
        if self.settings.read_only && self.transaction == TransactionState::None {
            self.execute("SET SESSION TRANSACTION READ ONLY").await?;
        }
        let result = self.run_statement(statement, classification, sink).await;
        self.follow_transaction(classification.kind, result.as_ref().err());
        result
    }

    async fn execute(&mut self, sql: &str) -> Result<()> {
        let result = self
            .connection()?
            .query_drop(sql)
            .await
            .map_err(statement_error);
        let kind = classify(sql, self.server.engine).kind;
        self.follow_transaction(kind, result.as_ref().err());
        result
    }

    async fn fetch(&mut self, sql: &str) -> Result<Vec<TextRow>> {
        fetch(self.connection()?, sql).await
    }

    async fn change(&mut self, target: &EditTarget, change: &RowChange) -> Result<ChangedRows> {
        let query = edits::change_query(target, change)?;
        let parameters: Vec<Value> = query.parameters.iter().map(value_of).collect();
        let connection = self.connection()?;
        let (count, inserted_id) = {
            let result = connection
                .exec_iter(query.sql.as_str(), parameters)
                .await
                .map_err(statement_error)?;
            let counted = (result.affected_rows(), result.last_insert_id());
            result.drop_result().await.map_err(statement_error)?;
            counted
        };
        let row = if count == 1
            && let Some(sql) = edits::changed_row_text_query(target, change, inserted_id)
        {
            self.read_row(&sql).await?
        } else {
            None
        };
        Ok(ChangedRows {
            count,
            row: row.map(|row| edited_row(target, row)),
        })
    }

    async fn current_row(
        &mut self,
        target: &EditTarget,
        row: &[CellValue],
    ) -> Result<Option<Vec<(usize, CellValue)>>> {
        let sql = edits::current_row_text_query(target, row)?;
        Ok(self
            .read_row(&sql)
            .await?
            .map(|row| edited_row(target, row)))
    }

    fn transaction(&self) -> TransactionState {
        self.transaction
    }

    fn is_closed(&mut self) -> bool {
        match &mut self.session {
            Some(session) => {
                session.connection.is_disconnected()
                    || session
                        .tunnel
                        .as_mut()
                        .is_some_and(|tunnel| !tunnel.is_open())
            }
            None => true,
        }
    }

    async fn probe(&mut self) -> bool {
        match &mut self.session {
            Some(session) => timeout(PROBE_LIMIT, session.connection.ping())
                .await
                .is_ok_and(|result| result.is_ok()),
            None => false,
        }
    }

    async fn reconnect(&mut self) -> Result<()> {
        self.abandon();
        let (session, server) = connect(&self.settings, self.password.as_ref()).await?;
        self.session = Some(session);
        self.server = server;
        Ok(())
    }

    async fn settle(&mut self) {
        if let Ok(connection) = self.connection() {
            // A harmless statement takes in the cancellation. Its error is the point of it.
            timeout(PROBE_LIMIT, connection.query_drop("DO 0"))
                .await
                .ok();
        }
    }

    fn abandon(&mut self) {
        self.session = None;
        self.transaction = TransactionState::None;
    }
}

/// Reads the rest of a result that Feather does not want, and of the results after it. Returns
/// whether a cancellation was sent that did not come back as an error.
async fn drain(
    result: &mut QueryResult<'_, 'static, TextProtocol>,
    opts: &Opts,
    connection_id: u32,
    classification: Classification,
) -> Result<bool> {
    let deadline = Instant::now() + DRAIN_LIMIT;
    let mut is_killed = false;
    loop {
        // Without columns there may still be an error in place of a later result.
        let is_last = result.columns().is_none();
        match result.next().await {
            Ok(_) if is_last => return Ok(is_killed),
            Ok(_) => {}
            Err(mysql_async::Error::Server(error))
                if is_killed && error.code == QUERY_INTERRUPTED =>
            {
                return Ok(false);
            }
            Err(error) => return Err(statement_error(error)),
        }
        // Cancelling a statement that writes would undo what it wrote.
        if !is_killed && classification.kind == StatementKind::Read && Instant::now() >= deadline {
            is_killed = true;
            // When the request does not get through, the rows come in to the last one.
            kill_query(opts.clone(), connection_id).await.ok();
        }
    }
}

async fn kill_query(opts: Opts, connection_id: u32) -> Result<()> {
    timeout(PROBE_LIMIT, async {
        let mut connection = Conn::new(opts).await.map_err(statement_error)?;
        connection
            .query_drop(format!("KILL QUERY {connection_id}"))
            .await
            .map_err(statement_error)?;
        connection.disconnect().await.map_err(statement_error)
    })
    .await
    .map_err(|_| DatabaseError::connection_lost())?
}

async fn connect(
    settings: &ConnectionSettings,
    password: Option<&Password>,
) -> Result<(MySqlSession, ServerInfo)> {
    let connecting = async {
        let mut last_error = None;
        for host in settings.hosts()? {
            let route = match Route::find(settings, host).await {
                Ok(route) => route,
                Err(error) if is_worth_another_host(&error) => {
                    last_error = Some(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            match connect_to(settings, password, route).await {
                Err(error) if is_worth_another_host(&error) => last_error = Some(error),
                result => return result,
            }
        }
        Err(last_error.unwrap_or_else(DatabaseError::connection_lost))
    };
    timeout(settings.connect_timeout, connecting)
        .await
        .unwrap_or_else(|_| Err(DatabaseError::timed_out(&describe_hosts(settings))))
}

async fn connect_to(
    settings: &ConnectionSettings,
    password: Option<&Password>,
    route: Route,
) -> Result<(MySqlSession, ServerInfo)> {
    let host = match route.address {
        Some(address) => address.to_string(),
        None => route.server_name.clone(),
    };
    let options = OptsBuilder::default()
        .ip_or_hostname(host)
        .tcp_port(route.port)
        .user(settings.user.clone())
        .pass(password.map(|password| password.expose().to_string()))
        .db_name(settings.database().map(str::to_string))
        .tcp_keepalive(Some(KEEP_ALIVE_IDLE))
        // The server could name a socket file of its own computer.
        .prefer_socket(false)
        // Otherwise an UPDATE that finds a row and changes nothing counts as no row at all.
        .client_found_rows(true);
    let context = ConnectContext {
        label: &route.label,
        settings,
        has_password: password.is_some(),
    };
    let tls_options = tls::mysql_options(&settings.tls, &route.server_name)?;
    let mut attempt = context.connect(options.clone().ssl_opts(tls_options)).await;
    if settings.tls.mode == TlsMode::VerifyAuthority
        && let Err(ConnectFailure {
            presented_name: Some(name),
            ..
        }) = &attempt
    {
        // The authority was good and only the name differs, which this mode allows. The second
        // connection checks the authority again.
        let tls_options = tls::mysql_options(&settings.tls, name)?;
        attempt = context.connect(options.clone().ssl_opts(tls_options)).await;
    }
    if settings.tls.mode == TlsMode::Prefer
        && let Err(failure) = &attempt
        && (failure.has_no_tls || failure.error.kind == ErrorKind::Tls)
    {
        attempt = context.connect(options).await;
    }
    let mut connection = attempt.map_err(|failure| *failure.error)?;
    let server = set_up(&mut connection, settings).await?;
    Ok((
        MySqlSession {
            connection,
            tunnel: route.tunnel,
        },
        server,
    ))
}

struct ConnectContext<'a> {
    label: &'a str,
    settings: &'a ConnectionSettings,
    has_password: bool,
}

struct ConnectFailure {
    error: Box<DatabaseError>,
    /// A name in the certificate, when only the name was wrong.
    presented_name: Option<String>,
    has_no_tls: bool,
}

impl ConnectContext<'_> {
    async fn connect(&self, options: OptsBuilder) -> Result<Conn, ConnectFailure> {
        Conn::new(options).await.map_err(|error| ConnectFailure {
            presented_name: refused_name(&error),
            has_no_tls: matches!(
                &error,
                mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer)
            ),
            error: Box::new(connection_error(
                &error,
                self.label,
                self.settings,
                self.has_password,
            )),
        })
    }
}

async fn set_up(connection: &mut Conn, settings: &ConnectionSettings) -> Result<ServerInfo> {
    connection
        .query_drop("SET NAMES utf8mb4")
        .await
        .map_err(statement_error)?;
    if let Some(time_zone) = &settings.time_zone {
        let time_zone = settings.engine.string_literal(time_zone);
        connection
            .query_drop(format!("SET time_zone = {time_zone}"))
            .await
            .map_err(statement_error)?;
    }
    if settings.read_only {
        connection
            .query_drop("SET SESSION TRANSACTION READ ONLY")
            .await
            .map_err(statement_error)?;
    }
    let rows = fetch(
        connection,
        "SELECT VERSION(), DATABASE(),
            IF(@@session.time_zone = 'SYSTEM', @@system_time_zone, @@session.time_zone)",
    )
    .await?;
    let row = rows.first().ok_or_else(DatabaseError::connection_lost)?;
    let cipher = fetch(connection, "SHOW SESSION STATUS LIKE 'Ssl_cipher'")
        .await
        .ok()
        .and_then(|rows| rows.first().map(|row| row.text(1)));
    let version = row.text(0);
    let (major, minor, patch) = connection.server_version();
    Ok(ServerInfo {
        engine: if version.to_ascii_lowercase().contains("mariadb") {
            Engine::MariaDb
        } else {
            Engine::MySql
        },
        version,
        version_number: u32::from(major) * 10_000 + u32::from(minor) * 100 + u32::from(patch),
        default_schema: row.optional(1),
        time_zone: row.optional(2),
        is_encrypted: cipher.map(|cipher| !cipher.is_empty()),
    })
}

async fn fetch(connection: &mut Conn, sql: &str) -> Result<Vec<TextRow>> {
    let mut result = connection.query_iter(sql).await.map_err(statement_error)?;
    let columns = result.columns().unwrap_or_default();
    let mut rows = Vec::new();
    while let Some(row) = result.next().await.map_err(statement_error)? {
        rows.push(TextRow(
            columns
                .iter()
                .zip(row.unwrap_raw())
                .map(|(_, value)| match value {
                    Some(Value::Bytes(bytes)) => Some(String::from_utf8_lossy(&bytes).into_owned()),
                    _ => None,
                })
                .collect(),
        ));
    }
    result.drop_result().await.map_err(statement_error)?;
    Ok(rows)
}

fn edited_row(target: &EditTarget, row: Vec<CellValue>) -> Vec<(usize, CellValue)> {
    target
        .columns
        .iter()
        .map(|column| column.result_index)
        .zip(row)
        .collect()
}

fn value_of(parameter: &Parameter) -> Value {
    match parameter {
        Parameter::Null => Value::NULL,
        Parameter::Text(text) => Value::Bytes(text.clone().into_bytes()),
        Parameter::Integer(number) => Value::Int(*number),
        Parameter::Unsigned(number) => Value::UInt(*number),
        Parameter::Real(number) => Value::Double(*number),
        Parameter::Binary(bytes) => Value::Bytes(bytes.clone()),
    }
}

/// The text protocol sends each value as bytes, and the column says what they are.
fn cell(column: &Column, value: Value, limit: usize) -> CellValue {
    let bytes = match value {
        Value::NULL => return CellValue::Null,
        Value::Bytes(bytes) => bytes,
        // Not in the text protocol.
        other => return CellValue::from_text(&other.as_sql(true), limit),
    };
    if column.column_type() == ColumnType::MYSQL_TYPE_BIT {
        return CellValue::text(bit_text(&bytes, column.column_length()));
    }
    if is_binary(column) {
        return CellValue::from_bytes(&bytes, limit);
    }
    match std::str::from_utf8(&bytes) {
        Ok(text) => CellValue::from_text(text, limit),
        Err(_) => CellValue::from_bytes(&bytes, limit),
    }
}

/// BIT(n) comes as raw bytes, the highest first.
fn bit_text(bytes: &[u8], length: u32) -> String {
    let bits: String = bytes.iter().map(|byte| format!("{byte:08b}")).collect();
    let length = usize::try_from(length).unwrap_or(bits.len());
    let start = bits.len().saturating_sub(length);
    bits.get(start..).unwrap_or(&bits).to_string()
}

fn is_binary(column: &Column) -> bool {
    match column.column_type() {
        ColumnType::MYSQL_TYPE_GEOMETRY | ColumnType::MYSQL_TYPE_VECTOR => true,
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB
        | ColumnType::MYSQL_TYPE_STRING
        | ColumnType::MYSQL_TYPE_VAR_STRING
        | ColumnType::MYSQL_TYPE_VARCHAR => column.character_set() == BINARY_CHARACTER_SET,
        _ => false,
    }
}

fn result_column(column: &Column) -> ResultColumn {
    let name = |bytes: &[u8]| -> Option<Arc<str>> {
        Some(String::from_utf8_lossy(bytes))
            .filter(|name| !name.is_empty())
            .map(|name| Arc::from(&*name))
    };
    ResultColumn {
        name: Arc::from(&*column.name_str()),
        type_name: Some(type_name(column).into()),
        is_numeric: is_numeric(column.column_type()),
        is_json: column.column_type() == ColumnType::MYSQL_TYPE_JSON,
        is_boolean: false,
        origin: name(column.org_table_ref())
            .zip(name(column.org_name_ref()))
            .map(|(table, original)| ColumnOrigin::Named {
                schema: name(column.schema_ref()),
                table,
                column: original,
            }),
    }
}

fn is_numeric(column_type: ColumnType) -> bool {
    matches!(
        column_type,
        ColumnType::MYSQL_TYPE_TINY
            | ColumnType::MYSQL_TYPE_SHORT
            | ColumnType::MYSQL_TYPE_INT24
            | ColumnType::MYSQL_TYPE_LONG
            | ColumnType::MYSQL_TYPE_LONGLONG
            | ColumnType::MYSQL_TYPE_FLOAT
            | ColumnType::MYSQL_TYPE_DOUBLE
            | ColumnType::MYSQL_TYPE_DECIMAL
            | ColumnType::MYSQL_TYPE_NEWDECIMAL
    )
}

fn type_name(column: &Column) -> String {
    let flags = column.flags();
    // A character of utf8mb4 takes up to four bytes, and the length is in bytes.
    let is_binary = is_binary(column);
    let characters = column.column_length() / if is_binary { 1 } else { 4 };
    let name = match column.column_type() {
        ColumnType::MYSQL_TYPE_TINY => "tinyint",
        ColumnType::MYSQL_TYPE_SHORT => "smallint",
        ColumnType::MYSQL_TYPE_INT24 => "mediumint",
        ColumnType::MYSQL_TYPE_LONG => "int",
        ColumnType::MYSQL_TYPE_LONGLONG => "bigint",
        ColumnType::MYSQL_TYPE_FLOAT => "float",
        ColumnType::MYSQL_TYPE_DOUBLE => "double",
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL => "decimal",
        ColumnType::MYSQL_TYPE_NULL => "null",
        ColumnType::MYSQL_TYPE_TIMESTAMP | ColumnType::MYSQL_TYPE_TIMESTAMP2 => "timestamp",
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE => "date",
        ColumnType::MYSQL_TYPE_TIME | ColumnType::MYSQL_TYPE_TIME2 => "time",
        ColumnType::MYSQL_TYPE_DATETIME | ColumnType::MYSQL_TYPE_DATETIME2 => "datetime",
        ColumnType::MYSQL_TYPE_YEAR => "year",
        ColumnType::MYSQL_TYPE_BIT => return format!("bit({})", column.column_length()),
        ColumnType::MYSQL_TYPE_JSON => "json",
        ColumnType::MYSQL_TYPE_ENUM => "enum",
        ColumnType::MYSQL_TYPE_SET => "set",
        ColumnType::MYSQL_TYPE_GEOMETRY => "geometry",
        ColumnType::MYSQL_TYPE_VECTOR => "vector",
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB => {
            if is_binary {
                "blob"
            } else {
                "text"
            }
        }
        ColumnType::MYSQL_TYPE_STRING if flags.contains(ColumnFlags::ENUM_FLAG) => "enum",
        ColumnType::MYSQL_TYPE_STRING if flags.contains(ColumnFlags::SET_FLAG) => "set",
        ColumnType::MYSQL_TYPE_STRING => {
            let name = if is_binary { "binary" } else { "char" };
            return format!("{name}({characters})");
        }
        ColumnType::MYSQL_TYPE_VAR_STRING | ColumnType::MYSQL_TYPE_VARCHAR => {
            let name = if is_binary { "varbinary" } else { "varchar" };
            return format!("{name}({characters})");
        }
        ColumnType::MYSQL_TYPE_TYPED_ARRAY | ColumnType::MYSQL_TYPE_UNKNOWN => "unknown",
    };
    if is_numeric(column.column_type()) && flags.contains(ColumnFlags::UNSIGNED_FLAG) {
        format!("{name} unsigned")
    } else {
        name.to_string()
    }
}

fn refused_name(error: &mysql_async::Error) -> Option<String> {
    let mysql_async::Error::Io(error) = error else {
        return None;
    };
    let error = match error {
        IoError::Io(error) => crate::error::tls_error(error)?,
        IoError::Tls(TlsError::Tls(error)) => error,
        IoError::Tls(_) => return None,
    };
    tls::name_in_refused_certificate(error)
}

fn connection_error(
    error: &mysql_async::Error,
    label: &str,
    settings: &ConnectionSettings,
    has_password: bool,
) -> DatabaseError {
    let user = settings.user.as_deref().unwrap_or("this user");
    match error {
        mysql_async::Error::Server(server_error) => {
            let (kind, message) = match server_error.code {
                1045 | 1698 if has_password => (
                    ErrorKind::WrongPassword,
                    format!("{label} refused the user {user} or the password."),
                ),
                1045 | 1698 => (
                    ErrorKind::WrongPassword,
                    format!("{label} asks {user} for a password."),
                ),
                1044 => (
                    ErrorKind::AccessDenied,
                    format!("{user} may not use this database on {label}."),
                ),
                1049 => (
                    ErrorKind::DatabaseNotFound,
                    format!(
                        "{label} has no database {}.",
                        settings.database().unwrap_or("of this name")
                    ),
                ),
                1040 | 1203 => (
                    ErrorKind::Unreachable,
                    format!("{label} has no free connection left."),
                ),
                1129 | 1130 => (
                    ErrorKind::AccessDenied,
                    format!("{label} does not accept connections from this computer."),
                ),
                _ => (
                    ErrorKind::Statement,
                    format!("{label} refused the connection."),
                ),
            };
            let mut described =
                DatabaseError::new(kind, message).with_detail(&server_error.message);
            described.code = Some(server_error.code.to_string());
            described
        }
        mysql_async::Error::Io(IoError::Io(error)) => DatabaseError::connecting(label, error),
        mysql_async::Error::Io(IoError::Tls(TlsError::Tls(error))) => {
            DatabaseError::tls(label, error)
        }
        mysql_async::Error::Io(IoError::Tls(error)) => DatabaseError::new(
            ErrorKind::Tls,
            format!("The encrypted connection to {label} could not be set up."),
        )
        .with_detail(error),
        mysql_async::Error::Driver(DriverError::NoClientSslFlagFromServer) => DatabaseError::new(
            ErrorKind::Tls,
            format!("{label} does not offer encrypted connections."),
        ),
        mysql_async::Error::Driver(
            error @ (DriverError::UnknownAuthPlugin { .. }
            | DriverError::MysqlOldPasswordDisabled
            | DriverError::CleartextPluginDisabled),
        ) => DatabaseError::new(
            ErrorKind::Unsupported,
            format!("{label} wants a way to sign in that Feather does not support."),
        )
        .with_detail(error),
        // Some driver errors carry what the server sent, so their text stays out.
        _ => DatabaseError::new(
            ErrorKind::ConnectionLost,
            format!(
                "{label} did not answer like a {} server.",
                settings.engine.name()
            ),
        ),
    }
}

fn statement_error(error: mysql_async::Error) -> DatabaseError {
    let mysql_async::Error::Server(error) = error else {
        return DatabaseError::connection_lost();
    };
    let kind = match error.code {
        QUERY_INTERRUPTED => ErrorKind::Cancelled,
        1792 | 1290 => ErrorKind::ReadOnly,
        1044 | 1142 | 1143 | 1227 | 1370 => ErrorKind::AccessDenied,
        // The server ends the connection: a shutdown, KILL, or an idle connection.
        1053 | 1927 | 4031 => ErrorKind::ConnectionLost,
        _ => ErrorKind::Statement,
    };
    DatabaseError {
        code: Some(error.code.to_string()),
        ..DatabaseError::new(kind, error.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_keep_their_length() {
        assert_eq!(bit_text(&[5], 3), "101");
        assert_eq!(bit_text(&[0], 1), "0");
        assert_eq!(bit_text(&[1, 0], 9), "100000000");
        assert_eq!(bit_text(&[1], 64).len(), 8);
    }

    #[test]
    fn bytes_are_told_from_text() {
        let blob = Column::new(ColumnType::MYSQL_TYPE_BLOB).with_character_set(63);
        let text = Column::new(ColumnType::MYSQL_TYPE_BLOB).with_character_set(45);
        assert_eq!(
            cell(&blob, Value::Bytes(b"a".to_vec()), 9),
            CellValue::Binary(b"a".as_slice().into())
        );
        assert_eq!(
            cell(&text, Value::Bytes(b"a".to_vec()), 9),
            CellValue::text("a")
        );
        assert_eq!(
            cell(&text, Value::Bytes(Vec::new()), 9),
            CellValue::text("")
        );
        assert_eq!(cell(&text, Value::NULL, 9), CellValue::Null);
        // Numbers have the binary character set too.
        let number = Column::new(ColumnType::MYSQL_TYPE_LONGLONG).with_character_set(63);
        assert_eq!(
            cell(&number, Value::Bytes(b"18446744073709551615".to_vec()), 99),
            CellValue::text("18446744073709551615")
        );
    }

    #[test]
    fn types_have_their_names() {
        let column =
            Column::new(ColumnType::MYSQL_TYPE_LONGLONG).with_flags(ColumnFlags::UNSIGNED_FLAG);
        assert_eq!(type_name(&column), "bigint unsigned");
        let column = Column::new(ColumnType::MYSQL_TYPE_VAR_STRING)
            .with_character_set(45)
            .with_column_length(80);
        assert_eq!(type_name(&column), "varchar(20)");
    }

    #[test]
    fn server_errors_are_sorted() {
        let error = |code| {
            statement_error(mysql_async::Error::Server(mysql_async::ServerError {
                code,
                message: "made up".into(),
                state: "HY000".into(),
            }))
        };
        assert_eq!(error(1317).kind, ErrorKind::Cancelled);
        assert_eq!(error(1792).kind, ErrorKind::ReadOnly);
        let error = error(1064);
        assert_eq!(
            (error.kind, error.code.as_deref()),
            (ErrorKind::Statement, Some("1064"))
        );
    }
}
