//! One result: its rows in a grid, the changes the user makes in them, and the way back into the
//! table.

use crate::{
    AddRow, CancelCell, CancelStatement, Commit, ConfirmCell, ConfirmCellAndEditNext, CopyAsCsv,
    CopyAsInserts, CopyAsJson, CopyCells, DeleteRows, EditCell, Export, ExtendDown, ExtendLeft,
    ExtendRight, ExtendUp, FocusFilter, LoadMore, OpenContextMenu, PageDown, PageUp,
    PreviewChanges, Refresh, RevertChanges, RevertSelectedRows, RollBack, SelectAll, SelectDown,
    SelectGridEnd, SelectGridStart, SelectLeft, SelectRight, SelectRowEnd, SelectRowStart,
    SelectUp, SetDefault, SetNull, ShowValue, SubmitChanges, describe_error,
    pending_changes::{ChangedRow, PendingChanges},
    result_grid::{CellStyle, CellText, CellTexts, ColumnLayout, row_height},
    session::{self, RunEnd, Session},
    store::DatabaseStore,
    update_in,
    value_dialog::{ShownValue, ValueDialog},
};
use editor::{Editor, EditorEvent};
use feather_database::{
    CellValue, ColumnOrigin, CsvOptions, DatabaseError, EditTarget, Editability, Engine,
    ExecutionEvent, ExportFormat, Limit, NewValue, ResultColumn, ResultSummary, Row, RunOptions,
    StatementKind, SubmitError, TransactionState, browse_statement, classify, preview, render_rows,
    split_statements,
};
use gpui::{
    Action, Anchor, AnyElement, App, ClipboardItem, Context, DismissEvent, DragMoveEvent, Empty,
    Entity, EntityId, FocusHandle, Focusable, Hsla, ListHorizontalSizingBehavior, MouseButton,
    MouseDownEvent, MouseMoveEvent, Pixels, Point, PromptLevel, Render, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, WeakEntity, Window, anchored, deferred,
    point, px, uniform_list,
};
use menu::{Cancel, Confirm};
use std::{
    collections::BTreeSet,
    ops::{Range, RangeInclusive},
    sync::Arc,
};
use ui::{
    Banner, ContextMenu, Divider, Metrics, ScrollAxes, Scrollbars, Severity, ToolWindowHeader,
    Tooltip, WithScrollbar as _, field_shape, focus_ring_color, prelude::*, tonal_fill,
};
use util::ResultExt as _;
use workspace::Workspace;

