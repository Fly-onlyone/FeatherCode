//! Puts the rows of a CSV file into a table: which column of the file goes where, how the first
//! rows look then, and one transaction for all of them.

use crate::{
    describe_error, schema_changes,
    session::{self, Session},
    show_notice,
    store::{DatabaseStore, SourceId},
    update_in,
};
use feather_database::{
    EditColumn, EditTarget, Field, NewValue, RowChange, SubmitError, TransactionMode,
    parse_delimited, preview,
};
use gpui::{
    Anchor, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PathPromptOptions, Render, ScrollHandle, Task, WeakEntity, Window,
};
use menu::{Cancel, SecondaryConfirm, SelectNext, SelectPrevious};
use std::{path::Path, sync::Arc};
use ui::{ContextMenu, Metrics, PopoverMenu, SwitchField, ToggleState, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// A larger file is read in by the tools of the database.
const LARGEST_FILE: u64 = 20 * 1024 * 1024;
const MOST_ROWS: usize = 100_000;
const PREVIEWED_ROWS: usize = 5;
const SEPARATORS: [(char, &str); 4] = [
    (',', "Comma"),
    (';', "Semicolon"),
    ('\t', "Tab"),
    ('|', "Vertical bar"),
];

pub struct ImportDialog {
    store: Entity<DatabaseStore>,
    workspace: WeakEntity<Workspace>,
    source: SourceId,
    target: Arc<EditTarget>,
    file_name: SharedString,
    text: String,
    rows: Vec<Vec<Field>>,
    separator: char,
    has_header: bool,
    empty_is_null: bool,
    /// For each column of the table that can be written, the column of the file that goes there.
    mapping: Vec<(EditColumn, Option<usize>)>,
    error: Option<SharedString>,
    is_running: bool,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
}

fn read_text(path: &Path) -> Result<String, String> {
    let length = std::fs::metadata(path)
        .map_err(|error| format!("The file cannot be read: {error}"))?
        .len();
    if length > LARGEST_FILE {
        return Err(
            "The file is larger than 20 MB. Load it with the tools of the database.".into(),
        );
    }
    let bytes = std::fs::read(path).map_err(|error| format!("The file cannot be read: {error}"))?;
    String::from_utf8(bytes).map_err(|_| "The file is not written in UTF-8.".into())
}

/// The separator that the first line has the most of.
fn likely_separator(text: &str) -> char {
    let line = text.lines().next().unwrap_or("");
    SEPARATORS
        .iter()
        .map(|(separator, _)| (*separator, line.matches(*separator).count()))
        .rev()
        .max_by_key(|(_, count)| *count)
        .filter(|(_, count)| *count > 0)
        .map_or(',', |(separator, _)| separator)
}

/// Asks for a file and opens the dialog for it. The error is a sentence.
pub fn open_import(
    workspace: WeakEntity<Workspace>,
    store: Entity<DatabaseStore>,
    source: SourceId,
    schema: String,
    table: String,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: None,
    });
    window.spawn(cx, async move |cx| {
        let path = match paths.await {
            Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                Some(path) => path,
                None => return Ok(()),
            },
            Ok(Err(error)) => return Err(format!("The file dialog did not open: {error:#}")),
            Ok(Ok(None)) | Err(_) => return Ok(()),
        };
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let text = cx.background_spawn(async move { read_text(&path) }).await?;
        let Ok(target) = cx.update(|window, cx| {
            store.update(cx, |store, cx| {
                store.with_schema_connection(&source, window, cx, async move |connection, _| {
                    connection.insert_target(&schema, &table).await
                })
            })
        }) else {
            return Ok(());
        };
        let target = target.await.map_err(|error| describe_error(&error))?;
        let handle = workspace.clone();
        update_in(&workspace, cx, |workspace, window, cx| {
            workspace.toggle_modal(window, cx, |_, cx| {
                ImportDialog::new(store, handle, source, target, file_name.into(), text, cx)
            })
        });
        Ok(())
    })
}

