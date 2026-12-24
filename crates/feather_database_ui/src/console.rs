//! A file with SQL that is bound to a data source: a console, or any `.sql` file of the project.
//! It has a connection of its own, which ends with its last editor.

use crate::{
    CancelStatement, Commit, Execute, ExplainAnalyse, ExplainPlan, QueryHistory, RollBack,
    ViewParameters,
    console_dialogs::{HistoryDialog, ParameterDialog},
    results_panel::{ConsoleStatement, ResultsPanel, RunRequest},
    session::{self, Session},
    show_notice,
    store::{DatabaseStore, Level, SourceId},
    update_in,
};
use anyhow::{Context as _, Result};
use editor::{
    Addon, CompletionContext, CompletionProvider, Editor, MultiBuffer, MultiBufferOffset, RunMark,
    RunMarkState,
};
use feather_database::{
    Completions, Engine, Placeholder, SchemaSnapshot, TransactionMode, analyze_refusal, bind,
    complete, explain_statement, placeholders, split_statements, statement_at, value_literal,
};
use fs::{CreateOptions, Fs};
use gpui::{
    App, AppContext as _, Context, Entity, EntityId, KeyContext, SharedString, Subscription, Task,
    WeakEntity, Window,
};
use language::{Buffer, BufferSnapshot, CharScopeContext, CodeLabel, ToOffset as _, ToPoint as _};
use project::{
    Completion, CompletionDisplayOptions, CompletionResponse, CompletionSource, Project,
};
use project_panel::{ConsoleFolder, ConsoleFolderProvider};
use std::{
    cell::RefCell,
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};
use util::ResultExt as _;
use workspace::{OpenOptions, OpenVisible, Pane, Workspace};

const PROJECT_CONSOLES: &str = ".idea/queries";
const CONSOLES_FOLDER: &str = "database_consoles";
const CONSOLE_NAME: &str = "console";
const MOST_CONSOLES: usize = 1_000;
/// The tables whose columns one completion asks for.
const MOST_ASKED_TABLES: usize = 5;
/// The statements of one file that keep their mark in the gutter.
const MOST_MARKS: usize = 500;

pub struct Console {
    store: WeakEntity<DatabaseStore>,
    buffer: WeakEntity<Buffer>,
    buffer_id: EntityId,
    path: PathBuf,
    /// `None` until the file is bound to a data source.
    session: Option<Entity<Session>>,
    editors: Vec<WeakEntity<Editor>>,
    marks: Vec<StatementMark>,
    _subscription: Subscription,
}

/// How a statement that ran ended.
struct StatementMark {
    range: Range<language::Anchor>,
    /// The statement as it was, so that the mark goes when the text changes.
    text: String,
    state: RunMarkState,
}

/// Marks the editors of `.sql` files, for the keys and the toolbar.
pub struct ConsoleAddon {
    console: WeakEntity<Console>,
    editor: WeakEntity<Editor>,
    multi_buffer: WeakEntity<MultiBuffer>,
}

impl Addon for ConsoleAddon {
    fn extend_key_context(&self, context: &mut KeyContext, _: &App) {
        context.add("DatabaseConsole");
    }

    fn run_marks(&self, cx: &App) -> Vec<RunMark> {
        let (Some(console), Some(multi_buffer)) =
            (self.console.upgrade(), self.multi_buffer.upgrade())
        else {
            return Vec::new();
        };
        let console = console.read(cx);
        if console.marks.is_empty() {
            return Vec::new();
        }
        let Some(buffer) = console.buffer.upgrade() else {
            return Vec::new();
        };
        let buffer = buffer.read(cx);
        let snapshot = multi_buffer.read(cx).snapshot(cx);
        console
            .marks
            .iter()
            .filter(|mark| {
                buffer
                    .text_for_range(mark.range.clone())
                    .collect::<String>()
                    == mark.text
            })
            .filter_map(|mark| {
                let label = match mark.state {
                    RunMarkState::Running => "The statement runs",
                    RunMarkState::Failed => "The statement failed. Press to run it again.",
                    RunMarkState::Passed | RunMarkState::Ready => {
                        "The statement ran. Press to run it again."
                    }
                };
                let editor = self.editor.clone();
                let start = mark.range.start;
                Some(RunMark {
                    position: snapshot.anchor_in_excerpt(start)?,
                    state: mark.state,
                    label: label.into(),
                    on_click: Rc::new(move |window, cx| {
                        let editor = editor.clone();
                        window.defer(cx, move |window, cx| run_again(&editor, start, window, cx));
                    }),
                })
            })
            .collect()
    }