/// Longer texts are edited in a dialog, where they can be seen.
const LONGEST_INLINE_TEXT: usize = 500;
const MOST_COPIED_CELLS: usize = 2_000_000;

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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
    filter: String,
    sort: Option<Sort>,
    max_rows: usize,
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
    editability: Option<Editability>,
    changes: PendingChanges,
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
            let filter_editor = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Filter by a condition, such as id > 10", window, cx);
                editor
            });
            let subscriptions = vec![cx.observe(&session, |_, _, cx| cx.notify())];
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
                    sort: None,
                    max_rows: row_limit,
                    max_bytes: options.max_bytes,
                    max_cell_bytes: options.max_cell_bytes,
                },
                filter_editor,
                editability: None,
                changes: PendingChanges::default(),
                layout: ColumnLayout::default(),
                texts: CellTexts::default(),
                cursor: Cell::default(),
                anchor: Cell::default(),
                is_selecting: false,
                editing: None,
                menu: None,
                scroll_handle: UniformListScrollHandle::new(),
                generation: 0,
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

    pub fn session(&self) -> &Entity<Session> {
        &self.session
    }

    pub fn has_changes(&self) -> bool {
        !self.changes.is_empty() || self.editing.is_some()
    }

    fn engine(&self, cx: &App) -> Engine {
        self.store
            .read(cx)
            .engine(&self.session.read(cx).source)
            .unwrap_or(Engine::Sqlite)
    }

    // The rows of a run that a console started

    pub fn start(&mut self, columns: Arc<[ResultColumn]>, cx: &mut Context<Self>) {
        self.columns = columns;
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

    /// The statement that the rows on the screen come from, with the filter and the sorting.
    pub fn query(&self, cx: &App) -> String {
        self.query_of(&self.view, cx)
    }

    fn query_of(&self, view: &View, cx: &App) -> String {
        let engine = self.engine(cx);
        let direction = |sort: &Sort| if sort.is_descending { " DESC" } else { "" };
        match &self.origin {
            ResultOrigin::Table {
                schema,
                name,
                with_row_id,
                ..
            } => {
                let mut query = browse_statement(engine, schema.as_deref(), name, *with_row_id);
                if !view.filter.is_empty() {
                    // On lines of its own, because the condition can end with a comment.
                    query.push_str(&format!(" WHERE (\n{}\n)", view.filter));
                }
                if let Some(sort) = &view.sort
                    && let Some(column) = self.columns.get(sort.column)
                {
                    query.push_str(&format!(
                        " ORDER BY {}{}",
                        engine.quote_identifier(&column.name),
                        direction(sort)
                    ));
                }
                query
            }
            ResultOrigin::Statement { text, .. } => {
                if view.filter.is_empty() && view.sort.is_none() {
                    return text.clone();
                }
                let mut query = format!("SELECT * FROM (\n{text}\n) AS feather_result");
                if !view.filter.is_empty() {
                    query.push_str(&format!(" WHERE (\n{}\n)", view.filter));
                }
                if let Some(sort) = &view.sort {
                    // By number, because two columns of a result can have the same name.
                    query.push_str(&format!(" ORDER BY {}{}", sort.column + 1, direction(sort)));
                }
                query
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
        let query = self.query_of(&view, cx);
        if split_statements(&query, self.engine(cx)).len() != 1 {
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
        let options = RunOptions {
            max_rows: view.max_rows,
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
                    this.view = view;
                    this.show(columns, rows, summary, window, cx);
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
        self.columns = columns;
        self.rows = rows;
        self.summary = summary;
        self.changes.clear();
        self.editing = None;
        self.texts.clear();
        self.keep_selection_inside();
        self.find_edit_target(window, cx);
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
        match &mut self.origin {
            ResultOrigin::Table {
                has_row_ids: true,
                with_row_id,
                ..
            } if !*with_row_id && !is_read_only && self.view.sort.is_none() => {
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

    fn refresh(&mut self, _: &Refresh, window: &mut Window, cx: &mut Context<Self>) {
        self.after_dropping_changes(window, cx, |this, window, cx| this.reload(window, cx));
    }

    fn load_more(&mut self, _: &LoadMore, window: &mut Window, cx: &mut Context<Self>) {
        if self.limit().is_none() || self.is_loading {
            return;
        }
        self.after_dropping_changes(window, cx, |this, window, cx| {
            let mut view = this.view.clone();
            view.max_rows = view.max_rows.max(this.rows.len()).saturating_mul(2);
            if this.limit() == Some(Limit::Bytes) {
                view.max_bytes = view.max_bytes.saturating_mul(2);
            }
            this.load(view, window, cx);
        });
    }

    fn load_whole_values(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.after_dropping_changes(window, cx, |this, window, cx| {
            let mut view = this.view.clone();
            view.max_cell_bytes = usize::MAX;
            view.max_bytes = usize::MAX;
            this.load(view, window, cx);
        });
    }

    fn sort_by(&mut self, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.after_dropping_changes(window, cx, move |this, window, cx| {
            let mut view = this.view.clone();
            view.sort = match view.sort {
                Some(sort) if sort.column == column && sort.is_descending => None,
                Some(sort) if sort.column == column => Some(Sort {
                    column,
                    is_descending: true,
                }),
                _ => Some(Sort {
                    column,
                    is_descending: false,
                }),
            };
            this.load(view, window, cx);
        });
    }

    fn apply_filter(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.after_dropping_changes(window, cx, |this, window, cx| {
            let mut view = this.view.clone();
            view.filter = this.filter_editor.read(cx).text(cx).trim().to_string();
            this.load(view, window, cx);
        });
    }

    fn cancel_filter(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        let filter = self.view.filter.clone();
        self.filter_editor
            .update(cx, |editor, cx| editor.set_text(filter, window, cx));
        window.focus(&self.focus_handle, cx);
    }

    fn focus_filter(&mut self, _: &FocusFilter, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.filter_editor.focus_handle(cx), cx);
    }

    fn limit(&self) -> Option<Limit> {
        self.summary.as_ref()?.limit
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
        self.scroll_handle
            .scroll_to_item(self.cursor.row, ScrollStrategy::Nearest);
        self.scroll_to_column(self.cursor.column);
        cx.notify();
    }

    fn scroll_to_column(&self, column: usize) {
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let width = handle.bounds().size.width - self.gutter_width();
        if width <= px(0.) {
            return;
        }
        let offset = handle.offset();
        let left = self.layout.left(column);
        let right = left + self.layout.width(column);
        let scrolled = -offset.x;
        let wanted = if left < scrolled {
            left
        } else if right > scrolled + width {
            // A column wider than the window starts at the left.
            (right - width).min(left)
        } else {
            return;
        };
        handle.set_offset(point(-wanted, offset.y));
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

    fn move_cursor(&mut self, step: Move, extends: bool, cx: &mut Context<Self>) {
        let last_row = self.row_count().saturating_sub(1);
        let last_column = self.columns.len().saturating_sub(1);
        let mut cell = self.cursor;
        match step {
            Move::Up(rows) => cell.row = cell.row.saturating_sub(rows),
            Move::Down(rows) => cell.row = (cell.row + rows).min(last_row),
            Move::Left => cell.column = cell.column.saturating_sub(1),
            Move::Right => cell.column = (cell.column + 1).min(last_column),
            Move::RowStart => cell.column = 0,
            Move::RowEnd => cell.column = last_column,
            Move::GridStart => cell = Cell::default(),
            Move::GridEnd => {
                cell = Cell {
                    row: last_row,
                    column: last_column,
                }
            }
        }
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

    pub fn edit_cell(&mut self, _: &EditCell, window: &mut Window, cx: &mut Context<Self>) {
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
                    "A binary value cannot be typed here. Set it to NULL or DEFAULT, or use a statement.",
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
            self.set_value(editing.cell, NewValue::Text(text), cx);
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
        for row in self.selected_rows() {
            for column in self.selected_columns() {
                self.set_value(Cell { row, column }, value.clone(), cx);
            }
        }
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
        self.changes.add_row();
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
        self.changes.toggle_deleted(&existing, &inserted);
        self.keep_selection_inside();
        cx.notify();
    }

    pub fn revert(&mut self, _: &RevertChanges, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_loading {
            return;
        }
        self.finish_editing(false, window, cx);
        self.changes.clear();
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
        self.changes.revert(&existing, &inserted);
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
                self.texts.clear();
                self.keep_selection_inside();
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
                            this.set_value(cell, NewValue::Text(text), cx)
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
            let text = match self.shown_value(self.cursor).display() {
                Some(text) => text.into_owned(),
                None => "NULL".to_string(),
            };
            cx.write_to_clipboard(ClipboardItem::new_string(text));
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
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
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
        let (schema, table) = match (&self.origin, &self.editability) {
            (ResultOrigin::Table { schema, name, .. }, _) => (schema.clone(), name.clone()),
            (_, Some(Editability::Editable(target))) => {
                (target.schema.clone(), target.table.clone())
            }
            _ => self
                .columns
                .iter()
                .find_map(|column| match &column.origin {
                    Some(ColumnOrigin::Named { schema, table, .. }) => Some((
                        schema.as_ref().map(|schema| schema.to_string()),
                        table.to_string(),
                    )),
                    _ => None,
                })
                .unwrap_or((None, "result".to_string())),
        };
        ExportFormat::Inserts {
            engine,
            schema,
            table,
        }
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

    // The menu

    fn open_menu_at(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_handle = self.focus_handle.clone();
        let is_editable = self.target().is_ok();
        let has_cut_values = self.can_run_again(cx)
            && self.rows.iter().any(|row| {
                matches!(
                    row.get(self.cursor.column),
                    Some(CellValue::Truncated { .. })
                )
            });
        let has_conflicts = !self.changes.conflicted_rows().is_empty();
        let view = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu
                .context(focus_handle)
                .action("Copy", CopyCells.boxed_clone())
                .action("Copy as CSV", CopyAsCsv.boxed_clone())
                .action("Copy as JSON", CopyAsJson.boxed_clone())
                .action("Copy as INSERT", CopyAsInserts.boxed_clone())
                .separator()
                .action("Show Value", ShowValue.boxed_clone());
            if has_cut_values {
                let view = view.clone();
                menu = menu.entry("Load Whole Values", None, move |window, cx| {
                    view.update(cx, |this, cx| this.load_whole_values(window, cx))
                        .log_err();
                });
            }
            if is_editable {
                let view = view.clone();
                menu = menu
                    .separator()
                    .action("Edit", EditCell.boxed_clone())
                    .action("Set NULL", SetNull.boxed_clone())
                    .action("Set DEFAULT", SetDefault.boxed_clone())
                    .entry("Set Empty Text", None, move |_, cx| {
                        view.update(cx, |this, cx| {
                            this.set_selected(NewValue::Text(String::new()), cx)
                        })
                        .log_err();
                    })
                    .separator()
                    .action("Add Row", AddRow.boxed_clone())
                    .action("Delete Rows", DeleteRows.boxed_clone())
                    .action("Revert Rows", RevertSelectedRows.boxed_clone());
            }
            if has_conflicts {
                for (label, keeps_changes) in
                    [("Load the Rows Again", false), ("Keep My Changes", true)]
                {
                    let view = view.clone();
                    menu = menu.entry(label, None, move |_, cx| {
                        view.update(cx, |this, cx| this.resolve_conflicts(keeps_changes, cx))
                            .log_err();
                    });
                }
            }
            menu.separator().action("Export…", Export.boxed_clone())
        });
        let menu_focus_handle = menu.focus_handle(cx);
        window.defer(cx, move |window, cx| window.focus(&menu_focus_handle, cx));
        let subscription =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    window.focus(&this.focus_handle, cx);
                }
                this.menu = None;
                cx.notify();
            });
        self.menu = Some(OpenMenu {
            menu,
            position,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let bounds = handle.bounds();
        let offset = handle.offset();
        let x = bounds.origin.x
            + (self.gutter_width() + self.layout.left(self.cursor.column) + offset.x)
                .clamp(px(0.), bounds.size.width.max(px(0.)));
        let y = bounds.origin.y
            + (row_height(window, cx) * (self.cursor.row + 1) + offset.y)
                .clamp(px(0.), bounds.size.height.max(px(0.)));
        self.open_menu_at(point(x, y), window, cx);
    }

    // Drawing

    fn gutter_width(&self) -> Pixels {
        let digits = self.row_count().max(1).ilog10() + 1;
        px(digits as f32 * 8. + 18.)
    }

    fn click_cell(
        &mut self,
        cell: Cell,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_editing(true, window, cx);
        window.focus(&self.focus_handle, cx);
        if event.click_count > 1 {
            self.select(cell, false, cx);
            self.edit_cell(&EditCell, window, cx);
        } else {
            self.is_selecting = true;
            self.select(cell, event.modifiers.shift, cx);
        }
    }

    fn right_click_cell(
        &mut self,
        cell: Cell,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_editing(true, window, cx);
        window.focus(&self.focus_handle, cx);
        let is_selected = self.selected_rows().contains(&cell.row)
            && self.selected_columns().contains(&cell.column);
        if !is_selected {
            self.select(cell, false, cx);
        }
        self.open_menu_at(event.position, window, cx);
    }

    /// How far the grid is scrolled to the right, and how much of it is on the screen.
    fn viewport(&self, window: &Window) -> (Pixels, Pixels) {
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let width = handle.bounds().size.width;
        let width = if width > px(0.) {
            width
        } else {
            window.viewport_size().width
        };
        ((-handle.offset().x).max(px(0.)), width)
    }

    fn visible_columns(&self, window: &Window) -> Range<usize> {
        let (scrolled, width) = self.viewport(window);
        self.layout.visible(scrolled, width - self.gutter_width())
    }

    fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (scrolled, _) = self.viewport(window);
        let gutter = self.gutter_width();
        let colors = cx.theme().colors();
        let border = colors.border_variant;
        let background = colors.surface_background;
        let view_id = cx.entity_id();
        let can_sort = self.can_run_again(cx);
        let cells: Vec<AnyElement> = self
            .visible_columns(window)
            .filter_map(|index| {
                let column = self.columns.get(index)?;
                let arrow = self
                    .view
                    .sort
                    .filter(|sort| sort.column == index)
                    .map(|sort| {
                        Icon::new(if sort.is_descending {
                            IconName::ArrowDown
                        } else {
                            IconName::ArrowUp
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Accent)
                    });
                let type_name: SharedString = column
                    .type_name
                    .clone()
                    .map_or_else(SharedString::default, Into::into);
                let name: SharedString = column.name.clone().into();
                Some(
                    div()
                        .id(("database-column", index))
                        .absolute()
                        .top_0()
                        .left(gutter + self.layout.left(index) - scrolled)
                        .w(self.layout.width(index))
                        .h_full()
                        .border_r_1()
                        .border_color(border)
                        .child(
                            h_flex()
                                .id("name")
                                .size_full()
                                .px_2()
                                .gap_1()
                                .overflow_hidden()
                                .child(Label::new(name.clone()).single_line().truncate())
                                .children(arrow)
                                .tooltip(move |_, cx| {
                                    Tooltip::with_meta(name.clone(), None, type_name.clone(), cx)
                                })
                                .when(can_sort, |this| {
                                    this.cursor_pointer().on_click(cx.listener(
                                        move |this, _, window, cx| this.sort_by(index, window, cx),
                                    ))
                                }),
                        )
                        .child(
                            div()
                                .id("edge")
                                .absolute()
                                .top_0()
                                .right_0()
                                .w(px(6.))
                                .h_full()
                                .cursor_col_resize()
                                .occlude()
                                .on_drag(
                                    DraggedColumnEdge {
                                        column: index,
                                        view: view_id,
                                    },
                                    |_, _, _, cx| cx.new(|_| Empty),
                                ),
                        )
                        .into_any_element(),
                )
            })
            .collect();
        div()
            .id("database-header")
            .relative()
            .flex_none()
            .w_full()
            .h(row_height(window, cx) + px(2.))
            .overflow_hidden()
            .bg(background)
            .border_b_1()
            .border_color(border)
            .children(cells)
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(gutter)
                    .h_full()
                    .bg(background)
                    .border_r_1()
                    .border_color(border),
            )
    }

    fn drag_edge(&mut self, event: &DragMoveEvent<DraggedColumnEdge>, cx: &mut Context<Self>) {
        let edge = event.drag(cx);
        if edge.view != cx.entity_id() {
            return;
        }
        let column = edge.column;
        let offset = self.scroll_handle.0.borrow().base_handle.offset();
        let position =
            event.event.position.x - event.bounds.left() - self.gutter_width() - offset.x;
        self.layout
            .resize(column, position - self.layout.left(column));
        cx.notify();
    }

    fn render_rows(
        &mut self,
        rows: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let columns = self.visible_columns(window);
        #[cfg(test)]
        {
            self.rendered_cells += rows.len() * columns.len();
        }
        let is_focused = self.focus_handle.contains_focused(window, cx);
        rows.map(|row| self.render_row(row, columns.clone(), is_focused, window, cx))
            .collect()
    }

    fn render_row(
        &self,
        row: usize,
        columns: Range<usize>,
        is_focused: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let status = cx.theme().status();
        let border = cx.theme().colors().border_variant;
        let edit = self.changes.edit(row);
        let is_inserted = self.inserted_index(row).is_some();
        let is_deleted = edit.is_some_and(|edit| edit.is_deleted);
        let is_conflicted = edit.is_some_and(|edit| edit.conflict.is_some());
        let tint = if is_conflicted {
            Some(status.conflict_background)
        } else if is_deleted {
            Some(status.deleted_background)
        } else if is_inserted {
            Some(status.created_background)
        } else {
            None
        };
        let modified = status.modified_background;
        let mark = if is_conflicted {
            Color::Conflict
        } else if is_deleted {
            Color::Deleted
        } else if is_inserted {
            Color::Created
        } else if edit.is_some() {
            Color::Modified
        } else {
            Color::Muted
        };
        let gutter = self.gutter_width();
        let (scrolled, _) = self.viewport(window);
        let gutter_background =
            tonal_fill(tint.unwrap_or(cx.theme().colors().surface_background), cx);
        let cells: Vec<AnyElement> = columns
            .map(|column| {
                self.render_cell(Cell { row, column }, is_deleted, is_focused, modified, cx)
            })
            .collect();
        div()
            .id(("database-row", row))
            .relative()
            .flex_none()
            .h(row_height(window, cx))
            .w(gutter + self.layout.total_width())
            .border_b_1()
            .border_color(border)
            .when_some(tint, |this, tint| this.bg(tint))
            .children(cells)
            .child(
                h_flex()
                    .absolute()
                    .top_0()
                    .left(scrolled)
                    .w(gutter)
                    .h_full()
                    .px_1()
                    .justify_end()
                    .bg(gutter_background)
                    .border_r_1()
                    .border_color(border)
                    .child(
                        Label::new((row + 1).to_string())
                            .size(LabelSize::Small)
                            .color(mark),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.finish_editing(true, window, cx);
                            window.focus(&this.focus_handle, cx);
                            let last = this.columns.len().saturating_sub(1);
                            if !event.modifiers.shift {
                                this.anchor = Cell { row, column: last };
                            }
                            this.cursor = Cell { row, column: 0 };
                            this.anchor.column = last;
                            this.keep_selection_inside();
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_cell(
        &self,
        cell: Cell,
        is_deleted: bool,
        is_focused: bool,
        modified: Hsla,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let border = colors.border_variant;
        let muted = colors.text_muted;
        let selected = colors.element_selected;
        let base = div()
            .absolute()
            .top_0()
            .left(self.gutter_width() + self.layout.left(cell.column))
            .w(self.layout.width(cell.column))
            .h_full()
            .px_2()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .border_r_1()
            .border_color(border);
        if let Some(editing) = self.editing.as_ref().filter(|editing| editing.cell == cell) {
            return base
                .bg(colors.editor_background)
                .border_1()
                .border_color(focus_ring_color(cx))
                .child(editing.editor.clone())
                .into_any_element();
        }
        let is_changed = self
            .changes
            .edit(cell.row)
            .is_some_and(|edit| edit.values.contains_key(&cell.column));
        let is_selected = self.selected_rows().contains(&cell.row)
            && self.selected_columns().contains(&cell.column);
        let is_number = self
            .columns
            .get(cell.column)
            .is_some_and(|column| column.is_numeric)
            || matches!(self.stored_value(cell), Some(CellValue::Number(_)));
        let content = self.cell_text(cell).map(|cell| {
            let is_special = cell.style != CellStyle::Plain;
            div()
                .when(is_special, |this| this.text_color(muted))
                .when(
                    matches!(cell.style, CellStyle::Null | CellStyle::Default),
                    |this| this.italic(),
                )
                .when(is_deleted, |this| this.line_through())
                .child(cell.text)
        });
        base.font_buffer(cx)
            .text_ui_sm(cx)
            .when(is_number, |this| this.justify_end())
            .when(is_changed, |this| this.bg(modified))
            .when(is_selected, |this| this.bg(selected))
            .when(is_focused && self.cursor == cell, |this| {
                this.border_1().border_color(focus_ring_color(cx))
            })
            .children(content)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.click_cell(cell, event, window, cx)
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.right_click_cell(cell, event, window, cx)
                }),
            )
            .on_mouse_move(cx.listener(move |this, event: &MouseMoveEvent, _, cx| {
                if this.is_selecting
                    && event.pressed_button == Some(MouseButton::Left)
                    && this.cursor != cell
                {
                    this.cursor = cell;
                    cx.notify();
                }
            }))
            .into_any_element()
    }

    fn status_text(&self) -> String {
        if self.is_loading && self.rows.is_empty() {
            return "Loading…".to_string();
        }
        let count = self.rows.len();
        let rows = if count == 1 { "row" } else { "rows" };
        match self.limit() {
            Some(Limit::Rows) => format!("The first {count} {rows}, there are more"),
            Some(Limit::Bytes) => {
                format!("The first {count} {rows}, the rest is too large to load at once")
            }
            None => format!("{count} {rows}"),
        }
    }

    fn render_toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.read(cx);
        let is_busy = session.is_busy();
        let transaction = session.transaction();
        let is_editable = self.target().is_ok();
        let change_count = self.changes.len();
        let can_run_again = self.can_run_again(cx);
        let reason = match &self.editability {
            Some(Editability::ReadOnly(reason)) => Some(SharedString::from(reason.clone())),
            _ => None,
        };
        let filter_is_focused = self.filter_editor.focus_handle(cx).is_focused(window);
        let button = |id: &'static str,
                      icon: IconName,
                      label: &'static str,
                      action: Box<dyn Action>,
                      is_enabled: bool| {
            let tooltip_action = action.boxed_clone();
            let focus_handle = self.focus_handle.clone();
            ToolWindowHeader::button(id, icon)
                .aria_label(label)
                .tab_index(0isize)
                .disabled(!is_enabled)
                .tooltip(move |_, cx| Tooltip::for_action(label, &*tooltip_action, cx))
                .on_click(move |_, window, cx| focus_handle.dispatch_action(&*action, window, cx))
        };
        let metrics = Metrics::get(cx);
        h_flex()
            .flex_none()
            .w_full()
            .px(metrics.panel_toolbar_inset_x.rems())
            .py(metrics.panel_toolbar_inset_y.rems())
            .gap_1()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(button(
                "refresh-result",
                IconName::RotateCw,
                "Refresh",
                Box::new(Refresh),
                can_run_again && !is_busy,
            ))
            .when(is_busy, |this| {
                this.child(button(
                    "cancel-result",
                    IconName::Stop,
                    "Cancel Statement",
                    Box::new(CancelStatement),
                    true,
                ))
            })
            .when(is_editable, |this| {
                this.child(Divider::vertical())
                    .child(button(
                        "add-row",
                        IconName::Plus,
                        "Add Row",
                        Box::new(AddRow),
                        !self.is_loading,
                    ))
                    .child(button(
                        "delete-rows",
                        IconName::Trash,
                        "Delete Rows",
                        Box::new(DeleteRows),
                        !self.is_loading && self.row_count() > 0,
                    ))
            })
            .when(change_count > 0, |this| {
                this.child(
                    Button::new("preview-changes", "Preview")
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.preview_changes(&PreviewChanges, window, cx)
                        })),
                )
                .child(
                    Button::new("submit-changes", format!("Submit ({change_count})"))
                        .style(ButtonStyle::Filled)
                        .tab_index(0isize)
                        .disabled(self.is_loading)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.submit(&SubmitChanges, window, cx)
                        })),
                )
                .child(
                    Button::new("revert-changes", "Revert")
                        .tab_index(0isize)
                        .disabled(self.is_loading)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.revert(&RevertChanges, window, cx)
                        })),
                )
            })
            .when(transaction != TransactionState::None, |this| {
                this.child(Divider::vertical())
                    .child(
                        Label::new("Transaction open")
                            .size(LabelSize::Small)
                            .color(Color::Warning),
                    )
                    .child(
                        Button::new("commit-result", "Commit")
                            .tab_index(0isize)
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.end_transaction(true, window, cx)
                            })),
                    )
                    .child(
                        Button::new("roll-back-result", "Roll Back")
                            .tab_index(0isize)
                            .disabled(is_busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.end_transaction(false, window, cx)
                            })),
                    )
            })
            .child(Divider::vertical())
            .child(button(
                "export-result",
                IconName::Download,
                "Export…",
                Box::new(Export),
                can_run_again && !is_busy,
            ))
            .when(can_run_again, |this| {
                this.child(
                    field_shape(h_flex(), filter_is_focused, cx)
                        .key_context("DatabaseFilter")
                        .on_action(cx.listener(Self::apply_filter))
                        .on_action(cx.listener(Self::cancel_filter))
                        .flex_1()
                        .min_w(px(160.))
                        .min_h(metrics.control_height.rems())
                        .px(metrics.control_inset.rems())
                        .gap_1p5()
                        .child(Icon::new(IconName::Filter).size(IconSize::Small).color(
                            if self.view.filter.is_empty() {
                                Color::Muted
                            } else {
                                Color::Accent
                            },
                        ))
                        .child(div().flex_1().min_w_0().child(self.filter_editor.clone())),
                )
            })
            .child(
                Label::new(self.status_text())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .when(self.limit().is_some() && can_run_again, |this| {
                this.child(
                    Button::new("load-more", "Load More")
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .disabled(self.is_loading)
                        .on_click(
                            cx.listener(|this, _, window, cx| {
                                this.load_more(&LoadMore, window, cx)
                            }),
                        ),
                )
            })
            .children(reason.map(|reason| {
                h_flex()
                    .id("read-only-reason")
                    .gap_1()
                    .child(
                        Icon::new(IconName::Lock)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new("Read-only")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .tooltip(Tooltip::text(reason))
            }))
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut messages = Vec::new();
        let has_conflicts = !self.changes.conflicted_rows().is_empty();
        if let Some(error) = &self.error {
            let actions = h_flex()
                .gap_1()
                .when(has_conflicts, |this| {
                    this.child(
                        Button::new("load-rows-again", "Load the Rows Again")
                            .tab_index(0isize)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.resolve_conflicts(false, cx)),
                            ),
                    )
                    .child(
                        Button::new("keep-my-changes", "Keep My Changes")
                            .tab_index(0isize)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.resolve_conflicts(true, cx)),
                            ),
                    )
                })
                .child(
                    IconButton::new("close-error", IconName::Close)
                        .icon_size(IconSize::Small)
                        .aria_label("Close")
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.error = None;
                            cx.notify();
                        })),
                );
            messages.push(
                Banner::new()
                    .severity(Severity::Error)
                    .child(Label::new(error.clone()))
                    .action_slot(actions)
                    .into_any_element(),
            );
        }
        // Said for the row under the cursor, because each row can have a reason of its own.
        if let Some(conflict) = self
            .changes
            .edit(self.cursor.row)
            .and_then(|edit| edit.conflict.as_ref())
        {
            messages.push(
                Banner::new()
                    .severity(Severity::Warning)
                    .child(Label::new(format!(
                        "Row {}: {}{}",
                        self.cursor.row + 1,
                        conflict.kind.message(),
                        self.describe_conflict(&conflict.current)
                    )))
                    .into_any_element(),
            );
        }
        let warning = match &self.editability {
            Some(Editability::Editable(target))
                if !target.is_transactional && !self.changes.is_empty() =>
            {
                Some(SharedString::from(
                    "This table cannot take changes back. When one of them fails, those before it stay.",
                ))
            }
            _ => None,
        };
        for notice in self.notice.iter().cloned().chain(warning) {
            messages.push(
                div()
                    .px(Metrics::get(cx).header_inset.rems())
                    .py_1p5()
                    .child(
                        Label::new(notice)
                            .size(LabelSize::Small)
                            .color(Color::Warning),
                    )
                    .into_any_element(),
            );
        }
        messages
    }

    /// The columns whose values are not the ones on the screen.
    fn describe_conflict(&self, current: &Option<Vec<(usize, CellValue)>>) -> String {
        let Some(current) = current else {
            return String::new();
        };
        let names: Vec<String> = current
            .iter()
            .filter(|(column, value)| {
                let cell = Cell {
                    row: self.cursor.row,
                    column: *column,
                };
                self.stored_value(cell).is_some_and(|seen| {
                    !matches!(seen, CellValue::Truncated { .. }) && seen != value
                })
            })
            .map(|(column, value)| {
                format!(
                    "{} is now {}",
                    self.column_name(*column),
                    CellText::of_value(value).text
                )
            })
            .collect();
        if names.is_empty() {
            String::new()
        } else {
            format!(" {}.", names.join(", "))
        }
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
    pub fn text_of(&self, row: usize, column: usize) -> Option<CellText> {
        self.cell_text(Cell { row, column })
    }

    #[cfg(test)]
    pub fn set_filter(&mut self, filter: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_editor
            .update(cx, |editor, cx| editor.set_text(filter, window, cx));
        self.apply_filter(&Confirm, window, cx);
    }

    #[cfg(test)]
    pub fn sort(&mut self, column: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.sort_by(column, window, cx);
    }

    #[cfg(test)]
    pub fn more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_more(&LoadMore, window, cx);
    }
}

