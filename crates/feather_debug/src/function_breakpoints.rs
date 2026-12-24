//! Function breakpoints are kept beside the line breakpoints of the workspace.

use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, Entity};
use project::debugger::breakpoint_store::{BreakpointStore, FunctionBreakpointEntry};
use util::ResultExt as _;
use workspace::Workspace;

/// Where the function breakpoints of a workspace are kept. `None` for one that is not saved.
pub fn key(workspace: &Workspace, cx: &App) -> Option<String> {
    // A side window has a place of its own in the database, and the breakpoints are the project's.
    let database_id = match workspace.main_workspace() {
        Some(main) => main.read(cx).database_id(),
        None => workspace.database_id(),
    };
    let database_id: i64 = database_id?.into();
    Some(format!("feather_function_breakpoints-{database_id}"))
}

/// Reads the function breakpoints of the workspace, unless some are set already.
pub fn load(workspace: &Workspace, cx: &mut App) {
    let store = workspace.project().read(cx).breakpoint_store();
    if !store.read(cx).function_breakpoints().is_empty() {
        return;
    }
    let Some(key) = key(workspace, cx) else {
        return;
    };
    let Some(text) = KeyValueStore::global(cx).read_kvp(&key).log_err().flatten() else {
        return;
    };
    let Some(entries) = serde_json::from_str::<Vec<FunctionBreakpointEntry>>(&text).log_err()
    else {
        return;
    };
    store.update(cx, |store, cx| store.set_function_breakpoints(entries, cx));
}

/// Sets the function breakpoints and keeps them for the next start.
pub fn set(
    store: &Entity<BreakpointStore>,
    key: Option<String>,
    entries: Vec<FunctionBreakpointEntry>,
    cx: &mut App,
) {
    let text = serde_json::to_string(&entries).log_err();
    store.update(cx, |store, cx| store.set_function_breakpoints(entries, cx));
    if let Some((key, text)) = key.zip(text) {
        let key_value_store = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            key_value_store.write_kvp(key, text).await.log_err();
        })
        .detach();
    }
}
