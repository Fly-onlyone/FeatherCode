//! The database tools: the tree of the data sources, consoles, and the grid with the results.
//!
//! Errors of a database can quote rows, so they are shown in these windows and never go into a log
//! or a notification.

mod close_questions;
mod console;
mod console_dialogs;
mod console_toolbar;
mod copy_dialog;
mod data_editor;
mod data_source_dialog;
mod database_panel;
mod database_settings;
mod diagram_view;
mod export_dialog;
mod import_dialog;
mod password_prompt;
mod pending_changes;
mod result_grid;
mod result_view;
mod results_panel;
mod schema_changes;
mod schema_dialog;
mod session;
mod store;
#[cfg(test)]
mod tests;
mod value_dialog;

use feather_database::{DatabaseError, ErrorKind};
use gpui::{App, AsyncWindowContext, Context, Entity, SharedString, WeakEntity, Window, actions};
use workspace::{Toast, Workspace, notifications::NotificationId};

pub use console_toolbar::ConsoleToolbar;
pub use data_editor::DataEditor;
pub use database_panel::DatabasePanel;
pub use results_panel::ResultsPanel;

use store::DatabaseStore;

/// "1 row", "2 rows".
pub(crate) fn count_of(noun: &str, count: u64) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

actions!(
    feather_database,
    [
        /// Focuses the Database tool window, or hides it when it has the focus.
        ToggleFocus,
        /// Focuses the Database Results tool window, or hides it when it has the focus.
        ToggleResults,
        /// Adds a data source to the project.
        NewDataSource,
        /// Opens the properties of the selected data source.
        EditDataSource,
        /// Removes the selected data source from the project, after a question.
        RemoveDataSource,
        /// Reads the schema of the selected data source, or the shown result, again.
        Refresh,
        /// Opens the rows of the selected table.
        OpenTable,
        /// Opens the console of the selected data source.
        OpenConsole,
        /// Makes another console for the selected data source.
        NewConsole,
        /// Copies the name of the selected object.
        CopyName,
        /// Copies the SQL that makes the selected object.
        CopyDefinition,
        /// Closes all connections of the selected data source.
        Disconnect,
        /// Writes the selected table, or the shown result, into a file.
        Export,
        /// Opens the menu of the selected row.
        OpenContextMenu,
        /// Runs the statement at the cursor, or the selected ones.
        Execute,
        /// Stops the running statement, on the server too.
        CancelStatement,
        /// Commits the open transaction.
        Commit,
        /// Rolls the open transaction back.
        RollBack,
        /// Shows the output of the statements.
        ShowOutput,
        /// Goes to the next tab of the results.
        NextResult,
        /// Goes to the previous tab of the results.
        PreviousResult,
        /// Closes the shown result.
        CloseResult,
        /// Starts to edit the selected cell.
        EditCell,
        /// Takes the typed value over.
        ConfirmCell,
        /// Takes the typed value over and goes on with the next cell.
        ConfirmCellAndEditNext,
        /// Drops the typed value.
        CancelCell,
        /// Sets the selected cells to NULL.
        SetNull,
        /// Sets the selected cells to the default of their columns.
        SetDefault,
        /// Adds a row to the table.
        AddRow,
        /// Marks the selected rows for deletion, or takes the mark away.
        DeleteRows,
        /// Writes the changes into the table.
        SubmitChanges,
        /// Shows the SQL of the changes.
        PreviewChanges,
        /// Drops all changes that are not written yet.
        RevertChanges,
        /// Drops the changes of the selected rows.
        RevertSelectedRows,
        /// Shows the first page of the rows.
        FirstPage,
        /// Shows the page of rows before this one.
        PreviousPage,
        /// Shows the page of rows after this one.
        NextPage,
        /// Shows the last page of the rows.
        LastPage,
        /// Looks for a text on the shown page.
        FindInResult,
        /// Goes to the next cell that holds the searched text.
        FindNext,
        /// Goes to the cell before that holds the searched text.
        FindPrevious,
        /// Opens the statement that makes the selected object.
        GoToDdl,
        /// Puts the columns of the result one below the other, or back side by side.
        ToggleTranspose,
        /// Shows or hides the columns of the selected row on their own.
        ToggleRecordView,
        /// Takes the last step of the changes back.
        UndoChange,
        /// Puts the values of the clipboard into the cells from the selected one on.
        PasteCells,
        /// Adds a copy of the selected rows.
        CloneRow,
        /// Shows the rows that a foreign key leads to from the selected row, either way.
        GoToRelatedRows,
        /// Shows the rows that the selected row points at.
        GoToReferencedRows,
        /// Shows the rows that point at the selected row.
        GoToReferencingRows,
        /// Puts the content of a file into the selected cell.
        LoadFile,
        /// Writes the value of the selected cell into a file.
        SaveValue,
        /// Offers to make a data source, a console or an object of the database.
        NewObject,
        /// Gives the selected object another name.
        RenameObject,
        /// Changes the columns of the selected table.
        ModifyTable,
        /// Removes the selected object from the database, after a question.
        DropObject,
        /// Deletes every row of the selected table, after a question.
        TruncateTable,
        /// Puts the rows of a CSV file into the selected table.
        ImportCsv,
        /// Writes the statements that make the selected object or schema.
        GenerateSql,
        /// Takes the last typed character out of the search of the tree.
        SpeedSearchDelete,
        /// Shows the statements of the data source that ran before.
        QueryHistory,
        /// Shows how the server would run the statement at the cursor.
        ExplainPlan,
        /// Runs the statement at the cursor and shows how the server ran it.
        ExplainAnalyse,
        /// Shows the values of the parameters of the statement at the cursor, to change them.
        ViewParameters,
        /// Copies the selected table into another schema or data source.
        CopyTable,
        /// Draws the tables of the selected schema or table with their foreign keys.
        ShowDiagram,
        /// Writes the diagram into an SVG file.
        ExportDiagram,
        /// Draws the diagram larger.
        DiagramZoomIn,
        /// Draws the diagram smaller.
        DiagramZoomOut,
        /// Selects the next table of the diagram.
        DiagramNextTable,
        /// Selects the table before this one in the diagram.
        DiagramPreviousTable,
        /// Moves the selected table of the diagram, or the picture, to the left.
        DiagramLeft,
        /// Moves the selected table of the diagram, or the picture, to the right.
        DiagramRight,
        /// Moves the selected table of the diagram, or the picture, up.
        DiagramUp,
        /// Moves the selected table of the diagram, or the picture, down.
        DiagramDown,
        /// Reads the tables of the diagram again and arranges them anew.
        ReloadDiagram,
        /// Shows the whole value of the selected cell.
        ShowValue,
        /// Moves the focus to the filter of the result.
        FocusFilter,
        /// Copies the selected cells, separated by tabs.
        CopyCells,
        /// Copies the selected cells as CSV with a header.
        CopyAsCsv,
        /// Copies the selected cells as JSON.
        CopyAsJson,
        /// Copies the selected cells as INSERT statements.
        CopyAsInserts,
        /// Selects the cell above.
        SelectUp,
        /// Selects the cell below.
        SelectDown,
        /// Selects the cell to the left.
        SelectLeft,
        /// Selects the cell to the right.
        SelectRight,
        /// Extends the selection upwards.
        ExtendUp,
        /// Extends the selection downwards.
        ExtendDown,
        /// Extends the selection to the left.
        ExtendLeft,
        /// Extends the selection to the right.
        ExtendRight,
        /// Goes one page up.
        PageUp,
        /// Goes one page down.
        PageDown,
        /// Selects the first cell of the row.
        SelectRowStart,
        /// Selects the last cell of the row.
        SelectRowEnd,
        /// Selects the first cell.
        SelectGridStart,
        /// Selects the last cell.
        SelectGridEnd,
        /// Selects all cells.
        SelectAll,
    ]
);

