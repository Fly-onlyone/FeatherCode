//! "TODO Filters": the patterns with their names, colours and case. Nothing is written before OK.

use std::sync::Arc;

use fancy_regex::RegexBuilder;
use gpui::{
    App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Render, ScrollHandle, SharedString, Window, rems,
};
use menu::{Cancel, SecondaryConfirm, SelectNext, SelectPrevious};
use project::Fs;
use settings::{Settings as _, TodoPatternContent};
use theme::try_parse_color;
use ui::{Checkbox, ToggleState, Tooltip, prelude::*};
use ui_input::InputField;
use workspace::ModalView;

use crate::todo_settings::{TodoPattern, TodoSettings};

pub(crate) struct PatternRow {
    pub name: Entity<InputField>,
    pub pattern: Entity<InputField>,
    pub color: Entity<InputField>,
    pub case_sensitive: bool,
}

pub(crate) struct FiltersDialog {
    fs: Arc<dyn Fs>,
    pub rows: Vec<PatternRow>,
    /// Why OK wrote nothing.
    pub error: Option<SharedString>,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

impl ModalView for FiltersDialog {}

impl EventEmitter<DismissEvent> for FiltersDialog {}

impl Focusable for FiltersDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn field(
    text: &str,
    placeholder: &str,
    window: &mut Window,
    cx: &mut Context<FiltersDialog>,
) -> Entity<InputField> {
    // Narrower than a field of a form, so that a row fits into the dialog.
    let field = cx.new(|cx| {
        InputField::new(window, cx, placeholder)
            .tab_index(0)
            .min_width(rems(7.))
    });
    let editor = field.read(cx).editor().clone();
    editor.set_text(text, window, cx);
    field
}

impl FiltersDialog {
    pub fn new(fs: Arc<dyn Fs>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let patterns = TodoSettings::get_global(cx).patterns.clone();
        let mut this = Self {
            fs,
            rows: Vec::new(),
            error: None,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
        };
        for pattern in patterns {
            this.add_row(&pattern, window, cx);
        }
        this
    }

    fn add_row(&mut self, pattern: &TodoPattern, window: &mut Window, cx: &mut Context<Self>) {
        self.rows.push(PatternRow {
            name: field(&pattern.name, "Name", window, cx),
            pattern: field(&pattern.pattern, "Regular expression", window, cx),
            color: field(
                pattern.color.as_deref().unwrap_or_default(),
                "#rrggbb",
                window,
                cx,
            ),
            case_sensitive: pattern.case_sensitive,
        });
    }

    pub fn add_pattern(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let empty = TodoPattern {
            pattern: String::new(),
            case_sensitive: false,
            name: String::new(),
            color: None,
        };
        self.add_row(&empty, window, cx);
        if let Some(row) = self.rows.last() {
            window.focus(&row.pattern.focus_handle(cx), cx);
        }
        self.scroll_handle.scroll_to_bottom();
        cx.notify();
    }

    /// The patterns as they are to be written, or why they cannot be. A row without a regular
    /// expression is left out.
    fn patterns(&self, cx: &App) -> Result<Vec<TodoPatternContent>, String> {
        let mut patterns = Vec::new();
        for row in &self.rows {
            let pattern = row.pattern.read(cx).text(cx);
            if pattern.is_empty() {
                continue;
            }
            if let Err(error) = RegexBuilder::new(&pattern).build() {
                return Err(format!(
                    "\"{pattern}\" is not a valid regular expression: {error}"
                ));
            }
            let color = row.color.read(cx).text(cx).trim().to_string();
            if !color.is_empty() && try_parse_color(&color).is_err() {
                return Err(format!("\"{color}\" is not a colour such as #ff8800."));
            }
            let name = row.name.read(cx).text(cx).trim().to_string();
            patterns.push(TodoPatternContent {
                pattern,
                case_sensitive: Some(row.case_sensitive),
                name: (!name.is_empty()).then_some(name),
                color: (!color.is_empty()).then_some(color),
            });
        }
        Ok(patterns)
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        match self.patterns(cx) {
            Ok(patterns) => {
                settings::update_settings_file(self.fs.clone(), cx, move |settings, _| {
                    settings.todo.get_or_insert_default().patterns = Some(patterns);
                });
                cx.emit(DismissEvent);
            }
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
            }
        }
    }

    fn render_row(&self, index: usize, row: &PatternRow, cx: &mut Context<Self>) -> Div {
        let color = try_parse_color(row.color.read(cx).text(cx).trim()).ok();
        h_flex()
            .gap_2()
            .items_center()
            .child(div().flex_none().w(rems(9.)).child(row.name.clone()))
            .child(div().flex_1().min_w_0().child(row.pattern.clone()))
            .child(div().flex_none().w(rems(7.)).child(row.color.clone()))
            .child(
                div()
                    .flex_none()
                    .size(rems(1.))
                    .rounded_sm()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(color.unwrap_or(cx.theme().colors().text_accent)),
            )
            .child(
                Checkbox::new(
                    ("todo-case-sensitive", index),
                    ToggleState::from(row.case_sensitive),
                )
                .label("Case Sensitive")
                .on_click(cx.listener(move |this, state: &ToggleState, _, cx| {
                    if let Some(row) = this.rows.get_mut(index) {
                        row.case_sensitive = state.selected();
                        cx.notify();
                    }
                })),
            )
            .child(
                IconButton::new(("todo-remove-pattern", index), IconName::Trash)
                    .icon_size(IconSize::Small)
                    .tab_index(0isize)
                    .aria_label("Remove Pattern")
                    .tooltip(Tooltip::text("Remove Pattern"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if index < this.rows.len() {
                            this.rows.remove(index);
                            cx.notify();
                        }
                    })),
            )
    }
}

impl Render for FiltersDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| self.render_row(index, row, cx))
            .collect::<Vec<_>>();
        v_flex()
            .id("todo-filters")
            .key_context("FeatherTodoFilters")
            .track_focus(&self.focus_handle)
            .w(rems(48.))
            .max_w(modal_max_width(window))
            .p_3()
            .gap_2()
            .elevation_3(cx)
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &SecondaryConfirm, _, cx| this.save(cx)))
            .on_action(|_: &SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &SelectPrevious, window, cx| window.focus_prev(cx))
            .child(Label::new("TODO Filters"))
            .child(
                Label::new("Patterns with one name are one filter of the TODO tool window.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                v_flex()
                    .id("todo-filter-rows")
                    .max_h(rems(20.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .gap_1()
                    .children(rows),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(Label::new(error).size(LabelSize::Small).color(Color::Error))
            })
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        Button::new("todo-add-pattern", "Add Pattern")
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_pattern(window, cx);
                            })),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("todo-filters-cancel", "Cancel")
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                            )
                            .child(
                                Button::new("todo-filters-ok", "OK")
                                    .style(ButtonStyle::Filled)
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                            ),
                    ),
            )
    }
}
