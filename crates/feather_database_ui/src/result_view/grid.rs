//! Where the cells of a result are on the screen, and how they are drawn. Transposed, the rows of
//! the result stand side by side and its columns one below the other.

use super::{Cell, DraggedColumnEdge, ResultView};
use crate::{
    EditCell,
    result_grid::{CellStyle, row_height},
};
use feather_database::CellValue;
use gpui::{
    AnyElement, ClickEvent, Context, DragMoveEvent, Empty, ListHorizontalSizingBehavior,
    MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, SharedString, Window, point, px,
    uniform_list,
};
use std::ops::Range;
use ui::{
    ScrollAxes, Scrollbars, Tooltip, WithScrollbar as _, focus_ring_color, prelude::*, tonal_fill,
};

/// The width of a row of the result when the grid is transposed.
const TRANSPOSED_WIDTH: Pixels = px(180.);
const GUTTER_CHARACTER_WIDTH: f32 = 7.6;

impl ResultView {
    /// The lines of the grid: the rows, or the columns when it is transposed.
    pub(super) fn line_count(&self) -> usize {
        if self.is_transposed {
            self.columns.len()
        } else {
            self.row_count()
        }
    }

    pub(super) fn field_count(&self) -> usize {
        if self.is_transposed {
            self.row_count()
        } else {
            self.columns.len()
        }
    }

    pub(super) fn cell_at(&self, line: usize, field: usize) -> Cell {
        if self.is_transposed {
            Cell {
                row: field,
                column: line,
            }
        } else {
            Cell {
                row: line,
                column: field,
            }
        }
    }

    /// The line and the field of a cell.
    pub(super) fn place_of(&self, cell: Cell) -> (usize, usize) {
        if self.is_transposed {
            (cell.column, cell.row)
        } else {
            (cell.row, cell.column)
        }
    }

    fn transposed_width(&self) -> Pixels {
        TRANSPOSED_WIDTH * self.layout.zoom()
    }

    fn field_left(&self, field: usize) -> Pixels {
        if self.is_transposed {
            self.transposed_width() * field as f32
        } else {
            self.layout.left(field)
        }
    }

    fn field_width(&self, field: usize) -> Pixels {
        if self.is_transposed {
            self.transposed_width()
        } else {
            self.layout.width(field)
        }
    }

    fn fields_width(&self) -> Pixels {
        if self.is_transposed {
            self.transposed_width() * self.field_count() as f32
        } else {
            self.layout.total_width()
        }
    }

    fn gutter_width(&self) -> Pixels {
        if self.is_transposed {
            let longest = self
                .columns
                .iter()
                .map(|column| column.name.chars().count())
                .max()
                .unwrap_or(0);
            px((longest as f32 * GUTTER_CHARACTER_WIDTH + 24.).clamp(80., 260.))
                * self.layout.zoom()
        } else {
            let last = self.view.offset.saturating_add(self.row_count()).max(1);
            let digits = last.ilog10() + 1;
            px(digits as f32 * 8. + 18.) * self.layout.zoom()
        }
    }