    fn to_any(&self) -> &dyn std::any::Any {
        self
    }
}

pub fn init(cx: &mut App) {
    cx.observe_new(|editor: &mut Editor, _, cx| attach(editor, cx))
        .detach();
    // The Project window lists the consoles under "Scratches and Consoles".
    cx.set_global(ConsoleFolderProvider(console_folders));
}

/// Where the consoles of the data sources of a project lie: the folder of the project that
/// holds consoles, and the one of each data source on this computer.
fn console_folders(project: &Entity<Project>, cx: &mut App) -> Vec<ConsoleFolder> {
    let Some(store) = DatabaseStore::existing(project, cx) else {
        return Vec::new();
    };
    let store = store.read(cx);
    let mut folders = Vec::new();
    for source in store.sources() {
        if let Some(root) = store.folder_path(source.id.worktree_id) {
            folders.push(ConsoleFolder {
                data_source: None,
                path: root.join(PROJECT_CONSOLES),
            });
        }
        folders.push(ConsoleFolder {
            data_source: Some(source.name()),
            path: paths::data_dir()
                .join(CONSOLES_FOLDER)
                .join(file_name(&source.id.id)),
        });
    }
    folders
}

/// Makes an editor of a `.sql` file one of a console.
pub fn attach(editor: &mut Editor, cx: &mut Context<Editor>) {
    if !editor.mode().is_full() || editor.addon::<ConsoleAddon>().is_some() {
        return;
    }
    let Some(store) = editor
        .project()
        .cloned()
        .and_then(|project| DatabaseStore::existing(&project, cx))
    else {
        return;
    };
    let Some(buffer) = editor.buffer().read(cx).as_singleton() else {
        return;
    };
    let Some(path) = sql_path(buffer.read(cx), cx) else {
        return;
    };
    let console = Console::of_buffer(&store, &buffer, path, cx);
    let weak_editor = cx.weak_entity();
    console.update(cx, |console, _| console.editors.push(weak_editor));
    let console = console.downgrade();
    editor.register_addon(ConsoleAddon {
        console: console.clone(),
        editor: cx.weak_entity(),
        multi_buffer: editor.buffer().downgrade(),
    });
    let other = editor.completion_provider();
    editor.set_completion_provider(Some(Rc::new(SqlCompletions {
        console: console.clone(),
        other,
    })));
    cx.on_release(move |_, cx| {
        // The console is gone already when this fails.
        console
            .update(cx, |console, cx| console.editor_closed(cx))
            .ok();
    })
    .detach();
}

/// Puts the cursor on a statement and runs it, for a press on its mark.
fn run_again(
    editor: &WeakEntity<Editor>,
    start: language::Anchor,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(editor) = editor.upgrade() else {
        return;
    };
    editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        if let Some(anchor) = snapshot.anchor_in_excerpt(start) {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([anchor..anchor])
            });
        }
        window.focus(&gpui::Focusable::focus_handle(editor, cx), cx);
    });
    window.dispatch_action(Box::new(Execute), cx);
}

fn sql_path(buffer: &Buffer, cx: &App) -> Option<PathBuf> {
    let path = buffer.file()?.as_local()?.abs_path(cx);
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("sql"))
        .then_some(path)
}

impl Console {
    fn of_buffer(
        store: &Entity<DatabaseStore>,
        buffer: &Entity<Buffer>,
        path: PathBuf,
        cx: &mut App,
    ) -> Entity<Self> {
        let buffer_id = buffer.entity_id();
        if let Some(console) = store.read(cx).console(buffer_id) {
            return console.clone();
        }
        let console = cx.new(|cx| Self {
            store: store.downgrade(),
            buffer: buffer.downgrade(),
            buffer_id,
            path,
            session: None,
            editors: Vec::new(),
            marks: Vec::new(),
            // The data sources can be read after the file was opened.
            _subscription: cx.observe(store, |this: &mut Self, _, cx| this.follow_binding(cx)),
        });
        console.update(cx, |console, cx| console.follow_binding(cx));
        store.update(cx, |store, _| {
            store.insert_console(buffer_id, console.clone())
        });
        console
    }

    fn follow_binding(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.upgrade() else {
            return;
        };
        let binding = store.read(cx).binding(&self.path);
        match (&self.session, binding) {
            (None, Some((source, schema))) => {
                self.session = Some(Session::new(&store, source, schema, self.name(), cx));
                cx.notify();
            }
            (Some(session), None) if !session.read(cx).is_connected() => {
                self.session = None;
                cx.notify();
            }
            _ => {}
        }
    }