impl ImportDialog {
    fn new(
        store: Entity<DatabaseStore>,
        workspace: WeakEntity<Workspace>,
        source: SourceId,
        target: Arc<EditTarget>,
        file_name: SharedString,
        text: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let separator = likely_separator(&text);
        let mut this = Self {
            store,
            workspace,
            source,
            target,
            file_name,
            text,
            rows: Vec::new(),
            separator,
            has_header: true,
            empty_is_null: true,
            mapping: Vec::new(),
            error: None,
            is_running: false,
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
        };
        this.read_rows();
        this
    }

    /// Splits the text again, and maps the columns anew: by their names, else by their places.
    fn read_rows(&mut self) {
        self.rows = parse_delimited(&self.text, self.separator);
        // An empty line is no row.
        self.rows.retain(
            |row| !matches!(row.as_slice(), [field] if field.text.is_empty() && !field.is_quoted),
        );
        let columns: Vec<EditColumn> = self
            .target
            .columns
            .iter()
            .filter(|column| !column.is_generated)
            .cloned()
            .collect();
        let header = self.rows.first().filter(|_| self.has_header);
        let by_name: Vec<Option<usize>> = columns
            .iter()
            .map(|column| {
                header?
                    .iter()
                    .position(|field| field.text.trim().eq_ignore_ascii_case(&column.name))
            })
            .collect();
        let uses_names = by_name.iter().any(Option::is_some);
        let width = self.width();
        self.mapping = columns
            .into_iter()
            .zip(by_name)
            .enumerate()
            .map(|(place, (column, named))| {
                let mapped = if uses_names {
                    named
                } else {
                    Some(place).filter(|place| *place < width)
                };
                (column, mapped)
            })
            .collect();
    }

    /// The number of columns of the file.
    fn width(&self) -> usize {
        self.rows.iter().map(Vec::len).max().unwrap_or(0)
    }

    fn file_column_name(&self, index: usize) -> String {
        self.rows
            .first()
            .filter(|_| self.has_header)
            .and_then(|header| header.get(index))
            .map_or_else(
                || format!("Column {}", index + 1),
                |field| field.text.clone(),
            )
    }

    fn data_rows(&self) -> &[Vec<Field>] {
        self.rows
            .get(usize::from(self.has_header)..)
            .unwrap_or_default()
    }

    fn value(&self, column: &EditColumn, field: &Field) -> Option<NewValue> {
        if field.text.is_empty() && !field.is_quoted && self.empty_is_null {
            // A column that takes no NULL gets its default.
            return column.is_nullable.then_some(NewValue::Null);
        }
        Some(NewValue::Text(field.text.clone()))
    }

