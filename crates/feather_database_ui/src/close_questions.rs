//! What is asked before a console or the project window closes.

use crate::{results_panel::may_drop_changes, session::settle_transactions, store::DatabaseStore};
use feather_database::TransactionState;
use gpui::{App, Entity, EntityId, Task, Window};
use project::Project;
use workspace::feather_close_questions::CloseQuestions;

pub fn init(cx: &mut App) {
    cx.set_global(CloseQuestions {
        before_items: ask_for_items,
        before_project: ask_for_project,
    });
}

fn ask_for_items(items: &[EntityId], window: &mut Window, cx: &mut App) -> Option<Task<bool>> {
    let mut sessions = Vec::new();
    let mut has_changes = false;
    for store in DatabaseStore::all(cx) {
        let store = store.read(cx);
        for console in store.consoles() {
            let console = console.read(cx);
            if let Some(session) = console.session()
                && session.read(cx).transaction() != TransactionState::None
                && console.closes_with(items)
            {
                sessions.push(session.clone());
            }
        }
        // A tab with a result takes its changes with it, and the connection of a table too.
        for view in store.views_of_tabs(items) {
            let view = view.read(cx);
            has_changes |= view.has_changes();
            sessions.extend(view.open_transaction(cx));
        }
    }
    if sessions.is_empty() && !has_changes {
        return None;
    }
    Some(window.spawn(cx, async move |cx| {
        if has_changes && !may_drop_changes(cx).await {
            return false;
        }
        settle_transactions(sessions, cx).await
    }))
}

fn ask_for_project(
    project: &Entity<Project>,
    window: &mut Window,
    cx: &mut App,
) -> Option<Task<bool>> {
    let store = DatabaseStore::existing(project, cx)?;
    let has_changes = store.read(cx).has_unsubmitted_changes(cx);
    let sessions = store.read(cx).open_transactions(None, cx);
    if sessions.is_empty() && !has_changes {
        return None;
    }
    Some(window.spawn(cx, async move |cx| {
        if has_changes && !may_drop_changes(cx).await {
            return false;
        }
        settle_transactions(sessions, cx).await
    }))
}
