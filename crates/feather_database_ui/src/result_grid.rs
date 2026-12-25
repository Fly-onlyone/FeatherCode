//! Where the columns of a wide result are, and the texts of its cells.

use feather_database::{CellValue, NewValue, ResultColumn, Row};
use gpui::{App, Pixels, SharedString, Window, px};
use std::{cell::RefCell, collections::HashMap, ops::Range};
use ui::Metrics;

/// The height of a row of the grid, that of a row of a JetBrains IDE. It grows with the font size.
pub fn row_height(window: &Window, cx: &App) -> Pixels {
    Metrics::get(cx)
        .row_height
        .rems()
        .to_pixels(window.rem_size())
}
const MINIMUM_WIDTH: Pixels = px(40.);
const MAXIMUM_FIRST_WIDTH: f32 = 360.;
const CHARACTER_WIDTH: f32 = 7.6;
const CELL_PADDING: f32 = 20.;
/// The rows that decide how wide the columns are at first.
const MEASURED_ROWS: usize = 50;
/// More than any screen shows of one cell.
const SHOWN_CHARACTERS: usize = 300;
const CACHED_CELLS: usize = 20_000;

/// The columns side by side. Only those on the screen are laid out, so a result with hundreds of
/// columns costs no more than one that fits.
#[derive(Clone, Debug)]
pub struct ColumnLayout {
    /// The left edges, and the right edge of the last column, without the zoom of the window.
    edges: Vec<Pixels>,
    /// The zoom of the window, by which every length that goes in or out is multiplied.
    zoom: f32,
}

impl Default for ColumnLayout {
    fn default() -> Self {
        Self {
            edges: Vec::new(),
            zoom: 1.,
        }
    }
}

impl ColumnLayout {
    pub fn new(columns: &[ResultColumn], rows: &[Row]) -> Self {
        let widths = columns.iter().enumerate().map(|(index, column)| {
            let longest = rows
                .iter()
                .take(MEASURED_ROWS)
                .filter_map(|row| Some(value_length(row.get(index)?)))
                .max()
                .unwrap_or(0);
            // Room for the arrow of the sorting and the button of the filter.
            let length = longest.max(column.name.chars().take(SHOWN_CHARACTERS).count() + 5);
            px((length as f32 * CHARACTER_WIDTH + CELL_PADDING).min(MAXIMUM_FIRST_WIDTH))
        });
        Self::of_widths(widths)
    }

    pub fn of_widths(widths: impl Iterator<Item = Pixels>) -> Self {
        let mut edge = px(0.);
        let mut edges = vec![edge];
        for width in widths {
            edge += width.max(MINIMUM_WIDTH);
            edges.push(edge);
        }
        Self { edges, zoom: 1. }
    }

    pub fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom;
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn total_width(&self) -> Pixels {
        self.edges.last().copied().unwrap_or(px(0.)) * self.zoom
    }

    pub fn len(&self) -> usize {
        self.edges.len().saturating_sub(1)
    }

    pub fn left(&self, column: usize) -> Pixels {
        self.edges
            .get(column)
            .map_or_else(|| self.total_width(), |edge| *edge * self.zoom)
    }

    pub fn width(&self, column: usize) -> Pixels {
        self.left(column + 1) - self.left(column)
    }

    /// The columns that are at least partly between `left` and `left + width`.
    pub fn visible(&self, left: Pixels, width: Pixels) -> Range<usize> {
        let (left, width) = (left / self.zoom, width / self.zoom);
        let first = self
            .edges
            .partition_point(|edge| *edge <= left)
            .saturating_sub(1);
        let end = self
            .edges
            .partition_point(|edge| *edge < left + width)
            .min(self.len());
        first.min(end)..end
    }

    pub fn resize(&mut self, column: usize, width: Pixels) {
        if column >= self.len() {
            return;
        }
        let change = (width / self.zoom).max(MINIMUM_WIDTH) - self.width(column) / self.zoom;
        for edge in self.edges.iter_mut().skip(column + 1) {
            *edge += change;
        }
    }
}

