//! The menu of a cell and what its entries do: paste, clone, filter by a value, follow a foreign
//! key, and move a value from or into a file.

use super::{Cell, OpenMenu, ResultOrigin, ResultView};
use crate::{
    AddRow, CloneRow, CopyAsCsv, CopyAsInserts, CopyAsJson, CopyCells, DeleteRows, EditCell,
    Export, LoadFile, OpenContextMenu, PasteCells, RevertSelectedRows, SaveValue, SetDefault,
    SetNull, ShowValue, ToggleRecordView,
    data_editor::{self, TableRequest},
    describe_error,
    result_grid::CellText,
    store::SourceId,
    update_in,
};
use feather_database::{
    CellValue, Comparison, Editability, Engine, ForeignKey, NewValue, condition, foreign_keys,
    parse_delimited, related_condition,
};
use gpui::{
    Action, ClipboardEntry, ClipboardItem, Context, DismissEvent, Entity, Focusable as _,
    PathPromptOptions, Pixels, Point, SharedString, Window,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use ui::{ContextMenu, prelude::*};
use util::ResultExt as _;

/// More cells than this are not pasted at once.
const MOST_PASTED_CELLS: usize = 100_000;
/// A larger file does not go into a cell.
const LARGEST_FILE: u64 = 16 * 1024 * 1024;
/// A larger text goes to the clipboard without the exact values beside it.
const LARGEST_EXACT_COPY: usize = 1024 * 1024;
const SHOWN_CONDITION: usize = 60;
const SHOWN_VALUES: usize = 30;

/// What a copy of cells says besides its text, so that a paste in Feather gives the same values.
#[derive(Serialize, Deserialize)]
struct CopiedCells {
    feather_cells: Vec<Vec<CopiedValue>>,
}

#[derive(Serialize, Deserialize)]
enum CopiedValue {
    Null,
    Text(String),
    Binary(Vec<u8>),
}

pub(super) fn clipboard_item(text: String, values: Vec<Vec<CellValue>>) -> ClipboardItem {
    let cells: Option<Vec<Vec<CopiedValue>>> = values
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|value| match value {
                    CellValue::Null => Some(CopiedValue::Null),
                    CellValue::Text(text) | CellValue::Number(text) => {
                        Some(CopiedValue::Text(text.to_string()))
                    }
                    CellValue::Binary(bytes) => Some(CopiedValue::Binary(bytes.to_vec())),
                    CellValue::Truncated { .. } => None,
                })
                .collect()
        })
        .collect();
    match cells {
        Some(feather_cells) if text.len() <= LARGEST_EXACT_COPY => {
            ClipboardItem::new_string_with_json_metadata(text, CopiedCells { feather_cells })
        }
        _ => ClipboardItem::new_string(text),
    }
}

/// The rows of values that the clipboard holds: those of a copy in Feather as they were, and
/// else the text split at tabs and line ends, as spreadsheets write it.
fn pasted_values(item: &ClipboardItem) -> Option<Vec<Vec<NewValue>>> {
    let exact = match item.entries().first() {
        Some(ClipboardEntry::String(string)) => string.metadata_json::<CopiedCells>(),
        _ => None,
    };
    if let Some(copied) = exact {
        return Some(
            copied
                .feather_cells
                .into_iter()
                .map(|row| {
                    row.into_iter()
                        .map(|value| match value {
                            CopiedValue::Null => NewValue::Null,
                            CopiedValue::Text(text) => NewValue::Text(text),
                            CopiedValue::Binary(bytes) => NewValue::Binary(bytes),
                        })
                        .collect()
                })
                .collect(),
        );
    }
    let text = item.text()?;
    let single = text.trim_end_matches(['\r', '\n']);
    if !single.contains(['\t', '\n']) {
        return Some(vec![vec![NewValue::Text(single.to_string())]]);
    }
    Some(
        parse_delimited(&text, '\t')
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|field| NewValue::Text(field.text))
                    .collect()
            })
            .collect(),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Direction {
    Referenced,
    Referencing,
}

/// The rows of another table that a foreign key leads to.
struct Related {
    label: SharedString,
    schema: String,
    table: String,
    filter: String,
}

