//! What changes a database from the tree and its dialogs, and the SQL that is only shown.

use crate::{
    session::{self, Session},
    store::{DatabaseStore, Source, SourceId},
};
use editor::{Editor, MultiBuffer};
use feather_database::{
    DatabaseError, Engine, ErrorKind, ExecutionEvent, RunOptions, TransactionMode,
    schema::{self, SchemaObject},
};
use gpui::{App, Context, Entity, SharedString, Task, Window};
use language::Buffer;
use ui::prelude::*;
use workspace::Workspace;

/// The engine of a data source that may be changed, or why it may not, as a sentence.
pub fn writable(
    store: &Entity<DatabaseStore>,
    source: &SourceId,
    cx: &mut App,
) -> Result<Engine, SharedString> {
    let (engine, is_read_only) = store
        .read(cx)
        .source(source)
        .and_then(Source::settings)
        .map(|settings| (settings.engine, settings.read_only))
        .ok_or_else(|| SharedString::from("Feather cannot connect to this data source."))?;
    if is_read_only {
        return Err("This data source is read-only.".into());
    }
    store
        .update(cx, |store, cx| store.check_trust(source.worktree_id, cx))
        .map_err(|error| SharedString::from(error.message))?;
    Ok(engine)
}

/// Runs statements that the user has seen and agreed to, on a connection of their own that commits
/// by itself. The first failure ends them.
pub fn run_change(
    store: &Entity<DatabaseStore>,
    source: SourceId,
    statements: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<(), DatabaseError>> {
    if let Err(reason) = writable(store, &source, cx) {
        return Task::ready(Err(DatabaseError::new(
            ErrorKind::ReadOnly,
            reason.to_string(),
        )));
    }
    let session = Session::new(store, source, None, "Schema change".into(), cx);
    session.update(cx, |session, cx| {
        session
            .set_mode(TransactionMode::Automatic, cx)
            .detach_and_log_err(cx)
    });
    window.spawn(cx, async move |cx| {
        let options = RunOptions {
            is_confirmed: true,
            ..RunOptions::default()
        };
        let mut failure = None;
        let result = session::run(
            &session,
            statements,
            options,
            |event, _| {
                if let ExecutionEvent::StatementFailed { error, .. } = event {
                    failure = Some(error);
                }
            },
            cx,
        )
        .await;
        match failure {
            Some(error) => Err(error),
            None => result.map(|_| ()),
        }
    })
}

/// Opens a text as a tab of the editor area, without a file.
pub fn open_text(
    workspace: &mut Workspace,
    title: String,
    text: String,
    is_read_only: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();
    let languages = project.read(cx).languages().clone();
    let buffer = cx.new(|cx| Buffer::local(text, cx));
    let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx).with_title(title));
    let editor = cx.new(|cx| {
        let mut editor = Editor::for_multibuffer(multi_buffer, Some(project), window, cx);
        editor.set_read_only(is_read_only);
        editor
    });
    workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
    let language = languages.language_for_name("SQL");
    cx.spawn(async move |_, cx| {
        // Without the SQL extension the text stays plain.
        if let Ok(language) = language.await {
            buffer.update(cx, |buffer, cx| buffer.set_language(Some(language), cx));
        }
    })
    .detach();
}

/// The statements that make a table, or all tables, views and routines of a schema.
pub fn generate_sql(
    store: &Entity<DatabaseStore>,
    source: &SourceId,
    schema: String,
    object: Option<SchemaObject>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<String, DatabaseError>> {
    store.update(cx, |store, cx| {
        store.with_schema_connection(source, window, cx, async move |connection, cache| {
            let objects = match object {
                Some(object) => vec![object],
                None => {
                    if cache.snapshot().schemas.is_none() {
                        cache.load_schemas(&connection).await?;
                    }
                    cache.load_objects(&connection, &schema).await?;
                    let snapshot = cache.snapshot();
                    let Some(objects) = snapshot
                        .schema(&schema)
                        .and_then(|schema| schema.objects.clone())
                    else {
                        return Ok(String::new());
                    };
                    let tables = objects
                        .tables
                        .iter()
                        .map(|table| SchemaObject::Table(table.name.clone()));
                    let routines = objects
                        .routines
                        .iter()
                        .map(|routine| SchemaObject::Routine {
                            name: routine.name.clone(),
                            kind: routine.kind,
                            arguments: routine.arguments.clone(),
                        });
                    tables.chain(routines).collect()
                }
            };
            let mut parts = Vec::new();
            for object in objects {
                match schema::definition(&connection, &schema, &object).await {
                    Ok(text) => parts.push(format!("{};", text.trim_end().trim_end_matches(';'))),
                    Err(error) if error.kind == ErrorKind::ConnectionLost => return Err(error),
                    Err(error) => {
                        let name = match &object {
                            SchemaObject::Table(name) | SchemaObject::Routine { name, .. } => name,
                        };
                        // A comment, which a line break in a name must not end.
                        parts.push(
                            format!("-- {name}: {}", error.message).replace(['\n', '\r'], " "),
                        );
                    }
                }
            }
            Ok(parts.join("\n\n"))
        })
    })
}
