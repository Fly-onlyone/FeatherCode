use crate::{
    CellValue, Classification, ConnectionSettings, DatabaseError, Engine, ErrorKind, Password,
    ResultColumn, RowChange, ServerInfo, StatementKind, TlsMode, TransactionState,
    connection::{Canceller, ChangedRows, Driver, Flow, Notice, ResultSink, TextRow},
    edits::{self, EditTarget, Parameter, Query},
    engine::from_hexadecimal,
    error::Result,
    network::{Route, describe_hosts, is_worth_another_host},
    ssh::SshTunnel,
    statements::{TransactionAction, classify},
    tls,
    value::ColumnOrigin,
};
use futures::{
    FutureExt as _, StreamExt as _,
    future::{BoxFuture, Either, select},
};
use std::{
    pin::{Pin, pin},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    runtime::Handle,
    sync::mpsc,
    time::{Instant, timeout, timeout_at},
};
use tokio_postgres::{
    AsyncMessage, Client, SimpleQueryMessage, SimpleQueryStream,
    config::SslMode,
    error::{DbError, ErrorPosition},
    types::{Kind, ToSql, Type},
};
use tokio_postgres_rustls::MakeRustlsConnect;

const PROBE_LIMIT: Duration = Duration::from_secs(5);
const KEEP_ALIVE_IDLE: Duration = Duration::from_secs(60);
/// How long Feather reads and forgets the rows above the limit before it cancels the query, which
/// most queries do not need.
const DRAIN_LIMIT: Duration = Duration::from_secs(1);
const READ_SAVEPOINT: &str = "feather_read";
const QUERY_CANCELED: &str = "57014";

pub(crate) struct PostgresDriver {
    settings: ConnectionSettings,
    password: Option<Password>,
    session: Option<PostgresSession>,
    server: ServerInfo,
    transaction: TransactionState,
}

struct PostgresSession {
    client: Client,
    notices: mpsc::UnboundedReceiver<Notice>,
    tls: MakeRustlsConnect,
    tunnel: Option<SshTunnel>,
}

impl PostgresDriver {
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

    fn session(&mut self) -> Result<&mut PostgresSession> {
        self.session
            .as_mut()
            .ok_or_else(DatabaseError::connection_lost)
    }

    /// PostgreSQL's driver does not say whether a transaction is open, so follow the statements.
    fn follow_transaction(&mut self, kind: StatementKind, has_failed: bool) {
        self.transaction = match (self.transaction, kind, has_failed) {
            (TransactionState::None, StatementKind::Transaction(action), false) => match action {
                TransactionAction::Begin | TransactionAction::Chain => TransactionState::Open,
                TransactionAction::End | TransactionAction::Savepoint => TransactionState::None,
            },
            (TransactionState::None, _, _) => TransactionState::None,
            (_, StatementKind::Transaction(TransactionAction::End), _) => TransactionState::None,
            (_, StatementKind::Transaction(_), false) => TransactionState::Open,
            (_, _, true) => TransactionState::Failed,
            (state, _, false) => state,
        };
    }

