//! Other ways to look at a result: as a tree, as text, one row on its own, what the selected cells
//! add up to, and where a text stands on the page.

use super::{Cell, Move, ResultView, ViewMode};
use crate::{
    ShowValue,
    pending_changes::PendingChanges,
    result_grid::{CellStyle, CellText, row_height},
};
use feather_database::{CellValue, CsvOptions, ExportFormat, Row, render_rows};
use gpui::{
    AnyElement, ClickEvent, Context, Focusable as _, ScrollStrategy, SharedString, Window, px,
    uniform_list,
};
use menu::Cancel;
use serde_json::Value;
use std::ops::Range;
use ui::{ListItem, ListItemSpacing, Metrics, Tooltip, field_shape, prelude::*};

/// Beyond this, a text of the page, the matches of a search and the sum of a selection are not
/// worked out, because the window would stop for them.
const MOST_CELLS: usize = 200_000;
const RECORD_WIDTH: f32 = 280.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TextFormat {
    Csv,
    Tsv,
    Json,
    Inserts,
}

impl TextFormat {
    pub(super) const ALL: [Self; 4] = [Self::Csv, Self::Tsv, Self::Json, Self::Inserts];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Csv => "CSV",
            Self::Tsv => "TSV",
            Self::Json => "JSON",
            Self::Inserts => "SQL INSERTs",
        }
    }
}

/// What the text of the text view was made of, so that it is made again only after a change.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct TextState {
    generation: usize,
    rows: usize,
    changes: PendingChanges,
    format: TextFormat,
}

/// One line of the tree view.
pub(super) struct TreeLine {
    /// Which node this is, to remember that it is open.
    key: String,
    depth: usize,
    label: SharedString,
    value: Option<CellText>,
    /// `None` for a line without children.
    is_open: Option<bool>,
    cell: Option<Cell>,
}

impl ResultView {
    pub(super) fn set_mode(&mut self, mode: ViewMode, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_editing(true, window, cx);
        self.mode = mode;
        if mode == ViewMode::Tree {
            self.open_nodes.insert(self.cursor.row.to_string());
            self.tree_selected = 0;
        }
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn set_text_format(&mut self, format: TextFormat, cx: &mut Context<Self>) {
        self.text_format = format;
        cx.notify();
    }

    pub(super) fn toggle_transposed(&mut self, cx: &mut Context<Self>) {
        self.is_transposed = !self.is_transposed;
        let (line, field) = self.place_of(self.cursor);
        self.scroll_handle
            .scroll_to_item(line, ScrollStrategy::Nearest);
        self.scroll_to_field(field);
        cx.notify();
    }

    pub(super) fn toggle_record_view(&mut self, cx: &mut Context<Self>) {
        self.shows_record = !self.shows_record;
        cx.notify();
    }

    // Find on the current page

    pub(super) fn start_finding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.is_finding = true;
        window.focus(&self.find_editor.focus_handle(cx), cx);
        self.find_editor.update(cx, |editor, cx| {
            editor.select_all(&editor::actions::SelectAll, window, cx)
        });
        self.update_matches(cx);
        cx.notify();
    }

    fn close_find(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        self.is_finding = false;
        self.matches.clear();
        self.matched.clear();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Looks for the typed text, and goes to the first cell that holds it from the cursor on.
    pub(super) fn update_matches(&mut self, cx: &mut Context<Self>) {
        self.matches.clear();
        self.matched.clear();
        if !self.is_finding {
            return;
        }
        let wanted = self.find_editor.read(cx).text(cx).to_lowercase();
        if wanted.is_empty() {
            return;
        }
        let columns = self.columns.len();
        let searched = self.row_count().min(MOST_CELLS / columns.max(1));
        for row in 0..searched {
            for column in 0..columns {
                let cell = Cell { row, column };
                let is_match = self
                    .cell_text(cell)
                    .is_some_and(|text| text.text.to_lowercase().contains(&wanted));
                if is_match {
                    self.matches.push(cell);
                    self.matched.insert(cell);
                }
            }
        }
        let next = self
            .matches
            .iter()
            .find(|cell| (cell.row, cell.column) >= (self.cursor.row, self.cursor.column))
            .or_else(|| self.matches.first())
            .copied();
        if let Some(cell) = next {
            self.select(cell, false, cx);
        }
    }

    pub(super) fn find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let cursor = (self.cursor.row, self.cursor.column);
        let next = if forward {
            self.matches
                .iter()
                .find(|cell| (cell.row, cell.column) > cursor)
                .or_else(|| self.matches.first())
        } else {
            self.matches
                .iter()
                .rev()
                .find(|cell| (cell.row, cell.column) < cursor)
                .or_else(|| self.matches.last())
        };
        if let Some(cell) = next.copied() {
            self.select(cell, false, cx);
        }
    }

