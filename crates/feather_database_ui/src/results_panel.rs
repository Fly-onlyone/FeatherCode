//! The Database Results window: the output of the statements, and one tab for each result.

use crate::{
    CancelStatement, CloseResult, Export, NextResult, PreviousResult, ShowOutput, ToggleResults,
    database_settings::{DatabaseSettings, content_position},
    describe_error,
    export_dialog::ExportDialog,
    one_line,
    result_view::{ResultOrigin, ResultView},
    session::{self, RunEnd, Session},
    store::{DatabaseStore, SourceId, StoreEvent},
    update_in,
};
use anyhow::Result;
use editor::Editor;
use feather_database::{
    DatabaseError, ErrorKind, ExecutionEvent, ExportFormat, Limit, RunOptions, TransactionState,
    export_to_file,
};
use gpui::{
    Action, AnyElement, App, AsyncWindowContext, Context, Entity, EntityId, EventEmitter,
    FocusHandle, Focusable, Pixels, PromptLevel, Render, ScrollHandle, SharedString, Subscription,
    WeakEntity, Window,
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
use ui::{Banner, Metrics, Severity, Tab, TabBar, Tooltip, WithScrollbar as _, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

const PANEL_KEY: &str = "DatabaseResultsPanel";
const KEPT_OUTPUT: usize = 200;
const SHOWN_STATEMENT_LENGTH: usize = 200;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

/// One statement of a console, and where it starts.
#[derive(Clone)]
pub struct ConsoleStatement {
    pub text: String,
    pub start: language::Anchor,
}

pub struct RunRequest {
    pub session: Entity<Session>,
    pub buffer: Entity<Buffer>,
    pub statements: Vec<ConsoleStatement>,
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
    /// The output is shown when this is `None`.
    active: Option<usize>,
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
                self.results.push(view.clone());
                if progress.first_result.is_none() {
                    progress.first_result = Some(view.clone());
                    self.activate_view(&view, window, cx);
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

    /// Shows the rows of a table, in the tab that it has or in a new one.
    pub fn open_table(
        &mut self,
        source: SourceId,
        schema: String,
        name: String,
        has_row_ids: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .results
            .iter()
            .find(|view| {
                let view = view.read(cx);
                view.session().read(cx).source == source
                    && matches!(
                        view.origin(),
                        ResultOrigin::Table { schema: other_schema, name: other_name, .. }
                            if other_schema.as_deref() == Some(schema.as_str())
                                && *other_name == name
                    )
            })
            .cloned();
        if let Some(view) = open {
            self.activate_view(&view, window, cx);
            window.focus(&view.focus_handle(cx), cx);
            return;
        }
        let title: SharedString = name.clone().into();
        let session = Session::new(&self.store, source, None, title.clone(), cx);
        let row_limit = DatabaseSettings::get_global(cx).row_limit;
        let view = ResultView::new(
            ResultOrigin::Table {
                schema: Some(schema),
                name,
                has_row_ids,
                with_row_id: false,
            },
            title,
            session,
            self.store.clone(),
            row_limit,
            window,
            cx,
        );
        view.update(cx, |view, cx| view.reload(window, cx));
        self.results.push(view.clone());
        self.activate_view(&view, window, cx);
        window.focus(&view.focus_handle(cx), cx);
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
        let has_changes = view.read(cx).has_changes();
        let session = view.read(cx).session().clone();
        // The session of a console goes on without this tab.
        let is_only_user = matches!(view.read(cx).origin(), ResultOrigin::Table { .. });
        let open_transaction = (is_only_user
            && session.read(cx).transaction() != TransactionState::None)
            .then(|| session.clone());
        cx.spawn_in(window, async move |this, cx| {
            if has_changes && !may_drop_changes(cx).await {
                return;
            }
            if !session::settle_transactions(open_transaction.into_iter().collect(), cx).await {
                return;
            }
            if is_only_user {
                session.update(cx, |session, _| session.cancel());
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

    fn export(&mut self, _: &Export, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_result().cloned() else {
            return;
        };
        let shown = view.read(cx);
        if !shown.can_run_again(cx) {
            return;
        }
        self.ask_for_export(
            shown.title(),
            shown.query(cx),
            shown.insert_format(cx),
            shown.session().clone(),
            window,
            cx,
        );
    }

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
                .toggle_state(self.active.is_none())
                .child(Label::new("Output"))
                .on_click(cx.listener(|this, _, window, cx| this.activate(None, window, cx))),
        );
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
    let offset = start.saturating_add(error.position.unwrap_or(0));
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
            None => self.render_output(window, cx),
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
            .on_action(cx.listener(Self::export))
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
