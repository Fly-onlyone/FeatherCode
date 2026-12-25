//! Feather: says which files the user made or deleted in Feather, as opposed to an agent, Git or
//! another program, to whoever wants to know.

use gpui::{AnyWindowHandle, App, Entity, Global};
use project::{Project, ProjectPath};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserFileChange {
    Created,
    Deleted,
}

/// Gets the files and the folders, in the window in which the user made the change.
pub struct UserFileListener(
    pub fn(&Entity<Project>, UserFileChange, Vec<ProjectPath>, AnyWindowHandle, &mut App),
);

impl Global for UserFileListener {}

pub fn user_changed_files(
    project: &Entity<Project>,
    change: UserFileChange,
    paths: Vec<ProjectPath>,
    window: AnyWindowHandle,
    cx: &mut App,
) {
    if paths.is_empty() {
        return;
    }
    let Some(listener) = cx
        .try_global::<UserFileListener>()
        .map(|listener| listener.0)
    else {
        return;
    };
    listener(project, change, paths, window, cx);
}
