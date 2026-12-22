//! Feather: questions that crates above this one ask before tabs or the project window close, such
//! as the one about an open transaction of a database.

use crate::ItemHandle;
use gpui::{App, AsyncWindowContext, Entity, EntityId, Global, Task, Window};
use project::Project;

/// Each function gives `None` when there is nothing to ask. `false` keeps everything open.
pub struct CloseQuestions {
    pub before_items: fn(&[EntityId], &mut Window, &mut App) -> Option<Task<bool>>,
    pub before_project: fn(&Entity<Project>, &mut Window, &mut App) -> Option<Task<bool>>,
}

impl Global for CloseQuestions {}

pub(crate) async fn may_close_items(
    items: &[Box<dyn ItemHandle>],
    cx: &mut AsyncWindowContext,
) -> bool {
    let ids: Vec<EntityId> = items.iter().map(|item| item.item_id()).collect();
    let question = cx.update(|window, cx| {
        let ask = cx.try_global::<CloseQuestions>()?.before_items;
        ask(&ids, window, cx)
    });
    // The window is gone when this fails, so nobody can be asked.
    match question.ok().flatten() {
        Some(question) => question.await,
        None => true,
    }
}

pub(crate) async fn may_close_project(
    project: &Entity<Project>,
    cx: &mut AsyncWindowContext,
) -> bool {
    let question = cx.update(|window, cx| {
        let ask = cx.try_global::<CloseQuestions>()?.before_project;
        ask(project, window, cx)
    });
    match question.ok().flatten() {
        Some(question) => question.await,
        None => true,
    }
}