impl Focusable for ResultView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ResultView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row_count = self.row_count();
        let list = uniform_list(
            "database-rows",
            row_count,
            cx.processor(|this, rows: Range<usize>, window, cx| this.render_rows(rows, window, cx)),
        )
        .size_full()
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&self.scroll_handle);
        let grid = v_flex()
            .id("database-grid")
            .key_context(if self.editing.is_some() {
                "DatabaseGrid editing"
            } else {
                "DatabaseGrid not_editing"
            })
            .track_focus(&self.focus_handle)
            .flex_1()
            .min_h_0()
            .w_full()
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
            .child(self.render_header(window, cx))
            .child(
                div()
                    .id("database-grid-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .child(list)
                    .custom_scrollbars(
                        Scrollbars::new(ScrollAxes::Both)
                            .id("database-grid-scrollbars")
                            .tracked_scroll_handle(&self.scroll_handle),
                        window,
                        cx,
                    ),
            );
        v_flex()
            .id("database-result")
            .key_context("DatabaseResult")
            .size_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::refresh))
            .on_action(cx.listener(Self::load_more))
            .on_action(cx.listener(Self::focus_filter))
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::preview_changes))
            .on_action(cx.listener(Self::revert))
            .on_action(cx.listener(Self::revert_selected))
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
            .children(self.render_messages(cx))
            .child(grid)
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
