//! Copies a table into another schema or data source. The statements are shown first. The rows are
//! read before anything is written, go in with one transaction, and a table that was made for them
//! goes away again when they do not get in.

use crate::{
    describe_error, schema_changes,
    session::{self, Session},
    show_notice,
    store::{DatabaseStore, SourceId},
    update_in,
};
use feather_database::{
    DatabaseError, EditTarget, Engine, ErrorKind, ExecutionEvent, NewValue, Row, RowChange,
    RunOptions, SchemaChange, SubmitError, TransactionMode, change_statement, copied_columns,
    copied_value, row_count,
    schema::{TableColumn, TableKind},
};
use gpui::{
    Anchor, App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Render, ScrollHandle, SharedString, Subscription, WeakEntity, Window,
};
use menu::{Cancel, SecondaryConfirm, SelectNext, SelectPrevious};
use std::{cell::Cell, rc::Rc, sync::Arc};
use ui::{ContextMenu, Metrics, PopoverMenu, prelude::*};
use ui_input::{ErasedEditorEvent, InputField};
use util::ResultExt as _;
use workspace::{DismissDecision, ModalView, Workspace};

/// A larger table is copied with the tools of the database, so that the window stays responsive.
const MOST_ROWS: usize = 100_000;
const MOST_BYTES: usize = 64 * 1024 * 1024;

/// What the preview showed, and so what the button does.
#[derive(Clone)]
struct Plan {
    engine: Engine,
    target: SourceId,
    schema: String,
    name: String,
    /// The statement that makes the table, and the one that takes it away again.
    new_table: Option<(String, String)>,
    /// The columns that are copied: the name and type in the source, and the name in the target.
    columns: Vec<(String, String, String)>,
    text: SharedString,
}

enum CopyError {
    /// Nothing is left of the copy.
    Nothing(String),
    /// The sentence says by itself what there is now.
    Said(String),
}

pub struct CopyDialog {
    store: Entity<DatabaseStore>,
    workspace: WeakEntity<Workspace>,
    source: SourceId,
    schema: String,
    table: String,
    target: SourceId,
    target_schema: Option<String>,
    /// The schemas of the target, once they are read.
    schemas: Vec<String>,
    name: Entity<InputField>,
    plan: Option<Plan>,
    error: Option<SharedString>,
    is_working: bool,
    /// The session whose statement Cancel stops.
    running: Option<Entity<Session>>,
    /// Also between two statements, where there is none to stop.
    is_cancelled: Rc<Cell<bool>>,
    /// Grows with each change of a choice, so that late answers are dropped.
    generation: usize,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    _subscription: Subscription,
}

fn failed(message: impl Into<String>) -> DatabaseError {
    DatabaseError::new(ErrorKind::Statement, message.into())
}

impl CopyDialog {
    pub fn open(
        workspace: &mut Workspace,
        store: Entity<DatabaseStore>,
        source: SourceId,
        schema: String,
        table: String,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        let handle = workspace.weak_handle();
        workspace.toggle_modal(window, cx, |window, cx| {
            Self::new(store, handle, source, schema, table, window, cx)
        });
    }