    pub fn name(&self) -> SharedString {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into()
    }

    pub fn session(&self) -> Option<&Entity<Session>> {
        self.session.as_ref()
    }

    /// Whether results go below the console.
    pub fn shows_results_in_editor(&self, cx: &App) -> bool {
        self.store
            .upgrade()
            .is_some_and(|store| store.read(cx).shows_results_in_editor(&self.path))
    }

    pub fn toggle_results_in_editor(&mut self, cx: &mut Context<Self>) {
        let shows = !self.shows_results_in_editor(cx);
        let path = self.path.clone();
        // The project window is gone when this fails.
        self.store
            .update(cx, |store, cx| {
                store.set_results_in_editor(&path, shows, cx)
            })
            .ok();
        cx.notify();
    }

    /// Shows in the gutter how the statement in this range ended.
    pub fn set_mark(
        &mut self,
        range: Range<language::Anchor>,
        state: RunMarkState,
        cx: &mut Context<Self>,
    ) {
        let Some(buffer) = self.buffer.upgrade() else {
            return;
        };
        let buffer = buffer.read(cx);
        let row = range.start.to_point(buffer).row;
        let text = buffer.text_for_range(range.clone()).collect::<String>();
        // One mark fits on a line.
        self.marks
            .retain(|mark| mark.range.start.to_point(buffer).row != row);
        self.marks.push(StatementMark { range, text, state });
        let surplus = self.marks.len().saturating_sub(MOST_MARKS);
        self.marks.drain(..surplus);
        for editor in self.editors.iter().filter_map(WeakEntity::upgrade) {
            editor.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
    }

    #[cfg(test)]
    pub fn marks(&self) -> Vec<(String, RunMarkState)> {
        self.marks
            .iter()
            .map(|mark| (mark.text.clone(), mark.state))
            .collect()
    }

    pub fn store(&self) -> Option<Entity<DatabaseStore>> {
        self.store.upgrade()
    }

    /// Whether all editors of this console are among `items`.
    pub fn closes_with(&self, items: &[EntityId]) -> bool {
        let mut editors = self
            .editors
            .iter()
            .filter(|editor| editor.upgrade().is_some())
            .peekable();
        editors.peek().is_some() && editors.all(|editor| items.contains(&editor.entity_id()))
    }

    fn editor_closed(&mut self, cx: &mut Context<Self>) {
        self.editors.retain(|editor| editor.upgrade().is_some());
        if self.editors.is_empty() {
            if let Some(session) = &self.session {
                session.update(cx, |session, _| session.cancel());
            }
            let buffer_id = self.buffer_id;
            // The project window is gone when this fails.
            self.store
                .update(cx, |store, cx| store.close_console(buffer_id, cx))
                .ok();
        }
    }

    /// Binds the file to a data source and a schema, after a question about an open transaction.
    pub fn set_target(
        &mut self,
        source: SourceId,
        schema: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .session
            .iter()
            .filter(|session| {
                session.read(cx).transaction() != feather_database::TransactionState::None
            })
            .cloned()
            .collect();
        cx.spawn_in(window, async move |this, cx| {
            if !session::settle_transactions(open, cx).await {
                return;
            }
            update_in(&this, cx, |this, _, cx| {
                if let Some(session) = &this.session {
                    session.update(cx, |session, cx| {
                        session.set_target(source.clone(), schema.clone(), cx)
                    });
                }
                let path = this.path.clone();
                // The project window is gone when this fails.
                this.store
                    .update(cx, |store, cx| store.bind(&path, &source, schema, cx))
                    .ok();
                this.follow_binding(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub fn set_mode(&mut self, mode: TransactionMode, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let change = session.update(cx, |session, cx| session.set_mode(mode, cx));
        self.report(change, window, cx);
    }

    pub fn end_transaction(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let end = session.update(cx, |session, cx| session.end_transaction(commit, cx));
        self.report(end, window, cx);
    }

    /// Shows a failure in the results window.
    fn report(
        &self,
        task: Task<Result<(), feather_database::DatabaseError>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ok(workspace) = self
            .store
            .read_with(cx, |store, _| store.workspace().clone())
        else {
            return;
        };
        let name = self.name();
        cx.spawn_in(window, async move |_, cx| {
            if let Err(error) = task.await {
                update_in(&workspace, cx, |workspace, window, cx| {
                    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
                        workspace.open_panel::<ResultsPanel>(window, cx);
                        if let Some(panel) = workspace.panel::<ResultsPanel>(cx) {
                            panel
                                .update(cx, |panel, cx| panel.show_error(name, &error, window, cx));
                        }
                    });
                });
            }
        })
        .detach();
    }

    /// What the completion knows, with the schema of this console as the default one.
    fn schema_snapshot(&self, cx: &App) -> Option<SchemaSnapshot> {
        let session = self.session.as_ref()?.read(cx);
        let store = self.store.upgrade()?;
        let source = store.read(cx).source(&session.source)?;
        let mut snapshot = source.cache.snapshot().as_ref().clone();
        if session.schema.is_some() {
            snapshot.default_schema = session.schema.clone();
        }
        Some(snapshot)
    }
}

/// The console of an editor, when its file is one with SQL.
pub fn console_of(editor: &Editor) -> Option<Entity<Console>> {
    editor.addon::<ConsoleAddon>()?.console.upgrade()
}

fn active_console(workspace: &Workspace, cx: &App) -> Option<(Entity<Console>, Entity<Editor>)> {
    let editor = workspace.active_item(cx)?.act_as::<Editor>(cx)?;
    let console = console_of(editor.read(cx))?;
    Some((console, editor))
}

pub fn register(workspace: &mut Workspace, store: &Entity<DatabaseStore>) {
    let store = store.clone();
    workspace.register_action({
        let store = store.clone();
        move |workspace, _: &Execute, window, cx| {
            execute(workspace, &store, Purpose::Run, window, cx)
        }
    });
    workspace.register_action({
        let store = store.clone();
        move |workspace, _: &ExplainPlan, window, cx| {
            execute(workspace, &store, Purpose::Explain, window, cx)
        }
    });
    workspace.register_action({
        let store = store.clone();
        move |workspace, _: &ExplainAnalyse, window, cx| {
            execute(workspace, &store, Purpose::Analyse, window, cx)
        }
    });
    workspace.register_action({
        let store = store.clone();
        move |workspace, _: &ViewParameters, window, cx| {
            execute(workspace, &store, Purpose::Parameters, window, cx)
        }
    });
    workspace.register_action(move |workspace, _: &QueryHistory, window, cx| {
        show_history(workspace, &store, window, cx)
    });
    workspace.register_action(|workspace, _: &CancelStatement, _, cx| {
        if let Some((console, _)) = active_console(workspace, cx)
            && let Some(session) = console.read(cx).session.clone()
        {
            session.update(cx, |session, _| session.cancel());
        }
    });
    workspace.register_action(|workspace, _: &Commit, window, cx| {
        if let Some((console, _)) = active_console(workspace, cx) {
            console.update(cx, |console, cx| console.end_transaction(true, window, cx));
        }
    });
    workspace.register_action(|workspace, _: &RollBack, window, cx| {
        if let Some((console, _)) = active_console(workspace, cx) {
            console.update(cx, |console, cx| console.end_transaction(false, window, cx));
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Run,
    Explain,
    /// Runs the statement and says how it went.
    Analyse,
    /// Only shows and keeps the values of the parameters.
    Parameters,
}

/// The statements of a console that are about to run.
struct Run {
    purpose: Purpose,
    engine: Engine,
    session: Entity<Session>,
    buffer: Entity<Buffer>,
    statements: Vec<ConsoleStatement>,
    is_in_editor: bool,
    console_pane: WeakEntity<Pane>,
}

/// Runs the selected statements, or the one at the cursor, asks for their plan, or shows their
/// parameters.
fn execute(
    workspace: &mut Workspace,
    store: &Entity<DatabaseStore>,
    purpose: Purpose,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((console, editor)) = active_console(workspace, cx) else {
        return;
    };
    let (session, buffer, is_in_editor) = {
        let console = console.read(cx);
        (
            console.session.clone(),
            console.buffer.upgrade(),
            console.shows_results_in_editor(cx),
        )
    };
    let Some(buffer) = buffer else {
        return;
    };
    let Some(session) = session else {
        show_notice(
            workspace,
            "This file belongs to no data source yet. Choose one in the bar above the text.",
            cx,
        );
        return;
    };
    let Some(engine) = store.read(cx).engine(&session.read(cx).source) else {
        show_notice(
            workspace,
            "The data source of this file is no longer in the project, or Feather cannot use it.",
            cx,
        );
        return;
    };
    let selection = editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let selection = editor
            .selections
            .newest::<MultiBufferOffset>(&snapshot)
            .range();
        selection.start.0..selection.end.0
    });
    let statements = {
        let buffer = buffer.read(cx);
        statements_to_run(&buffer.text(), engine, selection)
            .into_iter()
            .map(|(start, text)| ConsoleStatement {
                original: text.clone(),
                start: buffer.anchor_before(start),
                end: buffer.anchor_after(start + text.len()),
                text,
                bound: None,
            })
            .collect::<Vec<_>>()
    };
    if statements.is_empty() {
        show_notice(workspace, "There is no statement at the cursor.", cx);
        return;
    }
    if matches!(purpose, Purpose::Explain | Purpose::Analyse) && statements.len() != 1 {
        show_notice(workspace, "Select one statement to see its plan.", cx);
        return;
    }
    // Asked before the values of the parameters, which would be typed for nothing.
    if purpose == Purpose::Analyse
        && let Some(reason) = analyze_refusal(engine, None)
    {
        show_notice(workspace, reason, cx);
        return;
    }
    let run = Run {
        purpose,
        engine,
        session,
        buffer,
        statements,
        is_in_editor,
        console_pane: workspace.active_pane().downgrade(),
    };
    ask_for_parameters(workspace, store, run, window, cx);
}

/// Asks for the values of the parameters, when there are some, and goes on.
fn ask_for_parameters(
    workspace: &mut Workspace,
    store: &Entity<DatabaseStore>,
    run: Run,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (found, names) = parameters_of(&run.statements, run.engine);
    if names.is_empty() {
        if run.purpose == Purpose::Parameters {
            show_notice(workspace, "The statement has no parameters.", cx);
        } else {
            start(workspace, run, window, cx);
        }
        return;
    }
    let worktree = run.session.read(cx).source.worktree_id;
    let parameters = names
        .into_iter()
        .map(|name| {
            let value = store
                .read(cx)
                .parameter_value(worktree, &name)
                .unwrap_or_default();
            (name, value)
        })
        .collect();
    let store = store.clone();
    let handle = workspace.weak_handle();
    let verb = if run.purpose == Purpose::Parameters {
        "OK"
    } else {
        "Execute"
    };
    ParameterDialog::open(
        workspace,
        parameters,
        verb,
        move |values, window, cx| {
            store.update(cx, |store, cx| {
                store.set_parameter_values(worktree, &values, cx)
            });
            if run.purpose == Purpose::Parameters {
                return;
            }
            let mut run = run;
            let engine = run.engine;
            for (statement, parameters) in run.statements.iter_mut().zip(found) {
                if parameters.is_empty() {
                    continue;
                }
                let bound = bind(&statement.text, &parameters, |name| {
                    let value = values
                        .iter()
                        .find(|(other, _)| other == name)
                        .map_or("", |(_, value)| value.as_str());
                    value_literal(engine, value)
                });
                statement.text = bound.statement.clone();
                statement.bound = Some(bound);
            }
            handle
                .update(cx, |workspace, cx| start(workspace, run, window, cx))
                .log_err();
        },
        window,
        cx,
    );
}

/// The parameters of each statement, and their names in the order in which they are asked for.
fn parameters_of(
    statements: &[ConsoleStatement],
    engine: Engine,
) -> (Vec<Vec<Placeholder>>, Vec<String>) {
    let mut found = Vec::new();
    let mut names: Vec<String> = Vec::new();
    // Each `?` is a value of its own, also across several statements.
    let mut questions = 0;
    for statement in statements {
        let mut parameters = placeholders(&statement.text, engine);
        for parameter in &mut parameters {
            if parameter.name.starts_with('?') {
                questions += 1;
                parameter.name = format!("?{questions}");
            }
            if !names.contains(&parameter.name) {
                names.push(parameter.name.clone());
            }
        }
        found.push(parameters);
    }
    (found, names)
}

fn start(
    workspace: &mut Workspace,
    mut run: Run,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    // The results window is in the main window, and it cannot show results below a console of
    // another window.
    run.is_in_editor &= !workspace.is_side_window();
    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
        start_in_main_window(workspace, run, window, cx);
    });
}

fn start_in_main_window(
    workspace: &mut Workspace,
    run: Run,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Run {
        purpose,
        engine,
        session,
        buffer,
        statements,
        is_in_editor,
        console_pane,
    } = run;
    match purpose {
        Purpose::Parameters => {}
        Purpose::Analyse => {
            let Some(statement) = statements.into_iter().next() else {
                return;
            };
            workspace.open_panel::<ResultsPanel>(window, cx);
            if let Some(panel) = workspace.panel::<ResultsPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.analyse(session, statement.text, statement.original, window, cx)
                });
            }
        }
        Purpose::Run => {
            if !is_in_editor {
                workspace.open_panel::<ResultsPanel>(window, cx);
            }
            if let Some(panel) = workspace.panel::<ResultsPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.run(
                        RunRequest {
                            session,
                            buffer,
                            statements,
                            is_in_editor,
                            console_pane: Some(console_pane),
                        },
                        window,
                        cx,
                    )
                });
            }
        }
        Purpose::Explain => {
            let Some(statement) = statements.into_iter().next() else {
                return;
            };
            let Some(explain) = explain_statement(engine, &statement.text) else {
                show_notice(
                    workspace,
                    "Only a statement that reads or changes rows has a plan.",
                    cx,
                );
                return;
            };
            workspace.open_panel::<ResultsPanel>(window, cx);
            if let Some(panel) = workspace.panel::<ResultsPanel>(cx) {
                panel.update(cx, |panel, cx| {
                    panel.explain(session, engine, explain, statement.original, window, cx)
                });
            }
        }
    }
}

