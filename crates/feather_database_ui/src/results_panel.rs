//! The Database Results window: the output of the statements, the plan of a statement, and one tab
//! for each result.

use crate::{
    CancelStatement, CloseResult, NextResult, PreviousResult, ShowOutput, ToggleResults,
    data_editor,
    database_settings::{DatabaseSettings, content_position},
    describe_error,
    export_dialog::ExportDialog,
    one_line,
    result_view::{ResultOrigin, ResultView},
    session::{self, RunEnd, Session},
    store::{DatabaseStore, StoreEvent},
    update_in,
};
use anyhow::Result;
use collections::HashSet;
use editor::{Editor, RunMarkState};
use feather_database::{
    Bound, DatabaseError, Engine, ErrorKind, ExecutionEvent, ExportFormat, Limit, PlanNode, Row,
    RunOptions, StatementKind, TransactionMode, TransactionState, analyze_statement, classify,
    export_to_file, read_analysis, read_plan,
};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, Pixels, PromptLevel, Render, ScrollHandle, SharedString, Subscription,
    Task, WeakEntity, Window,
};
use language::{Bias, Buffer, ToOffset as _, ToPoint as _};
use project::Project;
use settings::{Settings as _, SettingsStore};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use ui::{
    Banner, ListItem, ListItemSpacing, Metrics, Severity, Tab, TabBar, Tooltip, WithScrollbar as _,
    prelude::*,
};
use util::ResultExt as _;
use workspace::{
    Pane, Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

const PANEL_KEY: &str = "DatabaseResultsPanel";
const KEPT_OUTPUT: usize = 200;
const SHOWN_STATEMENT_LENGTH: usize = 200;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
/// More steps than any plan has.
const MOST_PLAN_ROWS: usize = 10_000;
/// How much of a statement the question before an analysis shows.
const SHOWN_ANALYSED_LENGTH: usize = 2_000;

/// The rows of a plan. `None` when the user did not want the statement to run.
async fn ask_for_plan(
    session: &Entity<Session>,
    explain: String,
    is_confirmed: bool,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Vec<Row>>, DatabaseError> {
    let options = RunOptions {
        max_rows: MOST_PLAN_ROWS,
        max_cell_bytes: usize::MAX,
        is_confirmed,
        ..RunOptions::default()
    };
    let mut rows = Vec::new();
    let mut failure = None;
    let end = session::run(
        session,
        vec![explain],
        options,
        |event, _| match event {
            ExecutionEvent::Rows { rows: new, .. } => rows.extend(new),
            ExecutionEvent::StatementFailed { error, .. } => failure = Some(error),
            _ => {}
        },
        cx,
    )
    .await;
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(match end? {
        RunEnd::Finished => Some(rows),
        RunEnd::Declined => None,
    })
}

/// Runs a statement for Explain Analyse, with the engine that answered. One that changes data is
/// shown first, and a read-only data source refuses it.
async fn run_analysis(
    store: &Entity<DatabaseStore>,
    session: &Entity<Session>,
    statement: &str,
    original: &str,
    cx: &mut AsyncWindowContext,
) -> Result<Option<(Engine, Vec<Row>)>, DatabaseError> {
    // The server says which engine it is and which version, and so which statement it takes.
    let (server, is_read_only) = session::with_connection(
        session,
        |connection| Task::ready(Ok((connection.server().clone(), connection.is_read_only()))),
        cx,
    )
    .await?;
    let explain = analyze_statement(&server, statement)
        .map_err(|message| DatabaseError::new(ErrorKind::Unsupported, message))?;
    let changes_data = classify(statement, server.engine).kind != StatementKind::Read;
    if changes_data {
        if is_read_only {
            return Err(DatabaseError::new(
                ErrorKind::ReadOnly,
                "This data source is read-only, and Explain Analyse would run a statement that changes data.",
            ));
        }
        let consequence = match session.read_with(cx, |session, _| session.mode()) {
            TransactionMode::Automatic => "The change is committed at once.",
            TransactionMode::Manual => {
                "The change stays in the open transaction until you commit or roll back."
            }
        };
        let shown: String = explain.chars().take(SHOWN_ANALYSED_LENGTH).collect();
        let detail = format!(
            "Explain Analyse runs the statement, and it changes data. {consequence}\n\n{shown}"
        );
        let answer = cx.prompt(
            PromptLevel::Warning,
            "Run this statement to analyse it?",
            Some(&detail),
            &["Execute", "Cancel"],
        );
        if answer.await != Ok(0) {
            return Ok(None);
        }
    }
    let source = session.read_with(cx, |session, _| session.source.clone());
    store.update(cx, |store, cx| store.add_history(&source, original, cx));
    let rows = ask_for_plan(session, explain, changes_data, cx).await?;
    Ok(rows.map(|rows| (server.engine, rows)))
}

/// One statement of a console, and where it starts.
#[derive(Clone)]
pub struct ConsoleStatement {
    /// What goes to the server.
    pub text: String,
    /// As it stands in the console, with its parameters.
    pub original: String,
    pub start: language::Anchor,
    pub end: language::Anchor,
    /// Where the values of the parameters went.
    pub bound: Option<Bound>,
}

pub struct RunRequest {
    pub session: Entity<Session>,
    pub buffer: Entity<Buffer>,
    pub statements: Vec<ConsoleStatement>,
    /// Below the console instead of in this window.
    pub is_in_editor: bool,
    /// The pane of the console, which the results go below.
    pub console_pane: Option<WeakEntity<Pane>>,
}

/// Where in a console an error is.
#[derive(Clone)]
struct ErrorPlace {
    buffer: WeakEntity<Buffer>,
    anchor: language::Anchor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LineKind {
    Info,
    Warning,
    Error,
}

struct OutputEntry {
    source: SharedString,
    statement: SharedString,
    lines: Vec<(LineKind, SharedString)>,
    elapsed: Option<Duration>,
    is_running: bool,
    place: Option<ErrorPlace>,
}

/// What a run has made so far.
#[derive(Default)]
struct RunProgress {
    has_started: bool,
    first_result: Option<Entity<ResultView>>,
    results: Vec<Entity<ResultView>>,
    /// The one that gets the next rows.
    current: Option<Entity<ResultView>>,
    has_failed: bool,
    /// The statement that runs now.
    statement: usize,
}

struct Plan {
    title: SharedString,
    nodes: Vec<PlanNode>,
    /// The steps that are closed, by their place among all steps.
    closed: HashSet<usize>,
}

struct RunningExport {
    id: usize,
    label: SharedString,
    rows: Arc<AtomicUsize>,
    session: Entity<Session>,
}

pub struct ResultsPanel {
    focus_handle: FocusHandle,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    results: Vec<Entity<ResultView>>,
    /// The output, or the plan, is shown when this is `None`.
    active: Option<usize>,
    plan: Option<Plan>,
    shows_plan: bool,
    output: Vec<OutputEntry>,
    output_scroll_handle: ScrollHandle,
    exports: Vec<RunningExport>,
    next_export: usize,
    /// How the last export ended.
    export_message: Option<(Severity, SharedString)>,
    _subscriptions: Vec<Subscription>,
}

impl ResultsPanel {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: gpui::AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, _, cx| Self::new(workspace, cx))
    }

    pub fn new(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> Entity<Self> {
        let project = workspace.project().clone();
        let store = DatabaseStore::of_project(&project, cx);
        let workspace = workspace.weak_handle();
        cx.new(|cx| {
            let subscriptions = vec![
                cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
                cx.subscribe(&store, |this: &mut Self, _, event, cx| {
                    if let StoreEvent::ConsoleClosed(console) = event {
                        this.drop_results_of(*console, cx);
                    }
                }),
            ];
            Self {
                focus_handle: cx.focus_handle(),
                project,
                workspace,
                store,
                results: Vec::new(),
                active: None,
                plan: None,
                shows_plan: false,
                output: Vec::new(),
                output_scroll_handle: ScrollHandle::new(),
                exports: Vec::new(),
                next_export: 0,
                export_message: None,
                _subscriptions: subscriptions,
            }
        })
    }

    pub fn active_result(&self) -> Option<&Entity<ResultView>> {
        self.results.get(self.active?)
    }

    fn activate(&mut self, index: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.focus_handle.contains_focused(window, cx);
        self.active = index.filter(|index| *index < self.results.len());
        self.shows_plan = false;
        if had_focus {
            window.focus(&self.activation_focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn activate_view(
        &mut self,
        view: &Entity<ResultView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self.results.iter().position(|other| other == view);
        self.activate(index, window, cx);
    }

    /// The results of an earlier run make room, unless the user has changed something in them.
    fn drop_results_of(&mut self, console: EntityId, cx: &mut Context<Self>) {
        let active = self.active_result().cloned();
        self.results.retain(|view| {
            let view = view.read(cx);
            view.has_changes()
                || !matches!(
                    view.origin(),
                    ResultOrigin::Statement { console: other, .. } if *other == console
                )
        });
        self.active =
            active.and_then(|active| self.results.iter().position(|view| *view == active));
        cx.notify();
    }

    // Running

    pub fn run(&mut self, request: RunRequest, window: &mut Window, cx: &mut Context<Self>) {
        let options = RunOptions {
            max_rows: DatabaseSettings::get_global(cx).row_limit,
            ..RunOptions::default()
        };
        cx.spawn_in(window, async move |this, cx| {
            let mut progress = RunProgress::default();
            let texts = request
                .statements
                .iter()
                .map(|statement| statement.text.clone())
                .collect();
            let result = session::run(
                &request.session,
                texts,
                options,
                |event, cx| {
                    update_in(&this, cx, |this, window, cx| {
                        this.take_event(&request, &mut progress, event, window, cx)
                    });
                },
                cx,
            )
            .await;
            update_in(&this, cx, |this, window, cx| {
                this.end_run(&request, progress, result, window, cx)
            });
        })
        .detach();
    }

    fn take_event(
        &mut self,
        request: &RunRequest,
        progress: &mut RunProgress,
        event: ExecutionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !progress.has_started {
            progress.has_started = true;
            self.drop_results_of(request.buffer.entity_id(), cx);
        }
        match event {
            ExecutionEvent::StatementStarted { statement } => {
                if let Some(statement) = request.statements.get(statement) {
                    let source = request.session.read(cx).source.clone();
                    self.store.update(cx, |store, cx| {
                        store.add_history(&source, &statement.original, cx)
                    });
                }
                self.mark(request, statement, RunMarkState::Running, cx);
                progress.statement = statement;
                let text = request
                    .statements
                    .get(statement)
                    .map(|statement| one_line(&statement.text, SHOWN_STATEMENT_LENGTH))
                    .unwrap_or_default();
                self.add_output(OutputEntry {
                    source: request.session.read(cx).label.clone(),
                    statement: text.into(),
                    lines: Vec::new(),
                    elapsed: None,
                    is_running: true,
                    place: None,
                });
            }
            ExecutionEvent::Columns { statement, columns } => {
                let number = progress.results.len() + 1;
                let label = request.session.read(cx).label.clone();
                let text = request
                    .statements
                    .get(statement)
                    .map(|statement| statement.text.clone())
                    .unwrap_or_default();
                let row_limit = DatabaseSettings::get_global(cx).row_limit;
                let view = ResultView::new(
                    ResultOrigin::Statement {
                        console: request.buffer.entity_id(),
                        text,
                    },
                    format!("{label}: {number}").into(),
                    request.session.clone(),
                    self.store.clone(),
                    row_limit,
                    window,
                    cx,
                );
                view.update(cx, |view, cx| view.start(columns, cx));
                let is_first = progress.first_result.is_none();
                if is_first {
                    progress.first_result = Some(view.clone());
                }
                if request.is_in_editor {
                    self.show_in_editor(request, view.clone(), is_first, window, cx);
                } else {
                    self.results.push(view.clone());
                    if is_first {
                        self.activate_view(&view, window, cx);
                    }
                }
                progress.results.push(view.clone());
                progress.current = Some(view);
            }
            ExecutionEvent::Rows { rows, .. } => {
                if let Some(view) = &progress.current {
                    view.update(cx, |view, cx| view.push_rows(rows, cx));
                }
            }
            ExecutionEvent::Notice { notice, .. } => {
                let kind = if notice.is_warning {
                    LineKind::Warning
                } else {
                    LineKind::Info
                };
                let text = match &notice.detail {
                    Some(detail) => format!("{}\n{detail}", notice.message),
                    None => notice.message,
                };
                self.add_line(kind, text);
            }
            ExecutionEvent::ResultFinished { summary, .. } => {
                let mut texts = Vec::new();
                if progress.current.is_some() {
                    texts.push(match summary.limit {
                        Some(Limit::Rows) => {
                            format!("The first {} rows, there are more", summary.rows)
                        }
                        Some(Limit::Bytes) => format!(
                            "The first {} rows, the rest is too large to load at once",
                            summary.rows
                        ),
                        None => count_of("row", summary.rows as u64),
                    });
                }
                if let Some(affected) = summary.affected_rows {
                    texts.push(format!("{} affected", count_of("row", affected)));
                }
                for text in texts {
                    self.add_line(LineKind::Info, text);
                }
                if let Some(view) = progress.current.take() {
                    view.update(cx, |view, cx| view.finish(summary, cx));
                }
            }
            ExecutionEvent::StatementFinished { elapsed, .. } => {
                self.mark(request, progress.statement, RunMarkState::Passed, cx);
                if let Some(entry) = self.output.last_mut() {
                    entry.elapsed = Some(elapsed);
                    entry.is_running = false;
                }
            }
            ExecutionEvent::StatementFailed {
                statement,
                error,
                elapsed,
            } => {
                progress.has_failed = true;
                self.mark(request, statement, RunMarkState::Failed, cx);
                self.add_line(LineKind::Error, describe_error(&error));
                let place = request
                    .statements
                    .get(statement)
                    .map(|statement| error_place(request, statement, &error, cx));
                if let Some(entry) = self.output.last_mut() {
                    entry.elapsed = Some(elapsed);
                    entry.is_running = false;
                    entry.place = place;
                }
            }
            ExecutionEvent::Finished { transaction, .. } => {
                if transaction == TransactionState::Failed {
                    self.add_line(
                        LineKind::Warning,
                        "The transaction has failed. The server refuses every statement until it is rolled back.",
                    );
                }
            }
        }
        cx.notify();
    }

    fn end_run(
        &mut self,
        request: &RunRequest,
        progress: RunProgress,
        result: Result<RunEnd, DatabaseError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for view in &progress.results {
            view.update(cx, |view, cx| view.run_ended(window, cx));
        }
        if let Some(entry) = self.output.last_mut() {
            entry.is_running = false;
        }
        // Below the console, this window opens only for what the results do not say.
        if request.is_in_editor
            && (result != Ok(RunEnd::Finished)
                || progress.has_failed
                || progress.first_result.is_none())
            && result != Ok(RunEnd::Declined)
        {
            self.open_window(window, cx);
        }
        match result {
            Err(error) => {
                if !progress.has_started {
                    self.add_output(OutputEntry {
                        source: request.session.read(cx).label.clone(),
                        statement: request
                            .statements
                            .first()
                            .map(|statement| one_line(&statement.text, SHOWN_STATEMENT_LENGTH))
                            .unwrap_or_default()
                            .into(),
                        lines: Vec::new(),
                        elapsed: None,
                        is_running: false,
                        place: None,
                    });
                }
                self.mark(request, progress.statement, RunMarkState::Failed, cx);
                self.add_line(LineKind::Error, describe_error(&error));
                self.activate(None, window, cx);
            }
            Ok(RunEnd::Declined) => {}
            Ok(RunEnd::Finished) => {
                if progress.has_failed || progress.first_result.is_none() {
                    self.activate(None, window, cx);
                }
                let session = request.session.read(cx);
                let (source, schema) = (session.source.clone(), session.schema.clone());
                // The connection works, so the names for the completion can be read as well.
                self.store.update(cx, |store, cx| {
                    store.load_for_completion(&source, schema, window, cx)
                });
            }
        }
        cx.notify();
    }

    fn add_output(&mut self, entry: OutputEntry) {
        self.output.push(entry);
        let surplus = self.output.len().saturating_sub(KEPT_OUTPUT);
        self.output.drain(..surplus);
        self.output_scroll_handle.scroll_to_bottom();
    }

    fn add_line(&mut self, kind: LineKind, text: impl Into<SharedString>) {
        if let Some(entry) = self.output.last_mut() {
            entry.lines.push((kind, text.into()));
        }
        self.output_scroll_handle.scroll_to_bottom();
    }

    /// Something that a console did without a statement, such as a commit, did not work.
    pub fn show_error(
        &mut self,
        source: SharedString,
        error: &DatabaseError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_output(OutputEntry {
            source,
            statement: SharedString::default(),
            lines: vec![(LineKind::Error, describe_error(error).into())],
            elapsed: None,
            is_running: false,
            place: None,
        });
        self.activate(None, window, cx);
    }

    // The tabs

    fn close_result(&mut self, _: &CloseResult, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(view) = self.active_result().cloned() {
            self.close(view, window, cx);
        }
    }

    pub fn close(&mut self, view: Entity<ResultView>, window: &mut Window, cx: &mut Context<Self>) {
        // The session is that of the console, which goes on without this tab.
        let has_changes = view.read(cx).has_changes();
        cx.spawn_in(window, async move |this, cx| {
            if has_changes && !may_drop_changes(cx).await {
                return;
            }
            update_in(&this, cx, |this, window, cx| {
                let active = this.active_result().cloned();
                let position = this.results.iter().position(|other| *other == view);
                this.results.retain(|other| *other != view);
                let next = match active {
                    Some(active) if active != view => {
                        this.results.iter().position(|other| *other == active)
                    }
                    Some(_) => {
                        position.map(|position| position.min(this.results.len().saturating_sub(1)))
                    }
                    None => None,
                };
                this.activate(next, window, cx);
            });
        })
        .detach();
    }

    fn show_output(&mut self, _: &ShowOutput, window: &mut Window, cx: &mut Context<Self>) {
        self.activate(None, window, cx);
    }

    /// The output comes before the first result.
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.results.len() + 1;
        let current = self.active.map_or(0, |index| index + 1);
        let next = if forward {
            (current + 1) % count
        } else {
            (current + count - 1) % count
        };
        self.activate(next.checked_sub(1), window, cx);
    }

    fn next_result(&mut self, _: &NextResult, window: &mut Window, cx: &mut Context<Self>) {
        self.step(true, window, cx);
    }

    fn previous_result(&mut self, _: &PreviousResult, window: &mut Window, cx: &mut Context<Self>) {
        self.step(false, window, cx);
    }

    // Exporting

    pub fn ask_for_export(
        &mut self,
        label: SharedString,
        statement: String,
        inserts: ExportFormat,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let panel = cx.weak_entity();
        let workspace = self.workspace.clone();
        // The dialog takes the focus, which this window still looks at right now.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    ExportDialog::open(
                        workspace,
                        label.clone(),
                        inserts,
                        move |format, path, window, cx| {
                            panel
                                .update(cx, |this, cx| {
                                    this.start_export(
                                        label, statement, format, path, session, window, cx,
                                    )
                                })
                                .log_err();
                        },
                        window,
                        cx,
                    )
                })
                .log_err();
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn start_export(
        &mut self,
        label: SharedString,
        statement: String,
        format: ExportFormat,
        path: PathBuf,
        session: Entity<Session>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_export;
        self.next_export += 1;
        let rows = Arc::new(AtomicUsize::new(0));
        self.exports.push(RunningExport {
            id,
            label: label.clone(),
            rows: rows.clone(),
            session: session.clone(),
        });
        self.export_message = None;
        cx.spawn_in(window, async move |this, cx| {
            let file_name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let executor = cx.background_executor().clone();
            // Draws the number of rows so far, until it is dropped.
            let _progress = cx.spawn({
                let this = this.clone();
                let executor = executor.clone();
                async move |cx| {
                    loop {
                        executor.timer(PROGRESS_INTERVAL).await;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            break;
                        }
                    }
                }
            });
            let result = session::with_connection(
                &session,
                move |connection| {
                    executor.spawn(async move {
                        export_to_file(&connection, statement, &format, &path, |count| {
                            rows.store(count, Ordering::SeqCst)
                        })
                        .await
                    })
                },
                cx,
            )
            .await;
            update_in(&this, cx, |this, _, cx| {
                this.exports.retain(|export| export.id != id);
                this.export_message = Some(match result {
                    Ok(count) => (
                        Severity::Success,
                        format!("{} written to {file_name}.", count_of("row", count as u64)).into(),
                    ),
                    Err(error) if error.kind == ErrorKind::Cancelled => (
                        Severity::Info,
                        format!("The export of {label} was canceled. No file was written.").into(),
                    ),
                    Err(error) => (
                        Severity::Error,
                        format!("{label} was not exported. {}", describe_error(&error)).into(),
                    ),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // Below the console, and the gutter of the console

    fn show_in_editor(
        &self,
        request: &RunRequest,
        view: Entity<ResultView>,
        replaces: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        let console_pane = request.console_pane.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    data_editor::show_in_editor(
                        workspace,
                        &store,
                        view,
                        console_pane.and_then(|pane| pane.upgrade()),
                        replaces,
                        window,
                        cx,
                    )
                })
                .log_err();
        });
    }

    fn open_window(&self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.open_panel::<ResultsPanel>(window, cx)
                })
                .log_err();
        });
    }

    fn mark(
        &self,
        request: &RunRequest,
        statement: usize,
        state: RunMarkState,
        cx: &mut Context<Self>,
    ) {
        let Some(statement) = request.statements.get(statement) else {
            return;
        };
        let console = self
            .store
            .read(cx)
            .console(request.buffer.entity_id())
            .cloned();
        if let Some(console) = console {
            console.update(cx, |console, cx| {
                console.set_mark(statement.start..statement.end, state, cx)
            });
        }
    }

    // The plan

    /// Asks for the plan of a statement and shows it as a tree.
    pub fn explain(
        &mut self,
        session: Entity<Session>,
        engine: Engine,
        explain: String,
        statement: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = session.read(cx).label.clone();
        let title: SharedString = one_line(&statement, SHOWN_STATEMENT_LENGTH).into();
        cx.spawn_in(window, async move |this, cx| {
            let rows = match ask_for_plan(&session, explain, false, cx).await {
                Ok(Some(rows)) => Ok(rows),
                // The user did not want it to run.
                Ok(None) => return,
                Err(error) => Err(error),
            };
            update_in(&this, cx, |this, window, cx| {
                let nodes = rows.and_then(|rows| {
                    read_plan(engine, &rows)
                        .map_err(|message| DatabaseError::new(ErrorKind::Statement, message))
                });
                this.show_plan(title, label, nodes, window, cx);
            });
        })
        .detach();
    }

    /// Runs a statement, after a question when it changes data, and shows how it went as a tree.
    /// `statement` goes to the server, `original` is how the console has it.
    pub fn analyse(
        &mut self,
        session: Entity<Session>,
        statement: String,
        original: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = session.read(cx).label.clone();
        let title: SharedString =
            format!("Analysed: {}", one_line(&original, SHOWN_STATEMENT_LENGTH)).into();
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            let answer = run_analysis(&store, &session, &statement, &original, cx).await;
            let (engine, rows) = match answer {
                Ok(Some(answer)) => answer,
                // The user did not want it to run.
                Ok(None) => return,
                Err(error) => {
                    update_in(&this, cx, |this, window, cx| {
                        this.show_error(label, &error, window, cx)
                    });
                    return;
                }
            };
            update_in(&this, cx, |this, window, cx| {
                let nodes = read_analysis(engine, &rows)
                    .map_err(|message| DatabaseError::new(ErrorKind::Statement, message));
                this.show_plan(title, label, nodes, window, cx);
            });
        })
        .detach();
    }

    fn show_plan(
        &mut self,
        title: SharedString,
        label: SharedString,
        nodes: Result<Vec<PlanNode>, DatabaseError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match nodes {
            Ok(nodes) => {
                self.plan = Some(Plan {
                    title,
                    nodes,
                    closed: HashSet::default(),
                });
                self.activate(None, window, cx);
                self.shows_plan = true;
                cx.notify();
            }
            Err(error) => self.show_error(label, &error, window, cx),
        }
    }

    /// The steps of the plan that are on the screen, with their depth and their place among all.
    fn plan_lines(plan: &Plan) -> Vec<(usize, usize, &PlanNode)> {
        fn add<'a>(
            node: &'a PlanNode,
            depth: usize,
            place: &mut usize,
            shown: bool,
            closed: &HashSet<usize>,
            lines: &mut Vec<(usize, usize, &'a PlanNode)>,
        ) {
            let own = *place;
            *place += 1;
            if shown {
                lines.push((own, depth, node));
            }
            let shown = shown && !closed.contains(&own);
            for child in &node.children {
                add(child, depth + 1, place, shown, closed, lines);
            }
        }
        let mut lines = Vec::new();
        let mut place = 0;
        for node in &plan.nodes {
            add(node, 0, &mut place, true, &plan.closed, &mut lines);
        }
        lines
    }

    fn render_plan(&self, plan: &Plan, cx: &mut Context<Self>) -> AnyElement {
        let lines: Vec<AnyElement> = Self::plan_lines(plan)
            .into_iter()
            .map(|(place, depth, node)| {
                let details = node
                    .details
                    .iter()
                    .map(|(name, value)| format!("{name}: {value}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                let tooltip: SharedString = if details.is_empty() {
                    node.name.clone().into()
                } else {
                    format!("{}\n{details}", node.name).into()
                };
                let is_open = (!node.children.is_empty()).then(|| !plan.closed.contains(&place));
                ListItem::new(("database-plan-step", place))
                    .aria_label(node.name.clone())
                    .spacing(ListItemSpacing::Dense)
                    .indent_level(depth)
                    .indent_step_size(Metrics::get(cx).tree_indent.pixels())
                    .toggle(is_open)
                    .always_show_disclosure_icon(true)
                    .on_toggle(cx.listener(move |this, _, _, cx| {
                        if let Some(plan) = &mut this.plan
                            && !plan.closed.remove(&place)
                        {
                            plan.closed.insert(place);
                        }
                        cx.notify();
                    }))
                    .tooltip(Tooltip::text(tooltip))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(Label::new(node.name.clone()).single_line())
                            .child(
                                Label::new(details)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .single_line()
                                    .truncate(),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                div().px_2().py_1().child(
                    Label::new(plan.title.clone())
                        .size(LabelSize::Small)
                        .buffer_font(cx)
                        .single_line()
                        .truncate(),
                ),
            )
            .child(
                v_flex()
                    .id("database-plan")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(lines),
            )
            .into_any_element()
    }

    // Drawing

    fn go_to_error(&self, place: ErrorPlace, window: &mut Window, cx: &mut Context<Self>) {
        let Some(buffer) = place.buffer.upgrade() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            let point = {
                let buffer = buffer.read(cx);
                place.anchor.to_point(buffer)
            };
            workspace
                .update(cx, |workspace, cx| {
                    let editor = workspace.open_project_item::<Editor>(
                        None, buffer, true, true, true, false, window, cx,
                    );
                    editor.update(cx, |editor, cx| {
                        editor.go_to_singleton_buffer_point(point, window, cx)
                    });
                })
                .log_err();
        });
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut bar = TabBar::new("database-result-tabs").child(
            Tab::new("database-output")
                .toggle_state(self.active.is_none() && !self.shows_plan)
                .child(Label::new("Output"))
                .on_click(cx.listener(|this, _, window, cx| this.activate(None, window, cx))),
        );
        if self.plan.is_some() {
            bar = bar.child(
                Tab::new("database-plan-tab")
                    .toggle_state(self.active.is_none() && self.shows_plan)
                    .child(Label::new("Plan"))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.activate(None, window, cx);
                        this.shows_plan = true;
                    })),
            );
        }
        for (index, view) in self.results.iter().enumerate() {
            let shown = view.read(cx);
            let title = shown.title();
            let label = if shown.has_changes() {
                Label::new(format!("{title} *")).color(Color::Modified)
            } else {
                Label::new(title)
            };
            let closed_view = view.clone();
            bar = bar.child(
                Tab::new(("database-result-tab", index))
                    .toggle_state(self.active == Some(index))
                    .child(label)
                    .end_slot(
                        IconButton::new(("close-database-result", index), IconName::Close)
                            .icon_size(IconSize::Small)
                            .aria_label("Close")
                            .tooltip(Tooltip::text("Close"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.close(closed_view.clone(), window, cx);
                            })),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate(Some(index), window, cx)
                    })),
            );
        }
        // Feather: Options and Hide, as every tool window has them.
        bar.end_child(workspace::tool_window_actions(cx.entity_id(), cx))
    }

    fn render_exports(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut rows: Vec<AnyElement> = self
            .exports
            .iter()
            .map(|export| {
                let count = export.rows.load(Ordering::SeqCst);
                let session = export.session.clone();
                h_flex()
                    .px(Metrics::get(cx).header_inset.rems())
                    .py_1p5()
                    .gap_2()
                    .child(Label::new(format!(
                        "Exporting {}: {} so far",
                        export.label,
                        count_of("row", count as u64)
                    )))
                    .child(
                        Button::new(("cancel-export", export.id), "Cancel")
                            .tab_index(0isize)
                            .on_click(move |_, _, cx| {
                                session.update(cx, |session, _| session.cancel())
                            }),
                    )
                    .into_any_element()
            })
            .collect();
        if let Some((severity, message)) = &self.export_message {
            rows.push(
                Banner::new()
                    .severity(*severity)
                    .child(Label::new(message.clone()))
                    .action_slot(
                        IconButton::new("close-export-message", IconName::Close)
                            .icon_size(IconSize::Small)
                            .aria_label("Close")
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.export_message = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            );
        }
        rows
    }

    fn render_output(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.output.is_empty() {
            return feather_shell::empty_state(
                "Run a statement in a console, or open a table in the Database window.",
            )
            .into_any_element();
        }
        let entries: Vec<AnyElement> = self
            .output
            .iter()
            .enumerate()
            .map(|(index, entry)| self.render_output_entry(index, entry, cx))
            .collect();
        div()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                v_flex()
                    .id("database-output-entries")
                    .size_full()
                    .p_2()
                    .gap_2()
                    .overflow_y_scroll()
                    .track_scroll(&self.output_scroll_handle)
                    .children(entries),
            )
            .vertical_scrollbar_for(&self.output_scroll_handle, window, cx)
            .into_any_element()
    }

    fn render_output_entry(
        &self,
        index: usize,
        entry: &OutputEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let time = match entry.elapsed {
            Some(elapsed) => shown_duration(elapsed),
            None if entry.is_running => "running…".to_string(),
            None => String::new(),
        };
        v_flex()
            .flex_none()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Label::new(entry.source.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .flex_none(),
                    )
                    .child(
                        Label::new(entry.statement.clone())
                            .size(LabelSize::Small)
                            .buffer_font(cx)
                            .single_line()
                            .truncate(),
                    )
                    .child(
                        Label::new(time)
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .flex_none(),
                    ),
            )
            .children(entry.lines.iter().map(|(kind, text)| {
                Label::new(text.clone()).color(match kind {
                    LineKind::Info => Color::Default,
                    LineKind::Warning => Color::Warning,
                    LineKind::Error => Color::Error,
                })
            }))
            .children(entry.place.clone().map(|place| {
                h_flex().child(
                    Button::new(("go-to-error", index), "Go to the Error")
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.go_to_error(place.clone(), window, cx)
                        })),
                )
            }))
            .into_any_element()
    }

    #[cfg(test)]
    pub fn plan_text(&self) -> Option<String> {
        let plan = self.plan.as_ref().filter(|_| self.shows_plan)?;
        Some(
            Self::plan_lines(plan)
                .into_iter()
                .map(|(_, depth, node)| format!("{}{}", "  ".repeat(depth), node.name))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    #[cfg(test)]
    pub fn results(&self) -> &[Entity<ResultView>] {
        &self.results
    }

    #[cfg(test)]
    pub fn output_text(&self) -> String {
        self.output
            .iter()
            .flat_map(|entry| {
                std::iter::once(entry.statement.to_string())
                    .chain(entry.lines.iter().map(|(_, text)| format!("  {text}")))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[cfg(test)]
    pub fn go_to_last_error(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(place) = self.output.last().and_then(|entry| entry.place.clone()) {
            self.go_to_error(place, window, cx);
        }
    }

    #[cfg(test)]
    pub fn export_message(&self) -> Option<&str> {
        self.export_message
            .as_ref()
            .map(|(_, message)| message.as_ref())
    }
}

fn error_place(
    request: &RunRequest,
    statement: &ConsoleStatement,
    error: &DatabaseError,
    cx: &App,
) -> ErrorPlace {
    let buffer = request.buffer.read(cx);
    let start = statement.start.to_offset(buffer);
    let position = error.position.unwrap_or(0);
    // The server counts in the text that it got, with the values of the parameters in it.
    let position = statement
        .bound
        .as_ref()
        .map_or(position, |bound| bound.original_offset(position));
    let offset = start.saturating_add(position);
    let offset = buffer.clip_offset(offset.min(buffer.len()), Bias::Left);
    ErrorPlace {
        buffer: request.buffer.downgrade(),
        anchor: buffer.anchor_before(offset),
    }
}

/// Asks before changes in a grid get lost.
pub async fn may_drop_changes(cx: &mut AsyncWindowContext) -> bool {
    let answer = cx.prompt(
        PromptLevel::Warning,
        "Drop the changes that are not submitted?",
        Some("A result has changes that are not in its table yet."),
        &["Drop Changes", "Cancel"],
    );
    answer.await == Ok(0)
}

fn count_of(noun: &str, count: u64) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn shown_duration(duration: Duration) -> String {
    if duration < Duration::from_secs(1) {
        format!("{} ms", duration.as_millis())
    } else {
        format!("{:.1} s", duration.as_secs_f64())
    }
}

impl EventEmitter<PanelEvent> for ResultsPanel {}

impl Focusable for ResultsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ResultsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.active_result().cloned() {
            Some(view) => div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(view)
                .into_any_element(),
            None => match &self.plan {
                Some(plan) if self.shows_plan => self.render_plan(plan, cx),
                _ => self.render_output(window, cx),
            },
        };
        v_flex()
            .id("database-results")
            .key_context(PANEL_KEY)
            .track_focus(&self.focus_handle)
            .size_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::close_result))
            .on_action(cx.listener(Self::show_output))
            .on_action(cx.listener(Self::next_result))
            .on_action(cx.listener(Self::previous_result))
            .on_action(cx.listener(|this, _: &CancelStatement, _, cx| {
                // A result cancels its own statement. From the output, everything that runs stops.
                for session in this.store.read(cx).sessions() {
                    session.update(cx, |session, _| session.cancel());
                }
            }))
            .child(self.render_tabs(cx))
            .children(self.render_exports(cx))
            .child(content)
    }
}