    fn new(
        store: Entity<DatabaseStore>,
        workspace: WeakEntity<Workspace>,
        source: SourceId,
        schema: String,
        table: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            let input = InputField::new(window, cx, "The name of the copy")
                .label("Table")
                .tab_index(0);
            input.set_text(&format!("{table}_copy"), window, cx);
            input
        });
        let dialog = cx.weak_entity();
        let subscription = name.read(cx).editor().clone().subscribe(
            Box::new(move |event, _, cx| {
                if event == ErasedEditorEvent::BufferEdited {
                    dialog
                        .update(cx, |this: &mut Self, cx| this.choice_changed(cx))
                        .log_err();
                }
            }),
            window,
            cx,
        );
        let mut this = Self {
            store,
            workspace,
            target: source.clone(),
            target_schema: Some(schema.clone()),
            source,
            schema,
            table,
            schemas: Vec::new(),
            name,
            plan: None,
            error: None,
            is_working: false,
            running: None,
            is_cancelled: Rc::default(),
            generation: 0,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            _subscription: subscription,
        };
        this.read_schemas(window, cx);
        this
    }

    fn choice_changed(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.plan = None;
        self.error = None;
        cx.notify();
    }

    fn choose_target(&mut self, target: SourceId, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_working || self.target == target {
            return;
        }
        self.target = target;
        self.target_schema = None;
        self.schemas = Vec::new();
        self.choice_changed(cx);
        self.read_schemas(window, cx);
    }

    fn choose_schema(&mut self, schema: String, cx: &mut Context<Self>) {
        if !self.is_working {
            self.target_schema = Some(schema);
            self.choice_changed(cx);
        }
    }

    fn read_schemas(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = self.store.update(cx, |store, cx| {
            store.with_schema_connection(
                &self.target,
                window,
                cx,
                async move |connection, cache| {
                    cache.load_schemas(&connection).await?;
                    let snapshot = cache.snapshot();
                    let names: Vec<String> = snapshot
                        .schemas
                        .iter()
                        .flatten()
                        .filter(|schema| !schema.is_system)
                        .map(|schema| schema.name.clone())
                        .collect();
                    Ok((names, snapshot.default_schema.clone()))
                },
            )
        });
        let target = self.target.clone();
        cx.spawn_in(window, async move |this, cx| {
            let read = read.await;
            update_in(&this, cx, |this, _, cx| {
                if this.target != target {
                    return;
                }
                match read {
                    Ok((names, default_schema)) => {
                        let is_there = this
                            .target_schema
                            .as_ref()
                            .is_some_and(|schema| names.contains(schema));
                        if !is_there {
                            this.target_schema = default_schema.or_else(|| names.first().cloned());
                        }
                        this.schemas = names;
                    }
                    Err(error) => this.error = Some(describe_error(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn name_text(&self, cx: &App) -> String {
        self.name.read(cx).text(cx).trim().to_string()
    }

    /// Reads what both sides have, and writes down what a copy would do.
    pub fn preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_working {
            return;
        }
        let name = self.name_text(cx);
        let Some(target_schema) = self.target_schema.clone() else {
            return self.fail("Choose a schema for the copy.", cx);
        };
        if name.is_empty() {
            return self.fail("Enter the name of the copy.", cx);
        }
        let engine = match schema_changes::writable(&self.store, &self.target, cx) {
            Ok(engine) => engine,
            Err(reason) => return self.fail(reason, cx),
        };
        let Some(source_engine) = self.store.read(cx).engine(&self.source) else {
            return self.fail(
                "Feather cannot connect to the data source of the table.",
                cx,
            );
        };
        let is_itself = self.source == self.target
            && self.schema == target_schema
            && self.table.eq_ignore_ascii_case(&name);
        if is_itself {
            return self.fail("Choose another name or another place for the copy.", cx);
        }
        self.generation += 1;
        let generation = self.generation;
        self.is_working = true;
        self.plan = None;
        self.error = None;
        let (schema, table) = (self.schema.clone(), self.table.clone());
        let read_source = self.store.update(cx, |store, cx| {
            store.with_schema_connection(
                &self.source,
                window,
                cx,
                async move |connection, cache| {
                    if cache.snapshot().schemas.is_none() {
                        cache.load_schemas(&connection).await?;
                    }
                    cache.load_objects(&connection, &schema).await?;
                    cache.load_table(&connection, &schema, &table).await?;
                    let columns = cache
                        .snapshot()
                        .table(Some(&schema), &table)
                        .and_then(|(_, table)| table.columns.clone())
                        .ok_or_else(|| failed("There is no such table any more."))?;
                    let rows = row_count(&connection, &schema, &table).await?;
                    Ok((columns, rows))
                },
            )
        });
        let read_target = {
            let (schema, name) = (target_schema.clone(), name.clone());
            let target = self.target.clone();
            self.store.update(cx, |store, cx| {
                store.with_schema_connection(&target, window, cx, async move |connection, cache| {
                    if cache.snapshot().schemas.is_none() {
                        cache.load_schemas(&connection).await?;
                    }
                    cache.load_objects(&connection, &schema).await?;
                    let existing = cache
                        .snapshot()
                        .schema(&schema)
                        .and_then(|schema| schema.objects.as_ref())
                        .and_then(|objects| {
                            objects
                                .tables
                                .iter()
                                .find(|table| {
                                    if connection.engine() == Engine::PostgreSql {
                                        table.name == name
                                    } else {
                                        table.name.eq_ignore_ascii_case(&name)
                                    }
                                })
                                .map(|table| (table.name.clone(), table.kind))
                        });
                    match existing {
                        Some((_, TableKind::View | TableKind::MaterializedView)) => {
                            Err(failed(format!("{name} is a view, so no rows go into it.")))
                        }
                        Some((found, _)) => {
                            Ok(Some(connection.insert_target(&schema, &found).await?))
                        }
                        None => Ok(None),
                    }
                })
            })
        };
        let target = self.target.clone();
        cx.spawn_in(window, async move |this, cx| {
            let source = read_source.await;
            let existing = read_target.await;
            update_in(&this, cx, |this, _, cx| {
                this.is_working = false;
                if this.generation != generation {
                    return;
                }
                let plan = source.and_then(|(columns, rows)| {
                    let existing = existing?;
                    this.plan_for(
                        source_engine,
                        engine,
                        target,
                        target_schema,
                        name,
                        &columns,
                        rows,
                        existing,
                        cx,
                    )
                });
                match plan {
                    Ok(plan) => this.plan = Some(plan),
                    Err(error) => this.error = Some(describe_error(&error).into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_for(
        &self,
        source_engine: Engine,
        engine: Engine,
        target: SourceId,
        schema: String,
        name: String,
        columns: &[TableColumn],
        rows: u64,
        existing: Option<Arc<EditTarget>>,
        cx: &App,
    ) -> Result<Plan, DatabaseError> {
        if rows > MOST_ROWS as u64 {
            return Err(failed(format!(
                "The table has {rows} rows. More than {MOST_ROWS} are copied with the tools of the database."
            )));
        }
        let source_name = |id: &SourceId| {
            self.store
                .read(cx)
                .source(id)
                .map_or_else(SharedString::default, |source| source.name())
        };
        let (mapped, new_table, name, left_out) = match &existing {
            Some(existing) => {
                let mapped: Vec<(String, String, String)> = existing
                    .columns
                    .iter()
                    .filter(|column| !column.is_generated)
                    .filter_map(|column| {
                        let source = columns
                            .iter()
                            .find(|source| source.name.eq_ignore_ascii_case(&column.name))?;
                        Some((
                            source.name.clone(),
                            source.type_name.clone(),
                            column.name.clone(),
                        ))
                    })
                    .collect();
                let left_out: Vec<&str> = columns
                    .iter()
                    .filter(|column| !mapped.iter().any(|(source, ..)| *source == column.name))
                    .map(|column| column.name.as_str())
                    .collect();
                let left_out = left_out.join(", ");
                (mapped, None, existing.table.clone(), left_out)
            }
            None => {
                let change = SchemaChange::CreateTable {
                    schema: schema.clone(),
                    name: name.clone(),
                    columns: copied_columns(source_engine, engine, columns),
                };
                let create = change_statement(engine, &change).map_err(failed)?;
                let drop = change_statement(
                    engine,
                    &SchemaChange::DropTable {
                        schema: schema.clone(),
                        table: name.clone(),
                        kind: TableKind::Table,
                    },
                )
                .map_err(failed)?;
                let mapped = columns
                    .iter()
                    .map(|column| {
                        (
                            column.name.clone(),
                            column.type_name.clone(),
                            column.name.clone(),
                        )
                    })
                    .collect();
                (mapped, Some((create, drop)), name, String::new())
            }
        };
        if mapped.is_empty() {
            return Err(failed(
                "No column of the table has the name of a column of the target, so there is nothing to copy.",
            ));
        }
        let names: Vec<String> = mapped
            .iter()
            .map(|(_, _, column)| engine.quote_identifier(column))
            .collect();
        let values = vec!["?"; names.len()].join(", ");
        let insert = format!(
            "INSERT INTO {} ({}) VALUES ({values});",
            engine.table_name(Some(&schema), &name),
            names.join(", ")
        );
        // A line break in a name must not end a comment of the preview.
        let comment = |text: String| format!("-- {}", text.replace(['\n', '\r'], " "));
        let each = match rows {
            1 => "for the 1 row".to_string(),
            rows => format!("once for each of the {rows} rows"),
        };
        let what = comment(format!(
            "Then, in one transaction, {each} of {}.{} in {}, into {}:",
            self.schema,
            self.table,
            source_name(&self.source),
            source_name(&target),
        ));
        let text = match &new_table {
            Some((create, drop)) => format!(
                "{create};\n\n{what}\n{insert}\n\n{}\n{}",
                comment(
                    "When a row does not get in, none does, and the new table goes away:".into()
                ),
                comment(format!("{drop};"))
            ),
            None => {
                let mut text = format!(
                    "{}\n{what}\n{insert}\n\n{}",
                    comment("The table is there already. The rows are added to it.".into()),
                    comment("When a row does not get in, none does.".into())
                );
                if !left_out.is_empty() {
                    text.push('\n');
                    text.push_str(&comment(format!("Not copied: {left_out}")));
                }
                text
            }
        };
        Ok(Plan {
            engine,
            target,
            schema,
            name,
            new_table,
            columns: mapped,
            text: text.into(),
        })
    }

    fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }

    /// Does what the preview says.
    pub fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_working {
            return;
        }
        let Some(plan) = self.plan.clone() else {
            return;
        };
        if let Err(reason) = schema_changes::writable(&self.store, &plan.target, cx) {
            return self.fail(reason, cx);
        }
        let Some(source_engine) = self.store.read(cx).engine(&self.source) else {
            return self.fail(
                "Feather cannot connect to the data source of the table.",
                cx,
            );
        };
        let columns: Vec<String> = plan
            .columns
            .iter()
            .map(|(column, ..)| source_engine.quote_identifier(column))
            .collect();
        let query = format!(
            "SELECT {} FROM {}",
            columns.join(", "),
            source_engine.table_name(Some(&self.schema), &self.table)
        );
        let reader = self.session(self.source.clone(), cx);
        let writer = self.session(plan.target.clone(), cx);
        let store = self.store.clone();
        let workspace = self.workspace.clone();
        self.is_working = true;
        self.error = None;
        self.running = Some(reader.clone());
        self.is_cancelled.set(false);
        let is_cancelled = self.is_cancelled.clone();
        let shown = plan.name.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = async {
                let rows = read_rows(&reader, query, cx).await?;
                let count = rows.len();
                // Before anything is made: a value that cannot be taken over ends it here.
                let values = converted(source_engine, &plan, &rows)?;
                drop(rows);
                update_in(&this, cx, |this, _, _| this.running = Some(writer.clone()));
                write_rows(&store, &writer, &plan, values, &is_cancelled, cx).await?;
                Ok::<usize, CopyError>(count)
            }
            .await;
            match result {
                Ok(count) => {
                    update_in(&workspace, cx, |workspace, _, cx| {
                        show_notice(
                            workspace,
                            format!(
                                "{} copied into {shown}.",
                                match count {
                                    1 => "1 row was".to_string(),
                                    count => format!("{count} rows were"),
                                }
                            ),
                            cx,
                        )
                    });
                    update_in(&this, cx, |this, _, cx| {
                        this.is_working = false;
                        cx.emit(DismissEvent);
                    });
                }
                Err(error) => {
                    update_in(&this, cx, |this, _, cx| {
                        this.is_working = false;
                        this.running = None;
                        this.plan = None;
                        let message = match error {
                            CopyError::Nothing(reason) => format!("Nothing was copied. {reason}"),
                            CopyError::Said(message) => message,
                        };
                        this.fail(message, cx);
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// A connection of its own that commits by itself.
    fn session(&self, source: SourceId, cx: &mut App) -> Entity<Session> {
        let session = Session::new(&self.store, source, None, "Copy Table".into(), cx);
        session.update(cx, |session, cx| {
            session
                .set_mode(TransactionMode::Automatic, cx)
                .detach_and_log_err(cx)
        });
        session
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_working {
            cx.emit(DismissEvent);
        } else {
            self.stop(cx);
        }
    }

    /// The dialog stays until the copy says what there is now.
    fn stop(&mut self, cx: &mut Context<Self>) {
        self.is_cancelled.set(true);
        if let Some(session) = &self.running {
            session.update(cx, |session, _| session.cancel());
        }
    }

    fn confirm(&mut self, _: &SecondaryConfirm, window: &mut Window, cx: &mut Context<Self>) {
        if self.plan.is_some() {
            self.copy(window, cx);
        } else {
            self.preview(window, cx);
        }
    }

    #[cfg(test)]
    pub fn set_name(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let editor = self.name.read(cx).editor().clone();
        editor.set_text(name, window, cx);
        self.choice_changed(cx);
    }

    #[cfg(test)]
    pub fn preview_text(&self) -> Option<SharedString> {
        self.plan.as_ref().map(|plan| plan.text.clone())
    }

    #[cfg(test)]
    pub fn error(&self) -> Option<SharedString> {
        self.error.clone()
    }

    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        self.is_working
    }

    fn render_targets(&self, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.read(cx);
        let sources: Vec<(SourceId, SharedString)> = store
            .sources()
            .filter(|source| source.engine().is_some())
            .map(|source| {
                let is_read_only = source.settings().is_some_and(|settings| settings.read_only);
                let name = if is_read_only {
                    format!("{} (read-only)", source.name()).into()
                } else {
                    source.name()
                };
                (source.id.clone(), name)
            })
            .collect();
        let current_source = sources
            .iter()
            .find(|(id, _)| *id == self.target)
            .map_or_else(SharedString::default, |(_, name)| name.clone());
        let current_schema: SharedString = self
            .target_schema
            .clone()
            .map_or_else(|| "Choose a Schema".into(), SharedString::from);
        let target = self.target.clone();
        let schema = self.target_schema.clone();
        let schemas = self.schemas.clone();
        let source_dialog = cx.weak_entity();
        let schema_dialog = cx.weak_entity();
        h_flex()
            .gap_2()
            .flex_wrap()
            .child(Label::new("Into").size(LabelSize::Small))
            .child(
                PopoverMenu::new("copy-target-source")
                    .trigger(
                        Button::new("copy-target-source-button", current_source)
                            .style(ButtonStyle::Outlined)
                            .label_size(LabelSize::Small)
                            .tab_index(0isize),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| {
                        let dialog = source_dialog.clone();
                        let sources = sources.clone();
                        let target = target.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for (id, name) in sources {
                                let dialog = dialog.clone();
                                let is_current = id == target;
                                menu = menu.toggleable_entry(
                                    name,
                                    is_current,
                                    IconPosition::Start,
                                    None,
                                    move |window, cx| {
                                        dialog
                                            .update(cx, |this, cx| {
                                                this.choose_target(id.clone(), window, cx)
                                            })
                                            .log_err();
                                    },
                                );
                            }
                            menu
                        }))
                    }),
            )
            .child(
                PopoverMenu::new("copy-target-schema")
                    .trigger(
                        Button::new("copy-target-schema-button", current_schema)
                            .style(ButtonStyle::Outlined)
                            .label_size(LabelSize::Small)
                            .tab_index(0isize),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| {
                        let dialog = schema_dialog.clone();
                        let schemas = schemas.clone();
                        let schema = schema.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for name in schemas {
                                let dialog = dialog.clone();
                                let is_current = schema.as_ref() == Some(&name);
                                menu = menu.toggleable_entry(
                                    name.clone(),
                                    is_current,
                                    IconPosition::Start,
                                    None,
                                    move |_, cx| {
                                        dialog
                                            .update(cx, |this, cx| {
                                                this.choose_schema(name.clone(), cx)
                                            })
                                            .log_err();
                                    },
                                );
                            }
                            menu
                        }))
                    }),
            )
            .into_any_element()
    }
}

/// All rows of the query, or why they cannot be copied. Nothing is written yet.
async fn read_rows(
    session: &Entity<Session>,
    query: String,
    cx: &mut AsyncWindowContext,
) -> Result<Vec<Row>, CopyError> {
    let options = RunOptions {
        max_rows: MOST_ROWS,
        max_bytes: MOST_BYTES,
        max_cell_bytes: usize::MAX,
        ..RunOptions::default()
    };
    let mut rows = Vec::new();
    let mut is_cut = false;
    let mut failure = None;
    let result = session::run(
        session,
        vec![query],
        options,
        |event, _| match event {
            ExecutionEvent::Rows { rows: new, .. } => rows.extend(new),
            ExecutionEvent::ResultFinished { summary, .. } => is_cut |= summary.limit.is_some(),
            ExecutionEvent::StatementFailed { error, .. } => failure = Some(error),
            _ => {}
        },
        cx,
    )
    .await;
    if let Some(error) = failure.or(result.err()) {
        return Err(CopyError::Nothing(describe_error(&error)));
    }
    if is_cut {
        return Err(CopyError::Nothing(
            "The table is too large to copy here. Use the tools of the database.".into(),
        ));
    }
    Ok(rows)
}

fn converted(
    source_engine: Engine,
    plan: &Plan,
    rows: &[Row],
) -> Result<Vec<Vec<NewValue>>, CopyError> {
    rows.iter()
        .map(|row| {
            row.iter()
                .zip(&plan.columns)
                .map(|(value, (_, type_name, _))| {
                    copied_value(source_engine, plan.engine, type_name, value)
                        .ok_or_else(|| CopyError::Nothing("A value is too large to copy.".into()))
                })
                .collect()
        })
        .collect()
}

/// Makes the table when the plan says so, and puts all rows in or none.
async fn write_rows(
    store: &Entity<DatabaseStore>,
    writer: &Entity<Session>,
    plan: &Plan,
    values: Vec<Vec<NewValue>>,
    is_cancelled: &Cell<bool>,
    cx: &mut AsyncWindowContext,
) -> Result<(), CopyError> {
    let nothing = |error: DatabaseError| CopyError::Nothing(describe_error(&error));
    let closed = |_| CopyError::Nothing("The window was closed.".into());
    let canceled = "The copy was canceled.";
    if is_cancelled.get() {
        return Err(CopyError::Nothing(canceled.into()));
    }
    if let Some((create, _)) = &plan.new_table {
        let run = cx
            .update(|window, cx| {
                schema_changes::run_change(
                    store,
                    plan.target.clone(),
                    vec![create.clone()],
                    window,
                    cx,
                )
            })
            .map_err(closed)?;
        run.await.map_err(nothing)?;
    }
    let result = if is_cancelled.get() {
        Err((canceled.to_string(), true))
    } else {
        insert_rows(store, writer, plan, values, cx).await
    };
    let Err((reason, is_known_to_be_undone)) = result else {
        return Ok(());
    };
    let Some((_, drop)) = &plan.new_table else {
        return Err(if is_known_to_be_undone {
            CopyError::Nothing(reason)
        } else {
            CopyError::Said(reason)
        });
    };
    // Only a table that the statement above has made: it fails when the name is taken.
    let run = cx
        .update(|window, cx| {
            schema_changes::run_change(store, plan.target.clone(), vec![drop.clone()], window, cx)
        })
        .map_err(closed)?;
    match run.await {
        Ok(()) => Err(CopyError::Nothing(reason)),
        Err(error) => Err(CopyError::Said(format!(
            "No row was copied, but the new table {} is still there. {reason} {}",
            plan.name,
            describe_error(&error)
        ))),
    }
}

/// The error says whether the rows are known not to be in the table.
async fn insert_rows(
    store: &Entity<DatabaseStore>,
    writer: &Entity<Session>,
    plan: &Plan,
    values: Vec<Vec<NewValue>>,
    cx: &mut AsyncWindowContext,
) -> Result<(), (String, bool)> {
    if values.is_empty() {
        return Ok(());
    }
    let (schema, name) = (plan.schema.clone(), plan.name.clone());
    let target = cx
        .update(|window, cx| {
            store.update(cx, |store, cx| {
                store.with_schema_connection(
                    &plan.target,
                    window,
                    cx,
                    async move |connection, _| connection.insert_target(&schema, &name).await,
                )
            })
        })
        .map_err(|_| ("The window was closed.".to_string(), true))?;
    let target = target
        .await
        .map_err(|error| (describe_error(&error), true))?;
    let mut places = Vec::with_capacity(plan.columns.len());
    for (_, _, column) in &plan.columns {
        let found = target
            .columns
            .iter()
            .find(|found| found.name == *column)
            .ok_or_else(|| (format!("The table has no column {column} any more."), true))?;
        places.push(found.result_index);
    }
    let changes: Vec<RowChange> = values
        .into_iter()
        .map(|row| RowChange::Insert {
            values: places.iter().copied().zip(row).collect(),
        })
        .collect();
    match session::submit(writer, target, changes, cx).await {
        Ok(_) => Ok(()),
        Err(SubmitError::Failed { change, error }) => {
            let row = change.map_or_else(String::new, |change| format!("Row {}: ", change + 1));
            let reason = format!("{row}{}", describe_error(&error));
            match error.kind {
                // A canceled statement can have been committed already.
                ErrorKind::Cancelled => Err((reason, false)),
                // So can a COMMIT whose answer never arrived, which names no row. A new table
                // is dropped again, so this matters only for one that was there.
                ErrorKind::ConnectionLost if change.is_none() && plan.new_table.is_none() => Err((
                    format!(
                        "{reason} Look whether the rows are in {} before you copy again.",
                        plan.name
                    ),
                    false,
                )),
                _ => Err((reason, true)),
            }
        }
        Err(error @ SubmitError::Conflicts(_)) => Err((error.to_string(), true)),
    }
}

impl EventEmitter<DismissEvent> for CopyDialog {}

impl ModalView for CopyDialog {
    fn on_before_dismiss(&mut self, _: &mut Window, cx: &mut Context<Self>) -> DismissDecision {
        if self.is_working {
            self.stop(cx);
            return DismissDecision::Dismiss(false);
        }
        DismissDecision::Dismiss(true)
    }
}

impl Focusable for CopyDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.name.focus_handle(cx)
    }
}

impl Render for CopyDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let title = format!("Copy Table {}.{}", self.schema, self.table);
        let preview = self.plan.as_ref().map(|plan| plan.text.clone());
        let has_plan = preview.is_some();
        v_flex()
            .key_context("DatabaseCopyDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_action(|_: &SelectNext, window, cx| window.focus_next(cx))
            .on_action(|_: &SelectPrevious, window, cx| window.focus_prev(cx))
            .elevation_3(cx)
            .w(rems(44.))
            .max_w(modal_max_width(window))
            .max_h(modal_max_height(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_3()
            .child(Headline::new(title).size(HeadlineSize::XSmall))
            .child(self.render_targets(cx))
            .child(self.name.clone())
            .child(
                v_flex()
                    .id("copy-preview")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(
                        preview.map(|text| Label::new(text).size(LabelSize::Small).buffer_font(cx)),
                    ),
            )
            .when(!has_plan, |this| {
                this.child(
                    Label::new("Press Preview to read the statements before they run.")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
            })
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
                        Button::new("cancel-copy", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.cancel(&Cancel, window, cx)),
                            ),
                    )
                    .child(
                        Button::new("preview-copy", "Preview")
                            .for_dialog()
                            .tab_index(0isize)
                            .disabled(self.is_working)
                            .on_click(cx.listener(|this, _, window, cx| this.preview(window, cx))),
                    )
                    .child(
                        Button::new("run-copy", "Copy")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .loading(self.is_working)
                            .disabled(self.is_working || !has_plan)
                            .on_click(cx.listener(|this, _, window, cx| this.copy(window, cx))),
                    ),
            )
    }
}