/// What a row holds, by the names of the columns.
type RowValues = Vec<(String, CellValue, bool)>;

fn read_limited(path: &Path) -> Result<Vec<u8>, String> {
    let length = std::fs::metadata(path)
        .map_err(|error| format!("The file cannot be read: {error}"))?
        .len();
    if length > LARGEST_FILE {
        return Err(
            "The file is larger than 16 MB, which Feather does not put into a cell.".into(),
        );
    }
    std::fs::read(path).map_err(|error| format!("The file cannot be read: {error}"))
}

fn shortened(text: &str) -> String {
    let mut line: String = text
        .chars()
        .take(SHOWN_CONDITION)
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    if text.chars().nth(SHOWN_CONDITION).is_some() {
        line.push('…');
    }
    line
}

impl ResultView {
    fn show_menu(
        &mut self,
        menu: Entity<ContextMenu>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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

    /// The conditions on the value under the cursor, as the WHERE field would hold them.
    fn filter_choices(&self, cx: &App) -> Vec<String> {
        let Some(column) = self.columns.get(self.cursor.column) else {
            return Vec::new();
        };
        if self.row_count() == 0 || !self.can_run_again(cx) {
            return Vec::new();
        }
        let engine = self.engine(cx);
        let value = self.shown_value(self.cursor);
        Comparison::ALL
            .into_iter()
            .filter_map(|comparison| {
                condition(engine, &column.name, comparison, &value, column.is_numeric)
            })
            .fold(Vec::new(), |mut conditions, condition| {
                // NULL makes some comparisons say the same.
                if !conditions.contains(&condition) {
                    conditions.push(condition);
                }
                conditions
            })
    }

    /// Adds a condition to the WHERE field.
    pub fn filter_by(&mut self, condition: String, window: &mut Window, cx: &mut Context<Self>) {
        // The field has one line, and would change a value with a line break.
        if condition.contains(['\n', '\r']) {
            self.show_notice(
                "This value has several lines. Use the filter in the header of the column.",
                cx,
            );
            return;
        }
        let filter = if self.view.filter.is_empty() {
            condition
        } else {
            format!("({}) AND {condition}", self.view.filter)
        };
        self.set_where(filter, window, cx);
    }

    pub(super) fn open_menu_at(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus_handle = self.focus_handle.clone();
        let is_editable = self.target().is_ok();
        let has_table = self.table_of().is_some();
        let has_cut_values = self.can_run_again(cx)
            && self.rows.iter().any(|row| {
                matches!(
                    row.get(self.cursor.column),
                    Some(CellValue::Truncated { .. })
                )
            });
        let has_conflicts = !self.changes.conflicted_rows().is_empty();
        let filters = self.filter_choices(cx);
        let column_name = self.column_name(self.cursor.column);
        let view = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.context(focus_handle);
            if is_editable {
                menu = menu.action("Edit", EditCell.boxed_clone());
            }
            menu = menu.action("Edit Maximized", ShowValue.boxed_clone());
            if is_editable {
                let view = view.clone();
                menu = menu
                    .action("Set NULL", SetNull.boxed_clone())
                    .action("Set DEFAULT", SetDefault.boxed_clone())
                    .entry("Set Empty Text", None, move |_, cx| {
                        view.update(cx, |this, cx| {
                            this.set_selected(NewValue::Text(String::new()), cx)
                        })
                        .log_err();
                    });
            }
            menu = menu
                .separator()
                .action("Copy", CopyCells.boxed_clone())
                .action("Copy as CSV", CopyAsCsv.boxed_clone())
                .action("Copy as JSON", CopyAsJson.boxed_clone())
                .action("Copy as INSERT", CopyAsInserts.boxed_clone())
                .entry("Copy Column Name", None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(column_name.to_string()))
                });
            if is_editable {
                menu = menu
                    .action("Paste", PasteCells.boxed_clone())
                    .separator()
                    .action("Clone Row", CloneRow.boxed_clone())
                    .action("Add Row", AddRow.boxed_clone())
                    .action("Delete Row", DeleteRows.boxed_clone())
                    .action("Revert Selected", RevertSelectedRows.boxed_clone());
            }
            if !filters.is_empty() || has_table {
                menu = menu.separator();
            }
            if !filters.is_empty() {
                let view = view.clone();
                menu = menu.submenu("Filter By", move |mut menu, _, _| {
                    for condition in &filters {
                        let view = view.clone();
                        let condition = condition.clone();
                        menu = menu.entry(shortened(&condition), None, move |window, cx| {
                            view.update(cx, |this, cx| {
                                this.filter_by(condition.clone(), window, cx)
                            })
                            .log_err();
                        });
                    }
                    menu
                });
            }
            if has_table {
                let view = view.clone();
                menu = menu.submenu("Go To", move |mut menu, _, _| {
                    for (label, direction) in [
                        ("Referenced Rows", Direction::Referenced),
                        ("Referencing Rows", Direction::Referencing),
                    ] {
                        let view = view.clone();
                        menu = menu.entry(label, None, move |window, cx| {
                            view.update(cx, |this, cx| {
                                this.go_to_related(Some(direction), window, cx)
                            })
                            .log_err();
                        });
                    }
                    menu
                });
            }
            menu = menu.separator();
            if is_editable {
                menu = menu.action("Load File…", LoadFile.boxed_clone());
            }
            menu = menu.action("Save LOB…", SaveValue.boxed_clone());
            if has_cut_values {
                let view = view.clone();
                menu = menu.entry("Load Whole Values", None, move |window, cx| {
                    view.update(cx, |this, cx| this.load_whole_values(window, cx))
                        .log_err();
                });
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
            menu.separator()
                .action("Record View", ToggleRecordView.boxed_clone())
                .action("Export…", Export.boxed_clone())
        });
        self.show_menu(menu, position, window, cx);
    }

    pub(super) fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = self.cursor_position(window, cx);
        self.open_menu_at(position, window, cx);
    }

    /// The filter of a column: the values of this page, to choose which of them stay.
    pub(super) fn open_filter_menu(
        &mut self,
        column: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen: Vec<CellValue> = self
            .view
            .column_filters
            .iter()
            .find(|(other, _)| *other == column)
            .map(|(_, values)| values.clone())
            .unwrap_or_default();
        let mut values = chosen.clone();
        for row in &self.rows {
            if values.len() >= SHOWN_VALUES {
                break;
            }
            if let Some(value) = row.get(column)
                && !matches!(value, CellValue::Truncated { .. })
                && !values.contains(value)
            {
                values.push(value.clone());
            }
        }
        let view = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.header("Values of This Page");
            for value in values {
                let label = shortened(&CellText::of_value(&value).text);
                let view = view.clone();
                menu = menu.toggleable_entry(
                    label,
                    chosen.contains(&value),
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        view.update(cx, |this, cx| {
                            this.toggle_column_value(column, value.clone(), window, cx)
                        })
                        .log_err();
                    },
                );
            }
            menu.separator()
                .entry("Clear Filter", None, move |window, cx| {
                    view.update(cx, |this, cx| this.clear_column_filter(column, window, cx))
                        .log_err();
                })
        });
        self.show_menu(menu, position, window, cx);
    }

    pub(super) fn paste(&mut self, _: &PasteCells, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
        let target = match self.target() {
            Ok(target) => target,
            Err(reason) => return self.show_notice(reason, cx),
        };
        if self.is_loading || self.columns.is_empty() {
            return;
        }
        let Some(values) = cx
            .read_from_clipboard()
            .and_then(|item| pasted_values(&item))
        else {
            return;
        };
        let rows = self.selected_rows();
        let columns = self.selected_columns();
        // One value goes into every selected cell, several start at the first of them.
        let single = match values.as_slice() {
            [row] => match row.as_slice() {
                [value] => Some(value.clone()),
                _ => None,
            },
            _ => None,
        };
        let count = match &single {
            Some(_) => rows.clone().count().saturating_mul(columns.clone().count()),
            None => values.iter().map(Vec::len).sum(),
        };
        if count > MOST_PASTED_CELLS {
            self.show_notice(
                "This is too much to paste at once. Import it as a file.",
                cx,
            );
            return;
        }
        let mut cells: Vec<(Cell, NewValue)> = Vec::with_capacity(count);
        match single {
            Some(value) => {
                for row in rows.clone() {
                    for column in columns.clone() {
                        cells.push((Cell { row, column }, value.clone()));
                    }
                }
            }
            None => {
                for (line, row) in values.into_iter().enumerate() {
                    for (field, value) in row.into_iter().enumerate() {
                        let cell = Cell {
                            row: rows.start() + line,
                            column: columns.start() + field,
                        };
                        cells.push((cell, value));
                    }
                }
            }
        }
        // Either all of it goes in or nothing, so everything is checked first.
        let row_count = self.row_count();
        for (cell, _) in &cells {
            if cell.column >= self.columns.len() {
                self.show_notice(
                    "The clipboard has more columns than there are from the selected cell on.",
                    cx,
                );
                return;
            }
            let checked = if cell.row < row_count {
                self.check_editable(*cell)
            } else if target
                .columns
                .iter()
                .any(|column| column.result_index == cell.column && !column.is_generated)
            {
                Ok(())
            } else {
                Err(format!(
                    "The column {} cannot be written.",
                    self.column_name(cell.column)
                )
                .into())
            };
            if let Err(reason) = checked {
                self.show_notice(reason, cx);
                return;
            }
        }
        let added = cells
            .iter()
            .map(|(cell, _)| (cell.row + 1).saturating_sub(row_count))
            .max()
            .unwrap_or(0);
        let last = cells.last().map(|(cell, _)| *cell);
        self.notice = None;
        self.edit_changes(|this| {
            for _ in 0..added {
                this.changes.add_row();
            }
            for (cell, value) in cells {
                this.set_value(cell, value, cx);
            }
        });
        if let Some(last) = last {
            let first = Cell {
                row: *rows.start(),
                column: *columns.start(),
            };
            self.anchor = first;
            self.select(last, true, cx);
        }
        cx.notify();
    }

    /// Adds a copy of each selected row. What the database fills in by itself is left to it.
    pub(super) fn clone_rows(&mut self, _: &CloneRow, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
        let target = match self.target() {
            Ok(target) => target,
            Err(reason) => return self.show_notice(reason, cx),
        };
        if self.is_loading || self.row_count() == 0 {
            return;
        }
        let mut copies: Vec<Vec<(usize, NewValue)>> = Vec::new();
        for row in self.selected_rows() {
            let is_inserted = self.inserted_index(row).is_some();
            let mut values = Vec::new();
            for column in &target.columns {
                if column.is_generated
                    || column.is_auto_increment
                    || column.is_key && column.default.is_some()
                {
                    continue;
                }
                let cell = Cell {
                    row,
                    column: column.result_index,
                };
                // A row that is not in the table yet has nothing else to copy.
                let inserted = self.new_value(cell).filter(|_| is_inserted).cloned();
                let value = match inserted {
                    Some(value) => value,
                    None => match self.shown_value(cell) {
                        CellValue::Null => NewValue::Null,
                        CellValue::Text(text) | CellValue::Number(text) => {
                            NewValue::Text(text.to_string())
                        }
                        CellValue::Binary(bytes) => NewValue::Binary(bytes.to_vec()),
                        CellValue::Truncated { .. } => {
                            self.show_notice(
                                "A value of this row was not loaded as a whole. Use \"Load Whole Values\" first.",
                                cx,
                            );
                            return;
                        }
                    },
                };
                if value != NewValue::Default {
                    values.push((column.result_index, value));
                }
            }
            copies.push(values);
        }
        let first = self.row_count();
        self.edit_changes(|this| {
            for values in copies {
                this.changes.add_row();
                let index = this.changes.inserted_count().saturating_sub(1);
                for (column, value) in values {
                    this.changes.set_inserted(index, column, value);
                }
            }
        });
        let column = self.cursor.column;
        self.select(Cell { row: first, column }, false, cx);
    }

    /// Follows the foreign keys of the row under the cursor.
    pub(super) fn go_to_related(
        &mut self,
        direction: Option<Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cursor.row >= self.rows.len() {
            return;
        }
        let Some((schema, table)) = self.table_of() else {
            return self.show_notice("These rows do not come from one table.", cx);
        };
        let source = self.session.read(cx).source.clone();
        let schema = schema.unwrap_or_else(|| {
            self.store
                .read(cx)
                .source(&source)
                .and_then(|source| source.cache.snapshot().default_schema.clone())
                .unwrap_or_else(|| "main".to_string())
        });
        let row = self.cursor.row;
        let target = match &self.editability {
            Some(Editability::Editable(target)) => Some(target.clone()),
            _ => None,
        };
        // The values as the table holds them, under the names that the table gives the columns.
        let values: RowValues = self
            .columns
            .iter()
            .enumerate()
            .filter_map(|(index, column)| {
                let name = target
                    .as_ref()
                    .and_then(|target| {
                        target
                            .columns
                            .iter()
                            .find(|column| column.result_index == index)
                    })
                    .map_or_else(|| column.name.to_string(), |column| column.name.clone());
                let value = self.stored_value(Cell { row, column: index })?.clone();
                Some((name, value, column.is_numeric))
            })
            .collect();
        let keys = self.store.update(cx, |store, cx| {
            let (schema, table) = (schema.clone(), table.clone());
            store.with_schema_connection(&source, window, cx, async move |connection, _| {
                foreign_keys(&connection, &schema, &table).await
            })
        });
        let position = self.cursor_position(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let keys = keys.await;
            update_in(&this, cx, |this, window, cx| match keys {
                Ok(keys) => this.offer_related(
                    &keys, &schema, &table, &values, direction, position, window, cx,
                ),
                Err(error) => {
                    this.error = Some(describe_error(&error).into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    #[allow(clippy::too_many_arguments)]
    fn offer_related(
        &mut self,
        keys: &[ForeignKey],
        schema: &str,
        table: &str,
        values: &RowValues,
        direction: Option<Direction>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let engine = self.engine(cx);
        let is_same = |one: &str, other: &str| {
            if engine == Engine::Sqlite {
                one.eq_ignore_ascii_case(other)
            } else {
                one == other
            }
        };
        let mut related = Vec::new();
        let mut missing = None;
        for key in keys {
            for (way, own, own_columns, other, other_columns) in [
                (
                    Direction::Referenced,
                    (&key.schema, &key.table),
                    &key.columns,
                    (&key.referenced_schema, &key.referenced_table),
                    &key.referenced_columns,
                ),
                (
                    Direction::Referencing,
                    (&key.referenced_schema, &key.referenced_table),
                    &key.referenced_columns,
                    (&key.schema, &key.table),
                    &key.columns,
                ),
            ] {
                if direction.is_some_and(|direction| direction != way)
                    || !is_same(own.0, schema)
                    || !is_same(own.1, table)
                {
                    continue;
                }
                let own_values = own_columns
                    .iter()
                    .map(|wanted| {
                        values
                            .iter()
                            .find(|(name, ..)| name.eq_ignore_ascii_case(wanted))
                            .map(|(_, value, is_numeric)| (value.clone(), *is_numeric))
                    })
                    .collect::<Option<Vec<_>>>();
                let Some(own_values) = own_values else {
                    missing = Some(own_columns.join(", "));
                    continue;
                };
                // NULL points nowhere.
                let Some(filter) = related_condition(engine, other_columns, &own_values) else {
                    continue;
                };
                related.push(Related {
                    label: format!("{} ({})", other.1, other_columns.join(", ")).into(),
                    schema: other.0.clone(),
                    table: other.1.clone(),
                    filter,
                });
            }
        }
        let source = self.session.read(cx).source.clone();
        if related.len() == 1
            && let Some(only) = related.pop()
        {
            self.open_related(source, only, window, cx);
            return;
        }
        if related.is_empty() {
            let notice = match missing {
                Some(columns) => format!("To follow the key, the result must show: {columns}."),
                None => "No foreign key leads from this row to other rows.".to_string(),
            };
            return self.show_notice(notice, cx);
        }
        let view = cx.weak_entity();
        let menu = ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.header("Related Rows");
            for choice in related {
                let view = view.clone();
                let source = source.clone();
                let label = choice.label.clone();
                menu = menu.entry(label, None, move |window, cx| {
                    let choice = Related {
                        label: choice.label.clone(),
                        schema: choice.schema.clone(),
                        table: choice.table.clone(),
                        filter: choice.filter.clone(),
                    };
                    view.update(cx, |this, cx| {
                        this.open_related(source.clone(), choice, window, cx)
                    })
                    .log_err();
                });
            }
            menu
        });
        self.show_menu(menu, position, window, cx);
    }

    fn open_related(
        &self,
        source: SourceId,
        related: Related,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let store = self.store.clone();
        let has_row_ids = self.engine(cx) == Engine::Sqlite;
        // The tab of the other table can be this one, which is being updated right now.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    data_editor::open_table(
                        workspace,
                        &store,
                        TableRequest {
                            source,
                            schema: related.schema,
                            name: related.table,
                            has_row_ids,
                            filter: Some(related.filter),
                        },
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }

    /// Puts the content of a file into the cell under the cursor.
    pub(super) fn load_file(&mut self, _: &LoadFile, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
        let cell = self.cursor;
        if self.row_count() == 0 {
            return;
        }
        if let Err(reason) = self.check_editable(cell) {
            return self.show_notice(reason, cx);
        }
        let is_binary = self.target().is_ok_and(|target| {
            target
                .columns
                .iter()
                .any(|column| column.result_index == cell.column && column.is_binary())
        });
        let takes_any = self.engine(cx) == Engine::Sqlite;
        let generation = self.generation;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let path: PathBuf = match paths.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => path,
                    None => return,
                },
                Ok(Err(error)) => {
                    update_in(&this, cx, |this, _, cx| {
                        this.show_notice(format!("The file dialog did not open: {error:#}"), cx)
                    });
                    return;
                }
                Ok(Ok(None)) | Err(_) => return,
            };
            let content = cx
                .background_spawn(async move { read_limited(&path) })
                .await;
            update_in(&this, cx, |this, _, cx| {
                // The rows are not those any more that the file was chosen for.
                if this.generation != generation {
                    return;
                }
                let value = content.and_then(|bytes| {
                    if is_binary {
                        return Ok(NewValue::Binary(bytes));
                    }
                    match String::from_utf8(bytes) {
                        Ok(text) => Ok(NewValue::Text(text)),
                        Err(error) if takes_any => Ok(NewValue::Binary(error.into_bytes())),
                        Err(_) => Err("The file is no text, and the column takes no bytes.".into()),
                    }
                });
                match value {
                    Ok(value) => this.edit_changes(|this| this.set_value(cell, value, cx)),
                    Err(message) => this.show_notice(message, cx),
                }
            });
        })
        .detach();
    }

    /// Writes the value of the cell under the cursor into a file.
    pub(super) fn save_value(
        &mut self,
        _: &SaveValue,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.row_count() == 0 {
            return;
        }
        let bytes = match self.shown_value(self.cursor) {
            CellValue::Null => return self.show_notice("The value is NULL.", cx),
            CellValue::Truncated { .. } => {
                return self.show_notice(
                    "This value was not loaded as a whole. Use \"Load Whole Values\" first.",
                    cx,
                );
            }
            CellValue::Text(text) | CellValue::Number(text) => text.as_bytes().to_vec(),
            CellValue::Binary(bytes) => bytes.to_vec(),
        };
        let store = self.store.read(cx);
        let directory = store
            .first_folder()
            .and_then(|folder| store.folder_path(folder))
            .map(|path| path.to_path_buf())
            .unwrap_or_else(|| util::paths::home_dir().clone());
        let name: String = match &self.origin {
            ResultOrigin::Table { name, .. } => name.as_str(),
            ResultOrigin::Statement { .. } => "value",
        }
        .chars()
        .filter(|character| character.is_alphanumeric() || *character == '_')
        .collect();
        let name = format!("{name}_{}.bin", self.column_name(self.cursor.column))
            .replace(['<', '>', ':', '"', '/', '\\', '|', '?', '*'], "_");
        let path = cx.prompt_for_new_path(&directory, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            let written = cx
                .background_spawn(async move { std::fs::write(path, bytes) })
                .await;
            if let Err(error) = written {
                update_in(&this, cx, |this, _, cx| {
                    this.show_notice(format!("The file was not written: {error}"), cx)
                });
            }
        })
        .detach();
    }
}