    /// Returns whether the server gave the query up because Feather asked it to at the row limit.
    async fn run_statement(
        &mut self,
        statement: &str,
        classification: Classification,
        sink: &mut ResultSink,
    ) -> Result<bool> {
        let PostgresSession {
            client,
            notices,
            tls,
            ..
        } = self.session()?;
        let expects_rows = !matches!(
            classification.kind,
            StatementKind::Schema | StatementKind::Session | StatementKind::Transaction(_)
        );
        // The simple protocol sends every value as text, but the names of the columns only.
        let prepared = if expects_rows {
            Some(
                client
                    .prepare(statement)
                    .await
                    .map_err(|error| statement_error(&error, statement))?,
            )
        } else {
            None
        };
        let described = prepared
            .as_ref()
            .map(|prepared| prepared.columns())
            .unwrap_or_default();

        let stream = client
            .simple_query_raw(statement)
            .await
            .map_err(|error| statement_error(&error, statement))?;
        let mut stream = pin!(stream);
        let mut is_binary: Vec<bool> = Vec::new();
        let mut was_stopped = false;
        loop {
            let next = {
                match select(stream.next(), pin!(notices.recv())).await {
                    Either::Left((message, _)) => Either::Left(message),
                    Either::Right((notice, _)) => Either::Right(notice),
                }
            };
            let message = match next {
                Either::Left(message) => message,
                Either::Right(Some(notice)) => {
                    sink.notice(notice).await;
                    continue;
                }
                Either::Right(None) => stream.next().await,
            };
            let Some(message) = message else {
                break;
            };
            match message.map_err(|error| statement_error(&error, statement))? {
                SimpleQueryMessage::RowDescription(columns) => {
                    let columns: Vec<ResultColumn> = columns
                        .iter()
                        .enumerate()
                        .map(|(index, column)| {
                            match described
                                .get(index)
                                .filter(|_| described.len() == columns.len())
                            {
                                Some(described) => result_column(described),
                                None => ResultColumn::new(column.name()),
                            }
                        })
                        .collect();
                    is_binary = columns
                        .iter()
                        .map(|column| column.type_name.as_deref() == Some("bytea"))
                        .collect();
                    sink.columns(columns).await;
                }
                SimpleQueryMessage::Row(row) => {
                    let limit = sink.cell_limit();
                    let values = (0..row.len())
                        .map(|index| {
                            let text = row
                                .try_get(index)
                                .map_err(|error| statement_error(&error, statement))?;
                            let is_binary = is_binary.get(index).copied().unwrap_or(false);
                            Ok(cell(text, is_binary, limit))
                        })
                        .collect::<Result<Vec<_>>>()?;
                    if sink.row(values).await == Flow::Stop {
                        if sink.is_cancelled() {
                            while let Some(message) = stream.next().await {
                                message.map_err(|error| statement_error(&error, statement))?;
                            }
                            return Err(DatabaseError::cancelled());
                        }
                        let (is_cancelled, count) =
                            drain(stream.as_mut(), client, tls, classification, statement).await?;
                        was_stopped = is_cancelled;
                        let changes = classification.kind == StatementKind::Write;
                        sink.finish_result(count.filter(|_| changes)).await;
                        break;
                    }
                }
                SimpleQueryMessage::CommandComplete(count) => {
                    let changes = classification.kind == StatementKind::Write;
                    sink.finish_result(changes.then_some(count)).await;
                }
                _ => {}
            }
        }
        while let Ok(notice) = notices.try_recv() {
            sink.notice(notice).await;
        }
        Ok(was_stopped)
    }

    async fn query(&mut self, query: &Query) -> Result<Vec<Vec<Option<String>>>> {
        let values: Vec<Option<String>> = query
            .parameters
            .iter()
            .map(|parameter| match parameter {
                Parameter::Text(text) => Some(text.clone()),
                Parameter::Null => None,
                other => Some(other.to_text()),
            })
            .collect();
        let parameters: Vec<(&(dyn ToSql + Sync), Type)> = values
            .iter()
            .map(|value| (value as &(dyn ToSql + Sync), Type::TEXT))
            .collect();
        let rows = self
            .session()?
            .client
            .query_typed(&query.sql, &parameters)
            .await
            .map_err(|error| statement_error(&error, ""))?;
        rows.iter()
            .map(|row| {
                (0..row.len())
                    .map(|index| {
                        row.try_get::<_, Option<String>>(index)
                            .map_err(|error| statement_error(&error, ""))
                    })
                    .collect()
            })
            .collect()
    }
}