    pub(super) fn render_find(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.is_finding {
            return None;
        }
        let metrics = Metrics::get(cx);
        let is_focused = self.find_editor.focus_handle(cx).is_focused(window);
        let found = match self.matches.iter().position(|cell| *cell == self.cursor) {
            Some(place) => format!("{}/{}", place + 1, self.matches.len()),
            None if self.matches.len() == 1 => "1 match".to_string(),
            None => format!("{} matches", self.matches.len()),
        };
        Some(
            h_flex()
                .key_context("DatabaseFind")
                .on_action(cx.listener(Self::close_find))
                .flex_none()
                .w_full()
                .px(metrics.panel_toolbar_inset_x.rems())
                .py(metrics.panel_toolbar_inset_y.rems())
                .gap_1()
                .child(
                    field_shape(h_flex(), is_focused, cx)
                        .w(rems(20.))
                        .min_h(metrics.control_height.rems())
                        .px(metrics.control_inset.rems())
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::MagnifyingGlass)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(div().flex_1().min_w_0().child(self.find_editor.clone())),
                )
                .child(Label::new(found).size(LabelSize::Small).color(Color::Muted))
                .child(
                    IconButton::new("find-previous", IconName::ArrowUp)
                        .icon_size(IconSize::Small)
                        .aria_label("Previous Occurrence")
                        .tooltip(Tooltip::text("Previous Occurrence"))
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, _, cx| this.find_step(false, cx))),
                )
                .child(
                    IconButton::new("find-next", IconName::ArrowDown)
                        .icon_size(IconSize::Small)
                        .aria_label("Next Occurrence")
                        .tooltip(Tooltip::text("Next Occurrence"))
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, _, cx| this.find_step(true, cx))),
                )
                .child(
                    IconButton::new("close-find", IconName::Close)
                        .icon_size(IconSize::Small)
                        .aria_label("Close")
                        .tab_index(0isize)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.close_find(&Cancel, window, cx)),
                        ),
                )
                .into_any_element(),
        )
    }

    // The record view

    pub(super) fn render_record_view(
        &self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.shows_record {
            return None;
        }
        let row = self.cursor.row;
        let has_row = row < self.row_count();
        let title = if has_row {
            format!("Record View: Row {}", self.view.offset + row + 1)
        } else {
            "Record View".to_string()
        };
        let colors = cx.theme().colors();
        let border = colors.border_variant;
        let muted = colors.text_muted;
        let selected = colors.element_selected;
        let fields: Vec<AnyElement> = (0..self.columns.len())
            .filter(|_| has_row)
            .map(|column| {
                let cell = Cell { row, column };
                let text = self.cell_text(cell);
                let is_special = text
                    .as_ref()
                    .is_some_and(|text| text.style != CellStyle::Plain);
                v_flex()
                    .id(("record-field", column))
                    .flex_none()
                    .w_full()
                    .px_2()
                    .py_1()
                    .when(self.cursor.column == column, |this| this.bg(selected))
                    .child(
                        Label::new(self.column_name(column))
                            .size(LabelSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .font_buffer(cx)
                            .text_ui_sm(cx)
                            .when(is_special, |this| this.text_color(muted).italic())
                            .children(text.map(|text| text.text)),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.select(Cell { row, column }, false, cx);
                        window.focus(&this.focus_handle, cx);
                        if event.click_count() > 1 {
                            this.show_value(&ShowValue, window, cx);
                        }
                    }))
                    .into_any_element()
            })
            .collect();
        Some(
            v_flex()
                .id("record-view")
                .flex_none()
                .w(rems_from_px(RECORD_WIDTH))
                .h_full()
                .border_l_1()
                .border_color(border)
                .child(
                    div()
                        .flex_none()
                        .px_2()
                        .py_1()
                        .child(Label::new(title).size(LabelSize::Small)),
                )
                .child(
                    v_flex()
                        .id("record-fields")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .children(fields),
                )
                .into_any_element(),
        )
    }

    // What the selection adds up to

    pub(super) fn render_aggregates(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.cursor == self.anchor || self.mode == ViewMode::Text {
            return None;
        }
        let text = self.aggregates()?;
        Some(
            h_flex()
                .flex_none()
                .w_full()
                .px(Metrics::get(cx).header_inset.rems())
                .py_1()
                .border_t_1()
                .border_color(cx.theme().colors().border_variant)
                .child(Label::new(text).size(LabelSize::Small).color(Color::Muted))
                .into_any_element(),
        )
    }

    /// The number of the selected cells and, when they hold numbers, their sum and range.
    pub(super) fn aggregates(&self) -> Option<String> {
        if self.row_count() == 0 || self.columns.is_empty() {
            return None;
        }
        let rows = self.selected_rows();
        let columns = self.selected_columns();
        let count = rows.clone().count().saturating_mul(columns.clone().count());
        let mut text = format!("{count} cells");
        if count > MOST_CELLS {
            return Some(text);
        }
        let mut numbers = 0_usize;
        // Whole numbers are added exactly, as long as only they are selected.
        let mut whole: Option<i128> = Some(0);
        let mut sum = 0_f64;
        let mut range: Option<(f64, f64)> = None;
        for row in rows {
            for column in columns.clone() {
                let value = self.shown_value(Cell { row, column });
                let is_numeric = self
                    .columns
                    .get(column)
                    .is_some_and(|column| column.is_numeric)
                    || matches!(value, CellValue::Number(_));
                if !is_numeric {
                    continue;
                }
                let Some(shown) = value.display() else {
                    continue;
                };
                let Ok(number) = shown.trim().parse::<f64>() else {
                    continue;
                };
                numbers += 1;
                sum += number;
                whole =
                    whole.and_then(|whole| whole.checked_add(shown.trim().parse::<i128>().ok()?));
                range = Some(match range {
                    Some((least, most)) => (least.min(number), most.max(number)),
                    None => (number, number),
                });
            }
        }
        if let Some((least, most)) = range {
            let total = match whole {
                Some(whole) => whole.to_string(),
                None => sum.to_string(),
            };
            let average = sum / numbers as f64;
            text.push_str(&format!(
                "    Sum: {total}    Average: {average}    Min: {least}    Max: {most}"
            ));
        }
        Some(text)
    }

    // The text view

    pub(super) fn render_text(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.refresh_text(window, cx);
        div()
            .size_full()
            .p_1p5()
            .child(self.text_editor.clone())
            .into_any_element()
    }

    fn refresh_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = TextState {
            generation: self.generation,
            rows: self.rows.len(),
            changes: self.changes.clone(),
            format: self.text_format,
        };
        if self.text_state.as_ref() == Some(&state) {
            return;
        }
        self.text_state = Some(state);
        let count = self.columns.len();
        let format = match self.text_format {
            TextFormat::Csv => ExportFormat::Csv(CsvOptions::default()),
            TextFormat::Tsv => ExportFormat::Tsv { has_header: true },
            TextFormat::Json => ExportFormat::Json,
            TextFormat::Inserts => self.insert_format(cx),
        };
        let text = if self.row_count().saturating_mul(count) > MOST_CELLS {
            "This page is too large to show as text. Export the result into a file instead."
                .to_string()
        } else {
            let rows: Vec<Row> = (0..self.row_count())
                .map(|row| {
                    (0..count)
                        .map(|column| self.shown_value(Cell { row, column }))
                        .collect()
                })
                .collect();
            render_rows(&format, &self.columns, &rows).unwrap_or_else(|error| error.message)
        };
        self.text_editor.update(cx, |editor, cx| {
            editor.set_read_only(false);
            editor.set_text(text, window, cx);
            editor.set_read_only(true);
        });
    }

    // The tree view

    /// The lines of the tree as it is open now.
    pub(super) fn build_tree(&self) -> Vec<TreeLine> {
        let mut lines = Vec::new();
        for row in 0..self.row_count() {
            let key = row.to_string();
            let is_open = self.open_nodes.contains(&key);
            lines.push(TreeLine {
                key: key.clone(),
                depth: 0,
                label: (self.view.offset + row + 1).to_string().into(),
                value: None,
                is_open: Some(is_open),
                cell: Some(Cell { row, column: 0 }),
            });
            if !is_open {
                continue;
            }
            for column in 0..self.columns.len() {
                let cell = Cell { row, column };
                let value = self.shown_value(cell);
                let is_json_column = self
                    .columns
                    .get(column)
                    .is_some_and(|column| column.is_json);
                let parsed = match &value {
                    CellValue::Text(text)
                        if is_json_column || text.trim_start().starts_with(['{', '[']) =>
                    {
                        serde_json::from_str::<Value>(text)
                            .ok()
                            .filter(|value| value.is_object() || value.is_array())
                    }
                    _ => None,
                };
                let key = format!("{key}/{column}");
                let label = self.column_name(column);
                match parsed {
                    Some(parsed) => self.add_json(label, &parsed, key, 1, Some(cell), &mut lines),
                    None => lines.push(TreeLine {
                        key,
                        depth: 1,
                        label,
                        value: self.cell_text(cell),
                        is_open: None,
                        cell: Some(cell),
                    }),
                }
            }
        }
        lines
    }

    fn add_json(
        &self,
        label: SharedString,
        value: &Value,
        key: String,
        depth: usize,
        cell: Option<Cell>,
        lines: &mut Vec<TreeLine>,
    ) {
        let children: Vec<(String, &Value)> = match value {
            Value::Object(fields) => fields
                .iter()
                .map(|(name, value)| (name.clone(), value))
                .collect(),
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(index, value)| (index.to_string(), value))
                .collect(),
            value => {
                let value = match value {
                    Value::String(text) => CellValue::text(text.as_str()),
                    Value::Null => CellValue::Null,
                    other => CellValue::text(other.to_string()),
                };
                lines.push(TreeLine {
                    key,
                    depth,
                    label,
                    value: Some(CellText::of_value(&value)),
                    is_open: None,
                    cell,
                });
                return;
            }
        };
        let is_open = self.open_nodes.contains(&key);
        let summary = if value.is_array() {
            format!("[{}]", crate::count_of("item", children.len() as u64))
        } else {
            format!("{{{} keys}}", children.len())
        };
        lines.push(TreeLine {
            key: key.clone(),
            depth,
            label,
            value: Some(CellText::of_value(&CellValue::text(summary))),
            is_open: Some(is_open),
            cell,
        });
        if !is_open {
            return;
        }
        for (name, child) in children {
            self.add_json(
                name.clone().into(),
                child,
                format!("{key}/{name}"),
                depth + 1,
                cell,
                lines,
            );
        }
    }

    fn toggle_node(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(line) = self.tree_lines.get(index) else {
            return;
        };
        if line.is_open.is_none() {
            return;
        }
        if !self.open_nodes.remove(&line.key) {
            self.open_nodes.insert(line.key.clone());
        }
        self.tree_lines = self.build_tree();
        cx.notify();
    }

    pub(super) fn toggle_selected_node(&mut self, cx: &mut Context<Self>) {
        self.toggle_node(self.tree_selected, cx);
    }

    fn select_node(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(line) = self.tree_lines.get(index) else {
            return;
        };
        self.tree_selected = index;
        if let Some(cell) = line.cell {
            self.cursor = cell;
            self.anchor = cell;
        }
        self.tree_scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn move_in_tree(&mut self, step: Move, cx: &mut Context<Self>) {
        let last = self.tree_lines.len().saturating_sub(1);
        let selected = self.tree_selected.min(last);
        let is_open = self.tree_lines.get(selected).and_then(|line| line.is_open);
        match step {
            Move::Up(lines) => self.select_node(selected.saturating_sub(lines), cx),
            Move::Down(lines) => self.select_node(selected.saturating_add(lines).min(last), cx),
            Move::Right if is_open == Some(false) => self.toggle_node(selected, cx),
            Move::Right => self.select_node((selected + 1).min(last), cx),
            Move::Left if is_open == Some(true) => self.toggle_node(selected, cx),
            Move::Left => {
                let depth = self.tree_lines.get(selected).map_or(0, |line| line.depth);
                let parent = self
                    .tree_lines
                    .iter()
                    .take(selected)
                    .rposition(|line| line.depth < depth);
                if let Some(parent) = parent {
                    self.select_node(parent, cx);
                }
            }
            Move::RowStart | Move::GridStart => self.select_node(0, cx),
            Move::RowEnd | Move::GridEnd => self.select_node(last, cx),
        }
    }

    fn render_tree_lines(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let height = row_height(window, cx);
        range
            .filter_map(|index| {
                let line = self.tree_lines.get(index)?;
                let is_special = line
                    .value
                    .as_ref()
                    .is_some_and(|value| value.style != CellStyle::Plain);
                Some(
                    ListItem::new(("database-tree-line", index))
                        .aria_label(line.label.clone())
                        .spacing(ListItemSpacing::Dense)
                        .height(height)
                        .indent_level(line.depth)
                        .indent_step_size(px(16.))
                        .toggle_state(index == self.tree_selected)
                        .toggle(line.is_open)
                        .always_show_disclosure_icon(true)
                        .on_toggle(cx.listener(move |this, _, _, cx| this.toggle_node(index, cx)))
                        .child(
                            h_flex()
                                .gap_2()
                                .min_w_0()
                                .child(Label::new(line.label.clone()).single_line())
                                .children(line.value.as_ref().map(|value| {
                                    Label::new(value.text.clone())
                                        .single_line()
                                        .truncate()
                                        .color(if is_special {
                                            Color::Muted
                                        } else {
                                            Color::Default
                                        })
                                })),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            window.focus(&this.focus_handle, cx);
                            this.select_node(index, cx);
                        }))
                        .into_any_element(),
                )
            })
            .collect()
    }

    pub(super) fn render_tree(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.tree_lines = self.build_tree();
        uniform_list(
            "database-tree-lines",
            self.tree_lines.len(),
            cx.processor(|this, range: Range<usize>, window, cx| {
                this.render_tree_lines(range, window, cx)
            }),
        )
        .size_full()
        .track_scroll(&self.tree_scroll_handle)
        .into_any_element()
    }
}