/// The statements of the data source that ran before, to take one into the text.
fn show_history(
    workspace: &mut Workspace,
    store: &Entity<DatabaseStore>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((console, editor)) = active_console(workspace, cx) else {
        return;
    };
    let Some(session) = console.read(cx).session.clone() else {
        show_notice(
            workspace,
            "This file belongs to no data source yet. Choose one in the bar above the text.",
            cx,
        );
        return;
    };
    let statements = store.read(cx).history(&session.read(cx).source);
    let editor = editor.downgrade();
    HistoryDialog::open(
        workspace,
        statements,
        move |statement, window, cx| {
            if let Some(editor) = editor.upgrade() {
                editor.update(cx, |editor, cx| {
                    editor.insert(&statement, window, cx);
                    window.focus(&gpui::Focusable::focus_handle(editor, cx), cx);
                });
            }
        },
        window,
        cx,
    );
}

/// The statements with their offsets in the text.
fn statements_to_run(text: &str, engine: Engine, selection: Range<usize>) -> Vec<(usize, String)> {
    if selection.is_empty() {
        return statement_at(text, engine, selection.start)
            .into_iter()
            .map(|statement| (statement.range.start, statement.text(text).to_string()))
            .collect();
    }
    let start = selection.start;
    let selected = text.get(selection).unwrap_or("");
    split_statements(selected, engine)
        .into_iter()
        .map(|statement| {
            (
                start + statement.range.start,
                statement.text(selected).to_string(),
            )
        })
        .collect()
}

