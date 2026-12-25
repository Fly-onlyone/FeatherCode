//! One result: its rows in a grid, the changes the user makes in them, and the way back into the
//! table.

mod cells;
mod grid;
mod toolbar;
mod views;

use crate::{
    AddRow, CancelCell, CancelStatement, Commit, ConfirmCell, ConfirmCellAndEditNext, CopyAsCsv,
    CopyAsInserts, CopyAsJson, CopyCells, DeleteRows, EditCell, Export, ExtendDown, ExtendLeft,
    ExtendRight, ExtendUp, FindInResult, FindNext, FindPrevious, FirstPage, FocusFilter, GoToDdl,
    GoToReferencedRows, GoToReferencingRows, GoToRelatedRows, LastPage, NextPage, PageDown, PageUp,
    PreviewChanges, PreviousPage, Refresh, RevertChanges, RevertSelectedRows, RollBack, SelectAll,
    SelectDown, SelectGridEnd, SelectGridStart, SelectLeft, SelectRight, SelectRowEnd,
    SelectRowStart, SelectUp, SetDefault, SetNull, ShowValue, SubmitChanges, ToggleRecordView,
    ToggleTranspose, UndoChange, describe_error,
    pending_changes::{ChangedRow, PendingChanges},
    result_grid::{CellText, CellTexts, ColumnLayout, row_height},
    results_panel::ResultsPanel,
    schema_changes,
    session::{self, RunEnd, Session},
    store::{DatabaseStore, SourceId},
    update_in,
    value_dialog::{ShownValue, ValueDialog},
};
use collections::HashSet;
use editor::{Editor, EditorEvent};
use feather_database::{
    CellValue, ColumnOrigin, CsvOptions, DatabaseError, EditTarget, Editability, Engine,
    ExecutionEvent, ExportFormat, Limit, NewValue, PageQuery, ResultColumn, ResultSummary, Row,
    RunOptions, StatementKind, SubmitError, TransactionMode, TransactionState, classify,
    count_rows, is_single_read, one_of, order_list, preview, render_rows, schema::SchemaObject,
    statement_page, table_page,
};
use gpui::{
    Anchor, App, ClipboardItem, Context, DragMoveEvent, Entity, EntityId, FocusHandle, Focusable,
    MouseButton, Pixels, Point, PromptLevel, Render, ScrollStrategy, SharedString, Subscription,
    Task, UniformListScrollHandle, WeakEntity, Window, anchored, deferred,
};
use menu::{Cancel, Confirm};
use std::{
    cell::RefCell, collections::BTreeSet, ops::RangeInclusive, rc::Rc, sync::Arc, time::Duration,
};
use ui::{ContextMenu, prelude::*};
use util::ResultExt as _;
use workspace::Workspace;

