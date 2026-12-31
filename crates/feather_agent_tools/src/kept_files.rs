//! Keeps the last files of the tools open in their language servers for a while.
//!
//! Feather stops each server without an open file when a setting changes, and it takes the first
//! use of a language for such a change. A server can need minutes to load a big project again.

#[cfg(test)]
mod tests;

use crate::{ToolSession, hosted_projects::IDLE_TIME, open_files::is_unsaved};
use collections::{HashMap, HashSet};
use gpui::{App, AsyncApp, Entity, EntityId, Global, Subscription, Task, WeakEntity};
use language::{Buffer, BufferEvent, DiskState, LanguageServerId};
use project::{Event, Project, WorktreeId, lsp_store::OpenLspBufferHandle};

const MAX_FILES_OF_PROJECT: usize = 8;

#[derive(Default)]
struct KeptFiles {
    projects: HashMap<EntityId, KeptProject>,
    /// How many sessions each project has.
    sessions: HashMap<EntityId, usize>,
}

impl Global for KeptFiles {}

struct KeptProject {
    /// The one that was used last is at the end.
    files: Vec<KeptFile>,
    ending: Task<()>,
    _subscriptions: [Subscription; 2],
}

struct KeptFile {
    file: UsedFile,
    _subscription: Subscription,
}

/// A file that a call has used.
pub(crate) struct UsedFile {
    pub project: WeakEntity<Project>,
    /// The one of the session, which is another one when the file lies in a loaded worktree.
    pub session_project: EntityId,
    pub worktree_id: WorktreeId,
    pub buffer: Entity<Buffer>,
    pub _handle: OpenLspBufferHandle,
}

/// As long as a session has this, the files of its calls may stay open.
pub(crate) struct SessionFiles {
    project: EntityId,
    cx: AsyncApp,
}

impl SessionFiles {
    pub fn new(session: &ToolSession, cx: &mut App) -> Self {
        let project = session.project.entity_id();
        *cx.default_global::<KeptFiles>()
            .sessions
            .entry(project)
            .or_default() += 1;
        Self {
            project,
            cx: cx.to_async(),
        }
    }
}

impl Drop for SessionFiles {
    fn drop(&mut self) {
        let project = self.project;
        // The app can be borrowed where this is dropped.
        self.cx
            .spawn(async move |cx| cx.update(|cx| end_session(project, cx)))
            .detach();
    }
}

fn end_session(project: EntityId, cx: &mut App) {
    let kept = cx.default_global::<KeptFiles>();
    if let Some(count) = kept.sessions.get_mut(&project) {
        *count = count.saturating_sub(1);
        if *count > 0 {
            return;
        }
    }
    kept.sessions.remove(&project);
    for kept in kept.projects.values_mut() {
        kept.files
            .retain(|kept| kept.file.session_project != project);
    }
}

/// Takes over a file at the end of a call. It replaces those that need no other servers.
pub(crate) fn keep(file: UsedFile, cx: &mut App) {
    let Some(project) = file.project.upgrade() else {
        return;
    };
    let project_id = project.entity_id();
    let ending = cx.spawn(async move |cx| {
        cx.background_executor().timer(IDLE_TIME).await;
        cx.update(|cx| let_go(project_id, cx));
    });
    if let Some(kept) = cx
        .default_global::<KeptFiles>()
        .projects
        .get_mut(&project_id)
    {
        kept.ending = ending;
    } else {
        let subscriptions = [
            cx.observe_release(&project, move |_, cx| let_go(project_id, cx)),
            // A file holds its worktree, which watches its folder.
            cx.subscribe(&project, move |_, event: &Event, cx| {
                if let Event::WorktreeRemoved(worktree_id) = event {
                    let_go_of(project_id, |file| file.worktree_id == *worktree_id, cx);
                }
            }),
        ];
        cx.default_global::<KeptFiles>().projects.insert(
            project_id,
            KeptProject {
                files: Vec::new(),
                ending,
                _subscriptions: subscriptions,
            },
        );
    }

    if !may_stay(file.buffer.read(cx)) {
        return;
    }
    let servers = servers_of(&project, &file.buffer, cx);
    if servers.is_empty() {
        return;
    }
    let others = cx
        .default_global::<KeptFiles>()
        .projects
        .get(&project_id)
        .into_iter()
        .flat_map(|kept| &kept.files)
        .map(|kept| kept.file.buffer.clone())
        .collect::<Vec<_>>();
    let replaced = others
        .into_iter()
        .filter(|buffer| {
            *buffer == file.buffer || servers_of(&project, buffer, cx).is_subset(&servers)
        })
        .collect::<HashSet<_>>();
    // The user has the file in an editor when it has unsaved edits, and may drop them there.
    let subscription = cx.subscribe(&file.buffer, move |buffer, _: &BufferEvent, cx| {
        if !may_stay(buffer.read(cx)) {
            let_go_of(project_id, |file| file.buffer == buffer, cx);
        }
    });
    if let Some(kept) = cx
        .default_global::<KeptFiles>()
        .projects
        .get_mut(&project_id)
    {
        kept.files
            .retain(|kept| !replaced.contains(&kept.file.buffer));
        kept.files.push(KeptFile {
            file,
            _subscription: subscription,
        });
        if kept.files.len() > MAX_FILES_OF_PROJECT {
            kept.files.remove(0);
        }
    }
}

/// Closes the files of a project that ends.
pub(crate) fn let_go(project: EntityId, cx: &mut App) {
    cx.default_global::<KeptFiles>().projects.remove(&project);
}

fn let_go_of(project: EntityId, is_meant: impl Fn(&UsedFile) -> bool, cx: &mut App) {
    if let Some(kept) = cx.default_global::<KeptFiles>().projects.get_mut(&project) {
        kept.files.retain(|kept| !is_meant(&kept.file));
    }
}

fn may_stay(buffer: &Buffer) -> bool {
    !is_unsaved(buffer)
        && buffer
            .file()
            .is_some_and(|file| matches!(file.disk_state(), DiskState::Present { .. }))
}

fn servers_of(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &mut App,
) -> HashSet<LanguageServerId> {
    let lsp_store = project.read(cx).lsp_store();
    lsp_store.update(cx, |lsp_store, cx| {
        lsp_store
            .servers_of_file(buffer, cx)
            .into_iter()
            .filter_map(|server| server.live_id)
            .collect()
    })
}