// The files

/// Opens the console of a data source, and makes one when there is none or when `is_new`.
pub fn open_console(
    store: &Entity<DatabaseStore>,
    source: SourceId,
    schema: Option<String>,
    is_new: bool,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let (workspace, fs, root, name) = {
        let store = store.read(cx);
        (
            store.workspace().clone(),
            store.project().read(cx).fs().clone(),
            store.folder_path(source.worktree_id),
            store.source(&source).map(|source| source.name()),
        )
    };
    let store = store.clone();
    window.spawn(cx, async move |cx| {
        let root = root.context("the folder of the data source is closed")?;
        let project_folder = root.join(PROJECT_CONSOLES);
        // Only a project that has this folder already gets files in it, because a console can hold
        // what must not end up in the repository.
        let (directory, base_name) = if fs.is_dir(&project_folder).await {
            let name = name.unwrap_or_default();
            (project_folder, file_name(&name))
        } else {
            let directory = paths::data_dir()
                .join(CONSOLES_FOLDER)
                .join(file_name(&source.id));
            (directory, CONSOLE_NAME.to_string())
        };
        let path = console_file(&fs, &directory, &base_name, is_new).await?;
        store.update(cx, |store, cx| {
            if is_new || store.binding(&path).is_none() {
                store.bind(&path, &source, schema, cx);
            }
        });
        let open = update_in(&workspace, cx, |workspace, window, cx| {
            open_outside_project(workspace, path, window, cx)
        })
        .context("the window was closed")?;
        open.await
    })
}