    pub(super) fn scroll_to_field(&self, field: usize) {
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let width = handle.bounds().size.width - self.gutter_width();
        if width <= px(0.) {
            return;
        }
        let offset = handle.offset();
        let left = self.field_left(field);
        let right = left + self.field_width(field);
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

    fn visible_fields(&self, window: &Window) -> Range<usize> {
        let (scrolled, width) = self.viewport(window);
        let width = width - self.gutter_width();
        if !self.is_transposed {
            return self.layout.visible(scrolled, width);
        }
        let count = self.field_count();
        let first = (scrolled / self.transposed_width()).floor().max(0.) as usize;
        let end = ((scrolled + width) / self.transposed_width())
            .ceil()
            .max(0.) as usize;
        let end = end.min(count);
        first.min(end)..end
    }

    /// Where the cell under the cursor is in the window, for a menu that the keyboard opens.
    pub(super) fn cursor_position(&self, window: &Window, cx: &App) -> Point<Pixels> {
        let handle = self.scroll_handle.0.borrow().base_handle.clone();
        let bounds = handle.bounds();
        let offset = handle.offset();
        let (line, field) = self.place_of(self.cursor);
        let x = bounds.origin.x
            + (self.gutter_width() + self.field_left(field) + offset.x)
                .clamp(px(0.), bounds.size.width.max(px(0.)));
        let y = bounds.origin.y
            + (row_height(window, cx) * (line + 1) + offset.y)
                .clamp(px(0.), bounds.size.height.max(px(0.)));
        point(x, y)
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

    /// Selects a whole row of the result, or a whole column.
    fn select_whole(
        &mut self,
        is_row: bool,
        index: usize,
        extends: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.finish_editing(true, window, cx);
        window.focus(&self.focus_handle, cx);
        if is_row {
            let last = self.columns.len().saturating_sub(1);
            if !extends {
                self.anchor = Cell {
                    row: index,
                    column: last,
                };
            }
            self.cursor = Cell {
                row: index,
                column: 0,
            };
            self.anchor.column = last;
        } else {
            let last = self.row_count().saturating_sub(1);
            if !extends {
                self.anchor = Cell {
                    row: last,
                    column: index,
                };
            }
            self.cursor = Cell {
                row: 0,
                column: index,
            };
            self.anchor.row = last;
        }
        self.keep_selection_inside();
        cx.notify();
    }

    fn render_column_header(
        &self,
        index: usize,
        can_sort: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let column = self.columns.get(index)?;
        let border = cx.theme().colors().border_variant;
        let view_id = cx.entity_id();
        let place = self.view.sort.iter().position(|sort| sort.column == index);
        let arrow = place
            .and_then(|place| Some((place, self.view.sort.get(place)?)))
            .map(|(place, sort)| {
                h_flex()
                    .flex_none()
                    .child(
                        Icon::new(if sort.is_descending {
                            IconName::ArrowDown
                        } else {
                            IconName::ArrowUp
                        })
                        .size(IconSize::XSmall)
                        .color(Color::Accent),
                    )
                    // With several columns, which one counts first.
                    .when(self.view.sort.len() > 1, |this| {
                        this.child(
                            Label::new((place + 1).to_string())
                                .size(LabelSize::XSmall)
                                .color(Color::Accent),
                        )
                    })
            });
        let is_filtered = self
            .view
            .column_filters
            .iter()
            .any(|(other, _)| *other == index);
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
                .h_full()
                .border_r_1()
                .border_color(border)
                .child(
                    h_flex()
                        .id("name")
                        .size_full()
                        .pl_2()
                        .pr_1()
                        .gap_1()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Label::new(name.clone()).single_line().truncate()),
                        )
                        .children(arrow)
                        .when(can_sort, |this| {
                            this.child(
                                IconButton::new(("filter-column", index), IconName::Filter)
                                    .icon_size(IconSize::XSmall)
                                    .icon_color(if is_filtered {
                                        Color::Accent
                                    } else {
                                        Color::Muted
                                    })
                                    .aria_label("Filter the Column")
                                    .on_click(cx.listener(
                                        move |this, event: &ClickEvent, window, cx| {
                                            // The header behind the button would sort.
                                            cx.stop_propagation();
                                            this.open_filter_menu(
                                                index,
                                                event.position(),
                                                window,
                                                cx,
                                            )
                                        },
                                    )),
                            )
                        })
                        .tooltip(move |_, cx| {
                            Tooltip::with_meta(name.clone(), None, type_name.clone(), cx)
                        })
                        .when(can_sort, |this| {
                            this.cursor_pointer().on_click(cx.listener(
                                move |this, event: &ClickEvent, window, cx| {
                                    this.sort_by(index, event.modifiers().alt, window, cx)
                                },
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
                .left(self.gutter_width() + self.field_left(index) - self.viewport_left())
                .w(self.field_width(index))
                .into_any_element(),
        )
    }

    fn viewport_left(&self) -> Pixels {
        (-self.scroll_handle.0.borrow().base_handle.offset().x).max(px(0.))
    }

    /// The head of a row of the result that stands as a column.
    fn render_row_header(&self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .id(("database-row-header", row))
            .absolute()
            .top_0()
            .left(self.gutter_width() + self.field_left(row) - self.viewport_left())
            .w(self.field_width(row))
            .h_full()
            .px_2()
            .border_r_1()
            .border_color(cx.theme().colors().border_variant)
            .cursor_pointer()
            .child(
                Label::new((self.view.offset + row + 1).to_string())
                    .size(LabelSize::Small)
                    .color(self.row_mark(row)),
            )
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.select_whole(true, row, event.modifiers().shift, window, cx)
            }))
            .into_any_element()
    }

    fn render_header(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let gutter = self.gutter_width();
        let colors = cx.theme().colors();
        let border = colors.border_variant;
        // The cells of a table that is scrolled sideways are under it, so no background image shows
        // through it.
        let background = cx.solid_theme().colors().surface_background;
        let can_sort = self.can_run_again(cx);
        let cells: Vec<AnyElement> = self
            .visible_fields(window)
            .filter_map(|field| {
                if self.is_transposed {
                    Some(self.render_row_header(field, cx))
                } else {
                    self.render_column_header(field, can_sort, cx)
                }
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
            .into_any_element()
    }

    pub(super) fn drag_edge(
        &mut self,
        event: &DragMoveEvent<DraggedColumnEdge>,
        cx: &mut Context<Self>,
    ) {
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

    fn render_lines(
        &mut self,
        lines: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let fields = self.visible_fields(window);
        #[cfg(test)]
        {
            self.rendered_cells += lines.len() * fields.len();
        }
        let is_focused = self.focus_handle.contains_focused(window, cx);
        lines
            .map(|line| self.render_line(line, fields.clone(), is_focused, window, cx))
            .collect()
    }

    /// The color that says what happens to a row when it is submitted.
    fn row_mark(&self, row: usize) -> Color {
        let edit = self.changes.edit(row);
        if edit.is_some_and(|edit| edit.conflict.is_some()) {
            Color::Conflict
        } else if edit.is_some_and(|edit| edit.is_deleted) {
            Color::Deleted
        } else if self.inserted_index(row).is_some() {
            Color::Created
        } else if edit.is_some() {
            Color::Modified
        } else {
            Color::Muted
        }
    }

    fn row_tint(&self, row: usize, cx: &App) -> Option<gpui::Hsla> {
        let status = cx.theme().status();
        let edit = self.changes.edit(row);
        if edit.is_some_and(|edit| edit.conflict.is_some()) {
            Some(status.conflict_background)
        } else if edit.is_some_and(|edit| edit.is_deleted) {
            Some(status.deleted_background)
        } else if self.inserted_index(row).is_some() {
            Some(status.created_background)
        } else {
            None
        }
    }

    fn render_line(
        &self,
        line: usize,
        fields: Range<usize>,
        is_focused: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = cx.theme().colors().border_variant;
        let gutter = self.gutter_width();
        let scrolled = self.viewport_left();
        let is_transposed = self.is_transposed;
        let tint = (!is_transposed).then(|| self.row_tint(line, cx)).flatten();
        // The same for the numbers of the rows.
        let surface = cx.solid_theme().colors().surface_background;
        let gutter_background = tonal_fill(tint.unwrap_or(surface), cx);
        let gutter_label = if is_transposed {
            Label::new(self.column_name(line))
                .size(LabelSize::Small)
                .single_line()
                .truncate()
        } else {
            Label::new((self.view.offset + line + 1).to_string())
                .size(LabelSize::Small)
                .color(self.row_mark(line))
        };
        let cells: Vec<AnyElement> = fields
            .map(|field| self.render_cell(self.cell_at(line, field), is_focused, cx))
            .collect();
        div()
            .id(("database-row", line))
            .relative()
            .flex_none()
            .h(row_height(window, cx))
            .w(gutter + self.fields_width())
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
                    .overflow_hidden()
                    .when(!is_transposed, |this| this.justify_end())
                    .bg(gutter_background)
                    .border_r_1()
                    .border_color(border)
                    .child(gutter_label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.select_whole(
                                !is_transposed,
                                line,
                                event.modifiers.shift,
                                window,
                                cx,
                            );
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_cell(&self, cell: Cell, is_focused: bool, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let border = colors.border_variant;
        let muted = colors.text_muted;
        let selected = colors.element_selected;
        let found = colors.search_match_background;
        let modified = cx.theme().status().modified_background;
        let (_, field) = self.place_of(cell);
        let base = div()
            .absolute()
            .top_0()
            .left(self.gutter_width() + self.field_left(field))
            .w(self.field_width(field))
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
        let edit = self.changes.edit(cell.row);
        let is_deleted = edit.is_some_and(|edit| edit.is_deleted);
        let is_changed = edit.is_some_and(|edit| edit.values.contains_key(&cell.column));
        let is_selected = self.selected_rows().contains(&cell.row)
            && self.selected_columns().contains(&cell.column);
        let is_found = self.matched.contains(&cell);
        // A transposed row has no line of its own that could carry its color.
        let tint = self
            .is_transposed
            .then(|| self.row_tint(cell.row, cx))
            .flatten();
        let is_number = !self.is_transposed
            && (self
                .columns
                .get(cell.column)
                .is_some_and(|column| column.is_numeric)
                || matches!(self.stored_value(cell), Some(CellValue::Number(_))));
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
            .when_some(tint, |this, tint| this.bg(tint))
            .when(is_changed, |this| this.bg(modified))
            .when(is_found, |this| this.bg(found))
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

    pub(super) fn render_grid(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = uniform_list(
            "database-rows",
            self.line_count(),
            cx.processor(|this, lines: Range<usize>, window, cx| {
                this.render_lines(lines, window, cx)
            }),
        )
        .size_full()
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(&self.scroll_handle);
        v_flex()
            .size_full()
            .overflow_hidden()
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
            )
            .into_any_element()
    }
}