pub fn init(cx: &mut App) {
    close_questions::init(cx);
    console::init(cx);
    cx.observe_new(|workspace: &mut Workspace, _, cx| {
        let store = DatabaseStore::of_project(workspace.project(), cx);
        // The tool windows are in the main window.
        if !workspace.is_side_window() {
            store.update(cx, |store, _| store.set_workspace(workspace.weak_handle()));
        }
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            if !workspace.toggle_panel_focus::<DatabasePanel>(window, cx) {
                workspace.close_panel::<DatabasePanel>(window, cx);
            }
        });
        workspace.register_action(|workspace, _: &ToggleResults, window, cx| {
            if !workspace.toggle_panel_focus::<ResultsPanel>(window, cx) {
                workspace.close_panel::<ResultsPanel>(window, cx);
            }
        });
        workspace.register_action({
            let store = store.clone();
            move |workspace, _: &NewDataSource, window, cx| {
                data_source_dialog::DataSourceDialog::open(
                    workspace, &store, None, None, window, cx,
                );
            }
        });
        console::register(workspace, &store);
    })
    .detach();
}

/// `Entity::update_in` also for an entity that no window has drawn yet. `None` when the window is
/// gone.
fn update_with_window<T: 'static, R>(
    entity: &Entity<T>,
    cx: &mut AsyncWindowContext,
    update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
) -> Option<R> {
    cx.update(|window, cx| entity.update(cx, |this, cx| update(this, window, cx)))
        .ok()
}

/// The same for a weak handle. `None` also when the entity is gone.
fn update_in<T: 'static, R>(
    entity: &WeakEntity<T>,
    cx: &mut AsyncWindowContext,
    update: impl FnOnce(&mut T, &mut Window, &mut Context<T>) -> R,
) -> Option<R> {
    update_with_window(&entity.upgrade()?, cx, update)
}

struct DatabaseNotice;

/// For Feather's own sentences. What a database says is never shown this way, because
/// notifications are kept.
fn show_notice(
    workspace: &mut Workspace,
    message: impl Into<SharedString>,
    cx: &mut Context<Workspace>,
) {
    let message: SharedString = message.into();
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<DatabaseNotice>(),
            message.to_string(),
        ),
        cx,
    );
}

fn cancelled() -> DatabaseError {
    DatabaseError::new(ErrorKind::Cancelled, "The statement was canceled.")
}

/// The project window went away while something still ran for it.
fn closed() -> DatabaseError {
    DatabaseError::new(ErrorKind::Cancelled, "The project was closed.")
}

/// One line for a list, cut at `limit` characters.
fn one_line(text: &str, limit: usize) -> String {
    let words: Vec<&str> = text.split_whitespace().take(limit).collect();
    let mut line = words.join(" ");
    if let Some((end, _)) = line.char_indices().nth(limit) {
        line.truncate(end);
        line.push('…');
    }
    line
}

/// An error with everything the server said about it, for one of the database windows.
fn describe_error(error: &DatabaseError) -> String {
    let mut text = error.message.clone();
    if let Some(code) = &error.code {
        text.push_str(&format!(" [{code}]"));
    }
    if let Some(detail) = &error.detail {
        text.push_str(&format!("\n{detail}"));
    }
    if let Some(hint) = &error.hint {
        text.push_str(&format!("\n{hint}"));
    }
    text
}