/// Opens a console that was made before.
pub fn open_console_file(
    store: &Entity<DatabaseStore>,
    path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    let (workspace, fs) = {
        let store = store.read(cx);
        (
            store.workspace().clone(),
            store.project().read(cx).fs().clone(),
        )
    };
    let store = store.clone();
    window
        .spawn(cx, async move |cx| {
            let exists = fs.is_file(&path).await;
            if !exists {
                store.update(cx, |store, cx| store.unbind(&path, cx));
            }
            let open = update_in(&workspace, cx, |workspace, window, cx| {
                if exists {
                    Some(open_outside_project(workspace, path, window, cx))
                } else {
                    show_notice(workspace, "This console file does not exist any more.", cx);
                    None
                }
            });
            if let Some(Some(open)) = open {
                open.await.log_err();
            }
        })
        .detach();
}

/// Opens a file without making its folder part of the project.
fn open_outside_project(
    workspace: &mut Workspace,
    path: PathBuf,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let open = workspace.open_abs_path(
        path,
        OpenOptions {
            visible: Some(OpenVisible::None),
            focus: Some(true),
            ..OpenOptions::default()
        },
        window,
        cx,
    );
    cx.spawn(async move |_, _| {
        open.await?;
        Ok(())
    })
}

async fn console_file(
    fs: &Arc<dyn Fs>,
    directory: &Path,
    base_name: &str,
    is_new: bool,
) -> Result<PathBuf> {
    fs.create_dir(directory)
        .await
        .context("the folder of the consoles cannot be made")?;
    for number in 0..MOST_CONSOLES {
        let name = if number == 0 {
            format!("{base_name}.sql")
        } else {
            format!("{base_name}_{number}.sql")
        };
        let path = directory.join(name);
        if fs.is_file(&path).await {
            if is_new {
                continue;
            }
            return Ok(path);
        }
        fs.create_file(&path, CreateOptions::default())
            .await
            .context("the console file cannot be made")?;
        return Ok(path);
    }
    anyhow::bail!("there are too many consoles in {}", directory.display())
}

