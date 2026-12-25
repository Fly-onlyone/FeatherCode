//! The bars over a result: its actions and pages, the WHERE and ORDER BY fields, and what went
//! wrong.

use super::{Cell, ResultOrigin, ResultView, ViewMode, views::TextFormat};
use crate::{
    AddRow, CancelStatement, DeleteRows, Export, FindInResult, FirstPage, GoToDdl, ImportCsv,
    LastPage, NextPage, PreviewChanges, PreviousPage, Refresh, RevertChanges, SubmitChanges,
    ToggleRecordView, ToggleTranspose, import_dialog, result_grid::CellText, schema_changes,
};
use anyhow::Result;
use editor::{CompletionContext, CompletionProvider, Editor};
use feather_database::{CellValue, Editability, Engine, Limit, TransactionMode, TransactionState};
use gpui::{
    Action, Anchor, AnyElement, App, Context, Entity, Focusable as _, SharedString, Task,
    WeakEntity, Window,
};
use language::{Buffer, CodeLabel, ToOffset as _};
use project::{Completion, CompletionDisplayOptions, CompletionResponse, CompletionSource};
use std::{cell::RefCell, rc::Rc, time::Duration};
use ui::{
    Banner, ContextMenu, Divider, Metrics, PopoverMenu, Severity, ToolWindowHeader, Tooltip,
    field_shape, prelude::*,
};
use util::ResultExt as _;

const PAGE_SIZES: [usize; 5] = [10, 100, 250, 500, 1000];
/// The seconds that the menu of the update interval offers.
const UPDATE_INTERVALS: [u64; 5] = [5, 10, 30, 60, 300];

fn interval_name(interval: Duration) -> String {
    let seconds = interval.as_secs();
    if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min", seconds / 60)
    }
}

/// One of the two fields of the line with the conditions, which completes the names of the columns.
pub(super) fn condition_editor(
    placeholder: &'static str,
    engine: Engine,
    columns: Rc<RefCell<Vec<String>>>,
    is_order: bool,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::single_line(window, cx);
        editor.set_placeholder_text(placeholder, window, cx);
        editor.set_completion_provider(Some(Rc::new(ColumnCompletions {
            engine,
            columns,
            is_order,
        })));
        editor.set_show_completions_on_input(Some(true));
        editor
    })
}

struct ColumnCompletions {
    engine: Engine,
    columns: Rc<RefCell<Vec<String>>>,
    is_order: bool,
}

impl CompletionProvider for ColumnCompletions {
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        buffer_position: language::Anchor,
        _: CompletionContext,
        _: &mut Window,
        cx: &mut Context<Editor>,
    ) -> Task<Result<Vec<CompletionResponse>>> {
        let buffer = buffer.read(cx);
        let typed: usize = buffer
            .reversed_chars_at(buffer_position)
            .take_while(|character| character.is_alphanumeric() || *character == '_')
            .map(char::len_utf8)
            .sum();
        let start = buffer.anchor_before(buffer_position.to_offset(buffer).saturating_sub(typed));
        let keywords: &[&str] = if self.is_order {
            &["ASC", "DESC"]
        } else {
            &["AND", "OR", "NOT", "IS", "NULL", "LIKE", "IN", "BETWEEN"]
        };
        let columns = self
            .columns
            .borrow()
            .iter()
            .map(|name| (name.clone(), self.engine.identifier(name)))
            .collect::<Vec<_>>();
        let completions = columns
            .into_iter()
            .chain(
                keywords
                    .iter()
                    .map(|word| (word.to_string(), word.to_string())),
            )
            .map(|(label, new_text)| Completion {
                replace_range: start..buffer_position,
                label: CodeLabel::plain(label, None),
                new_text,
                documentation: None,
                source: CompletionSource::Custom,
                icon_path: None,
                icon_color: None,
                match_start: None,
                snippet_deduplication_key: None,
                insert_text_mode: None,
                confirm: None,
                group: None,
            })
            .collect();
        Task::ready(Ok(vec![CompletionResponse {
            completions,
            display_options: CompletionDisplayOptions::default(),
            is_incomplete: false,
        }]))
    }

    fn is_completion_trigger(
        &self,
        _: &Entity<Buffer>,
        _: language::Anchor,
        text: &str,
        _: bool,
        _: &mut Context<Editor>,
    ) -> bool {
        text.chars()
            .last()
            .is_some_and(|last| last.is_alphanumeric() || last == '_')
    }
}

