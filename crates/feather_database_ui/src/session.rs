//! One connection that a console, or a table on the screen, works with.

use crate::{
    cancelled, closed, one_line,
    store::{DatabaseStore, SourceId},
    update_with_window,
};
use feather_database::{
    CancelHandle, Connection, Danger, DatabaseError, EditTarget, Editability, ErrorKind,
    ExecutionEvent, ResultColumn, RowChange, RunOptions, ServerInfo, SubmitError, SubmittedRow,
    TransactionMode, TransactionState, Unconfirmed,
};
use futures::{FutureExt as _, channel::oneshot};
use gpui::{
    AppContext as _, AsyncWindowContext, Context, Entity, PromptLevel, SharedString, Task,
    WeakEntity,
};
use std::sync::Arc;

const SHOWN_STATEMENT_LENGTH: usize = 2_000;

pub struct Session {
    store: WeakEntity<DatabaseStore>,
    pub source: SourceId,
    pub schema: Option<String>,
    /// What the user knows it by: the file name of the console, or the name of the table.
    pub label: SharedString,
    connection: Option<Connection>,
    mode: TransactionMode,
    transaction: TransactionState,
    activity: Option<Activity>,
}

/// What the connection is doing. There is only one thing at a time.
#[derive(Default)]
struct Activity {
    /// Ends the waiting for something that has no handle of its own.
    stop: Option<oneshot::Sender<()>>,
    cancel: Option<CancelHandle>,
    is_cancelled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunEnd {
    Finished,
    /// The user did not want to run a dangerous statement.
    Declined,
}

impl Session {
    pub fn new(
        store: &Entity<DatabaseStore>,
        source: SourceId,
        schema: Option<String>,
        label: SharedString,
        cx: &mut gpui::App,
    ) -> Entity<Self> {
        let mode = if store.read(cx).options(&source).manual_commit {
            TransactionMode::Manual
        } else {
            TransactionMode::Automatic
        };
        let session = cx.new(|_| Self {
            store: store.downgrade(),
            source,
            schema,
            label,
            connection: None,
            mode,
            transaction: TransactionState::None,
            activity: None,
        });
        let weak_session = session.downgrade();
        store.update(cx, |store, _| store.add_session(weak_session));
        session
    }

    pub fn is_connected(&self) -> bool {
        self.connection.is_some()
    }

    /// What answered, once the session is connected.
    pub fn server(&self) -> Option<&ServerInfo> {
        self.connection.as_ref().map(Connection::server)
    }

    pub fn is_busy(&self) -> bool {
        self.activity.is_some()
    }

    pub fn mode(&self) -> TransactionMode {
        self.mode
    }

    pub fn transaction(&self) -> TransactionState {
        self.transaction
    }

    /// Works with another data source or schema from now on. The caller has asked about an open
    /// transaction.
    pub fn set_target(&mut self, source: SourceId, schema: Option<String>, cx: &mut Context<Self>) {
        if self.source == source && self.schema == schema {
            return;
        }
        self.disconnect(cx);
        self.source = source;
        self.schema = schema;
    }

    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.cancel();
        self.connection = None;
        self.transaction = TransactionState::None;
        cx.notify();
    }

    pub fn cancel(&mut self) {
        if let Some(activity) = &mut self.activity {
            activity.is_cancelled = true;
            if let Some(cancel) = &activity.cancel {
                cancel.cancel();
            }
            if let Some(stop) = activity.stop.take() {
                // Nobody waits for it any more when this fails.
                stop.send(()).ok();
            }
        }
    }

    fn begin(&mut self, cx: &mut Context<Self>) -> Result<oneshot::Receiver<()>, DatabaseError> {
        if self.activity.is_some() {
            return Err(DatabaseError::new(
                ErrorKind::Unsupported,
                "Another statement still runs here. Wait for it, or cancel it.",
            ));
        }
        let (stop, stopped) = oneshot::channel();
        self.activity = Some(Activity {
            stop: Some(stop),
            ..Activity::default()
        });
        cx.notify();
        Ok(stopped)
    }

    fn end(&mut self, cx: &mut Context<Self>) {
        self.activity = None;
        cx.notify();
    }

    fn lost(&mut self, cx: &mut Context<Self>) {
        self.connection = None;
        self.transaction = TransactionState::None;
        cx.notify();
    }

    /// Changing to automatic while a transaction is open is refused with a sentence.
    pub fn set_mode(
        &mut self,
        mode: TransactionMode,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), DatabaseError>> {
        let Some(connection) = self.connection.clone() else {
            self.mode = mode;
            cx.notify();
            return Task::ready(Ok(()));
        };
        cx.spawn(async move |this, cx| {
            connection.set_transaction_mode(mode).await?;
            this.update(cx, |this, cx| {
                this.mode = mode;
                cx.notify();
            })
            .map_err(|_| closed())
        })
    }