/// The id and the name of a data source come from a file of the project, so neither may lead out
/// of the folder.
fn file_name(text: &str) -> String {
    let name: String = text
        .chars()
        .take(100)
        .map(|character| {
            if character.is_alphanumeric() || matches!(character, '-' | '_' | ' ' | '@') {
                character
            } else {
                '_'
            }
        })
        .collect();
    let name = name.trim();
    if name.is_empty() {
        CONSOLE_NAME.to_string()
    } else {
        name.to_string()
    }
}

// The completion

/// Suggests the names of the schema in a bound file, next to what the editor suggests anyway.
struct SqlCompletions {
    console: WeakEntity<Console>,
    other: Option<Rc<dyn CompletionProvider>>,
}

impl SqlCompletions {
    /// Reads the columns that a completion missed, for the next one.
    fn load_columns(&self, unknown: Vec<(String, String)>, window: &mut Window, cx: &mut App) {
        let Some(console) = self.console.upgrade() else {
            return;
        };
        let console = console.read(cx);
        let (Some(store), Some(session)) = (console.store(), console.session().cloned()) else {
            return;
        };
        let source = session.read(cx).source.clone();
        store.update(cx, |store, cx| {
            // The completion is no reason to connect.
            if !store
                .source(&source)
                .is_some_and(|source| source.is_connected())
            {
                return;
            }
            for (schema, table) in unknown.into_iter().take(MOST_ASKED_TABLES) {
                store.load(&source, Level::Table(schema, table), window, cx);
            }
        });
    }
}

fn to_completions(found: Completions, snapshot: &BufferSnapshot) -> CompletionResponse {
    let start = found.replace.start;
    let replace_range = snapshot.anchor_before(start)..snapshot.anchor_after(found.replace.end);
    // The quote is not part of the name that the menu compares with.
    let is_quoted = snapshot
        .text_for_range(found.replace.clone())
        .next()
        .is_some_and(|text| text.starts_with(['"', '`', '[']));
    let match_start = snapshot.anchor_before(if is_quoted { start + 1 } else { start });
    CompletionResponse {
        completions: found
            .items
            .into_iter()
            .map(|item| {
                let text = match &item.detail {
                    Some(detail) => format!("{} {detail}", item.label),
                    None => item.label.clone(),
                };
                Completion {
                    replace_range: replace_range.clone(),
                    new_text: item.insert_text,
                    label: CodeLabel::filtered(
                        text,
                        item.label.len(),
                        Some(&item.label),
                        Vec::new(),
                    ),
                    documentation: None,
                    source: CompletionSource::Custom,
                    icon_path: None,
                    icon_color: None,
                    match_start: Some(match_start),
                    snippet_deduplication_key: None,
                    insert_text_mode: None,
                    confirm: None,
                    group: None,
                }
            })
            .collect(),
        display_options: CompletionDisplayOptions::default(),
        is_incomplete: found.is_incomplete,
    }
}