impl ResultView {
    fn status_text(&self) -> String {
        if self.is_loading && self.rows.is_empty() {
            return "Loading…".to_string();
        }
        let count = self.rows.len();
        if count == 0 {
            return "0 rows".to_string();
        }
        let first = self.view.offset + 1;
        let last = self.view.offset + count;
        let total = self
            .total
            .or_else(|| (!self.has_next_page()).then_some(last as u64));
        let mut text = match total {
            Some(total) => format!("{first}-{last} of {total}"),
            None => format!("{first}-{last} of {}+", last + 1),
        };
        if self.limit() == Some(Limit::Bytes) {
            text.push_str(", the rest is too large to load at once");
        }
        text
    }

    fn page_size_menu(
        view: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let current = view.upgrade()?.read(cx).view.page;
        let view = view.clone();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            menu = menu.header("Page Size");
            for size in PAGE_SIZES.into_iter().chain([super::ALL_ROWS]) {
                let view = view.clone();
                let label = if size == super::ALL_ROWS {
                    "All".to_string()
                } else {
                    size.to_string()
                };
                menu = menu.toggleable_entry(
                    label,
                    size == current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        view.update(cx, |this, cx| this.set_page_size(size, window, cx))
                            .log_err();
                    },
                );
            }
            menu
        }))
    }

    fn transaction_menu(
        view: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let current = view.upgrade()?.read(cx).session.read(cx).mode();
        let view = view.clone();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            menu = menu.header("Transaction Mode");
            for (mode, label) in [
                (TransactionMode::Automatic, "Auto"),
                (TransactionMode::Manual, "Manual"),
            ] {
                let view = view.clone();
                menu = menu.toggleable_entry(
                    label,
                    mode == current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        view.update(cx, |this, cx| this.set_transaction_mode(mode, window, cx))
                            .log_err();
                    },
                );
            }
            menu
        }))
    }

    fn interval_menu(
        view: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let current = view.upgrade()?.read(cx).update_interval;
        let view = view.clone();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            menu = menu.header("Update Interval");
            let choices = std::iter::once(None).chain(
                UPDATE_INTERVALS
                    .into_iter()
                    .map(|seconds| Some(Duration::from_secs(seconds))),
            );
            for choice in choices {
                let view = view.clone();
                menu = menu.toggleable_entry(
                    choice.map_or_else(|| "Off".to_string(), interval_name),
                    choice == current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        view.update(cx, |this, cx| this.set_update_interval(choice, window, cx))
                            .log_err();
                    },
                );
            }
            menu
        }))
    }

    pub(super) fn import_csv(
        &mut self,
        _: &ImportCsv,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ResultOrigin::Table {
            schema: Some(schema),
            name,
            ..
        } = &self.origin
        else {
            return;
        };
        let (schema, name) = (schema.clone(), name.clone());
        let source = self.session.read(cx).source.clone();
        if let Err(reason) = schema_changes::writable(&self.store, &source, cx) {
            return self.show_notice(reason, cx);
        }
        let import = import_dialog::open_import(
            self.workspace.clone(),
            self.store.clone(),
            source,
            schema,
            name,
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if let Err(message) = import.await {
                // The tab was closed when this fails.
                this.update(cx, |this, cx| this.show_notice(message, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn view_menu(
        view: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let entity = view.upgrade()?;
        let (current, format) = {
            let this = entity.read(cx);
            (this.mode, this.text_format)
        };
        let view = view.clone();
        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
            menu = menu.header("View As");
            for (mode, label) in [
                (ViewMode::Table, "Table"),
                (ViewMode::Tree, "Tree"),
                (ViewMode::Text, "Text"),
            ] {
                let view = view.clone();
                menu = menu.toggleable_entry(
                    label,
                    mode == current,
                    IconPosition::Start,
                    None,
                    move |window, cx| {
                        view.update(cx, |this, cx| this.set_mode(mode, window, cx))
                            .log_err();
                    },
                );
            }
            if current == ViewMode::Text {
                menu = menu.separator().header("Format of the Text");
                for choice in TextFormat::ALL {
                    let view = view.clone();
                    menu = menu.toggleable_entry(
                        choice.name(),
                        choice == format,
                        IconPosition::Start,
                        None,
                        move |_, cx| {
                            view.update(cx, |this, cx| this.set_text_format(choice, cx))
                                .log_err();
                        },
                    );
                }
            }
            menu
        }))
    }

    fn render_pages(
        &self,
        button: &dyn Fn(&'static str, IconName, &'static str, Box<dyn Action>, bool) -> IconButton,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can_go_back = self.view.offset > 0 && !self.is_loading;
        let can_go_on = self.has_next_page() && !self.is_loading;
        let view = cx.weak_entity();
        let status = self.status_text();
        let range = if self.total.is_none() && self.has_next_page() {
            Button::new("count-rows", status)
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .disabled(self.is_loading)
                .tooltip(Tooltip::text("Count the rows"))
                .on_click(cx.listener(|this, _, window, cx| this.count(false, window, cx)))
                .into_any_element()
        } else {
            Label::new(status)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element()
        };
        h_flex()
            .gap_1()
            .child(button(
                "first-page",
                IconName::ArrowLeft,
                "First Page",
                Box::new(FirstPage),
                can_go_back,
            ))
            .child(button(
                "previous-page",
                IconName::ChevronLeft,
                "Previous Page",
                Box::new(PreviousPage),
                can_go_back,
            ))
            .child(range)
            .child(
                PopoverMenu::new("page-size")
                    .trigger_with_tooltip(
                        IconButton::new("page-size-button", IconName::ChevronDown)
                            .icon_size(IconSize::XSmall)
                            .aria_label("Change Page Size")
                            .tab_index(0isize),
                        Tooltip::text("Change Page Size"),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| Self::page_size_menu(&view, window, cx)),
            )
            .child(button(
                "next-page",
                IconName::ChevronRight,
                "Next Page",
                Box::new(NextPage),
                can_go_on,
            ))
            .child(button(
                "last-page",
                IconName::ArrowRight,
                "Last Page",
                Box::new(LastPage),
                can_go_on,
            ))
            .into_any_element()
    }

    pub(super) fn render_toolbar(
        &self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let session = self.session.read(cx);
        let is_busy = session.is_busy();
        let transaction = session.transaction();
        let mode = session.mode();
        let is_editable = self.target().is_ok();
        let has_changes = !self.changes.is_empty();
        let change_count = self.changes.len();
        let can_run_again = self.can_run_again(cx);
        let has_table = self.table_of().is_some();
        let reason = match &self.editability {
            Some(Editability::ReadOnly(reason)) => Some(SharedString::from(reason.clone())),
            _ => None,
        };
        let focus_handle = self.focus_handle.clone();
        let button = move |id: &'static str,
                           icon: IconName,
                           label: &'static str,
                           action: Box<dyn Action>,
                           is_enabled: bool| {
            let tooltip_action = action.boxed_clone();
            let focus_handle = focus_handle.clone();
            ToolWindowHeader::button(id, icon)
                .aria_label(label)
                .tab_index(0isize)
                .disabled(!is_enabled)
                .tooltip(move |_, cx| Tooltip::for_action(label, &*tooltip_action, cx))
                .on_click(move |_, window, cx| focus_handle.dispatch_action(&*action, window, cx))
        };
        let metrics = Metrics::get(cx);
        let transactions = cx.weak_entity();
        let views = cx.weak_entity();
        h_flex()
            .flex_none()
            .w_full()
            .px(metrics.panel_toolbar_inset_x.rems())
            .py(metrics.panel_toolbar_inset_y.rems())
            .gap_1()
            .flex_wrap()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .when(can_run_again, |this| {
                this.child(self.render_pages(&button, cx))
                    .child(Divider::vertical())
            })
            .child(button(
                "refresh-result",
                IconName::RotateCw,
                "Reload Page",
                Box::new(Refresh),
                can_run_again && !is_busy,
            ))
            .when(can_run_again, |this| {
                let intervals = cx.weak_entity();
                let current = self.update_interval;
                this.child(
                    PopoverMenu::new("result-update-interval")
                        .trigger_with_tooltip(
                            Button::new(
                                "result-update-interval-button",
                                current.map_or_else(
                                    || SharedString::from("Update: Off"),
                                    |interval| {
                                        format!("Update: {}", interval_name(interval)).into()
                                    },
                                ),
                            )
                            .label_size(LabelSize::Small)
                            .tab_index(0isize),
                            Tooltip::text("Update Interval"),
                        )
                        .anchor(Anchor::TopLeft)
                        .menu(move |window, cx| Self::interval_menu(&intervals, window, cx)),
                )
            })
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
                        IconName::Dash,
                        "Delete Row",
                        Box::new(DeleteRows),
                        !self.is_loading && self.row_count() > 0,
                    ))
                    .child(button(
                        "revert-changes",
                        IconName::Undo,
                        "Revert",
                        Box::new(RevertChanges),
                        has_changes && !self.is_loading,
                    ))
                    .child(Divider::vertical())
                    .child(button(
                        "preview-changes",
                        IconName::Eye,
                        "Preview Pending Changes",
                        Box::new(PreviewChanges),
                        has_changes,
                    ))
                    .child(button(
                        "submit-changes",
                        IconName::ArrowUp,
                        "Submit",
                        Box::new(SubmitChanges),
                        has_changes && !self.is_loading,
                    ))
                    .when(has_changes, |this| {
                        this.child(
                            Label::new(change_count.to_string())
                                .size(LabelSize::Small)
                                .color(Color::Modified),
                        )
                    })
            })
            .child(Divider::vertical())
            .child(
                PopoverMenu::new("result-transaction")
                    .trigger_with_tooltip(
                        Button::new(
                            "result-transaction-button",
                            match mode {
                                TransactionMode::Automatic => "Tx: Auto",
                                TransactionMode::Manual => "Tx: Manual",
                            },
                        )
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .disabled(is_busy),
                        Tooltip::text("Transaction Mode"),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| Self::transaction_menu(&transactions, window, cx)),
            )
            .when(transaction != TransactionState::None, |this| {
                this.child(
                    Label::new("Transaction open")
                        .size(LabelSize::Small)
                        .color(Color::Warning),
                )
                .child(
                    Button::new("commit-result", "Commit")
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .disabled(is_busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.end_transaction(true, window, cx)
                        })),
                )
                .child(
                    Button::new("roll-back-result", "Roll Back")
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .disabled(is_busy)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.end_transaction(false, window, cx)
                        })),
                )
            })
            .child(Divider::vertical())
            .child(button(
                "result-ddl",
                IconName::FileCode,
                "Go to DDL",
                Box::new(GoToDdl),
                has_table,
            ))
            .child(button(
                "find-in-result",
                IconName::MagnifyingGlass,
                "Find on Current Page",
                Box::new(FindInResult),
                true,
            ))
            .child(button(
                "transpose-result",
                IconName::ArrowRightLeft,
                "Transpose",
                Box::new(ToggleTranspose),
                self.mode == ViewMode::Table,
            ))
            .child(button(
                "record-view",
                IconName::Split,
                "Record View",
                Box::new(ToggleRecordView),
                true,
            ))
            .child(
                PopoverMenu::new("result-view-as")
                    .trigger_with_tooltip(
                        Button::new(
                            "result-view-as-button",
                            match self.mode {
                                ViewMode::Table => "Table",
                                ViewMode::Tree => "Tree",
                                ViewMode::Text => "Text",
                            },
                        )
                        .label_size(LabelSize::Small)
                        .tab_index(0isize),
                        Tooltip::text("View As"),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| Self::view_menu(&views, window, cx)),
            )
            .child(button(
                "export-result",
                IconName::Download,
                "Export…",
                Box::new(Export),
                can_run_again && !is_busy,
            ))
            .when(
                is_editable && matches!(self.origin, ResultOrigin::Table { .. }),
                |this| {
                    this.child(button(
                        "import-into-table",
                        IconName::ArrowDown,
                        "Import Data from CSV…",
                        Box::new(ImportCsv),
                        !is_busy,
                    ))
                },
            )
            .when(!can_run_again, |this| {
                this.child(
                    Label::new(self.status_text())
                        .size(LabelSize::Small)
                        .color(Color::Muted),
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

    pub(super) fn render_conditions(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.can_run_again(cx) {
            return None;
        }
        let field = |label: &'static str,
                     editor: &Entity<Editor>,
                     is_set: bool,
                     window: &Window,
                     cx: &App| {
            let metrics = Metrics::get(cx);
            let is_focused = editor.focus_handle(cx).is_focused(window);
            field_shape(h_flex(), is_focused, cx)
                .min_w(rems_from_px(160_f32))
                .min_h(metrics.control_height.rems())
                .px(metrics.control_inset.rems())
                .gap_1p5()
                .child(Label::new(label).size(LabelSize::Small).color(if is_set {
                    Color::Accent
                } else {
                    Color::Muted
                }))
                .child(div().flex_1().min_w_0().child(editor.clone()))
        };
        let filter = field(
            "WHERE",
            &self.filter_editor,
            !self.view.filter.is_empty(),
            window,
            cx,
        );
        let order = field(
            "ORDER BY",
            &self.order_editor,
            !self.view.sort.is_empty() || !self.view.order_by.is_empty(),
            window,
            cx,
        );
        let metrics = Metrics::get(cx);
        Some(
            h_flex()
                .key_context("DatabaseFilter")
                .on_action(cx.listener(Self::apply_conditions))
                .on_action(cx.listener(Self::cancel_conditions))
                .flex_none()
                .w_full()
                .px(metrics.panel_toolbar_inset_x.rems())
                .py(metrics.panel_toolbar_inset_y.rems())
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .child(div().flex_1().min_w_0().child(filter))
                .child(div().flex_1().min_w_0().child(order))
                .into_any_element(),
        )
    }

    pub(super) fn render_messages(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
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
}