/// Longer texts are edited in a dialog, where they can be seen.
const LONGEST_INLINE_TEXT: usize = 500;
const MOST_COPIED_CELLS: usize = 2_000_000;
/// How far back the changes of a grid can be undone.
const KEPT_UNDO_STEPS: usize = 100;
/// A page that holds every row.
const ALL_ROWS: usize = usize::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResultOrigin {
    Statement {
        /// The buffer of the console.
        console: EntityId,
        text: String,
    },
    Table {
        schema: Option<String>,
        name: String,
        /// A table of SQLite, which has row ids unless it has a key.
        has_row_ids: bool,
        with_row_id: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cell {
    pub row: usize,
    pub column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Sort {
    column: usize,
    is_descending: bool,
}

/// What the rows on the screen were read with.
#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    /// What stands in the WHERE field.
    filter: String,
    /// What was typed into the ORDER BY field, when no header sorts.
    order_by: String,
    /// The sorting of the headers, the first one first.
    sort: Vec<Sort>,
    /// The values that the filters of the headers let through.
    column_filters: Vec<(usize, Vec<CellValue>)>,
    /// The rows of a page.
    page: usize,
    /// The rows before this page.
    offset: usize,
    max_bytes: usize,
    max_cell_bytes: usize,
}

struct CellEditor {
    cell: Cell,
    editor: Entity<Editor>,
    initial_text: String,
    _subscription: Subscription,
}

struct OpenMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

/// The right edge of a column on its way.
struct DraggedColumnEdge {
    column: usize,
    view: EntityId,
}

#[derive(Clone, Copy)]
enum Move {
    Up(usize),
    Down(usize),
    Left,
    Right,
    RowStart,
    RowEnd,
    GridStart,
    GridEnd,
}

/// How the rows are shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Table,
    Tree,
    Text,
}

pub struct ResultView {
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    session: Entity<Session>,
    origin: ResultOrigin,
    title: SharedString,
    columns: Arc<[ResultColumn]>,
    rows: Vec<Row>,
    summary: Option<ResultSummary>,
    is_loading: bool,
    error: Option<SharedString>,
    notice: Option<SharedString>,
    view: View,
    filter_editor: Entity<Editor>,
    order_editor: Entity<Editor>,
    /// For the completion of the two fields.
    column_names: Rc<RefCell<Vec<String>>>,
    /// How many rows there are, once that is known.
    total: Option<u64>,
    editability: Option<Editability>,
    changes: PendingChanges,
    /// The changes as they were before each step.
    undo: Vec<PendingChanges>,
    layout: ColumnLayout,
    texts: CellTexts,
    cursor: Cell,
    /// The other corner of the selected cells.
    anchor: Cell,
    is_selecting: bool,
    editing: Option<CellEditor>,
    menu: Option<OpenMenu>,
    scroll_handle: UniformListScrollHandle,
    /// Grows with each run, so that late answers are dropped.
    generation: usize,
    /// How often the rows are read again by themselves.
    update_interval: Option<Duration>,
    _update_task: Option<Task<()>>,
    mode: ViewMode,
    is_transposed: bool,
    shows_record: bool,
    find_editor: Entity<Editor>,
    is_finding: bool,
    matches: Vec<Cell>,
    matched: HashSet<Cell>,
    text_editor: Entity<Editor>,
    text_format: views::TextFormat,
    /// What the text of the text view was made of.
    text_state: Option<views::TextState>,
    open_nodes: HashSet<String>,
    tree_lines: Vec<views::TreeLine>,
    tree_selected: usize,
    tree_scroll_handle: UniformListScrollHandle,
    #[cfg(test)]
    pub rendered_cells: usize,
    _subscriptions: Vec<Subscription>,
}

impl ResultView {
    pub fn new(
        origin: ResultOrigin,
        title: SharedString,
        session: Entity<Session>,
        store: Entity<DatabaseStore>,
        row_limit: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        // A console starts the run before it makes the result.
        let is_loading = matches!(origin, ResultOrigin::Statement { .. });
        let view = cx.new(|cx| {
            let column_names: Rc<RefCell<Vec<String>>> = Rc::default();
            let engine = store
                .read(cx)
                .engine(&session.read(cx).source)
                .unwrap_or(Engine::Sqlite);
            let filter_editor = toolbar::condition_editor(
                "column = value",
                engine,
                column_names.clone(),
                false,
                window,
                cx,
            );
            let order_editor = toolbar::condition_editor(
                "column DESC",
                engine,
                column_names.clone(),
                true,
                window,
                cx,
            );
            let find_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Find on this page", window, cx);
                editor
            });
            let text_editor = cx.new(|cx| {
                let mut editor = Editor::multi_line(window, cx);
                editor.set_show_gutter(false, cx);
                editor.set_read_only(true);
                editor
            });
            let subscriptions = vec![
                cx.observe(&session, |_, _, cx| cx.notify()),
                cx.subscribe(
                    &find_editor,
                    |this: &mut Self, _, event: &EditorEvent, cx| {
                        if matches!(event, EditorEvent::BufferEdited) {
                            this.update_matches(cx);
                            cx.notify();
                        }
                    },
                ),
            ];
            let options = RunOptions::default();
            Self {
                focus_handle: cx.focus_handle(),
                workspace: store.read(cx).workspace().clone(),
                store: store.clone(),
                session,
                origin,
                title,
                columns: Arc::default(),
                rows: Vec::new(),
                summary: None,
                is_loading,
                error: None,
                notice: None,
                view: View {
                    filter: String::new(),
                    order_by: String::new(),
                    sort: Vec::new(),
                    column_filters: Vec::new(),
                    page: row_limit,
                    offset: 0,
                    max_bytes: options.max_bytes,
                    max_cell_bytes: options.max_cell_bytes,
                },
                filter_editor,
                order_editor,
                column_names,
                total: None,
                editability: None,
                changes: PendingChanges::default(),
                undo: Vec::new(),
                layout: ColumnLayout::default(),
                texts: CellTexts::default(),
                cursor: Cell::default(),
                anchor: Cell::default(),
                is_selecting: false,
                editing: None,
                menu: None,
                scroll_handle: UniformListScrollHandle::new(),
                generation: 0,
                update_interval: None,
                _update_task: None,
                mode: ViewMode::Table,
                is_transposed: false,
                shows_record: false,
                find_editor,
                is_finding: false,
                matches: Vec::new(),
                matched: HashSet::default(),
                text_editor,
                text_format: views::TextFormat::Csv,
                text_state: None,
                open_nodes: HashSet::default(),
                tree_lines: Vec::new(),
                tree_selected: 0,
                tree_scroll_handle: UniformListScrollHandle::new(),
                #[cfg(test)]
                rendered_cells: 0,
                _subscriptions: subscriptions,
            }
        });
        let weak_view = view.downgrade();
        store.update(cx, |store, _| store.add_view(weak_view));
        view
    }

    pub fn origin(&self) -> &ResultOrigin {
        &self.origin
    }

    pub fn title(&self) -> SharedString {
        self.title.clone()
    }

    /// Where the rows come from, for the tooltip of a tab.
    pub fn description(&self, cx: &App) -> SharedString {
        let source = self
            .store
            .read(cx)
            .source(&self.session.read(cx).source)
            .map(|source| source.name());
        let object = match &self.origin {
            ResultOrigin::Table {
                schema: Some(schema),
                name,
                ..
            } => format!("{schema}.{name}"),
            ResultOrigin::Table { name, .. } => name.clone(),
            ResultOrigin::Statement { .. } => self.title.to_string(),
        };
        match source {
            Some(source) => format!("{object} [{source}]").into(),
            None => object.into(),
        }
    }

    pub fn session(&self) -> &Entity<Session> {
        &self.session
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty() || self.editing.is_some()
    }

    /// The session of a table with a transaction that ends with the tab.
    pub fn open_transaction(&self, cx: &App) -> Option<Entity<Session>> {
        (matches!(self.origin, ResultOrigin::Table { .. })
            && self.session.read(cx).transaction() != TransactionState::None)
            .then(|| self.session.clone())
    }

    /// The buffer of the console that made this result.
    pub fn console(&self) -> Option<EntityId> {
        match &self.origin {
            ResultOrigin::Statement { console, .. } => Some(*console),
            ResultOrigin::Table { .. } => None,
        }
    }

    pub fn shows_table(&self, source: &SourceId, schema: &str, name: &str, cx: &App) -> bool {
        self.session.read(cx).source == *source
            && matches!(
                &self.origin,
                ResultOrigin::Table { schema: other_schema, name: other_name, .. }
                    if other_schema.as_deref() == Some(schema) && other_name == name
            )
    }

    fn engine(&self, cx: &App) -> Engine {
        self.store
            .read(cx)
            .engine(&self.session.read(cx).source)
            .unwrap_or(Engine::Sqlite)
    }

    /// The table that the rows come from, once it is known.
    fn table_of(&self) -> Option<(Option<String>, String)> {
        match (&self.origin, &self.editability) {
            (ResultOrigin::Table { schema, name, .. }, _) => Some((schema.clone(), name.clone())),
            (_, Some(Editability::Editable(target))) => {
                Some((target.schema.clone(), target.table.clone()))
            }
            _ => None,
        }
    }

    fn set_columns(&mut self, columns: Arc<[ResultColumn]>) {
        *self.column_names.borrow_mut() = columns
            .iter()
            .map(|column| column.name.to_string())
            .collect();
        self.columns = columns;
    }

    // The rows of a run that a console started

    pub fn start(&mut self, columns: Arc<[ResultColumn]>, cx: &mut Context<Self>) {
        self.set_columns(columns);
        self.layout = ColumnLayout::new(&self.columns, &[]);
        cx.notify();
    }

    pub fn push_rows(&mut self, rows: Vec<Row>, cx: &mut Context<Self>) {
        let is_first = self.rows.is_empty();
        self.rows.extend(rows);
        if is_first {
            self.layout = ColumnLayout::new(&self.columns, &self.rows);
        }
        cx.notify();
    }

    pub fn finish(&mut self, summary: ResultSummary, cx: &mut Context<Self>) {
        self.summary = Some(summary);
        self.is_loading = false;
        cx.notify();
    }

    /// The run of the console ended, also with an error in the middle of this result.
    pub fn run_ended(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_loading = false;
        self.find_edit_target(window, cx);
        cx.notify();
    }

    // The query

    /// The statement that reads all rows that the filters let through, in their order.
    pub fn query(&self, cx: &App) -> String {
        self.query_of(&self.view, false, cx)
    }

    fn query_of(&self, view: &View, is_paged: bool, cx: &App) -> String {
        let engine = self.engine(cx);
        let conditions: Vec<String> = view
            .column_filters
            .iter()
            .filter_map(|(index, values)| {
                let column = self.columns.get(*index)?;
                one_of(engine, &column.name, values, column.is_numeric)
            })
            .collect();
        let direction = |sort: &Sort| if sort.is_descending { " DESC" } else { "" };
        match &self.origin {
            ResultOrigin::Table {
                schema,
                name,
                with_row_id,
                ..
            } => {
                let order_by = if view.sort.is_empty() {
                    view.order_by.clone()
                } else {
                    view.sort
                        .iter()
                        .filter_map(|sort| {
                            let column = self.columns.get(sort.column)?;
                            Some(format!(
                                "{}{}",
                                engine.quote_identifier(&column.name),
                                direction(sort)
                            ))
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let page = (is_paged && view.page != ALL_ROWS).then_some((view.page, view.offset));
                table_page(
                    engine,
                    schema.as_deref(),
                    name,
                    *with_row_id,
                    PageQuery {
                        filter: &view.filter,
                        conditions: &conditions,
                        order_by: &order_by,
                    },
                    page,
                )
            }
            ResultOrigin::Statement { text, .. } => {
                // By number, because two columns of a result can have the same name.
                let order_by = if view.sort.is_empty() {
                    view.order_by.clone()
                } else {
                    view.sort
                        .iter()
                        .map(|sort| format!("{}{}", sort.column + 1, direction(sort)))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                statement_page(
                    text,
                    PageQuery {
                        filter: &view.filter,
                        conditions: &conditions,
                        order_by: &order_by,
                    },
                )
            }
        }
    }

    /// Whether running the statement again changes nothing.
    pub fn can_run_again(&self, cx: &App) -> bool {
        match &self.origin {
            ResultOrigin::Table { .. } => true,
            ResultOrigin::Statement { text, .. } => {
                let classification = classify(text, self.engine(cx));
                classification.kind == StatementKind::Read && classification.danger.is_none()
            }
        }
    }

    /// Reads the rows again. The old ones stay on the screen until the new ones are there, and also
    /// when the server refuses the filter.
    pub fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load(self.view.clone(), window, cx);
    }

    /// Reads the rows again every `interval` from now on, or not any more.
    pub fn set_update_interval(
        &mut self,
        interval: Option<Duration>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_interval = interval;
        self._update_task = interval.map(|interval| {
            cx.spawn_in(window, async move |this, cx| {
                loop {
                    cx.background_executor().timer(interval).await;
                    let goes_on =
                        this.update_in(cx, |this, window, cx| this.update_by_itself(window, cx));
                    if !matches!(goes_on, Ok(true)) {
                        break;
                    }
                }
            })
        });
        cx.notify();
    }

    /// One reading of the interval. Returns whether the next one is due.
    fn update_by_itself(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let session = self.session.read(cx);
        // Nothing connects by itself, and a statement that failed would only fail again.
        if !session.is_connected() || self.error.is_some() {
            self.update_interval = None;
            cx.notify();
            return false;
        }
        // Reading now would drop what the user changes, or get in the way of what runs.
        let has_to_wait = session.is_busy()
            || self.is_loading
            || !self.changes.is_empty()
            || self.editing.is_some()
            || self.menu.is_some();
        if !has_to_wait {
            self.load(self.view.clone(), window, cx);
        }
        true
    }

    #[cfg(test)]
    pub fn update_interval(&self) -> Option<Duration> {
        self.update_interval
    }

    fn load(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        if !self.can_run_again(cx) {
            self.show_notice(
                "Only a SELECT is run again. Run the statement in its console instead.",
                cx,
            );
            return;
        }
        let query = self.query_of(&view, true, cx);
        if !is_single_read(&query, self.engine(cx)) {
            self.error = Some("The filter has to be one condition.".into());
            cx.notify();
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        self.is_loading = true;
        self.error = None;
        self.notice = None;
        let session = self.session.clone();
        let skip_rows = match self.origin {
            // A table starts further down in its statement.
            ResultOrigin::Table { .. } => 0,
            ResultOrigin::Statement { .. } => view.offset,
        };
        let options = RunOptions {
            max_rows: view.page,
            skip_rows,
            max_bytes: view.max_bytes,
            max_cell_bytes: view.max_cell_bytes,
            ..RunOptions::default()
        };
        cx.spawn_in(window, async move |this, cx| {
            let mut columns: Option<Arc<[ResultColumn]>> = None;
            let mut rows: Vec<Row> = Vec::new();
            let mut summary = None;
            let mut failure = None;
            let result = session::run(
                &session,
                vec![query],
                options,
                |event, _| match event {
                    ExecutionEvent::Columns { columns: new, .. } => columns = Some(new),
                    ExecutionEvent::Rows { rows: new, .. } => rows.extend(new),
                    ExecutionEvent::ResultFinished { summary: new, .. } => summary = Some(new),
                    ExecutionEvent::StatementFailed { error, .. } => failure = Some(error),
                    ExecutionEvent::StatementStarted { .. }
                    | ExecutionEvent::StatementFinished { .. }
                    | ExecutionEvent::Notice { .. }
                    | ExecutionEvent::Finished { .. } => {}
                },
                cx,
            )
            .await;
            update_in(&this, cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.is_loading = false;
                let failure = failure.or(result.as_ref().err().cloned());
                if let Some(error) = failure {
                    this.error = Some(describe_error(&error).into());
                } else if result == Ok(RunEnd::Finished)
                    && let Some(columns) = columns
                {
                    let is_other_page = view.offset != this.view.offset;
                    let is_other_set = view.filter != this.view.filter
                        || view.column_filters != this.view.column_filters;
                    if is_other_set {
                        this.total = None;
                    }
                    if is_other_page {
                        this.cursor.row = 0;
                        this.anchor = this.cursor;
                        this.scroll_handle.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    this.view = view;
                    this.show(columns, rows, summary, window, cx);
                    this.show_order(window, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn show(
        &mut self,
        columns: Arc<[ResultColumn]>,
        rows: Vec<Row>,
        summary: Option<ResultSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.columns != columns || self.rows.is_empty() {
            self.layout = ColumnLayout::new(&columns, &rows);
        }
        self.set_columns(columns);
        self.rows = rows;
        self.summary = summary;
        self.changes.clear();
        self.undo.clear();
        self.editing = None;
        self.texts.clear();
        self.keep_selection_inside();
        self.update_matches(cx);
        self.find_edit_target(window, cx);
    }

    /// Writes the sorting of the headers into the ORDER BY field.
    fn show_order(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.order_text(&self.view, cx);
        self.order_editor
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
    }

    fn order_text(&self, view: &View, cx: &App) -> String {
        if view.sort.is_empty() {
            return view.order_by.clone();
        }
        order_list(
            self.engine(cx),
            view.sort.iter().filter_map(|sort| {
                let column = self.columns.get(sort.column)?;
                Some((column.name.as_ref(), sort.is_descending))
            }),
        )
    }

    fn find_edit_target(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editability = None;
        if self.columns.is_empty() {
            return;
        }
        let generation = self.generation;
        let columns = self.columns.clone();
        let target = self
            .session
            .update(cx, |session, cx| session.edit_target(columns, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result = target.await;
            update_in(&this, cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                let editability =
                    result.unwrap_or_else(|error| Editability::ReadOnly(error.message));
                if matches!(editability, Editability::ReadOnly(_)) && this.use_row_ids(cx) {
                    this.reload(window, cx);
                    return;
                }
                this.editability = Some(editability);
                cx.notify();
            });
        })
        .detach();
    }

    /// A table of SQLite without a key can be edited by its row ids, once the result shows them.
    fn use_row_ids(&mut self, cx: &App) -> bool {
        let is_read_only = self
            .store
            .read(cx)
            .source(&self.session.read(cx).source)
            .and_then(|source| source.settings())
            .is_none_or(|settings| settings.read_only);
        // The row ids are one more column, which would move those that are sorted or filtered.
        let has_numbered_columns =
            !self.view.sort.is_empty() || !self.view.column_filters.is_empty();
        match &mut self.origin {
            ResultOrigin::Table {
                has_row_ids: true,
                with_row_id,
                ..
            } if !*with_row_id && !is_read_only && !has_numbered_columns => {
                *with_row_id = true;
                true
            }
            _ => false,
        }
    }

    /// Does something that drops the changes, after a question when there are some.
    fn after_dropping_changes(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        action: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.finish_editing(true, window, cx);
        if self.changes.is_empty() {
            action(self, window, cx);
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Drop the changes that are not submitted?",
            Some("The rows are read again, and your changes are not in the table yet."),
            &["Drop Changes", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                update_in(&this, cx, |this, window, cx| action(this, window, cx));
            }
        })
        .detach();
    }

    fn load_changed_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Self, &mut View, &App) + 'static,
    ) {
        self.after_dropping_changes(window, cx, move |this, window, cx| {
            let mut view = this.view.clone();
            change(this, &mut view, cx);
            this.load(view, window, cx);
        });
    }

    fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        self.total = None;
        self.after_dropping_changes(window, cx, |this, window, cx| this.reload(window, cx));
    }

    fn load_whole_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_changed_view(window, cx, |_, view, _| {
            view.max_cell_bytes = usize::MAX;
            view.max_bytes = usize::MAX;
        });
    }

    /// Sorts by a column: ascending, then descending, then not. With `adds`, the other columns
    /// keep their places.
    fn sort_by(&mut self, column: usize, adds: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.load_changed_view(window, cx, move |_, view, _| {
            let ascending = Sort {
                column,
                is_descending: false,
            };
            if adds {
                match view.sort.iter().position(|sort| sort.column == column) {
                    Some(place) => {
                        if view.sort.get(place).is_some_and(|sort| sort.is_descending) {
                            view.sort.remove(place);
                        } else if let Some(sort) = view.sort.get_mut(place) {
                            sort.is_descending = true;
                        }
                    }
                    None => view.sort.push(ascending),
                }
            } else {
                view.sort = match view.sort.as_slice() {
                    [sort] if sort.column == column && sort.is_descending => Vec::new(),
                    [sort] if sort.column == column => vec![Sort {
                        column,
                        is_descending: true,
                    }],
                    _ => vec![ascending],
                };
            }
            view.order_by.clear();
            view.offset = 0;
        });
    }

    /// Lets a value through the filter of a column, or takes it out again.
    fn toggle_column_value(
        &mut self,
        column: usize,
        value: CellValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_changed_view(window, cx, move |_, view, _| {
            let place = view
                .column_filters
                .iter()
                .position(|(other, _)| *other == column);
            match place {
                Some(place) => {
                    if let Some((_, values)) = view.column_filters.get_mut(place) {
                        match values.iter().position(|other| *other == value) {
                            Some(found) => {
                                values.remove(found);
                            }
                            None => values.push(value),
                        }
                        if values.is_empty() {
                            view.column_filters.remove(place);
                        }
                    }
                }
                None => view.column_filters.push((column, vec![value])),
            }
            view.offset = 0;
        });
    }

    fn clear_column_filter(&mut self, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.load_changed_view(window, cx, move |_, view, _| {
            view.column_filters.retain(|(other, _)| *other != column);
            view.offset = 0;
        });
    }

    /// Puts a condition into the WHERE field and reads the rows with it.
    pub fn set_where(&mut self, filter: String, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_editor
            .update(cx, |editor, cx| editor.set_text(filter.clone(), window, cx));
        self.load_changed_view(window, cx, move |_, view, _| {
            view.filter = filter;
            view.offset = 0;
        });
    }

    /// Enter in the WHERE or the ORDER BY field.
    fn apply_conditions(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.filter_editor.read(cx).text(cx).trim().to_string();
        let order_by = self.order_editor.read(cx).text(cx).trim().to_string();
        self.load_changed_view(window, cx, move |this, view, cx| {
            // A field that still shows the sorting of the headers keeps it.
            if order_by != this.order_text(view, cx) {
                view.sort.clear();
                view.order_by = order_by;
            }
            view.filter = filter;
            view.offset = 0;
        });
    }

    fn cancel_conditions(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.view.filter.clone();
        self.filter_editor
            .update(cx, |editor, cx| editor.set_text(filter, window, cx));
        self.show_order(window, cx);
        window.focus(&self.focus_handle, cx);
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.filter_editor.focus_handle(cx), cx);
    }

    // The pages

    fn limit(&self) -> Option<Limit> {
        self.summary.as_ref()?.limit
    }

    fn has_next_page(&self) -> bool {
        self.limit().is_some()
    }

    fn go_to_offset(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        self.load_changed_view(window, cx, move |_, view, _| view.offset = offset);
    }

    fn first_page(&mut self, _: &FirstPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.view.offset > 0 {
            self.go_to_offset(0, window, cx);
        }
    }

    fn previous_page(&mut self, _: &PreviousPage, window: &mut Window, cx: &mut Context<Self>) {
        if self.view.offset > 0 {
            let offset = self.view.offset.saturating_sub(self.view.page);
            self.go_to_offset(offset, window, cx);
        }
    }

    fn next_page(&mut self, _: &NextPage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_next_page() {
            return;
        }
        // A page that was cut by its size goes on where it stopped.
        let step = if self.limit() == Some(Limit::Bytes) {
            self.rows.len()
        } else {
            self.view.page
        };
        let offset = self.view.offset.saturating_add(step);
        self.go_to_offset(offset, window, cx);
    }

    fn last_page(&mut self, _: &LastPage, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_next_page() {
            return;
        }
        match self.total {
            Some(total) => {
                let offset = last_offset(total, self.view.page);
                self.go_to_offset(offset, window, cx);
            }
            None => self.count(true, window, cx),
        }
    }

    fn set_page_size(&mut self, page: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.load_changed_view(window, cx, move |_, view, _| {
            view.page = page.max(1);
            view.offset = 0;
        });
    }

    /// Asks the server how many rows there are.
    pub fn count(&mut self, goes_to_last: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_loading || !self.can_run_again(cx) {
            return;
        }
        let query = self.query_of(&self.view, false, cx);
        self.generation += 1;
        let generation = self.generation;
        self.is_loading = true;
        self.error = None;
        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let executor = cx.background_executor().clone();
            let result = session::with_connection(
                &session,
                move |connection| {
                    executor.spawn(async move { count_rows(&connection, &query).await })
                },
                cx,
            )
            .await;
            update_in(&this, cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                this.is_loading = false;
                match result {
                    Ok(total) => {
                        this.total = Some(total);
                        if goes_to_last {
                            let offset = last_offset(total, this.view.page);
                            this.go_to_offset(offset, window, cx);
                        } else {
                            // The count has taken the place of this question.
                            this.find_edit_target(window, cx);
                        }
                    }
                    Err(error) => this.error = Some(describe_error(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // The cells

    fn row_count(&self) -> usize {
        self.rows.len() + self.changes.inserted_count()
    }

    fn inserted_index(&self, row: usize) -> Option<usize> {
        row.checked_sub(self.rows.len())
    }

    fn new_value(&self, cell: Cell) -> Option<&NewValue> {
        match self.inserted_index(cell.row) {
            Some(index) => Some(
                self.changes
                    .inserted(index)?
                    .get(&cell.column)
                    .unwrap_or(&NewValue::Default),
            ),
            None => self.changes.edit(cell.row)?.values.get(&cell.column),
        }
    }

    fn stored_value(&self, cell: Cell) -> Option<&CellValue> {
        self.rows.get(cell.row)?.get(cell.column)
    }

    fn cell_text(&self, cell: Cell) -> Option<CellText> {
        if let Some(value) = self.new_value(cell) {
            return Some(CellText::of_new_value(value));
        }
        let value = self.stored_value(cell)?;
        Some(self.texts.get(cell.row, cell.column, value))
    }

    /// The value as the grid shows it, for the clipboard.
    fn shown_value(&self, cell: Cell) -> CellValue {
        match self.new_value(cell) {
            Some(NewValue::Text(text)) => CellValue::text(text.as_str()),
            Some(NewValue::Binary(bytes)) => CellValue::Binary(bytes.as_slice().into()),
            Some(NewValue::Null | NewValue::Default) => CellValue::Null,
            None => self.stored_value(cell).cloned().unwrap_or(CellValue::Null),
        }
    }

    fn selected_rows(&self) -> RangeInclusive<usize> {
        self.cursor.row.min(self.anchor.row)..=self.cursor.row.max(self.anchor.row)
    }

    fn selected_columns(&self) -> RangeInclusive<usize> {
        self.cursor.column.min(self.anchor.column)..=self.cursor.column.max(self.anchor.column)
    }

    fn keep_selection_inside(&mut self) {
        let last = Cell {
            row: self.row_count().saturating_sub(1),
            column: self.columns.len().saturating_sub(1),
        };
        for cell in [&mut self.cursor, &mut self.anchor] {
            cell.row = cell.row.min(last.row);
            cell.column = cell.column.min(last.column);
        }
    }

    pub fn select(&mut self, cell: Cell, extends: bool, cx: &mut Context<Self>) {
        self.cursor = cell;
        if !extends {
            self.anchor = cell;
        }
        self.keep_selection_inside();
        let (line, field) = self.place_of(self.cursor);
        self.scroll_handle
            .scroll_to_item(line, ScrollStrategy::Nearest);
        self.scroll_to_field(field);
        cx.notify();
    }

    fn page_rows(&self, window: &Window, cx: &App) -> usize {
        let height = self
            .scroll_handle
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height;
        ((height / row_height(window, cx)) as usize)
            .saturating_sub(1)
            .max(1)
    }

    /// Moves as the cells are on the screen, which is another way when they are transposed.
    fn move_cursor(&mut self, step: Move, extends: bool, cx: &mut Context<Self>) {
        if self.mode == ViewMode::Tree {
            self.move_in_tree(step, cx);
            return;
        }
        let last_line = self.line_count().saturating_sub(1);
        let last_field = self.field_count().saturating_sub(1);
        let (mut line, mut field) = self.place_of(self.cursor);
        match step {
            Move::Up(lines) => line = line.saturating_sub(lines),
            Move::Down(lines) => line = line.saturating_add(lines).min(last_line),
            Move::Left => field = field.saturating_sub(1),
            Move::Right => field = (field + 1).min(last_field),
            Move::RowStart => field = 0,
            Move::RowEnd => field = last_field,
            Move::GridStart => (line, field) = (0, 0),
            Move::GridEnd => (line, field) = (last_line, last_field),
        }
        let cell = self.cell_at(line, field);
        self.select(cell, extends, cx);
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        self.anchor = Cell::default();
        self.cursor = Cell {
            row: self.row_count().saturating_sub(1),
            column: self.columns.len().saturating_sub(1),
        };
        cx.notify();
    }

    fn show_notice(&mut self, notice: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(notice.into());
        cx.notify();
    }

    // Editing

    fn target(&self) -> Result<Arc<EditTarget>, SharedString> {
        match &self.editability {
            Some(Editability::Editable(target)) => Ok(target.clone()),
            Some(Editability::ReadOnly(reason)) => Err(reason.clone().into()),
            None => Err("Feather still finds out whether these rows can be edited.".into()),
        }
    }

    /// Why a cell cannot get a new value, as a sentence.
    fn check_editable(&self, cell: Cell) -> Result<(), SharedString> {
        let target = self.target()?;
        if self.is_loading {
            return Err("Wait until the rows are there.".into());
        }
        let Some(column) = target
            .columns
            .iter()
            .find(|column| column.result_index == cell.column)
        else {
            return Err("This column does not come from the table, so it cannot be edited.".into());
        };
        if column.is_generated {
            return Err("The database computes this column.".into());
        }
        if self
            .changes
            .edit(cell.row)
            .is_some_and(|edit| edit.is_deleted)
        {
            return Err("This row is marked for deletion.".into());
        }
        Ok(())
    }

    fn column_name(&self, column: usize) -> SharedString {
        self.columns
            .get(column)
            .map_or_else(SharedString::default, |column| column.name.clone().into())
    }

    /// Makes changes that can be undone as one step.
    fn edit_changes(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.changes.clone();
        change(self);
        if self.changes != before {
            self.undo.push(before);
            let surplus = self.undo.len().saturating_sub(KEPT_UNDO_STEPS);
            self.undo.drain(..surplus);
        }
    }

    fn undo_change(&mut self, _: &UndoChange, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        self.finish_editing(false, window, cx);
        if let Some(changes) = self.undo.pop() {
            self.changes = changes;
            self.error = None;
            self.keep_selection_inside();
            cx.notify();
        }
    }

    pub fn edit_cell(&mut self, _: &EditCell, window: &mut Window, cx: &mut Context<Self>) {
        if self.mode == ViewMode::Tree {
            self.toggle_selected_node(cx);
            return;
        }
        let cell = self.cursor;
        if self.row_count() == 0 {
            return;
        }
        if let Err(reason) = self.check_editable(cell) {
            self.show_notice(reason, cx);
            return;
        }
        let text = match (self.new_value(cell), self.stored_value(cell)) {
            (Some(NewValue::Text(text)), _) => text.clone(),
            (Some(NewValue::Null | NewValue::Default), _) => String::new(),
            (Some(NewValue::Binary(_)), _) | (None, Some(CellValue::Binary(_))) => {
                self.show_notice(
                    "A binary value cannot be typed here. Use \"Load File\" in the menu of the cell, or set it to NULL or DEFAULT.",
                    cx,
                );
                return;
            }
            (None, Some(CellValue::Truncated { .. })) => {
                self.show_notice(
                    "Feather did not load the whole value, so it cannot be edited yet. Use \"Load Whole Values\" first.",
                    cx,
                );
                return;
            }
            (None, Some(CellValue::Text(text) | CellValue::Number(text))) => text.to_string(),
            (None, Some(CellValue::Null) | None) => String::new(),
        };
        if text.contains(['\n', '\r']) || text.len() > LONGEST_INLINE_TEXT {
            self.open_value(text, None, true, window, cx);
            return;
        }
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(text.as_str(), window, cx);
            editor.select_all(&editor::actions::SelectAll, window, cx);
            editor
        });
        let subscription = cx.subscribe_in(
            &editor,
            window,
            |this, editor, event: &EditorEvent, window, cx| {
                if matches!(event, EditorEvent::Blurred)
                    && this
                        .editing
                        .as_ref()
                        .is_some_and(|editing| editing.editor == *editor)
                {
                    this.finish_editing(true, window, cx);
                }
            },
        );
        window.focus(&editor.focus_handle(cx), cx);
        self.editing = Some(CellEditor {
            cell,
            editor,
            initial_text: text,
            _subscription: subscription,
        });
        self.notice = None;
        cx.notify();
    }

    fn finish_editing(&mut self, takes_over: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        let text = editing.editor.read(cx).text(cx);
        // An untouched field changes nothing, so that NULL does not turn into an empty text.
        if takes_over && text != editing.initial_text {
            self.edit_changes(|this| this.set_value(editing.cell, NewValue::Text(text), cx));
        }
        if editing.editor.focus_handle(cx).is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    fn confirm_cell(&mut self, _: &ConfirmCell, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
    }

    fn confirm_and_edit_next(
        &mut self,
        _: &ConfirmCellAndEditNext,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_editing(true, window, cx);
        self.move_cursor(Move::Right, false, cx);
        self.edit_cell(&EditCell, window, cx);
    }

    fn cancel_cell(&mut self, _: &CancelCell, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(false, window, cx);
    }

    pub fn set_value(&mut self, cell: Cell, value: NewValue, cx: &mut Context<Self>) {
        if let Err(reason) = self.check_editable(cell) {
            self.show_notice(reason, cx);
            return;
        }
        match self.inserted_index(cell.row) {
            Some(index) => self.changes.set_inserted(index, cell.column, value),
            None => {
                if let Some(current) = self.rows.get(cell.row).and_then(|row| row.get(cell.column))
                {
                    self.changes.set(cell.row, cell.column, value, current);
                }
            }
        }
        cx.notify();
    }

    fn set_selected(&mut self, value: NewValue, cx: &mut Context<Self>) {
        self.notice = None;
        self.edit_changes(|this| {
            for row in this.selected_rows() {
                for column in this.selected_columns() {
                    this.set_value(Cell { row, column }, value.clone(), cx);
                }
            }
        });
    }

    pub fn add_row(&mut self, _: &AddRow, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(reason) = self.target() {
            self.show_notice(reason, cx);
            return;
        }
        if self.is_loading {
            return;
        }
        self.finish_editing(true, window, cx);
        self.edit_changes(|this| this.changes.add_row());
        let cell = Cell {
            row: self.row_count().saturating_sub(1),
            column: self.cursor.column,
        };
        self.select(cell, false, cx);
    }

    /// The selected rows of the table, and the selected ones that are not in it yet.
    fn selected_by_kind(&self) -> (Vec<usize>, BTreeSet<usize>) {
        let rows = self.selected_rows();
        let existing = rows
            .clone()
            .filter(|row| *row < self.rows.len())
            .collect::<Vec<_>>();
        let inserted = rows.filter_map(|row| self.inserted_index(row)).collect();
        (existing, inserted)
    }

    pub fn delete_rows(&mut self, _: &DeleteRows, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(reason) = self.target() {
            self.show_notice(reason, cx);
            return;
        }
        if self.is_loading || self.row_count() == 0 {
            return;
        }
        self.finish_editing(true, window, cx);
        let (existing, inserted) = self.selected_by_kind();
        self.edit_changes(|this| this.changes.toggle_deleted(&existing, &inserted));
        self.keep_selection_inside();
        cx.notify();
    }

    pub fn revert(&mut self, _: &RevertChanges, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        self.finish_editing(false, window, cx);
        self.edit_changes(|this| this.changes.clear());
        self.error = None;
        self.keep_selection_inside();
        cx.notify();
    }

    fn revert_selected(
        &mut self,
        _: &RevertSelectedRows,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_loading {
            return;
        }
        self.finish_editing(false, window, cx);
        let (existing, inserted) = self.selected_by_kind();
        self.edit_changes(|this| this.changes.revert(&existing, &inserted));
        self.keep_selection_inside();
        cx.notify();
    }

    fn preview_changes(&mut self, _: &PreviewChanges, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
        let target = match self.target() {
            Ok(target) => target,
            Err(reason) => return self.show_notice(reason, cx),
        };
        if self.changes.is_empty() {
            return;
        }
        let (changes, _) = self.changes.changes(&self.rows);
        match preview(&target, &changes) {
            Ok(text) => self.open_dialog(
                ShownValue {
                    title: "SQL Preview".into(),
                    text,
                    note: None,
                    is_json: false,
                    on_save: None,
                },
                window,
                cx,
            ),
            Err(error) => {
                self.error = Some(describe_error(&error).into());
                cx.notify();
            }
        }
    }

    pub fn submit(&mut self, _: &SubmitChanges, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
        let target = match self.target() {
            Ok(target) => target,
            Err(reason) => return self.show_notice(reason, cx),
        };
        if self.changes.is_empty() || self.is_loading {
            return;
        }
        let (changes, changed_rows) = self.changes.changes(&self.rows);
        self.is_loading = true;
        self.error = None;
        self.notice = None;
        self.generation += 1;
        let session = self.session.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = session::submit(&session, target, changes, cx).await;
            update_in(&this, cx, |this, window, cx| {
                this.is_loading = false;
                this.take_submission(result, &changed_rows, window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn take_submission(
        &mut self,
        result: Result<Vec<feather_database::SubmittedRow>, SubmitError>,
        changed_rows: &[ChangedRow],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let error = match result {
            Ok(submitted) => {
                let is_incomplete = self.changes.apply_submitted(
                    submitted,
                    changed_rows,
                    &mut self.rows,
                    self.columns.len(),
                );
                self.undo.clear();
                self.total = None;
                self.texts.clear();
                self.keep_selection_inside();
                self.update_matches(cx);
                if is_incomplete {
                    self.reload(window, cx);
                }
                return;
            }
            Err(error) => error,
        };
        self.error = Some(match &error {
            SubmitError::Conflicts(_) => format!("Nothing was written. {error}").into(),
            SubmitError::Failed { error, .. } => {
                format!("Nothing was written. {}", describe_error(error)).into()
            }
        });
        let first = match error {
            SubmitError::Conflicts(conflicts) => {
                let first = conflicts.first().map(|conflict| conflict.change);
                self.changes.set_conflicts(conflicts, changed_rows);
                first
            }
            SubmitError::Failed { change, .. } => change,
        };
        let row = first
            .and_then(|change| changed_rows.get(change))
            .map(|row| match row {
                ChangedRow::Existing(row) => *row,
                ChangedRow::Inserted(index) => self.rows.len() + index,
            });
        if let Some(row) = row {
            let column = self.cursor.column;
            self.select(Cell { row, column }, false, cx);
        }
    }

    /// Goes through the conflicted rows of the selection, or through all when none is selected.
    pub fn resolve_conflicts(&mut self, keeps_changes: bool, cx: &mut Context<Self>) {
        let mut rows = self.changes.conflicted_rows();
        let selected = self.selected_rows();
        if rows.iter().any(|row| selected.contains(row)) {
            rows.retain(|row| selected.contains(row));
        }
        // From the end, so that a row that goes away does not move the ones still to do.
        for row in rows.into_iter().rev() {
            if self.changes.resolve(row, &mut self.rows, keeps_changes) {
                self.rows.remove(row);
                self.changes.remove_row(row);
            }
        }
        // The steps before name rows that may have moved.
        self.undo.clear();
        self.texts.clear();
        if self.changes.conflicted_rows().is_empty() {
            self.error = None;
        }
        self.keep_selection_inside();
        cx.notify();
    }

    // Values and the clipboard

    fn open_dialog(&self, value: ShownValue, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    ValueDialog::open(workspace, value, window, cx)
                })
                .log_err();
        });
    }

    fn open_value(
        &mut self,
        text: String,
        note: Option<SharedString>,
        is_editable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cell = self.cursor;
        let is_json = self
            .columns
            .get(cell.column)
            .is_some_and(|column| column.is_json)
            || text.trim_start().starts_with(['{', '[']);
        let view = cx.weak_entity();
        let initial_text = text.clone();
        let is_null = matches!(self.shown_value(cell), CellValue::Null);
        self.open_dialog(
            ShownValue {
                title: self.column_name(cell.column),
                text,
                note,
                is_json,
                on_save: is_editable.then(|| {
                    Box::new(move |text: String, _: &mut Window, cx: &mut App| {
                        if text == initial_text && !is_null {
                            return;
                        }
                        // The result was closed when this fails.
                        view.update(cx, |this, cx| {
                            this.edit_changes(|this| this.set_value(cell, NewValue::Text(text), cx))
                        })
                        .ok();
                    }) as Box<dyn FnOnce(String, &mut Window, &mut App)>
                }),
            },
            window,
            cx,
        );
    }

    fn show_value(&mut self, _: &ShowValue, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
        if self.row_count() == 0 {
            return;
        }
        let value = self.shown_value(self.cursor);
        let is_editable = self.check_editable(self.cursor).is_ok()
            && !matches!(value, CellValue::Binary(_) | CellValue::Truncated { .. });
        let note = match &value {
            CellValue::Null => Some("The value is NULL.".into()),
            CellValue::Truncated { length, .. } => Some(
                format!(
                    "This is only the start of a value of {length} bytes. \"Load Whole Values\" in the menu of the grid reads all of it."
                )
                .into(),
            ),
            CellValue::Binary(bytes) => Some(format!("A binary value of {} bytes.", bytes.len()).into()),
            CellValue::Text(_) | CellValue::Number(_) => None,
        };
        let text = value.display().unwrap_or_default().into_owned();
        self.open_value(text, note, is_editable, window, cx);
    }

    fn copy_cells(&mut self, _: &CopyCells, _: &mut Window, cx: &mut Context<Self>) {
        if self.cursor == self.anchor && self.row_count() > 0 {
            // As it is, without the marks that keep the cells of a table apart.
            let value = self.shown_value(self.cursor);
            let text = match value.display() {
                Some(text) => text.into_owned(),
                None => "NULL".to_string(),
            };
            cx.write_to_clipboard(cells::clipboard_item(text, vec![vec![value]]));
            return;
        }
        self.copy_as(ExportFormat::Tsv { has_header: false }, cx);
    }

    pub fn copy_as(&mut self, format: ExportFormat, cx: &mut Context<Self>) {
        if self.row_count() == 0 || self.columns.is_empty() {
            return;
        }
        let rows = self.selected_rows();
        let columns = self.selected_columns();
        let count = rows.clone().count().saturating_mul(columns.clone().count());
        if count > MOST_COPIED_CELLS {
            self.show_notice(
                "This is too much for the clipboard. Export the result into a file instead.",
                cx,
            );
            return;
        }
        let selected_columns: Vec<ResultColumn> = columns
            .clone()
            .filter_map(|column| self.columns.get(column).cloned())
            .collect();
        let selected_rows: Vec<Row> = rows
            .map(|row| {
                columns
                    .clone()
                    .map(|column| self.shown_value(Cell { row, column }))
                    .collect()
            })
            .collect();
        // Cells that are pasted back keep what the text of them cannot say, such as NULL.
        let exact = matches!(format, ExportFormat::Tsv { has_header: false })
            .then(|| selected_rows.clone());
        let text =
            cx.background_spawn(
                async move { render_rows(&format, &selected_columns, &selected_rows) },
            );
        cx.spawn(async move |this, cx| {
            let result = text.await;
            // The result was closed when this fails.
            this.update(cx, |this, cx| match result {
                Ok(text) => {
                    let text = text.trim_end_matches(['\r', '\n']).to_string();
                    cx.write_to_clipboard(match exact {
                        Some(exact) => cells::clipboard_item(text, exact),
                        None => ClipboardItem::new_string(text),
                    });
                }
                Err(error) => this.show_notice(error.message, cx),
            })
            .ok();
        })
        .detach();
    }

    /// The table that INSERT statements of this result name.
    pub fn insert_format(&self, cx: &App) -> ExportFormat {
        let engine = self.engine(cx);
        let (schema, table) = self.table_of().unwrap_or_else(|| {
            self.columns
                .iter()
                .find_map(|column| match &column.origin {
                    Some(ColumnOrigin::Named { schema, table, .. }) => Some((
                        schema.as_ref().map(|schema| schema.to_string()),
                        table.to_string(),
                    )),
                    _ => None,
                })
                .unwrap_or((None, "result".to_string()))
        });
        ExportFormat::Inserts {
            engine,
            schema,
            table,
        }
    }

    fn export(&mut self, _: &Export, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_run_again(cx) {
            return;
        }
        let label = self.title();
        let statement = self.query(cx);
        let inserts = self.insert_format(cx);
        let session = self.session.clone();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
                        // The results window shows how the export goes.
                        workspace.open_panel::<ResultsPanel>(window, cx);
                        if let Some(panel) = workspace.panel::<ResultsPanel>(cx) {
                            panel.update(cx, |panel, cx| {
                                panel.ask_for_export(label, statement, inserts, session, window, cx)
                            });
                        }
                    });
                })
                .log_err();
        });
    }

    /// Opens the statement that makes the table of these rows.
    fn go_to_ddl(&mut self, _: &GoToDdl, window: &mut Window, cx: &mut Context<Self>) {
        let Some((schema, name)) = self.table_of() else {
            self.show_notice("These rows do not come from one table.", cx);
            return;
        };
        let source = self.session.read(cx).source.clone();
        let schema = schema.unwrap_or_else(|| {
            self.store
                .read(cx)
                .source(&source)
                .and_then(|source| source.cache.snapshot().default_schema.clone())
                .unwrap_or_else(|| "main".to_string())
        });
        let object = SchemaObject::Table(name.clone());
        let definition = self.store.update(cx, |store, cx| {
            store.definition(&source, schema, object, window, cx)
        });
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| match definition.await {
            Ok(text) => {
                update_in(&workspace, cx, |workspace, window, cx| {
                    schema_changes::open_text(
                        workspace,
                        format!("{name} (DDL)"),
                        text,
                        true,
                        window,
                        cx,
                    )
                });
            }
            Err(error) => {
                update_in(&this, cx, |this, _, cx| {
                    this.error = Some(describe_error(&error).into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    // Transactions

    fn set_transaction_mode(
        &mut self,
        mode: TransactionMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let change = self
            .session
            .update(cx, |session, cx| session.set_mode(mode, cx));
        cx.spawn_in(window, async move |this, cx| {
            if let Err(error) = change.await {
                update_in(&this, cx, |this, _, cx| {
                    this.error = Some(describe_error(&error).into());
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn end_transaction(&mut self, commit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let end = self
            .session
            .update(cx, |session, cx| session.end_transaction(commit, cx));
        cx.spawn_in(window, async move |this, cx| {
            let result: Result<(), DatabaseError> = end.await;
            update_in(&this, cx, |this, window, cx| match result {
                // The table does not hold any more what the grid shows.
                Ok(()) if !commit && this.can_run_again(cx) && this.changes.is_empty() => {
                    this.reload(window, cx)
                }
                Ok(()) => {}
                Err(error) => {
                    this.error = Some(describe_error(&error).into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    #[cfg(test)]
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    #[cfg(test)]
    pub fn editability(&self) -> Option<&Editability> {
        self.editability.as_ref()
    }

    #[cfg(test)]
    pub fn is_loading(&self) -> bool {
        self.is_loading
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
    pub fn total(&self) -> Option<u64> {
        self.total
    }

    #[cfg(test)]
    pub fn text_of(&self, row: usize, column: usize) -> Option<CellText> {
        self.cell_text(Cell { row, column })
    }

    #[cfg(test)]
    pub fn set_filter(&mut self, filter: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_editor
            .update(cx, |editor, cx| editor.set_text(filter, window, cx));
        self.apply_conditions(&Confirm, window, cx);
    }

    #[cfg(test)]
    pub fn sort(&mut self, column: usize, adds: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.sort_by(column, adds, window, cx);
    }

    #[cfg(test)]
    pub fn page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if forward {
            self.next_page(&NextPage, window, cx);
        } else {
            self.previous_page(&PreviousPage, window, cx);
        }
    }

    #[cfg(test)]
    pub fn order_field(&self, cx: &App) -> String {
        self.order_editor.read(cx).text(cx)
    }
}

/// Where the last page starts.
fn last_offset(total: u64, page: usize) -> usize {
    let page = page.max(1) as u64;
    let offset = total.saturating_sub(1) / page * page;
    usize::try_from(offset).unwrap_or(usize::MAX)
}

impl Focusable for ResultView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ResultView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.layout.set_zoom(ui::utils::ide_zoom(cx));
        let content = match self.mode {
            ViewMode::Table => self.render_grid(window, cx),
            ViewMode::Tree => self.render_tree(window, cx),
            ViewMode::Text => self.render_text(window, cx),
        };
        let content = div()
            .id("database-grid")
            .key_context(if self.editing.is_some() {
                "DatabaseGrid editing"
            } else {
                "DatabaseGrid not_editing"
            })
            .track_focus(&self.focus_handle)
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::edit_cell))
            .on_action(cx.listener(Self::confirm_cell))
            .on_action(cx.listener(Self::confirm_and_edit_next))
            .on_action(cx.listener(Self::cancel_cell))
            .on_action(
                cx.listener(|this, _: &SetNull, _, cx| this.set_selected(NewValue::Null, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SetDefault, _, cx| this.set_selected(NewValue::Default, cx)),
            )
            .on_action(cx.listener(Self::add_row))
            .on_action(cx.listener(Self::delete_rows))
            .on_action(cx.listener(Self::clone_rows))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::undo_change))
            .on_action(cx.listener(Self::load_file))
            .on_action(cx.listener(Self::save_value))
            .on_action(cx.listener(|this, _: &GoToRelatedRows, window, cx| {
                this.go_to_related(None, window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToReferencedRows, window, cx| {
                this.go_to_related(Some(cells::Direction::Referenced), window, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToReferencingRows, window, cx| {
                this.go_to_related(Some(cells::Direction::Referencing), window, cx)
            }))
            .on_action(cx.listener(Self::show_value))
            .on_action(cx.listener(Self::copy_cells))
            .on_action(cx.listener(|this, _: &CopyAsCsv, _, cx| {
                this.copy_as(ExportFormat::Csv(CsvOptions::default()), cx)
            }))
            .on_action(
                cx.listener(|this, _: &CopyAsJson, _, cx| this.copy_as(ExportFormat::Json, cx)),
            )
            .on_action(cx.listener(|this, _: &CopyAsInserts, _, cx| {
                this.copy_as(this.insert_format(cx), cx)
            }))
            .on_action(cx.listener(Self::open_context_menu))
            .on_action(cx.listener(Self::select_all))
            .on_action(
                cx.listener(|this, _: &SelectUp, _, cx| this.move_cursor(Move::Up(1), false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectDown, _, cx| {
                    this.move_cursor(Move::Down(1), false, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &SelectLeft, _, cx| this.move_cursor(Move::Left, false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SelectRight, _, cx| {
                    this.move_cursor(Move::Right, false, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &ExtendUp, _, cx| this.move_cursor(Move::Up(1), true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ExtendDown, _, cx| {
                    this.move_cursor(Move::Down(1), true, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &ExtendLeft, _, cx| this.move_cursor(Move::Left, true, cx)),
            )
            .on_action(
                cx.listener(|this, _: &ExtendRight, _, cx| this.move_cursor(Move::Right, true, cx)),
            )
            .on_action(cx.listener(|this, _: &PageUp, window, cx| {
                this.move_cursor(Move::Up(this.page_rows(window, cx)), false, cx)
            }))
            .on_action(cx.listener(|this, _: &PageDown, window, cx| {
                this.move_cursor(Move::Down(this.page_rows(window, cx)), false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectRowStart, _, cx| {
                this.move_cursor(Move::RowStart, false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectRowEnd, _, cx| {
                this.move_cursor(Move::RowEnd, false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectGridStart, _, cx| {
                this.move_cursor(Move::GridStart, false, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectGridEnd, _, cx| {
                this.move_cursor(Move::GridEnd, false, cx)
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.is_selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.is_selecting = false),
            )
            .on_drag_move::<DraggedColumnEdge>(cx.listener(
                |this, event: &DragMoveEvent<DraggedColumnEdge>, _, cx| this.drag_edge(event, cx),
            ))
            .child(content);
        v_flex()
            .id("database-result")
            .key_context("DatabaseResult")
            .size_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::preview_changes))
            .on_action(cx.listener(Self::revert))
            .on_action(cx.listener(Self::revert_selected))
            .on_action(cx.listener(Self::export))
            .on_action(cx.listener(Self::import_csv))
            .on_action(cx.listener(Self::go_to_ddl))
            .on_action(cx.listener(Self::first_page))
            .on_action(cx.listener(Self::previous_page))
            .on_action(cx.listener(Self::next_page))
            .on_action(cx.listener(Self::last_page))
            .on_action(
                cx.listener(|this, _: &FindInResult, window, cx| this.start_finding(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FindNext, _, cx| this.find_step(true, cx)))
            .on_action(cx.listener(|this, _: &FindPrevious, _, cx| this.find_step(false, cx)))
            .on_action(cx.listener(|this, _: &ToggleTranspose, _, cx| this.toggle_transposed(cx)))
            .on_action(cx.listener(|this, _: &ToggleRecordView, _, cx| this.toggle_record_view(cx)))
            .on_action(cx.listener(|this, _: &CancelStatement, _, cx| {
                this.session.update(cx, |session, _| session.cancel());
            }))
            .on_action(
                cx.listener(|this, _: &Commit, window, cx| this.end_transaction(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &RollBack, window, cx| {
                    this.end_transaction(false, window, cx)
                }),
            )
            .child(self.render_toolbar(window, cx))
            .children(self.render_conditions(window, cx))
            .children(self.render_find(window, cx))
            .children(self.render_messages(cx))
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .child(content)
                    .children(self.render_record_view(window, cx)),
            )
            .children(self.render_aggregates(cx))
            .children(self.menu.as_ref().map(|menu| {
                deferred(
                    anchored()
                        .position(menu.position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.menu.clone()),
                )
                .with_priority(1)
            }))
    }
}