    pub fn end_transaction(
        &mut self,
        commit: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), DatabaseError>> {
        let Some(connection) = self.connection.clone() else {
            return Task::ready(Ok(()));
        };
        cx.spawn(async move |this, cx| {
            let result = if commit {
                connection.commit().await
            } else {
                connection.roll_back().await
            };
            let transaction = connection
                .transaction_state()
                .await
                .unwrap_or(TransactionState::None);
            this.update(cx, |this, cx| {
                this.transaction = transaction;
                cx.notify();
            })
            .map_err(|_| closed())?;
            result
        })
    }

    /// Whether a result of this session can be edited.
    pub fn edit_target(
        &self,
        columns: Arc<[ResultColumn]>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Editability, DatabaseError>> {
        let Some(connection) = self.connection.clone() else {
            return Task::ready(Err(closed()));
        };
        cx.background_spawn(async move { connection.edit_target(&columns).await })
    }
}

/// The connection of the session, opened when there is none.
async fn connection(
    session: &Entity<Session>,
    mut stopped: &mut oneshot::Receiver<()>,
    cx: &mut AsyncWindowContext,
) -> Result<Connection, DatabaseError> {
    if let Some(connection) = session.read_with(cx, |session, _| session.connection.clone()) {
        return Ok(connection);
    }
    let (store, source, schema, mode) = session.read_with(cx, |session, _| {
        (
            session.store.clone(),
            session.source.clone(),
            session.schema.clone(),
            session.mode,
        )
    });
    let store = store.upgrade().ok_or_else(closed)?;
    let connecting = update_with_window(&store, cx, |store, window, cx| {
        store.connect(&source, schema.as_deref(), window, cx)
    })
    .ok_or_else(closed)?;
    let connection = futures::select_biased! {
        connection = connecting.fuse() => connection?,
        _ = stopped => return Err(cancelled()),
    };
    if mode != TransactionMode::Automatic {
        connection.set_transaction_mode(mode).await?;
    }
    session.update(cx, |session, cx| {
        session.connection = Some(connection.clone());
        cx.notify();
    });
    Ok(connection)
}

/// Runs statements one after the other and hands every event to `on_event`. A dangerous statement
/// is shown to the user first.
pub async fn run(
    session: &Entity<Session>,
    statements: Vec<String>,
    options: RunOptions,
    on_event: impl FnMut(ExecutionEvent, &mut AsyncWindowContext),
    cx: &mut AsyncWindowContext,
) -> Result<RunEnd, DatabaseError> {
    let stopped = session.update(cx, |session, cx| session.begin(cx))?;
    let result = run_statements(session, statements, options, stopped, on_event, cx).await;
    session.update(cx, |session, cx| session.end(cx));
    result
}

async fn run_statements(
    session: &Entity<Session>,
    statements: Vec<String>,
    mut options: RunOptions,
    mut stopped: oneshot::Receiver<()>,
    mut on_event: impl FnMut(ExecutionEvent, &mut AsyncWindowContext),
    cx: &mut AsyncWindowContext,
) -> Result<RunEnd, DatabaseError> {
    let connection = connection(session, &mut stopped, cx).await?;
    let mut execution = match connection.execute(statements.clone(), options.clone()) {
        Ok(execution) => execution,
        Err(Unconfirmed(dangers)) => {
            if !confirm(&statements, &dangers, cx).await {
                return Ok(RunEnd::Declined);
            }
            options.is_confirmed = true;
            connection
                .execute(statements, options)
                .map_err(|_| cancelled())?
        }
    };
    let is_cancelled = session.update(cx, |session, _| match &mut session.activity {
        Some(activity) => {
            activity.cancel = Some(execution.cancel_handle());
            activity.is_cancelled
        }
        None => true,
    });
    if is_cancelled {
        return Err(cancelled());
    }
    let mut is_finished = false;
    let mut has_new_schema = false;
    while let Some(event) = execution.next().await {
        if let ExecutionEvent::Finished {
            transaction,
            schema_changed,
        } = &event
        {
            is_finished = true;
            has_new_schema = *schema_changed;
            session.update(cx, |session, cx| {
                session.transaction = *transaction;
                cx.notify();
            });
        }
        on_event(event, cx);
    }
    if !is_finished {
        session.update(cx, |session, cx| session.lost(cx));
        return Err(DatabaseError::new(
            ErrorKind::ConnectionLost,
            "The connection to the server was lost. An open transaction was rolled back.",
        ));
    }
    if has_new_schema {
        refresh_schema(session, cx);
    }
    Ok(RunEnd::Finished)
}

/// Reads the schema again after a change, when the tree or the completion shows it.
fn refresh_schema(session: &Entity<Session>, cx: &mut AsyncWindowContext) {
    let (store, source) = session.read_with(cx, |session, _| {
        (session.store.clone(), session.source.clone())
    });
    if let Some(store) = store.upgrade() {
        // The window is gone when this fails, and the tree with it.
        update_with_window(&store, cx, |store, window, cx| {
            if store
                .source(&source)
                .is_some_and(|source| source.is_connected())
            {
                store.refresh(&source, window, cx);
            }
        });
    }
}

async fn confirm(
    statements: &[String],
    dangers: &[(usize, Danger)],
    cx: &mut AsyncWindowContext,
) -> bool {
    let detail = dangers
        .iter()
        .filter_map(|(index, danger)| {
            let statement = statements.get(*index)?;
            let shown: String = statement.chars().take(SHOWN_STATEMENT_LENGTH).collect();
            let rest = if shown.len() < statement.len() {
                "…"
            } else {
                ""
            };
            Some(format!("{}\n\n{shown}{rest}", danger.message()))
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let title = if dangers.len() == 1 {
        "Run this statement?"
    } else {
        "Run these statements?"
    };
    let answer = cx.prompt(
        PromptLevel::Warning,
        title,
        Some(&detail),
        &["Run", "Cancel"],
    );
    answer.await == Ok(0)
}

/// Writes the changes of a grid.
pub async fn submit(
    session: &Entity<Session>,
    target: Arc<EditTarget>,
    changes: Vec<RowChange>,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<SubmittedRow>, SubmitError> {
    let failed = |error| SubmitError::Failed {
        change: None,
        error: Box::new(error),
    };
    let mut stopped = session
        .update(cx, |session, cx| session.begin(cx))
        .map_err(failed)?;
    let result = async {
        let connection = connection(session, &mut stopped, cx)
            .await
            .map_err(failed)?;
        let mut submission = connection.submit(target, changes);
        let result = futures::select_biased! {
            result = Box::pin(submission.result()).fuse() => result,
            // Dropping the submission cancels it.
            _ = stopped => Err(failed(DatabaseError::new(
                ErrorKind::Cancelled,
                "The changes were canceled. Refresh to see what the table holds.",
            ))),
        };
        if let Ok(transaction) = connection.transaction_state().await {
            session.update(cx, |session, _| session.transaction = transaction);
        }
        result
    }
    .await;
    session.update(cx, |session, cx| session.end(cx));
    result
}

/// Does something else with the connection of the session, which waits for it. Dropping `work`
/// has to stop it.
pub async fn with_connection<R: 'static>(
    session: &Entity<Session>,
    work: impl FnOnce(Connection) -> Task<Result<R, DatabaseError>>,
    cx: &mut AsyncWindowContext,
) -> Result<R, DatabaseError> {
    let mut stopped = session.update(cx, |session, cx| session.begin(cx))?;
    let result = async {
        let connection = connection(session, &mut stopped, cx).await?;
        futures::select_biased! {
            result = work(connection).fuse() => result,
            _ = stopped => Err(cancelled()),
        }
    }
    .await;
    session.update(cx, |session, cx| session.end(cx));
    result
}

/// Asks what happens to open transactions before their connections close. Returns whether they may.
pub async fn settle_transactions(
    sessions: Vec<Entity<Session>>,
    cx: &mut AsyncWindowContext,
) -> bool {
    if sessions.is_empty() {
        return true;
    }
    let labels: Vec<String> = sessions
        .iter()
        .map(|session| session.read_with(cx, |session, _| one_line(&session.label, 100)))
        .collect();
    let title = if sessions.len() == 1 {
        "A transaction is still open. Commit it?"
    } else {
        "Transactions are still open. Commit them?"
    };
    let answer = cx.prompt(
        PromptLevel::Warning,
        title,
        Some(&format!(
            "{}\n\nWithout a commit, everything that was changed in it is lost.",
            labels.join("\n")
        )),
        &["Commit", "Roll Back", "Cancel"],
    );
    let commit = match answer.await {
        Ok(0) => true,
        Ok(1) => false,
        _ => return false,
    };
    for session in sessions {
        let end = session.update(cx, |session, cx| session.end_transaction(commit, cx));
        if let Err(error) = end.await
            && commit
        {
            let answer = cx.prompt(
                PromptLevel::Critical,
                "The transaction could not be committed.",
                Some(&error.message),
                &["OK"],
            );
            // It only has to be read.
            answer.await.ok();
            return false;
        }
    }
    true
}
