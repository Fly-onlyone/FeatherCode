//! The dialog that makes, renames and changes objects of a database. It shows the statements
//! before it runs them.

use crate::{
    count_of, describe_error, schema_changes,
    store::{DatabaseStore, SourceId},
    update_in,
};
use feather_database::{
    Engine, NewColumn, SchemaChange, change_statement, row_count,
    schema::{Table, TableColumn},
};
use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, PromptLevel, Render,
    ScrollHandle, Subscription, Window,
};
use menu::{Cancel, Confirm, SecondaryConfirm, SelectNext, SelectPrevious};
use std::sync::Arc;
use ui::{Metrics, SwitchField, ToggleState, Tooltip, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// What the dialog is opened for.
pub enum Asked {
    NewTable {
        schema: String,
    },
    NewView {
        schema: String,
    },
    NewSchema,
    NewColumn {
        schema: String,
        table: String,
    },
    NewIndex {
        schema: String,
        table: String,
    },
    /// The change with the old name where the new one goes.
    Rename(SchemaChange),
    ModifyTable {
        schema: String,
        table: Arc<Table>,
    },
}

struct ColumnRow {
    /// `None` for a new column.
    original: Option<TableColumn>,
    name: Entity<InputField>,
    type_name: Entity<InputField>,
    default: Entity<InputField>,
    is_not_null: bool,
    is_key: bool,
    is_dropped: bool,
}

pub struct SchemaDialog {
    store: Entity<DatabaseStore>,
    source: SourceId,
    engine: Engine,
    asked: Asked,
    name: Entity<InputField>,
    /// The query of a view, or the columns of an index.
    text: Entity<InputField>,
    columns: Vec<ColumnRow>,
    is_unique: bool,
    error: Option<SharedString>,
    is_running: bool,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    subscriptions: Vec<Subscription>,
}

/// A field that draws the dialog again when it changes, so that the statement follows.
fn field(
    label: &'static str,
    placeholder: &'static str,
    text: &str,
    subscriptions: &mut Vec<Subscription>,
    window: &mut Window,
    cx: &mut Context<SchemaDialog>,
) -> Entity<InputField> {
    let input = cx.new(|cx| {
        let mut input = InputField::new(window, cx, placeholder).tab_index(0);
        if !label.is_empty() {
            input = input.label(label);
        }
        input.set_text(text, window, cx);
        input
    });
    let dialog = cx.weak_entity();
    let editor = input.read(cx).editor().clone();
    subscriptions.push(editor.subscribe(
        Box::new(move |event, _, cx| {
            if event == ErasedEditorEvent::BufferEdited {
                dialog
                    .update(cx, |this, cx| {
                        this.error = None;
                        cx.notify();
                    })
                    .log_err();
            }
        }),
        window,
        cx,
    ));
    input
}

impl SchemaDialog {
    pub fn open(
        workspace: &mut Workspace,
        store: Entity<DatabaseStore>,
        source: SourceId,
        engine: Engine,
        asked: Asked,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        workspace.toggle_modal(window, cx, |window, cx| {
            Self::new(store, source, engine, asked, window, cx)
        });
    }

    fn new(
        store: Entity<DatabaseStore>,
        source: SourceId,
        engine: Engine,
        asked: Asked,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = match &asked {
            Asked::Rename(
                SchemaChange::RenameTable { new_name, .. }
                | SchemaChange::RenameColumn { new_name, .. }
                | SchemaChange::RenameIndex { new_name, .. }
                | SchemaChange::RenameSchema { new_name, .. },
            ) => new_name.clone(),
            Asked::ModifyTable { table, .. } => table.name.clone(),
            _ => String::new(),
        };
        let mut subscriptions = Vec::new();
        let (text_label, text_placeholder) = match &asked {
            Asked::NewView { .. } => ("Query", "SELECT …"),
            Asked::NewIndex { .. } => ("Columns", "Names, separated by commas"),
            _ => ("", ""),
        };
        let name = field("Name", "Name", &name, &mut subscriptions, window, cx);
        let text = field(
            text_label,
            text_placeholder,
            "",
            &mut subscriptions,
            window,
            cx,
        );
        let existing: Vec<TableColumn> = match &asked {
            Asked::ModifyTable { table, .. } => table.columns.clone().unwrap_or_default(),
            _ => Vec::new(),
        };
        let mut this = Self {
            store,
            source,
            engine,
            asked,
            name,
            text,
            columns: Vec::new(),
            is_unique: false,
            error: None,
            is_running: false,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            subscriptions,
        };
        for column in existing {
            this.add_column_row(Some(column), window, cx);
        }
        if matches!(this.asked, Asked::NewTable { .. } | Asked::NewColumn { .. }) {
            this.add_column_row(None, window, cx);
        }
        this
    }

    fn add_column_row(
        &mut self,
        original: Option<TableColumn>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (name, type_name, default, is_not_null, is_key) = match &original {
            Some(column) => (
                column.name.clone(),
                column.type_name.clone(),
                column.default.clone().unwrap_or_default(),
                !column.is_nullable,
                column.is_primary_key,
            ),
            None => (String::new(), String::new(), String::new(), false, false),
        };
        let name = field("", "Column", &name, &mut self.subscriptions, window, cx);
        let type_name = field("", "Type", &type_name, &mut self.subscriptions, window, cx);
        let default = field("", "Default", &default, &mut self.subscriptions, window, cx);
        self.columns.push(ColumnRow {
            original,
            name,
            type_name,
            default,
            is_not_null,
            is_key,
            is_dropped: false,
        });
        cx.notify();
    }

    fn title(&self) -> String {
        match &self.asked {
            Asked::NewTable { schema } => format!("New Table in {schema}"),
            Asked::NewView { schema } => format!("New View in {schema}"),
            Asked::NewSchema => "New Schema".to_string(),
            Asked::NewColumn { table, .. } => format!("New Column in {table}"),
            Asked::NewIndex { table, .. } => format!("New Index on {table}"),
            Asked::Rename(_) => "Rename".to_string(),
            Asked::ModifyTable { table, .. } => format!("Modify {}", table.name),
        }
    }

    fn new_column(row: &ColumnRow, cx: &App) -> NewColumn {
        let default = row.default.read(cx).text(cx);
        NewColumn {
            name: row.name.read(cx).text(cx).trim().to_string(),
            type_name: row.type_name.read(cx).text(cx).trim().to_string(),
            is_nullable: !row.is_not_null,
            is_primary_key: row.is_key,
            default: Some(default.trim().to_string()).filter(|default| !default.is_empty()),
        }
    }

    /// What the dialog asks for, or why it cannot yet, as a sentence.
    fn changes(&self, cx: &App) -> Result<Vec<SchemaChange>, String> {
        let name = self.name.read(cx).text(cx).trim().to_string();
        let text = self.text.read(cx).text(cx).trim().to_string();
        let filled = |row: &&ColumnRow| {
            let column = Self::new_column(row, cx);
            !column.name.is_empty() || !column.type_name.is_empty()
        };
        Ok(match &self.asked {
            Asked::NewTable { schema } => vec![SchemaChange::CreateTable {
                schema: schema.clone(),
                name,
                columns: self
                    .columns
                    .iter()
                    .filter(filled)
                    .map(|row| Self::new_column(row, cx))
                    .collect(),
            }],
            Asked::NewView { schema } => vec![SchemaChange::CreateView {
                schema: schema.clone(),
                name,
                query: text,
            }],
            Asked::NewSchema => vec![SchemaChange::CreateSchema { name }],
            Asked::NewColumn { schema, table } => {
                let Some(row) = self.columns.first() else {
                    return Err("Enter the column.".to_string());
                };
                let mut column = Self::new_column(row, cx);
                // The name field of the dialog is the one of the column.
                column.name = name;
                vec![SchemaChange::AddColumn {
                    schema: schema.clone(),
                    table: table.clone(),
                    column,
                }]
            }
            Asked::NewIndex { schema, table } => vec![SchemaChange::CreateIndex {
                schema: schema.clone(),
                table: table.clone(),
                name,
                columns: text
                    .split(',')
                    .map(str::trim)
                    .filter(|column| !column.is_empty())
                    .map(str::to_string)
                    .collect(),
                is_unique: self.is_unique,
            }],
            Asked::Rename(change) => {
                let mut change = change.clone();
                if let SchemaChange::RenameTable { new_name, .. }
                | SchemaChange::RenameColumn { new_name, .. }
                | SchemaChange::RenameIndex { new_name, .. }
                | SchemaChange::RenameSchema { new_name, .. } = &mut change
                {
                    if *new_name == name {
                        return Err("Enter another name.".to_string());
                    }
                    *new_name = name;
                }
                vec![change]
            }
            Asked::ModifyTable { schema, table } => {
                self.table_changes(schema, &table.name, &name, cx)?
            }
        })
    }

    /// Dropped columns first, so that a new one can take their name, and the table last, because
    /// the statements before name it.
    fn table_changes(
        &self,
        schema: &str,
        table: &str,
        new_table: &str,
        cx: &App,
    ) -> Result<Vec<SchemaChange>, String> {
        let schema = || schema.to_string();
        let owner = || table.to_string();
        let mut drops = Vec::new();
        let mut changes = Vec::new();
        let mut additions = Vec::new();
        for row in &self.columns {
            let column = Self::new_column(row, cx);
            let Some(original) = &row.original else {
                if !column.name.is_empty() || !column.type_name.is_empty() {
                    additions.push(SchemaChange::AddColumn {
                        schema: schema(),
                        table: owner(),
                        column,
                    });
                }
                continue;
            };
            if row.is_dropped {
                drops.push(SchemaChange::DropColumn {
                    schema: schema(),
                    table: owner(),
                    column: original.name.clone(),
                });
                continue;
            }
            if column.name != original.name {
                changes.push(SchemaChange::RenameColumn {
                    schema: schema(),
                    table: owner(),
                    column: original.name.clone(),
                    new_name: column.name.clone(),
                });
            }
            if self.engine != Engine::PostgreSql || original.is_generated {
                continue;
            }
            if column.type_name != original.type_name {
                changes.push(SchemaChange::SetColumnType {
                    schema: schema(),
                    table: owner(),
                    column: column.name.clone(),
                    type_name: column.type_name.clone(),
                });
            }
            if column.is_nullable != original.is_nullable {
                changes.push(SchemaChange::SetColumnNullable {
                    schema: schema(),
                    table: owner(),
                    column: column.name.clone(),
                    is_nullable: column.is_nullable,
                });
            }
            if column.default.as_deref() != original.default.as_deref().map(str::trim) {
                changes.push(SchemaChange::SetColumnDefault {
                    schema: schema(),
                    table: owner(),
                    column: column.name.clone(),
                    default: column.default,
                });
            }
        }
        let mut all = drops;
        all.append(&mut changes);
        all.append(&mut additions);
        if new_table != table {
            all.push(SchemaChange::RenameTable {
                schema: schema(),
                table: owner(),
                new_name: new_table.to_string(),
                kind: feather_database::schema::TableKind::Table,
            });
        }
        if all.is_empty() {
            return Err("Nothing is changed.".to_string());
        }
        Ok(all)
    }

    /// The statements as they will run.
    pub fn statements(&self, cx: &App) -> Result<Vec<String>, String> {
        let mut statements = self
            .changes(cx)?
            .iter()
            .map(|change| change_statement(self.engine, change))
            .collect::<Result<Vec<_>, _>>()?;
        // MySQL commits each change of a table by itself, whatever is around it.
        if statements.len() > 1 && matches!(self.engine, Engine::PostgreSql | Engine::Sqlite) {
            statements.insert(0, "BEGIN".to_string());
            statements.push("COMMIT".to_string());
        }
        Ok(statements)
    }

    fn dropped_columns(&self) -> usize {
        self.columns.iter().filter(|row| row.is_dropped).count()
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        let statements = match self.statements(cx) {
            Ok(statements) => statements,
            Err(reason) => {
                self.error = Some(reason.into());
                cx.notify();
                return;
            }
        };
        self.is_running = true;
        self.error = None;
        // A dropped column loses values, so the question names the rows that hold them.
        let dropped = self.dropped_columns();
        let counted = match &self.asked {
            Asked::ModifyTable { schema, table } if dropped > 0 => {
                Some((schema.clone(), table.name.clone()))
            }
            _ => None,
        };
        let source = self.source.clone();
        let rows = counted.clone().map(|(schema, table)| {
            self.store.update(cx, |store, cx| {
                store.with_schema_connection(&source, window, cx, async move |connection, _| {
                    row_count(&connection, &schema, &table).await
                })
            })
        });
        let store = self.store.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(rows) = rows
                && let Some((_, table)) = counted
            {
                let rows = match rows.await {
                    Ok(rows) => format!("The table holds {}.", count_of("row", rows)),
                    Err(error) => format!("Feather could not count its rows: {}", error.message),
                };
                let answer = cx.prompt(
                    PromptLevel::Warning,
                    &format!("Drop {dropped} column(s) of the table “{table}”?"),
                    Some(&format!("{rows} Their values are lost.")),
                    &["Drop", "Cancel"],
                );
                if answer.await != Ok(0) {
                    update_in(&this, cx, |this, _, cx| {
                        this.is_running = false;
                        cx.notify();
                    });
                    return;
                }
            }
            let Ok(run) = cx.update(|window, cx| {
                schema_changes::run_change(&store, source, statements, window, cx)
            }) else {
                return;
            };
            let result = run.await;
            update_in(&this, cx, |this, _, cx| {
                this.is_running = false;
                match result {
                    Ok(()) => cx.emit(DismissEvent),
                    Err(error) => this.error = Some(describe_error(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_column(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.columns.get(index)?;
        let is_new = row.original.is_none();
        // MySQL and SQLite cannot change these of a column that exists.
        let is_fixed = !is_new && self.engine != Engine::PostgreSql;
        let is_single = matches!(self.asked, Asked::NewColumn { .. });
        let is_new_table = matches!(self.asked, Asked::NewTable { .. });
        Some(
            h_flex()
                .w_full()
                .gap_2()
                .when(row.is_dropped, |this| this.opacity(0.4))
                .when(!is_single, |this| {
                    this.child(div().flex_1().min_w_0().child(row.name.clone()))
                })
                .map(|this| {
                    if is_fixed {
                        let original = row.original.as_ref();
                        this.child(
                            div().flex_1().min_w_0().child(
                                Label::new(
                                    original.map_or_else(String::new, |column| {
                                        column.type_name.clone()
                                    }),
                                )
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            ),
                        )
                    } else {
                        this.child(div().flex_1().min_w_0().child(row.type_name.clone()))
                            .child(div().flex_1().min_w_0().child(row.default.clone()))
                            .child(
                                div().flex_none().child(
                                    SwitchField::new(
                                        ("column-not-null", index),
                                        Some("Not null"),
                                        None,
                                        row.is_not_null,
                                        cx.listener(move |this, state: &ToggleState, _, cx| {
                                            if let Some(row) = this.columns.get_mut(index) {
                                                row.is_not_null = *state == ToggleState::Selected;
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .tab_index(0),
                                ),
                            )
                    }
                })
                .when(is_new_table, |this| {
                    this.child(
                        div().flex_none().child(
                            SwitchField::new(
                                ("column-key", index),
                                Some("Key"),
                                None,
                                row.is_key,
                                cx.listener(move |this, state: &ToggleState, _, cx| {
                                    if let Some(row) = this.columns.get_mut(index) {
                                        row.is_key = *state == ToggleState::Selected;
                                    }
                                    cx.notify();
                                }),
                            )
                            .tab_index(0),
                        ),
                    )
                })
                .when(!is_single, |this| {
                    let label = if row.is_dropped {
                        "Keep the Column"
                    } else {
                        "Remove the Column"
                    };
                    this.child(
                        IconButton::new(
                            ("remove-column", index),
                            if row.is_dropped {
                                IconName::Undo
                            } else {
                                IconName::Trash
                            },
                        )
                        .icon_size(IconSize::Small)
                        .aria_label(label)
                        .tooltip(Tooltip::text(label))
                        .tab_index(0isize)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let is_new = this
                                .columns
                                .get(index)
                                .is_some_and(|row| row.original.is_none());
                            if is_new {
                                this.columns.remove(index);
                            } else if let Some(row) = this.columns.get_mut(index) {
                                row.is_dropped = !row.is_dropped;
                            }
                            cx.notify();
                        })),
                    )
                })
                .into_any_element(),
        )
    }
}

impl EventEmitter<DismissEvent> for SchemaDialog {}
impl ModalView for SchemaDialog {}

impl Focusable for SchemaDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for SchemaDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let has_text = matches!(self.asked, Asked::NewView { .. } | Asked::NewIndex { .. });
        let has_columns = matches!(
            self.asked,
            Asked::NewTable { .. } | Asked::NewColumn { .. } | Asked::ModifyTable { .. }
        );
        let can_add = matches!(
            self.asked,
            Asked::NewTable { .. } | Asked::ModifyTable { .. }
        );
        let columns: Vec<AnyElement> = (0..self.columns.len())
            .filter_map(|index| self.render_column(index, cx))
            .collect();
        let (preview, preview_color) = match self.statements(cx) {
            Ok(statements) => (format!("{};", statements.join(";\n")), Color::Default),
            Err(reason) => (reason, Color::Muted),
        };
        v_flex()
            .key_context("DatabaseSchemaDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.execute(window, cx)))
            .on_action(
                cx.listener(|this, _: &SecondaryConfirm, window, cx| this.execute(window, cx)),
            )
            .on_action(|_: &SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(48.))
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(Headline::new(self.title()).size(HeadlineSize::XSmall))
            .child(self.name.clone())
            .when(has_text, |this| this.child(self.text.clone()))
            .when(matches!(self.asked, Asked::NewIndex { .. }), |this| {
                this.child(
                    SwitchField::new(
                        "index-unique",
                        Some("Unique"),
                        None,
                        self.is_unique,
                        cx.listener(|this, state: &ToggleState, _, cx| {
                            this.is_unique = *state == ToggleState::Selected;
                            cx.notify();
                        }),
                    )
                    .tab_index(0),
                )
            })
            .when(has_columns, |this| {
                this.child(
                    v_flex()
                        .id("schema-columns")
                        .gap_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll_handle)
                        .children(columns),
                )
            })
            .when(can_add, |this| {
                this.child(
                    h_flex().child(
                        Button::new("add-column-row", "Add Column")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.add_column_row(None, window, cx)
                            })),
                    ),
                )
            })
            .child(
                v_flex()
                    .id("schema-preview")
                    .max_h(rems(10.))
                    .flex_none()
                    .overflow_y_scroll()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .pt_2()
                    .child(
                        Label::new(preview)
                            .size(LabelSize::Small)
                            .color(preview_color)
                            .buffer_font(cx),
                    ),
            )
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel-schema-change", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("run-schema-change", "Execute")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .loading(self.is_running)
                            .disabled(self.is_running)
                            .on_click(cx.listener(|this, _, window, cx| this.execute(window, cx))),
                    ),
            )
    }
}