impl Driver for PostgresDriver {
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
            .map(|session| (session.client.cancel_token(), session.tls.clone()));
        let runtime = Handle::current();
        Arc::new(move || {
            let (token, tls) = target.clone()?;
            Some(runtime.spawn(async move {
                // When this fails, the server does not react either, and the caller handles that.
                timeout(PROBE_LIMIT, token.cancel_query(tls)).await.ok();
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
            self.execute("SET default_transaction_read_only = on")
                .await?;
        }
        // Stopping a query at the row limit is an error for the server, and an error ends the
        // user's transaction. The savepoint keeps it alive.
        let is_guarded = self.transaction == TransactionState::Open
            && classification.kind == StatementKind::Read;
        if is_guarded {
            self.execute(&format!("SAVEPOINT {READ_SAVEPOINT}")).await?;
        }
        let result = self.run_statement(statement, classification, sink).await;
        if !is_guarded {
            self.follow_transaction(classification.kind, result.is_err());
            return result.map(|_| ());
        }
        let is_intact = matches!(result, Ok(false));
        if !is_intact {
            self.transaction = TransactionState::Failed;
        }
        let end = if is_intact {
            format!("RELEASE SAVEPOINT {READ_SAVEPOINT}")
        } else {
            format!("ROLLBACK TO SAVEPOINT {READ_SAVEPOINT}; RELEASE SAVEPOINT {READ_SAVEPOINT}")
        };
        let ended = self.execute(&end).await;
        result.and(ended)
    }

    async fn execute(&mut self, sql: &str) -> Result<()> {
        let result = self
            .session()?
            .client
            .batch_execute(sql)
            .await
            .map_err(|error| statement_error(&error, sql));
        let kind = classify(sql, Engine::PostgreSql).kind;
        self.follow_transaction(kind, result.is_err());
        result
    }

    async fn fetch(&mut self, sql: &str) -> Result<Vec<TextRow>> {
        let result = fetch(&self.session()?.client, sql).await;
        self.follow_transaction(StatementKind::Read, result.is_err());
        result
    }

    async fn change(&mut self, target: &EditTarget, change: &RowChange) -> Result<ChangedRows> {
        let query = edits::change_query(target, change)?;
        let result = self.query(&query).await;
        self.follow_transaction(StatementKind::Write, result.is_err());
        let rows = result?;
        Ok(ChangedRows {
            count: rows.len() as u64,
            row: rows
                .into_iter()
                .next()
                .filter(|row| !row.is_empty() && !matches!(change, RowChange::Delete { .. }))
                .map(|row| edited_row(target, row)),
        })
    }

    async fn current_row(
        &mut self,
        target: &EditTarget,
        row: &[CellValue],
    ) -> Result<Option<Vec<(usize, CellValue)>>> {
        let query = edits::current_row_query(target, row)?;
        let result = self.query(&query).await;
        self.follow_transaction(StatementKind::Read, result.is_err());
        Ok(result?
            .into_iter()
            .next()
            .map(|row| edited_row(target, row)))
    }

    fn transaction(&self) -> TransactionState {
        self.transaction
    }

    fn is_closed(&mut self) -> bool {
        match &mut self.session {
            Some(session) => {
                session.client.is_closed()
                    || session
                        .tunnel
                        .as_mut()
                        .is_some_and(|tunnel| !tunnel.is_open())
            }
            None => true,
        }
    }

    async fn probe(&mut self) -> bool {
        match &self.session {
            Some(session) => timeout(PROBE_LIMIT, session.client.check_connection())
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
        if let Some(session) = &self.session {
            // An empty query takes in the cancellation. Its error is the point of it.
            timeout(PROBE_LIMIT, session.client.batch_execute(""))
                .await
                .ok();
        }
    }

    fn abandon(&mut self) {
        self.session = None;
        self.transaction = TransactionState::None;
    }
}

/// Reads the rest of a result that Feather does not want. Returns whether the server gave the
/// query up because it was asked to, and the number of rows that the server counted.
async fn drain(
    mut stream: Pin<&mut SimpleQueryStream>,
    client: &Client,
    tls: &MakeRustlsConnect,
    classification: Classification,
    statement: &str,
) -> Result<(bool, Option<u64>)> {
    let deadline = Instant::now() + DRAIN_LIMIT;
    let mut count = None;
    loop {
        match timeout_at(deadline, stream.next()).await {
            Ok(Some(message)) => {
                let message = message.map_err(|error| statement_error(&error, statement))?;
                if let SimpleQueryMessage::CommandComplete(rows) = message {
                    count = Some(rows);
                }
            }
            Ok(None) => return Ok((false, count)),
            Err(_) => break,
        }
    }
    // Cancelling a statement that writes would undo what it wrote.
    let is_cancelled = classification.kind == StatementKind::Read;
    if is_cancelled {
        // When the request does not get through, the rows come in to the last one.
        timeout(PROBE_LIMIT, client.cancel_token().cancel_query(tls.clone()))
            .await
            .ok();
    }
    while let Some(message) = stream.next().await {
        match message {
            Ok(SimpleQueryMessage::CommandComplete(rows)) => count = Some(rows),
            Ok(_) => {}
            Err(error) => {
                let error = statement_error(&error, statement);
                if is_cancelled && error.code.as_deref() == Some(QUERY_CANCELED) {
                    return Ok((true, None));
                }
                return Err(error);
            }
        }
    }
    if is_cancelled {
        // The query ended first, so the cancellation may still be on its way.
        client.batch_execute("").await.ok();
    }
    Ok((false, count))
}

async fn connect(
    settings: &ConnectionSettings,
    password: Option<&Password>,
) -> Result<(PostgresSession, ServerInfo)> {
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
) -> Result<(PostgresSession, ServerInfo)> {
    let tls = MakeRustlsConnect::new(tls::client_config(&settings.tls)?);
    let mut config = tokio_postgres::Config::new();
    config
        .host(&route.server_name)
        .port(route.port)
        .application_name("Feather")
        .keepalives_idle(KEEP_ALIVE_IDLE)
        .ssl_mode(match settings.tls.mode {
            TlsMode::Disable => SslMode::Disable,
            TlsMode::Prefer => SslMode::Prefer,
            TlsMode::Require | TlsMode::VerifyAuthority | TlsMode::VerifyFull => SslMode::Require,
        });
    if let Some(address) = route.address {
        config.hostaddr(address);
    }
    if let Some(user) = &settings.user {
        config.user(user);
    }
    if let Some(password) = password {
        config.password(password.expose());
    }
    if let Some(database) = settings.database() {
        config.dbname(database);
    }

    let (sender, notices) = mpsc::unbounded_channel();
    let describe = |error: &tokio_postgres::Error| {
        connection_error(error, &route.label, settings, password.is_some())
    };
    let client = match config.connect(tls.clone()).await {
        Ok((client, connection)) => {
            tokio::spawn(drive(connection, sender));
            client
        }
        Err(error)
            if settings.tls.mode == TlsMode::Prefer && describe(&error).kind == ErrorKind::Tls =>
        {
            let (client, connection) = config
                .ssl_mode(SslMode::Disable)
                .connect(tls.clone())
                .await
                .map_err(|error| describe(&error))?;
            tokio::spawn(drive(connection, sender));
            client
        }
        Err(error) => return Err(describe(&error)),
    };

    let server = set_up(&client, settings).await?;
    Ok((
        PostgresSession {
            client,
            notices,
            tls,
            tunnel: route.tunnel,
        },
        server,
    ))
}

/// Makes the text of the values exact, and reads who answered.
async fn set_up(client: &Client, settings: &ConnectionSettings) -> Result<ServerInfo> {
    let mut statements = vec![
        "SET DateStyle = 'ISO'".to_string(),
        "SET bytea_output = 'hex'".to_string(),
        // Before version 12 the default cuts digits off a float.
        "SET extra_float_digits = 3".to_string(),
    ];
    if let Some(time_zone) = &settings.time_zone {
        statements.push(format!(
            "SET TimeZone = {}",
            Engine::PostgreSql.string_literal(time_zone)
        ));
    }
    if !settings.search_path.is_empty() {
        let schemas: Vec<String> = settings
            .search_path
            .iter()
            .map(|schema| Engine::PostgreSql.quote_identifier(schema))
            .collect();
        statements.push(format!("SET search_path = {}", schemas.join(", ")));
    }
    if settings.read_only {
        statements.push("SET default_transaction_read_only = on".to_string());
    }
    let sql = statements.join("; ");
    client
        .batch_execute(&sql)
        .await
        .map_err(|error| statement_error(&error, &sql))?;

    let rows = fetch(
        client,
        "SELECT current_setting('server_version'), current_setting('server_version_num'),
            current_schema(), current_setting('TimeZone')",
    )
    .await?;
    let row = rows.first().ok_or_else(DatabaseError::connection_lost)?;
    // Behind a connection pool this view can be missing or say something else.
    let is_encrypted = fetch(
        client,
        "SELECT ssl FROM pg_catalog.pg_stat_ssl WHERE pid = pg_catalog.pg_backend_pid()",
    )
    .await
    .ok()
    .and_then(|rows| rows.first().map(|row| row.flag(0)));
    Ok(ServerInfo {
        engine: Engine::PostgreSql,
        version: row.text(0),
        version_number: row
            .number(1)
            .and_then(|number| u32::try_from(number).ok())
            .unwrap_or_default(),
        default_schema: row.optional(2),
        time_zone: row.optional(3),
        is_encrypted,
    })
}

async fn drive<S, T>(
    mut connection: tokio_postgres::Connection<S, T>,
    notices: mpsc::UnboundedSender<Notice>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
    T: AsyncRead + AsyncWrite + Unpin,
{
    while let Some(message) = std::future::poll_fn(|context| connection.poll_message(context)).await
    {
        let notice = match &message {
            Ok(AsyncMessage::Notice(notice)) => Some(notice_of(notice)),
            Ok(AsyncMessage::Notification(notification)) => Some(Notice {
                is_warning: false,
                message: format!("Notification on {}", notification.channel()),
                detail: Some(notification.payload().to_string())
                    .filter(|payload| !payload.is_empty()),
            }),
            Ok(_) => None,
            // The last words of the server, for example that an administrator ended the connection.
            Err(error) => error.as_db_error().map(|error| Notice {
                is_warning: true,
                ..notice_of(error)
            }),
        };
        if let Some(notice) = notice {
            // Without a receiver the connection is about to close.
            notices.send(notice).ok();
        }
        if message.is_err() {
            break;
        }
    }
}

fn notice_of(notice: &DbError) -> Notice {
    let detail: Vec<&str> = [notice.detail(), notice.hint()]
        .into_iter()
        .flatten()
        .collect();
    Notice {
        is_warning: notice.severity() == "WARNING",
        message: notice.message().to_string(),
        detail: Some(detail.join("\n")).filter(|detail| !detail.is_empty()),
    }
}

async fn fetch(client: &Client, sql: &str) -> Result<Vec<TextRow>> {
    let messages = client
        .simple_query(sql)
        .await
        .map_err(|error| statement_error(&error, sql))?;
    messages
        .into_iter()
        .filter_map(|message| match message {
            SimpleQueryMessage::Row(row) => Some(row),
            _ => None,
        })
        .map(|row| {
            (0..row.len())
                .map(|index| {
                    row.try_get(index)
                        .map(|text| text.map(str::to_string))
                        .map_err(|error| statement_error(&error, sql))
                })
                .collect::<Result<Vec<_>>>()
                .map(TextRow)
        })
        .collect()
}

fn cell(text: Option<&str>, is_binary: bool, limit: usize) -> CellValue {
    let Some(text) = text else {
        return CellValue::Null;
    };
    if is_binary && let Some(digits) = text.strip_prefix("\\x") {
        let length = digits.len() / 2;
        let wanted = digits.get(..length.min(limit) * 2).unwrap_or(digits);
        if let Some(bytes) = from_hexadecimal(wanted) {
            return if length <= limit {
                CellValue::Binary(bytes.into())
            } else {
                CellValue::Truncated {
                    preview: format!("0x{wanted}").into(),
                    length,
                    is_binary: true,
                }
            };
        }
    }
    CellValue::from_text(text, limit)
}

fn edited_row(target: &EditTarget, row: Vec<Option<String>>) -> Vec<(usize, CellValue)> {
    target
        .columns
        .iter()
        .zip(row)
        .map(|(column, text)| {
            (
                column.result_index,
                cell(text.as_deref(), column.is_binary, usize::MAX),
            )
        })
        .collect()
}

fn result_column(column: &tokio_postgres::Column) -> ResultColumn {
    let type_ = column.type_();
    ResultColumn {
        name: column.name().into(),
        type_name: Some(type_name(type_, column.type_modifier()).into()),
        is_numeric: [
            Type::INT2,
            Type::INT4,
            Type::INT8,
            Type::OID,
            Type::FLOAT4,
            Type::FLOAT8,
            Type::NUMERIC,
        ]
        .contains(type_),
        is_json: [Type::JSON, Type::JSONB].contains(type_),
        is_boolean: *type_ == Type::BOOL,
        origin: column
            .table_oid()
            .zip(column.column_id())
            .map(|(table, column)| ColumnOrigin::Numbered { table, column }),
    }
}

fn type_name(type_: &Type, modifier: i32) -> String {
    if let Kind::Array(element) = type_.kind() {
        return format!("{}[]", type_name(element, modifier));
    }
    let name = type_.name();
    let length = modifier - 4;
    if length >= 0 && [Type::VARCHAR, Type::BPCHAR].contains(type_) {
        format!("{name}({length})")
    } else if length >= 0 && *type_ == Type::NUMERIC {
        format!("{name}({},{})", (length >> 16) & 0xffff, length & 0x7ff)
    } else {
        name.to_string()
    }
}

fn connection_error(
    error: &tokio_postgres::Error,
    label: &str,
    settings: &ConnectionSettings,
    has_password: bool,
) -> DatabaseError {
    if let Some(server_error) = error.as_db_error() {
        let user = settings.user.as_deref().unwrap_or("this user");
        let (kind, message) = match server_error.code().code() {
            "28P01" if has_password => (
                ErrorKind::WrongPassword,
                format!("{label} refused the password of {user}."),
            ),
            "28P01" | "28000" => (
                ErrorKind::WrongPassword,
                format!("{label} did not let {user} in."),
            ),
            "3D000" => (
                ErrorKind::DatabaseNotFound,
                format!(
                    "{label} has no database {}.",
                    settings.database().unwrap_or(user)
                ),
            ),
            "53300" => (
                ErrorKind::Unreachable,
                format!("{label} has no free connection left."),
            ),
            "57P03" => (
                ErrorKind::Unreachable,
                format!("{label} is starting or stopping. Try again in a moment."),
            ),
            _ => (
                ErrorKind::Statement,
                format!("{label} refused the connection."),
            ),
        };
        let mut described = DatabaseError::new(kind, message).with_detail(server_error.message());
        described.code = Some(server_error.code().code().to_string());
        return described;
    }
    // The kind of an error is private, but its text is fixed.
    let text = error.to_string();
    let source = std::error::Error::source(error);
    if let Some(source) = source.and_then(|source| source.downcast_ref::<std::io::Error>()) {
        let described = DatabaseError::connecting(label, source);
        if text.starts_with("error performing TLS") && described.kind != ErrorKind::Tls {
            return DatabaseError::new(
                ErrorKind::Tls,
                format!("The encrypted connection to {label} could not be set up."),
            )
            .with_detail(source);
        }
        return described;
    }
    let detail = source.map(|source| source.to_string()).unwrap_or_default();
    if detail.contains("does not support TLS") {
        DatabaseError::new(
            ErrorKind::Tls,
            format!("{label} does not offer encrypted connections."),
        )
    } else if detail.contains("password missing") {
        DatabaseError::new(
            ErrorKind::WrongPassword,
            format!("{label} asks for a password."),
        )
    } else {
        DatabaseError::new(
            ErrorKind::Unreachable,
            format!("Connecting to {label} failed."),
        )
        .with_detail(if detail.is_empty() { text } else { detail })
    }
}

fn statement_error(error: &tokio_postgres::Error, statement: &str) -> DatabaseError {
    let Some(server_error) = error.as_db_error() else {
        return DatabaseError::connection_lost().with_detail(error);
    };
    let code = server_error.code().code();
    let kind = match code {
        QUERY_CANCELED => ErrorKind::Cancelled,
        // An administrator ended the connection, or the server is stopping.
        "57P01" | "57P02" | "57P03" => ErrorKind::ConnectionLost,
        "25006" => ErrorKind::ReadOnly,
        "42501" => ErrorKind::AccessDenied,
        _ => ErrorKind::Statement,
    };
    DatabaseError {
        kind,
        message: server_error.message().to_string(),
        code: Some(code.to_string()),
        detail: server_error.detail().map(str::to_string),
        hint: server_error.hint().map(str::to_string),
        position: match server_error.position() {
            Some(ErrorPosition::Original(position)) => byte_position(statement, *position),
            _ => None,
        },
    }
}

/// The server counts characters from 1.
fn byte_position(statement: &str, position: u32) -> Option<usize> {
    let index = usize::try_from(position).ok()?.checked_sub(1)?;
    statement
        .char_indices()
        .map(|(offset, _)| offset)
        .chain([statement.len()])
        .nth(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_come_from_text() {
        assert_eq!(cell(None, false, 9), CellValue::Null);
        assert_eq!(cell(Some(""), false, 9), CellValue::text(""));
        assert_eq!(
            cell(Some("\\x00ff"), true, 9),
            CellValue::Binary([0, 255].as_slice().into())
        );
        assert_eq!(cell(Some("\\x00ff"), false, 9), CellValue::text("\\x00ff"));
        assert_eq!(
            cell(Some("\\x00ff01"), true, 1),
            CellValue::Truncated {
                preview: "0x00".into(),
                length: 3,
                is_binary: true,
            }
        );
    }

    #[test]
    fn type_names_have_their_length() {
        assert_eq!(type_name(&Type::VARCHAR, 24), "varchar(20)");
        assert_eq!(type_name(&Type::VARCHAR, -1), "varchar");
        assert_eq!(
            type_name(&Type::NUMERIC, (10 << 16) + 2 + 4),
            "numeric(10,2)"
        );
        assert_eq!(type_name(&Type::TEXT_ARRAY, -1), "text[]");
        assert_eq!(type_name(&Type::INT4, -1), "int4");
    }

    #[test]
    fn positions_are_counted_in_bytes() {
        assert_eq!(byte_position("é x", 3), Some(3));
        assert_eq!(byte_position("ab", 3), Some(2));
        assert_eq!(byte_position("ab", 9), None);
        assert_eq!(byte_position("ab", 0), None);
    }
}