    fn changes(&self, limit: usize) -> Vec<RowChange> {
        self.data_rows()
            .iter()
            .take(limit)
            .map(|row| RowChange::Insert {
                values: self
                    .mapping
                    .iter()
                    .filter_map(|(column, mapped)| {
                        let field = row.get((*mapped)?)?;
                        Some((column.result_index, self.value(column, field)?))
                    })
                    .collect(),
            })
            .collect()
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub fn import(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_running {
            return;
        }
        let count = self.data_rows().len();
        let problem = if self.mapping.iter().all(|(_, mapped)| mapped.is_none()) {
            Some("Choose which columns of the file go into the table.".to_string())
        } else if count == 0 {
            Some("The file has no rows.".to_string())
        } else if count > MOST_ROWS {
            Some(format!(
                "The file has more than {MOST_ROWS} rows. Load it with the tools of the database."
            ))
        } else {
            schema_changes::writable(&self.store, &self.source, cx)
                .err()
                .map(|reason| reason.to_string())
        };
        if let Some(problem) = problem {
            self.error = Some(problem.into());
            cx.notify();
            return;
        }
        let changes = self.changes(MOST_ROWS);
        let target = self.target.clone();
        let session = Session::new(&self.store, self.source.clone(), None, "Import".into(), cx);
        session.update(cx, |session, cx| {
            session
                .set_mode(TransactionMode::Automatic, cx)
                .detach_and_log_err(cx)
        });
        self.is_running = true;
        self.error = None;
        let workspace = self.workspace.clone();
        let table = self.target.table.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = session::submit(&session, target, changes, cx).await;
            match result {
                Ok(rows) => {
                    update_in(&workspace, cx, |workspace, _, cx| {
                        show_notice(
                            workspace,
                            format!(
                                "{} imported into {table}.",
                                match rows.len() {
                                    1 => "1 row was".to_string(),
                                    count => format!("{count} rows were"),
                                }
                            ),
                            cx,
                        )
                    });
                    update_in(&this, cx, |_, _, cx| cx.emit(DismissEvent));
                }
                Err(error) => {
                    update_in(&this, cx, |this, _, cx| {
                        let reason = match &error {
                            SubmitError::Failed { change, error } => {
                                let row = change.map_or_else(String::new, |change| {
                                    format!("Row {} of the file: ", change + 1)
                                });
                                format!("{row}{}", describe_error(error))
                            }
                            SubmitError::Conflicts(_) => error.to_string(),
                        };
                        this.is_running = false;
                        this.error = Some(format!("Nothing was imported. {reason}").into());
                        cx.notify();
                    });
                }
            }
        })
        .detach();
        cx.notify();
    }

    fn render_separator(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.separator;
        let name = SEPARATORS
            .iter()
            .find(|(separator, _)| *separator == current)
            .map_or("Comma", |(_, name)| *name);
        let dialog = cx.weak_entity();
        h_flex()
            .gap_2()
            .child(Label::new("Separator").size(LabelSize::Small))
            .child(
                PopoverMenu::new("import-separator")
                    .trigger(
                        Button::new("import-separator-button", name)
                            .style(ButtonStyle::Outlined)
                            .label_size(LabelSize::Small)
                            .tab_index(0isize),
                    )
                    .anchor(Anchor::TopLeft)
                    .menu(move |window, cx| {
                        let dialog = dialog.clone();
                        Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                            for (separator, name) in SEPARATORS {
                                let dialog = dialog.clone();
                                menu = menu.toggleable_entry(
                                    name,
                                    separator == current,
                                    IconPosition::Start,
                                    None,
                                    move |_, cx| {
                                        dialog
                                            .update(cx, |this, cx| {
                                                this.separator = separator;
                                                this.read_rows();
                                                cx.notify();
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

    fn render_mapping(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (column, mapped) = self.mapping.get(index)?;
        let current = *mapped;
        let shown: String = match current {
            Some(source) => self.file_column_name(source),
            None => "(not imported)".to_string(),
        };
        let choices: Vec<String> = (0..self.width())
            .map(|source| self.file_column_name(source))
            .collect();
        let dialog = cx.weak_entity();
        Some(
            h_flex()
                .gap_2()
                .child(
                    div().w(rems(14.)).flex_none().child(
                        Label::new(format!("{}  {}", column.name, column.type_name))
                            .size(LabelSize::Small)
                            .single_line()
                            .truncate(),
                    ),
                )
                .child(
                    PopoverMenu::new(("import-column", index))
                        .trigger(
                            Button::new(("import-column-button", index), shown)
                                .style(ButtonStyle::Outlined)
                                .label_size(LabelSize::Small)
                                .tab_index(0isize),
                        )
                        .anchor(Anchor::TopLeft)
                        .menu(move |window, cx| {
                            let dialog = dialog.clone();
                            let choices = choices.clone();
                            Some(ContextMenu::build(window, cx, move |menu, _, _| {
                                let choose = |source: Option<usize>| {
                                    let dialog = dialog.clone();
                                    move |_: &mut Window, cx: &mut App| {
                                        dialog
                                            .update(cx, |this, cx| {
                                                if let Some((_, mapped)) =
                                                    this.mapping.get_mut(index)
                                                {
                                                    *mapped = source;
                                                }
                                                cx.notify();
                                            })
                                            .log_err();
                                    }
                                };
                                let mut menu = menu.toggleable_entry(
                                    "(not imported)",
                                    current.is_none(),
                                    IconPosition::Start,
                                    None,
                                    choose(None),
                                );
                                for (source, name) in choices.into_iter().enumerate() {
                                    menu = menu.toggleable_entry(
                                        name,
                                        current == Some(source),
                                        IconPosition::Start,
                                        None,
                                        choose(Some(source)),
                                    );
                                }
                                menu
                            }))
                        }),
                )
                .into_any_element(),
        )
    }

    /// The first rows as the table would get them.
    fn render_preview(&self, cx: &mut Context<Self>) -> AnyElement {
        let imported: Vec<(&EditColumn, usize)> = self
            .mapping
            .iter()
            .filter_map(|(column, mapped)| Some((column, (*mapped)?)))
            .collect();
        let line = |cells: Vec<String>, color: Color| {
            h_flex().gap_2().children(cells.into_iter().map(|cell| {
                div().w(rems(10.)).flex_none().child(
                    Label::new(cell)
                        .size(LabelSize::Small)
                        .color(color)
                        .single_line()
                        .truncate(),
                )
            }))
        };
        let header = line(
            imported
                .iter()
                .map(|(column, _)| column.name.clone())
                .collect(),
            Color::Muted,
        );
        let rows: Vec<_> = self
            .data_rows()
            .iter()
            .take(PREVIEWED_ROWS)
            .map(|row| {
                let cells = imported
                    .iter()
                    .map(|(column, source)| {
                        match row.get(*source).map(|field| self.value(column, field)) {
                            Some(Some(NewValue::Text(text))) => text,
                            Some(Some(NewValue::Null)) => "NULL".to_string(),
                            _ => "DEFAULT".to_string(),
                        }
                    })
                    .collect();
                line(cells, Color::Default)
            })
            .collect();
        let statement = preview(&self.target, &self.changes(1)).unwrap_or_default();
        v_flex()
            .gap_1()
            .child(
                v_flex()
                    .id("import-preview")
                    .w_full()
                    .overflow_x_scroll()
                    .child(header)
                    .children(rows),
            )
            .child(
                Label::new(statement)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .buffer_font(cx)
                    .single_line()
                    .truncate(),
            )
            .into_any_element()
    }
}

impl EventEmitter<DismissEvent> for ImportDialog {}
impl ModalView for ImportDialog {}

impl Focusable for ImportDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// What the dialog says about the rows that the file holds.
fn rows_sentence(count: usize) -> String {
    match count {
        1 => "1 row goes into the table.".to_string(),
        count => format!("{count} rows go into the table, all of them or none."),
    }
}

impl Render for ImportDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let count = self.data_rows().len();
        let schema = self
            .target
            .schema
            .as_ref()
            .map_or_else(String::new, |schema| format!("{schema}."));
        let title = format!(
            "Import {} into {schema}{}",
            self.file_name, self.target.table
        );
        let mapping: Vec<AnyElement> = (0..self.mapping.len())
            .filter_map(|index| self.render_mapping(index, cx))
            .collect();
        v_flex()
            .key_context("DatabaseImportDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(
                cx.listener(|this, _: &SecondaryConfirm, window, cx| this.import(window, cx)),
            )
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
            .child(self.render_separator(cx))
            .child(
                SwitchField::new(
                    "import-header",
                    Some("The first row holds the names of the columns"),
                    None,
                    self.has_header,
                    cx.listener(|this, state: &ToggleState, _, cx| {
                        this.has_header = *state == ToggleState::Selected;
                        this.read_rows();
                        cx.notify();
                    }),
                )
                .tab_index(0),
            )
            .child(
                SwitchField::new(
                    "import-empty-null",
                    Some("Empty values are NULL"),
                    None,
                    self.empty_is_null,
                    cx.listener(|this, state: &ToggleState, _, cx| {
                        this.empty_is_null = *state == ToggleState::Selected;
                        cx.notify();
                    }),
                )
                .tab_index(0),
            )
            .child(
                v_flex()
                    .id("import-mapping")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .gap_1()
                    .children(mapping),
            )
            .child(self.render_preview(cx))
            .child(
                Label::new(rows_sentence(count))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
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
                        Button::new("cancel-import", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("run-import", "Import")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .loading(self.is_running)
                            .disabled(self.is_running)
                            .on_click(cx.listener(|this, _, window, cx| this.import(window, cx))),
                    ),
            )
    }
}