fn value_length(value: &CellValue) -> usize {
    match value {
        CellValue::Null => 4,
        CellValue::Text(text) | CellValue::Number(text) => {
            text.chars().take(SHOWN_CHARACTERS).count()
        }
        CellValue::Binary(bytes) => bytes.len().saturating_mul(2).saturating_add(2),
        CellValue::Truncated { .. } => SHOWN_CHARACTERS,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellStyle {
    Plain,
    Null,
    Default,
    Binary,
    Truncated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellText {
    pub text: SharedString,
    pub style: CellStyle,
}

impl CellText {
    pub fn of_value(value: &CellValue) -> Self {
        let (text, style) = match value {
            CellValue::Null => ("NULL".into(), CellStyle::Null),
            CellValue::Text(text) | CellValue::Number(text) => (shown(text), CellStyle::Plain),
            CellValue::Binary(bytes) => {
                let start = bytes.get(..SHOWN_CHARACTERS).unwrap_or(bytes);
                let start = CellValue::Binary(start.into());
                (
                    shown(&start.display().unwrap_or_default()),
                    CellStyle::Binary,
                )
            }
            CellValue::Truncated { preview, .. } => (shown(preview), CellStyle::Truncated),
        };
        Self { text, style }
    }

    pub fn of_new_value(value: &NewValue) -> Self {
        match value {
            NewValue::Null => Self {
                text: "NULL".into(),
                style: CellStyle::Null,
            },
            NewValue::Default => Self {
                text: "DEFAULT".into(),
                style: CellStyle::Default,
            },
            NewValue::Text(text) => Self {
                text: shown(text),
                style: CellStyle::Plain,
            },
            NewValue::Binary(bytes) => Self::of_value(&CellValue::Binary(bytes.as_slice().into())),
        }
    }
}

/// One line, with marks where the line breaks are, and not longer than anybody can see.
fn shown(text: &str) -> SharedString {
    let mut line = String::new();
    let characters = text.chars().filter(|character| *character != '\r');
    for (index, character) in characters.enumerate() {
        if index == SHOWN_CHARACTERS {
            line.push('…');
            break;
        }
        match character {
            '\n' => line.push('⏎'),
            character if character.is_control() => line.push(' '),
            character => line.push(character),
        }
    }
    line.into()
}

/// The texts of the cells that were on the screen, so that a frame formats nothing again.
#[derive(Default)]
pub struct CellTexts(RefCell<HashMap<(usize, usize), CellText>>);

impl CellTexts {
    pub fn get(&self, row: usize, column: usize, value: &CellValue) -> CellText {
        let mut cells = self.0.borrow_mut();
        if let Some(cell) = cells.get(&(row, column)) {
            return cell.clone();
        }
        if cells.len() >= CACHED_CELLS {
            cells.clear();
        }
        let cell = CellText::of_value(value);
        cells.insert((row, column), cell.clone());
        cell
    }

    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_columns_on_the_screen_are_visible() {
        let layout = ColumnLayout::of_widths((0..200).map(|_| px(100.)));
        assert_eq!(layout.total_width(), px(20_000.));
        assert_eq!(layout.visible(px(0.), px(450.)), 0..5);
        assert_eq!(layout.visible(px(10_050.), px(300.)), 100..104);
        assert_eq!(layout.visible(px(19_900.), px(500.)), 199..200);
        assert_eq!(ColumnLayout::default().visible(px(0.), px(100.)), 0..0);
    }

    #[test]
    fn a_wider_column_moves_the_others() {
        let mut layout = ColumnLayout::of_widths((0..3).map(|_| px(100.)));
        layout.resize(1, px(150.));
        assert_eq!(layout.width(1), px(150.));
        assert_eq!(layout.left(2), px(250.));
        layout.resize(1, px(1.));
        assert_eq!(layout.width(1), MINIMUM_WIDTH);
        assert_eq!(layout.width(2), px(100.));
    }

    #[test]
    fn the_columns_grow_with_the_zoom_of_the_window() {
        let mut layout = ColumnLayout::of_widths((0..3).map(|_| px(100.)));
        layout.set_zoom(2.);
        assert_eq!(layout.total_width(), px(600.));
        assert_eq!(layout.left(1), px(200.));
        assert_eq!(layout.visible(px(200.), px(200.)), 1..2);
        layout.resize(1, px(300.));
        assert_eq!(layout.width(1), px(300.));
        layout.set_zoom(1.);
        assert_eq!(layout.width(1), px(150.));
    }

    #[test]
    fn null_empty_and_default_look_different() {
        let null = CellText::of_value(&CellValue::Null);
        let empty = CellText::of_value(&CellValue::text(""));
        let word = CellText::of_value(&CellValue::text("NULL"));
        let default = CellText::of_new_value(&NewValue::Default);
        assert_ne!(null, empty);
        assert_ne!(null, word);
        assert_ne!(null, default);
        assert_eq!(empty.text, "");
    }

    #[test]
    fn a_long_value_is_cut_to_one_line() {
        let text = format!("a\r\nb{}", "x".repeat(10_000));
        let cell = CellText::of_value(&CellValue::text(text));
        assert!(cell.text.starts_with("a⏎b"));
        assert_eq!(cell.text.chars().count(), SHOWN_CHARACTERS + 1);
    }
}
