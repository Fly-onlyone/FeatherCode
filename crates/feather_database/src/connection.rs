//! One connection to a database. A task of its own holds the connection of the driver and takes one
//! command after the other, so a caller that goes away never leaves the connection in the middle of
//! a result.

use crate::{
    CellValue, Classification, ConnectionSettings, Danger, DatabaseError, EditTarget, Engine,
    ErrorKind, Password, ResultColumn, Row, RowChange, RowConflict, StatementKind, SubmitError,
    SubmittedRow, classify,
    edits::ConflictKind,
    error::Result,
    mysql::MySqlDriver,
    postgres::PostgresDriver,
    sqlite::SqliteDriver,
    statements::{lifts_read_only, needs_client_file},
};
use futures::{
    SinkExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    future::{BoxFuture, Either, select},
};
use parking_lot::Mutex;
use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::Notify, task::JoinHandle};

/// How long the server may take to react to a cancellation before Feather closes the connection.
const CANCEL_LIMIT: Duration = Duration::from_secs(5);
/// A connection that was idle for this long is tried before the next statement goes to it.
const PROBE_AFTER: Duration = Duration::from_secs(30);
/// How many batches of rows wait for a reader before the server has to wait.
const WAITING_EVENTS: usize = 8;
const FIRST_BATCH_ROWS: usize = 50;
const BATCH_ROWS: usize = 500;
const BATCH_BYTES: usize = 256 * 1024;
const BATCH_AGE: Duration = Duration::from_millis(100);
const SUBMIT_SAVEPOINT: &str = "feather_submit";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerInfo {
    /// What answered, which can be MariaDB although the data source says MySQL.
    pub engine: Engine,
    pub version: String,
    /// `160004` for PostgreSQL 16.4, `80400` for MySQL 8.4.0.
    pub version_number: u32,
    pub default_schema: Option<String>,
    /// The time zone that values with a zone are shown in. `None` for SQLite, which has none.
    pub time_zone: Option<String>,
    /// `None` when the server does not say.
    pub is_encrypted: Option<bool>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TransactionMode {
    /// The server commits each statement by itself, except between `BEGIN` and `COMMIT`.
    #[default]
    Automatic,
    /// The first statement starts a transaction that stays open until the user ends it.
    Manual,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransactionState {
    None,
    Open,
    /// PostgreSQL refuses every statement until the transaction is rolled back.
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    /// The user agreed to the dangers that [`Connection::execute`] reported.
    pub is_confirmed: bool,
    /// For each result.
    pub max_rows: usize,
    pub max_bytes: usize,
    pub max_cell_bytes: usize,
    pub continue_after_error: bool,
    /// Rows of each result that are read and not handed on, for a page further down.
    pub skip_rows: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionEvent {
    StatementStarted {
        statement: usize,
    },
    /// A result with rows begins. One statement can have several.
    Columns {
        statement: usize,
        columns: Arc<[ResultColumn]>,
    },
    Rows {
        statement: usize,
        rows: Vec<Row>,
    },
    Notice {
        statement: usize,
        notice: Notice,
    },
    /// A result ends, with rows or without.
    ResultFinished {
        statement: usize,
        summary: ResultSummary,
    },
    StatementFinished {
        statement: usize,
        elapsed: Duration,
    },
    StatementFailed {
        statement: usize,
        error: DatabaseError,
        elapsed: Duration,
    },
    /// The last event, unless the connection ended.
    Finished {
        transaction: TransactionState,
        /// The cached schema is out of date.
        schema_changed: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultSummary {
    pub rows: usize,
    /// Why there are more rows than these.
    pub limit: Option<Limit>,
    /// `None` when the statement cannot change rows.
    pub affected_rows: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Rows,
    Bytes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub is_warning: bool,
    pub message: String,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultSet {
    pub statement: usize,
    pub columns: Arc<[ResultColumn]>,
    pub rows: Vec<Row>,
    pub summary: ResultSummary,
}

/// The statements that need a confirmation, by their index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unconfirmed(pub Vec<(usize, Danger)>);

/// Closes when it is dropped. An open transaction is rolled back by the server then.
#[derive(Clone)]
pub struct Connection {
    commands: mpsc::UnboundedSender<Command>,
    server: Arc<ServerInfo>,
    is_read_only: bool,
}

/// A running list of statements. Dropping it cancels what still runs.
pub struct Execution {
    events: mpsc::Receiver<ExecutionEvent>,
    cancel: CancelHandle,
}

/// Row changes on their way into the table. Dropping it cancels them.
pub struct Submission {
    result: oneshot::Receiver<Result<Vec<SubmittedRow>, SubmitError>>,
    cancel: CancelHandle,
}

#[derive(Clone)]
pub struct CancelHandle(Arc<CancelState>);

/// Asks the server to stop. The task ends when the request was sent.
pub(crate) type Canceller = Arc<dyn Fn() -> Option<JoinHandle<()>> + Send + Sync>;

pub(crate) struct CancelState {
    is_requested: Arc<AtomicBool>,
    changed: Notify,
    running: Mutex<Running>,
}

#[derive(Default)]
struct Running {
    canceller: Option<Canceller>,
    request: Option<JoinHandle<()>>,
}

enum Command {
    Execute {
        statements: Vec<String>,
        options: RunOptions,
        events: mpsc::Sender<ExecutionEvent>,
        cancel: Arc<CancelState>,
    },
    Submit {
        target: Arc<EditTarget>,
        changes: Vec<RowChange>,
        cancel: Arc<CancelState>,
        reply: oneshot::Sender<Result<Vec<SubmittedRow>, SubmitError>>,
    },
    Fetch {
        sql: String,
        reply: oneshot::Sender<Result<Vec<TextRow>>>,
    },
    SetTransactionMode {
        mode: TransactionMode,
        reply: oneshot::Sender<Result<()>>,
    },
    EndTransaction {
        commit: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    TransactionState {
        reply: oneshot::Sender<TransactionState>,
    },
}

/// A row of Feather's own questions to the catalog, as text.
pub(crate) struct TextRow(pub Vec<Option<String>>);

impl TextRow {
    pub fn optional(&self, index: usize) -> Option<String> {
        self.0.get(index).cloned().flatten()
    }

    pub fn text(&self, index: usize) -> String {
        self.optional(index).unwrap_or_default()
    }

    pub fn number(&self, index: usize) -> Option<i64> {
        self.0.get(index)?.as_deref()?.parse().ok()
    }

    pub fn flag(&self, index: usize) -> bool {
        matches!(
            self.0.get(index).and_then(Option::as_deref),
            Some("t" | "true" | "1" | "YES")
        )
    }
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            is_confirmed: false,
            max_rows: 500,
            max_bytes: 32 * 1024 * 1024,
            max_cell_bytes: 1024 * 1024,
            continue_after_error: false,
            skip_rows: 0,
        }
    }
}

impl RunOptions {
    pub(crate) fn unlimited() -> Self {
        Self {
            is_confirmed: false,
            max_rows: usize::MAX,
            max_bytes: usize::MAX,
            max_cell_bytes: usize::MAX,
            continue_after_error: false,
            skip_rows: 0,
        }
    }
}

impl Connection {
    /// Connects, which ends after `settings.connect_timeout` at the latest. The network drivers run
    /// on `runtime` (`gpui_tokio::Tokio::handle`), and SQLite on a thread of its own.
    pub async fn open(
        settings: ConnectionSettings,
        password: Option<Password>,
        runtime: Handle,
    ) -> Result<Self> {
        let (commands, receiver) = mpsc::unbounded();
        let (opened, server) = oneshot::channel();
        let session = SessionOptions {
            is_read_only: settings.read_only,
            keep_alive: settings.keep_alive,
        };
        match settings.engine {
            Engine::Sqlite => {
                std::thread::Builder::new()
                    .name("feather-sqlite".to_string())
                    .spawn(move || {
                        let driver = SqliteDriver::open(settings);
                        futures::executor::block_on(start(driver, opened, session, receiver));
                    })
                    .map_err(|error| DatabaseError::local("Starting a thread", error))?;
            }
            Engine::PostgreSql => {
                runtime.spawn(async move {
                    let driver = PostgresDriver::open(settings, password).await;
                    start(driver, opened, session, receiver).await;
                });
            }
            Engine::MySql | Engine::MariaDb => {
                runtime.spawn(async move {
                    let driver = MySqlDriver::open(settings, password).await;
                    start(driver, opened, session, receiver).await;
                });
            }
        }
        let server = server
            .await
            .map_err(|_| DatabaseError::connection_lost())??;
        Ok(Self {
            commands,
            server: Arc::new(server),
            is_read_only: session.is_read_only,
        })
    }

    pub fn server(&self) -> &ServerInfo {
        &self.server
    }

    pub fn engine(&self) -> Engine {
        self.server.engine
    }

    pub fn is_read_only(&self) -> bool {
        self.is_read_only
    }

    /// Runs the statements one after the other. Each is one statement without its delimiter, as
    /// [`crate::split_statements`] finds them. A dangerous one runs only with
    /// [`RunOptions::is_confirmed`].
    pub fn execute(
        &self,
        statements: Vec<String>,
        options: RunOptions,
    ) -> Result<Execution, Unconfirmed> {
        if !options.is_confirmed {
            let dangers: Vec<_> = statements
                .iter()
                .enumerate()
                .filter_map(|(index, statement)| {
                    Some((index, classify(statement, self.engine()).danger?))
                })
                .collect();
            if !dangers.is_empty() {
                return Err(Unconfirmed(dangers));
            }
        }
        let (sender, events) = mpsc::channel(WAITING_EVENTS);
        let cancel = CancelHandle::new();
        let command = Command::Execute {
            statements,
            options,
            events: sender,
            cancel: cancel.0.clone(),
        };
        if let Err(error) = self.commands.unbounded_send(command)
            && let Command::Execute { mut events, .. } = error.into_inner()
        {
            // The channel is new and empty, so there is room for one event.
            events
                .try_send(ExecutionEvent::StatementFailed {
                    statement: 0,
                    error: DatabaseError::connection_lost(),
                    elapsed: Duration::ZERO,
                })
                .ok();
        }
        Ok(Execution { events, cancel })
    }

    /// Writes the changes of a grid, all of them or none. In [`TransactionMode::Manual`] they stay
    /// in the open transaction.
    pub fn submit(&self, target: Arc<EditTarget>, changes: Vec<RowChange>) -> Submission {
        let (reply, result) = oneshot::channel();
        let cancel = CancelHandle::new();
        self.send(Command::Submit {
            target,
            changes,
            cancel: cancel.0.clone(),
            reply,
        });
        Submission { result, cancel }
    }

    /// Changing to [`TransactionMode::Automatic`] fails while a transaction is open.
    pub async fn set_transaction_mode(&self, mode: TransactionMode) -> Result<()> {
        self.ask(|reply| Command::SetTransactionMode { mode, reply })
            .await?
    }

    pub async fn commit(&self) -> Result<()> {
        self.ask(|reply| Command::EndTransaction {
            commit: true,
            reply,
        })
        .await?
    }

    pub async fn roll_back(&self) -> Result<()> {
        self.ask(|reply| Command::EndTransaction {
            commit: false,
            reply,
        })
        .await?
    }

    pub async fn transaction_state(&self) -> Result<TransactionState> {
        self.ask(|reply| Command::TransactionState { reply }).await
    }

    /// Runs one of Feather's own questions, whatever the limits and the transaction mode are.
    pub(crate) async fn fetch(&self, sql: impl Into<String>) -> Result<Vec<TextRow>> {
        let sql = sql.into();
        self.ask(|reply| Command::Fetch { sql, reply }).await?
    }

    fn send(&self, command: Command) {
        // A failure drops the reply, and the caller that waits for it reports the lost connection.
        self.commands.unbounded_send(command).ok();
    }

    async fn ask<T>(&self, command: impl FnOnce(oneshot::Sender<T>) -> Command) -> Result<T> {
        let (reply, answer) = oneshot::channel();
        self.send(command(reply));
        answer.await.map_err(|_| DatabaseError::connection_lost())
    }
}

/// Connects, asks the server who it is, and disconnects.
pub async fn test_connection(
    settings: ConnectionSettings,
    password: Option<Password>,
    runtime: Handle,
) -> Result<(ServerInfo, Duration)> {
    let started = Instant::now();
    let connection = Connection::open(settings, password, runtime).await?;
    connection.fetch("SELECT 1").await?;
    Ok((connection.server().clone(), started.elapsed()))
}

impl Execution {
    /// `None` after the last event.
    pub async fn next(&mut self) -> Option<ExecutionEvent> {
        self.events.next().await
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// For a button that lives longer than the borrow of this.
    pub fn cancel_handle(&self) -> CancelHandle {
        self.cancel.clone()
    }

    /// Waits for the end. Fails with the first error of a statement.
    pub async fn collect(mut self) -> Result<Vec<ResultSet>> {
        let mut results = Vec::new();
        let mut columns: Arc<[ResultColumn]> = Arc::default();
        let mut collected = Vec::new();
        while let Some(event) = self.next().await {
            match event {
                ExecutionEvent::Columns { columns: new, .. } => columns = new,
                ExecutionEvent::Rows { rows, .. } => collected.extend(rows),
                ExecutionEvent::ResultFinished { statement, summary } => {
                    results.push(ResultSet {
                        statement,
                        columns: std::mem::take(&mut columns),
                        rows: std::mem::take(&mut collected),
                        summary,
                    });
                }
                ExecutionEvent::StatementFailed { error, .. } => return Err(error),
                ExecutionEvent::Finished { .. } => return Ok(results),
                ExecutionEvent::StatementStarted { .. }
                | ExecutionEvent::StatementFinished { .. }
                | ExecutionEvent::Notice { .. } => {}
            }
        }
        Err(DatabaseError::connection_lost())
    }
}

impl Drop for Execution {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Submission {
    pub async fn result(&mut self) -> Result<Vec<SubmittedRow>, SubmitError> {
        (&mut self.result).await.unwrap_or_else(|_| {
            Err(SubmitError::Failed {
                change: None,
                error: Box::new(DatabaseError::connection_lost()),
            })
        })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

impl Drop for Submission {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl CancelHandle {
    fn new() -> Self {
        Self(Arc::new(CancelState {
            is_requested: Arc::default(),
            changed: Notify::new(),
            running: Mutex::default(),
        }))
    }

    /// Stops the statement on the server too. Does nothing after the end.
    pub fn cancel(&self) {
        let state = &self.0;
        if state.is_requested.swap(true, Ordering::SeqCst) {
            return;
        }
        {
            let mut running = state.running.lock();
            if let Some(canceller) = &running.canceller {
                let request = canceller();
                running.request = request;
            }
        }
        state.changed.notify_one();
    }
}

impl CancelState {
    pub fn is_requested(&self) -> bool {
        self.is_requested.load(Ordering::SeqCst)
    }

    /// The flag alone, for the callback that SQLite asks while it works.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.is_requested.clone()
    }

    async fn requested(&self) {
        while !self.is_requested() {
            self.changed.notified().await;
        }
    }

    /// From here on a cancellation goes to the server. Fails when one came before.
    fn start(&self, canceller: Canceller) -> Result<()> {
        self.running.lock().canceller = Some(canceller);
        if self.is_requested() {
            self.running.lock().canceller = None;
            return Err(DatabaseError::cancelled());
        }
        Ok(())
    }

    /// Waits until a cancellation has left this computer, so that it cannot hit the next statement.
    async fn finish(&self) {
        let request = {
            let mut running = self.running.lock();
            running.canceller = None;
            running.request.take()
        };
        if let Some(request) = request {
            // Only a panic in the request ends in an error, and it left nothing to wait for.
            request.await.ok();
        }
    }
}

/// What a driver does for the task that owns it.
pub(crate) trait Driver: Sized {
    /// Waits, on a runtime that has a clock. Never ends for SQLite, which has no network to wait
    /// for.
    fn delay(duration: Duration) -> BoxFuture<'static, ()>;

    /// How a transaction that will write starts.
    const BEGIN_WRITING: &'static str;

    fn server(&self) -> &ServerInfo;

    fn canceller(&self) -> Canceller;

    /// Runs one statement of the user and gives its results to `sink`.
    async fn run(
        &mut self,
        statement: &str,
        classification: Classification,
        sink: &mut ResultSink,
    ) -> Result<()>;

    /// Runs a statement of Feather that has no result.
    async fn execute(&mut self, sql: &str) -> Result<()>;

    async fn fetch(&mut self, sql: &str) -> Result<Vec<TextRow>>;

    /// Runs one change of a grid, without looking at how many rows it hit.
    async fn change(&mut self, target: &EditTarget, change: &RowChange) -> Result<ChangedRows>;

    /// The row of the table that `row` was read from.
    async fn current_row(
        &mut self,
        target: &EditTarget,
        row: &[CellValue],
    ) -> Result<Option<Vec<(usize, CellValue)>>>;

    fn transaction(&self) -> TransactionState;

    fn is_closed(&mut self) -> bool;

    /// Asks the server for a sign of life.
    async fn probe(&mut self) -> bool;

    async fn reconnect(&mut self) -> Result<()>;

    /// Takes in a cancellation that may still be on its way.
    async fn settle(&mut self);

    /// Closes the connection without waiting for the server.
    fn abandon(&mut self);
}

pub(crate) struct ChangedRows {
    pub count: u64,
    /// The row as it is now, by the index of the result column.
    pub row: Option<Vec<(usize, CellValue)>>,
}

#[derive(Clone, Copy)]
struct SessionOptions {
    is_read_only: bool,
    keep_alive: Option<Duration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Flow {
    Continue,
    Stop,
}

/// Takes the results of a driver, cuts them at the limits and hands them on in batches.
pub(crate) struct ResultSink {
    events: mpsc::Sender<ExecutionEvent>,
    options: RunOptions,
    cancel: Arc<CancelState>,
    statement: usize,
    batch: Vec<Row>,
    batch_bytes: usize,
    batch_started: Instant,
    skipped: usize,
    rows: usize,
    bytes: usize,
    limit: Option<Limit>,
}

impl ResultSink {
    fn new(
        events: mpsc::Sender<ExecutionEvent>,
        options: RunOptions,
        cancel: Arc<CancelState>,
    ) -> Self {
        Self {
            events,
            options,
            cancel,
            statement: 0,
            batch: Vec::new(),
            batch_bytes: 0,
            batch_started: Instant::now(),
            skipped: 0,
            rows: 0,
            bytes: 0,
            limit: None,
        }
    }

    async fn send(&mut self, event: ExecutionEvent) {
        // Nobody listens any more when this fails, and dropping the receiver has cancelled the run.
        self.events.send(event).await.ok();
    }

    async fn start(&mut self, statement: usize) {
        self.statement = statement;
        self.reset();
        self.send(ExecutionEvent::StatementStarted { statement })
            .await;
    }

    fn reset(&mut self) {
        self.batch.clear();
        self.batch_bytes = 0;
        self.batch_started = Instant::now();
        self.skipped = 0;
        self.rows = 0;
        self.bytes = 0;
        self.limit = None;
    }

    pub fn cell_limit(&self) -> usize {
        self.options.max_cell_bytes
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_requested()
    }

    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancel.flag()
    }

    pub async fn columns(&mut self, columns: Vec<ResultColumn>) {
        self.reset();
        let statement = self.statement;
        self.send(ExecutionEvent::Columns {
            statement,
            columns: columns.into(),
        })
        .await;
    }

    /// Returns [`Flow::Stop`] when the row was one too many, or after a cancellation.
    pub async fn row(&mut self, row: Row) -> Flow {
        if self.is_cancelled() {
            return Flow::Stop;
        }
        if self.skipped < self.options.skip_rows {
            self.skipped += 1;
            return Flow::Continue;
        }
        let size: usize = row.iter().map(CellValue::size).sum();
        if self.rows >= self.options.max_rows {
            self.limit = Some(Limit::Rows);
        } else if self.rows > 0 && self.bytes.saturating_add(size) > self.options.max_bytes {
            self.limit = Some(Limit::Bytes);
        }
        if self.limit.is_some() {
            return Flow::Stop;
        }
        self.rows += 1;
        self.bytes = self.bytes.saturating_add(size);
        if self.batch.is_empty() {
            self.batch_started = Instant::now();
        }
        self.batch.push(row);
        self.batch_bytes += size;
        let full = if self.rows <= FIRST_BATCH_ROWS {
            FIRST_BATCH_ROWS
        } else {
            BATCH_ROWS
        };
        if self.batch.len() >= full
            || self.batch_bytes >= BATCH_BYTES
            || self.batch_started.elapsed() >= BATCH_AGE
        {
            self.flush().await;
        }
        Flow::Continue
    }

    async fn flush(&mut self) {
        if !self.batch.is_empty() {
            let rows = std::mem::take(&mut self.batch);
            self.batch_bytes = 0;
            let statement = self.statement;
            self.send(ExecutionEvent::Rows { statement, rows }).await;
        }
    }

    pub async fn notice(&mut self, notice: Notice) {
        let statement = self.statement;
        self.send(ExecutionEvent::Notice { statement, notice })
            .await;
    }

    pub async fn finish_result(&mut self, affected_rows: Option<u64>) {
        self.flush().await;
        let statement = self.statement;
        let summary = ResultSummary {
            rows: self.rows,
            limit: self.limit,
            affected_rows,
        };
        self.send(ExecutionEvent::ResultFinished { statement, summary })
            .await;
        self.reset();
    }
}

async fn start<D: Driver>(
    driver: Result<D>,
    opened: oneshot::Sender<Result<ServerInfo>>,
    options: SessionOptions,
    commands: mpsc::UnboundedReceiver<Command>,
) {
    match driver {
        Ok(driver) => {
            // When nobody waits any more, the connection closes again.
            if opened.send(Ok(driver.server().clone())).is_ok() {
                Session {
                    driver,
                    options,
                    mode: TransactionMode::Automatic,
                    last_use: Instant::now(),
                }
                .serve(commands)
                .await;
            }
        }
        Err(error) => {
            opened.send(Err(error)).ok();
        }
    }
}

struct Session<D> {
    driver: D,
    options: SessionOptions,
    mode: TransactionMode,
    last_use: Instant,
}

impl<D: Driver> Session<D> {
    async fn serve(mut self, mut commands: mpsc::UnboundedReceiver<Command>) {
        loop {
            // A transaction must not be kept open by Feather longer than the server allows.
            let can_wait =
                self.driver.transaction() == TransactionState::None && !self.driver.is_closed();
            let command = match self.options.keep_alive.filter(|_| can_wait) {
                Some(interval) => match select(commands.next(), D::delay(interval)).await {
                    Either::Left((command, _)) => command,
                    Either::Right(_) => {
                        if !self.driver.probe().await {
                            self.driver.abandon();
                        }
                        self.last_use = Instant::now();
                        continue;
                    }
                },
                None => commands.next().await,
            };
            let Some(command) = command else {
                break;
            };
            self.handle(command).await;
            self.last_use = Instant::now();
        }
    }

    async fn handle(&mut self, command: Command) {
        // A caller that no longer waits for its answer makes `send` fail, which is fine.
        match command {
            Command::Execute {
                statements,
                options,
                events,
                cancel,
            } => {
                let mut sink = ResultSink::new(events, options, cancel);
                self.execute(&statements, &mut sink).await;
            }
            Command::Submit {
                target,
                changes,
                cancel,
                reply,
            } => {
                reply
                    .send(self.submit(&target, &changes, &cancel).await)
                    .ok();
            }
            Command::Fetch { sql, reply } => {
                let result = match self.connected().await {
                    Ok(_) => self.driver.fetch(&sql).await,
                    Err(error) => Err(error),
                };
                reply.send(result).ok();
            }
            Command::SetTransactionMode { mode, reply } => {
                let is_open = self.driver.transaction() != TransactionState::None;
                let result = if is_open && mode != self.mode {
                    Err(DatabaseError::new(
                        ErrorKind::Settings,
                        "Commit or roll back the open transaction first.",
                    ))
                } else {
                    self.mode = mode;
                    Ok(())
                };
                reply.send(result).ok();
            }
            Command::EndTransaction { commit, reply } => {
                reply.send(self.end_transaction(commit).await).ok();
            }
            Command::TransactionState { reply } => {
                reply.send(self.driver.transaction()).ok();
            }
        }
    }

    /// Makes sure that the connection works. Returns whether it had to be made again, which happens
    /// once for each command at most.
    async fn connected(&mut self) -> Result<bool> {
        let state = self.driver.transaction();
        let works = !self.driver.is_closed()
            && (state != TransactionState::None
                || self.last_use.elapsed() < PROBE_AFTER
                || self.driver.probe().await);
        if works {
            return Ok(false);
        }
        self.driver.reconnect().await?;
        self.last_use = Instant::now();
        if state == TransactionState::None {
            Ok(true)
        } else {
            Err(DatabaseError::new(
                ErrorKind::ConnectionLost,
                "The connection was lost, and with it the open transaction: the server has rolled it back. Feather has connected again.",
            ))
        }
    }

    async fn execute(&mut self, statements: &[String], sink: &mut ResultSink) {
        let mut schema_changed = false;
        for (index, statement) in statements.iter().enumerate() {
            let started = Instant::now();
            let kind = classify(statement, self.driver.server().engine).kind;
            sink.start(index).await;
            match self.run(statement, sink).await {
                Ok(()) => {
                    schema_changed |= kind == StatementKind::Schema;
                    sink.send(ExecutionEvent::StatementFinished {
                        statement: index,
                        elapsed: started.elapsed(),
                    })
                    .await;
                }
                Err(error) => {
                    // The rows that came before the error are shown.
                    sink.flush().await;
                    let is_over =
                        matches!(error.kind, ErrorKind::Cancelled | ErrorKind::ConnectionLost);
                    sink.send(ExecutionEvent::StatementFailed {
                        statement: index,
                        error,
                        elapsed: started.elapsed(),
                    })
                    .await;
                    if is_over || !sink.options.continue_after_error {
                        break;
                    }
                }
            }
        }
        sink.send(ExecutionEvent::Finished {
            transaction: self.driver.transaction(),
            schema_changed,
        })
        .await;
    }

    async fn run(&mut self, statement: &str, sink: &mut ResultSink) -> Result<()> {
        if self.connected().await? {
            sink.notice(Notice {
                is_warning: true,
                message: "The server had closed the idle connection, so Feather connected again. Temporary tables and settings of the old connection are gone.".to_string(),
                detail: None,
            })
            .await;
        }
        let engine = self.driver.server().engine;
        let classification = classify(statement, engine);
        if self.options.is_read_only && lifts_read_only(statement, engine) {
            return Err(DatabaseError::new(
                ErrorKind::ReadOnly,
                "This data source is read-only, and a statement cannot change that. Change the data source instead.",
            ));
        }
        if needs_client_file(statement, engine) {
            return Err(DatabaseError::new(
                ErrorKind::Unsupported,
                "Feather cannot send or receive a file for this statement. Use the export of the result, or the command line program of the database.",
            ));
        }
        if self.mode == TransactionMode::Manual
            && self.driver.transaction() == TransactionState::None
            && !matches!(
                classification.kind,
                StatementKind::Transaction(_) | StatementKind::Session
            )
        {
            self.driver.execute("BEGIN").await?;
        }
        let cancel = sink.cancel.clone();
        cancel.start(self.driver.canceller())?;
        let result =
            until_cancelled::<D, _>(&cancel, self.driver.run(statement, classification, sink))
                .await;
        self.after_cancellable(&cancel, result).await
    }

    /// Leaves the connection in order after a run that could be cancelled. `None` stands for a
    /// server that did not react.
    async fn after_cancellable<T>(
        &mut self,
        cancel: &CancelState,
        result: Option<Result<T>>,
    ) -> Result<T> {
        cancel.finish().await;
        let Some(result) = result else {
            self.driver.abandon();
            return Err(DatabaseError::new(
                ErrorKind::Cancelled,
                "The server did not react to the cancellation, so Feather closed the connection.",
            ));
        };
        if cancel.is_requested()
            && !matches!(&result, Err(error) if error.kind == ErrorKind::Cancelled)
        {
            self.driver.settle().await;
        }
        if matches!(&result, Err(error) if error.kind == ErrorKind::ConnectionLost) {
            // The server can say goodbye in an error, and then the driver still takes the
            // connection for a good one.
            self.driver.abandon();
        }
        result
    }

    async fn end_transaction(&mut self, commit: bool) -> Result<()> {
        if self.driver.transaction() == TransactionState::None {
            return Ok(());
        }
        if self.driver.is_closed() {
            self.connected().await?;
        }
        if commit && self.driver.transaction() == TransactionState::Failed {
            return Err(DatabaseError::new(
                ErrorKind::Statement,
                "A statement of this transaction failed, so the server can only roll it back.",
            ));
        }
        self.driver
            .execute(if commit { "COMMIT" } else { "ROLLBACK" })
            .await
    }

    async fn submit(
        &mut self,
        target: &EditTarget,
        changes: &[RowChange],
        cancel: &CancelState,
    ) -> Result<Vec<SubmittedRow>, SubmitError> {
        let failed = |error| SubmitError::Failed {
            change: None,
            error: Box::new(error),
        };
        if self.options.is_read_only {
            return Err(failed(DatabaseError::new(
                ErrorKind::ReadOnly,
                "This data source is read-only.",
            )));
        }
        if !target.is_transactional && changes.len() > 1 {
            return Err(failed(DatabaseError::new(
                ErrorKind::Unsupported,
                "The storage engine of this table has no transactions, so a failure would leave half of the changes behind. Submit one row at a time.",
            )));
        }
        self.connected().await.map_err(failed)?;
        if self.driver.transaction() == TransactionState::Failed {
            return Err(failed(DatabaseError::new(
                ErrorKind::Statement,
                "A statement of the open transaction failed. Roll it back first.",
            )));
        }
        if self.driver.transaction() == TransactionState::None {
            self.driver
                .execute(D::BEGIN_WRITING)
                .await
                .map_err(failed)?;
            if self.mode == TransactionMode::Automatic {
                let result = self.write_changes(target, changes, cancel).await;
                return self.finish_changes(result, "COMMIT", "ROLLBACK").await;
            }
        }
        self.driver
            .execute(&format!("SAVEPOINT {SUBMIT_SAVEPOINT}"))
            .await
            .map_err(failed)?;
        let result = self.write_changes(target, changes, cancel).await;
        self.finish_changes(
            result,
            &format!("RELEASE SAVEPOINT {SUBMIT_SAVEPOINT}"),
            &format!("ROLLBACK TO SAVEPOINT {SUBMIT_SAVEPOINT}"),
        )
        .await
    }

    async fn finish_changes(
        &mut self,
        result: Result<Vec<SubmittedRow>, SubmitError>,
        keep: &str,
        undo: &str,
    ) -> Result<Vec<SubmittedRow>, SubmitError> {
        let error = match result {
            Ok(rows) => match self.driver.execute(keep).await {
                Ok(()) => return Ok(rows),
                Err(error) => SubmitError::Failed {
                    change: None,
                    error: Box::new(error),
                },
            },
            Err(error) => error,
        };
        // A server that lost the connection, or that refused the COMMIT, has rolled back by itself.
        let is_open =
            !self.driver.is_closed() && self.driver.transaction() != TransactionState::None;
        if is_open && self.driver.execute(undo).await.is_err() {
            // Closing the connection rolls back as well.
            self.driver.abandon();
        }
        Err(error)
    }

    async fn write_changes(
        &mut self,
        target: &EditTarget,
        changes: &[RowChange],
        cancel: &CancelState,
    ) -> Result<Vec<SubmittedRow>, SubmitError> {
        let mut rows = Vec::with_capacity(changes.len());
        let mut conflicts = Vec::new();
        for (index, change) in changes.iter().enumerate() {
            let failed = |error| SubmitError::Failed {
                change: Some(index),
                error: Box::new(error),
            };
            cancel.start(self.driver.canceller()).map_err(failed)?;
            let result = until_cancelled::<D, _>(cancel, self.driver.change(target, change)).await;
            let changed = self
                .after_cancellable(cancel, result)
                .await
                .map_err(failed)?;
            if changed.count == 1 {
                rows.push(SubmittedRow {
                    values: changed.row,
                });
                continue;
            }
            let (kind, current) = match change.row() {
                _ if changed.count > 1 => (ConflictKind::SeveralRows, None),
                None => (ConflictKind::BlockedByServer, None),
                Some(row) => {
                    let current = self.driver.current_row(target, row).await.map_err(failed)?;
                    let kind = match &current {
                        None => ConflictKind::Deleted,
                        Some(current) if target.is_same_row(row, current) => {
                            ConflictKind::BlockedByServer
                        }
                        Some(_) => ConflictKind::Changed,
                    };
                    (kind, current)
                }
            };
            conflicts.push(RowConflict {
                change: index,
                kind,
                current,
            });
        }
        if conflicts.is_empty() {
            Ok(rows)
        } else {
            Err(SubmitError::Conflicts(conflicts))
        }
    }
}

/// `None` when a cancellation was asked for and nothing came back in time.
async fn until_cancelled<D: Driver, T>(
    cancel: &CancelState,
    run: impl Future<Output = T>,
) -> Option<T> {
    let run = pin!(run);
    let give_up = pin!(async {
        cancel.requested().await;
        D::delay(CANCEL_LIMIT).await;
    });
    match select(run, give_up).await {
        Either::Left((result, _)) => Some(result),
        Either::Right(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(options: RunOptions) -> (ResultSink, mpsc::Receiver<ExecutionEvent>, CancelHandle) {
        let (sender, receiver) = mpsc::channel(100);
        let cancel = CancelHandle::new();
        let sink = ResultSink::new(sender, options, cancel.0.clone());
        (sink, receiver, cancel)
    }

    #[test]
    fn results_are_cut_at_the_limits() {
        futures::executor::block_on(async {
            let (mut sink, mut events, _cancel) = sink(RunOptions {
                max_rows: 2,
                ..RunOptions::default()
            });
            sink.columns(vec![ResultColumn::new("a")]).await;
            assert_eq!(sink.row(vec![CellValue::text("1")]).await, Flow::Continue);
            assert_eq!(sink.row(vec![CellValue::text("2")]).await, Flow::Continue);
            assert_eq!(sink.row(vec![CellValue::text("3")]).await, Flow::Stop);
            sink.finish_result(None).await;
            drop(sink);
            let mut rows = 0;
            let mut limit = None;
            while let Some(event) = events.next().await {
                match event {
                    ExecutionEvent::Rows { rows: batch, .. } => rows += batch.len(),
                    ExecutionEvent::ResultFinished { summary, .. } => limit = summary.limit,
                    _ => {}
                }
            }
            assert_eq!((rows, limit), (2, Some(Limit::Rows)));
        });
    }

    #[test]
    fn a_result_of_exactly_the_limit_is_complete() {
        futures::executor::block_on(async {
            let (mut sink, _events, _cancel) = sink(RunOptions {
                max_rows: 1,
                ..RunOptions::default()
            });
            assert_eq!(sink.row(vec![CellValue::Null]).await, Flow::Continue);
            assert_eq!(sink.limit, None);
        });
    }

    #[test]
    fn skipped_rows_do_not_count() {
        futures::executor::block_on(async {
            let (mut sink, _events, _cancel) = sink(RunOptions {
                max_rows: 1,
                skip_rows: 2,
                ..RunOptions::default()
            });
            assert_eq!(sink.row(vec![CellValue::text("1")]).await, Flow::Continue);
            assert_eq!(sink.row(vec![CellValue::text("2")]).await, Flow::Continue);
            assert_eq!(sink.rows, 0);
            assert_eq!(sink.row(vec![CellValue::text("3")]).await, Flow::Continue);
            assert_eq!(sink.row(vec![CellValue::text("4")]).await, Flow::Stop);
            assert_eq!((sink.rows, sink.limit), (1, Some(Limit::Rows)));
        });
    }

    #[test]
    fn one_row_above_the_byte_limit_is_still_shown() {
        futures::executor::block_on(async {
            let (mut sink, _events, _cancel) = sink(RunOptions {
                max_bytes: 2,
                ..RunOptions::default()
            });
            assert_eq!(
                sink.row(vec![CellValue::text("long")]).await,
                Flow::Continue
            );
            assert_eq!(sink.row(vec![CellValue::text("x")]).await, Flow::Stop);
            assert_eq!(sink.limit, Some(Limit::Bytes));
        });
    }

    #[test]
    fn a_cancellation_before_the_start_is_not_lost() {
        let cancel = CancelHandle::new();
        cancel.cancel();
        let canceller: Canceller = Arc::new(|| None);
        assert_eq!(
            cancel.0.start(canceller).unwrap_err().kind,
            ErrorKind::Cancelled
        );
    }

    #[test]
    fn a_cancellation_is_sent_once_and_only_while_a_statement_runs() {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let canceller: Canceller = Arc::new({
            let count = count.clone();
            move || {
                count.fetch_add(1, Ordering::SeqCst);
                None
            }
        });
        let cancel = CancelHandle::new();
        cancel.0.start(canceller.clone()).unwrap();
        cancel.cancel();
        cancel.cancel();
        assert_eq!(count.load(Ordering::SeqCst), 1);

        let cancel = CancelHandle::new();
        cancel.0.start(canceller).unwrap();
        futures::executor::block_on(cancel.0.finish());
        cancel.cancel();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