impl CompletionProvider for SqlCompletions {
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: language::Anchor,
        trigger: CompletionContext,
        window: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Vec<CompletionResponse>>> {
        let others = self
            .other
            .as_ref()
            .map(|other| other.completions(buffer, buffer_position, trigger, window, cx));
        let schema = self
            .console
            .upgrade()
            .and_then(|console| console.read(cx).schema_snapshot(cx));
        let Some(schema) = schema else {
            return others.unwrap_or_else(|| Task::ready(Ok(Vec::new())));
        };
        let snapshot = buffer.read(cx).snapshot();
        let own = cx.background_spawn(async move {
            let offset = buffer_position.to_offset(&snapshot);
            let mut found = complete(&snapshot.text(), offset, &schema);
            let unknown = std::mem::take(&mut found.unknown_columns);
            (to_completions(found, &snapshot), unknown)
        });
        let provider = Self {
            console: self.console.clone(),
            other: None,
        };
        cx.spawn_in(window, async move |_, cx| {
            let (own, unknown) = own.await;
            if !unknown.is_empty() {
                // The window is gone when this fails.
                cx.update(|window, cx| provider.load_columns(unknown, window, cx))
                    .ok();
            }
            let mut responses = vec![own];
            if let Some(others) = others {
                // A language server that fails must not hide the names of the schema.
                responses.extend(others.await.log_err().unwrap_or_default());
            }
            Ok(responses)
        })
    }

    fn resolve_completions(
        &self,
        buffer: Entity<Buffer>,
        completion_indices: Vec<usize>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        cx: &mut Context<Editor>,
    ) -> Task<Result<bool>> {
        match &self.other {
            Some(other) => other.resolve_completions(buffer, completion_indices, completions, cx),
            None => Task::ready(Ok(false)),
        }
    }

    fn apply_additional_edits_for_completion(
        &self,
        buffer: Entity<Buffer>,
        completions: Rc<RefCell<Box<[Completion]>>>,
        completion_index: usize,
        push_to_history: bool,
        all_commit_ranges: Vec<Range<language::Anchor>>,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Option<language::Transaction>>> {
        match &self.other {
            Some(other) => other.apply_additional_edits_for_completion(
                buffer,
                completions,
                completion_index,
                push_to_history,
                all_commit_ranges,
                cx,
            ),
            None => Task::ready(Ok(None)),
        }
    }

    fn is_completion_trigger(
        &self,
        buffer: &Entity<Buffer>,
        position: language::Anchor,
        text: &str,
        trigger_in_words: bool,
        cx: &mut Context<Editor>,
    ) -> bool {
        let is_bound = self
            .console
            .upgrade()
            .is_some_and(|console| console.read(cx).session().is_some());
        if is_bound {
            if text == "." {
                return true;
            }
            let mut characters = text.chars();
            if let (Some(character), None) = (characters.next(), characters.next())
                && trigger_in_words
                && buffer
                    .read(cx)
                    .snapshot()
                    .char_classifier_at(position)
                    .scope_context(Some(CharScopeContext::Completion))
                    .is_word(character)
            {
                return true;
            }
        }
        self.other.as_ref().is_some_and(|other| {
            other.is_completion_trigger(buffer, position, text, trigger_in_words, cx)
        })
    }

    fn show_snippets(&self) -> bool {
        self.other
            .as_ref()
            .is_some_and(|other| other.show_snippets())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_statement_at_the_cursor_or_the_selected_ones_run() {
        let text = "select 1;\nselect 2;\n\nselect 3";
        let run = |selection: Range<usize>| statements_to_run(text, Engine::Sqlite, selection);
        assert_eq!(run(12..12), [(10, "select 2".to_string())]);
        assert_eq!(
            run(0..19),
            [(0, "select 1".to_string()), (10, "select 2".to_string())]
        );
        // Only the selected part of a statement, as the user asked for.
        assert_eq!(run(21..text.len()), [(21, "select 3".to_string())]);
    }

    #[test]
    fn a_data_source_cannot_choose_another_folder() {
        assert_eq!(file_name("../../x"), "______x");
        assert_eq!(file_name("orders@localhost"), "orders@localhost");
        assert_eq!(file_name(""), "console");
    }
}