impl Panel for ResultsPanel {
    fn persistent_name() -> &'static str {
        "Database Results Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        match self.active_result() {
            Some(view) => view.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }

    fn position(&self, _: &Window, cx: &App) -> DockPosition {
        DatabaseSettings::get_global(cx).results_dock
    }

    fn position_is_valid(&self, _: DockPosition) -> bool {
        true
    }

    fn set_position(&mut self, position: DockPosition, _: &mut Window, cx: &mut Context<Self>) {
        let fs = self.project.read(cx).fs().clone();
        settings::update_settings_file(fs, cx, move |settings, _| {
            settings.database.get_or_insert_default().results_dock =
                Some(content_position(position));
        });
    }

    fn default_size(&self, window: &Window, cx: &App) -> Pixels {
        let settings = DatabaseSettings::get_global(cx);
        match self.position(window, cx) {
            DockPosition::Left | DockPosition::Right => settings.default_width,
            DockPosition::Bottom => settings.default_height,
        }
    }

    fn icon(&self, _: &Window, cx: &App) -> Option<IconName> {
        DatabaseSettings::get_global(cx)
            .results_button
            .then_some(IconName::Table)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Database Results")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        Box::new(ToggleResults)
    }

    fn activation_priority(&self) -> u32 {
        12
    }

    fn hide_button_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        Some(workspace::HideStatusItem::new(|settings| {
            settings.database.get_or_insert_default().results_button = Some(false);
        }))
    }
}
