//! Working copies of a session that no window shows: Feather loads them for the tools, and lets go
//! of them again. The language servers of a closed window are handled the same way.

use crate::{ClosedWindowServers, kept_files};
use anyhow::{Result, anyhow, bail};
use collections::{HashMap, HashSet};
use futures::{
    FutureExt as _,
    future::Shared,
    lock::{Mutex, OwnedMutexGuard},
    select_biased,
};
use gpui::{App, AsyncApp, Entity, EntityId, Global, SharedString, Task, WeakEntity};
use project::{
    LocalProjectFlags, Project,
    project_settings::ProjectSettings,
    trusted_worktrees::{PathTrust, TrustedWorktrees},
};
use settings::Settings as _;
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use workspace::AppState;

/// How long something stays after the last call that used it.
pub(crate) const IDLE_TIME: Duration = Duration::from_secs(10 * 60);
const MAX_LOADED_PROJECTS: usize = 2;
/// How often to look whether a loaded worktree was deleted.
const WORKTREE_CHECK_INTERVAL: Duration = Duration::from_secs(1);

pub(crate) const SERVERS_STOPPED: &str = "The user stopped the language servers of this project in Feather. The tools cannot use them until \
     the user starts them again.";

/// Its error is text, because every call that waits gets it.
type Loading = Shared<Task<Result<Entity<Project>, SharedString>>>;

enum Kept {
    Project {
        root: PathBuf,
        loading: Loading,
        _end_with_worktree: Task<()>,
    },
    Servers(WeakEntity<Project>),
}

struct Keeping {
    id: usize,
    kept: Kept,
    users: Rc<Cell<usize>>,
    last_use: Instant,
    ending: Option<Task<()>>,
}

#[derive(Default)]
struct HostedProjects {
    next_id: usize,
    keepings: Vec<Keeping>,
    changes: HashMap<EntityId, Changes>,
}

#[derive(Clone, Default)]
struct Changes {
    lock: Arc<Mutex<()>>,
    /// What holds the lock, or held it last.
    present: Rc<RefCell<String>>,
}

impl Global for HostedProjects {}

/// As long as a call holds this, what it uses stays.
pub(crate) struct InUse {
    id: usize,
    users: Rc<Cell<usize>>,
    cx: AsyncApp,
}

impl Drop for InUse {
    fn drop(&mut self) {
        self.users.set(self.users.get().saturating_sub(1));
        if self.users.get() == 0 {
            let id = self.id;
            // The app can be borrowed where this is dropped.
            self.cx
                .spawn(async move |cx| cx.update(|cx| became_idle(id, cx)))
                .detach();
        }
    }
}

/// The project for a working copy that no window shows. All sessions share it. The caller has
/// checked that the working copy belongs to `source`, whose user trusts it.
pub(crate) async fn project_of_working_copy(
    root: &Path,
    cx: &mut AsyncApp,
) -> Result<(Entity<Project>, InUse)> {
    let (loading, in_use) = cx.update(|cx| {
        let known = cx
            .default_global::<HostedProjects>()
            .keepings
            .iter()
            .find_map(|keeping| match &keeping.kept {
                Kept::Project {
                    root: other,
                    loading,
                    ..
                } if other == root => Some((keeping.id, loading.clone())),
                _ => None,
            });
        let (id, loading) = match known {
            Some(known) => known,
            None => {
                make_room(cx)?;
                let loading = load(root.to_path_buf(), cx).shared();
                let id = keep(
                    |id, cx| Kept::Project {
                        root: root.to_path_buf(),
                        loading: loading.clone(),
                        _end_with_worktree: end_with_worktree(id, root, cx),
                    },
                    cx,
                );
                (id, loading)
            }
        };
        anyhow::Ok((loading, use_kept(id, cx)?))
    })?;
    match loading.await {
        Ok(project) => Ok((project, in_use)),
        Err(error) => {
            cx.update(|cx| {
                cx.default_global::<HostedProjects>()
                    .keepings
                    .retain(|keeping| keeping.id != in_use.id)
            });
            bail!("Feather could not load {}: {error}", root.display())
        }
    }
}

/// Makes sure that the project starts language servers. A closed window took them with it, and
/// they come back for the tools.
pub(crate) fn use_language_servers(
    project: &Entity<Project>,
    cx: &mut App,
) -> Result<Option<InUse>> {
    let id = cx
        .default_global::<HostedProjects>()
        .keepings
        .iter()
        .find_map(|keeping| match &keeping.kept {
            Kept::Servers(other) if other.entity_id() == project.entity_id() => Some(keeping.id),
            _ => None,
        });
    let lsp_store = project.read(cx).lsp_store();
    if lsp_store.read(cx).starts_language_servers() {
        return id.map(|id| use_kept(id, cx)).transpose();
    }
    let servers = cx.try_global::<ClosedWindowServers>().copied();
    if !servers.is_some_and(|servers| (servers.wake)(project, cx)) {
        bail!(SERVERS_STOPPED);
    }
    let id = match id {
        Some(id) => id,
        None => keep(|_, _| Kept::Servers(project.downgrade()), cx),
    };
    use_kept(id, cx).map(Some)
}

/// Only one call at a time changes the files of a project. `change` completes “still runs”.
pub(crate) async fn begin_change(
    project: &Entity<Project>,
    change: String,
    deadline: Instant,
    cx: &mut AsyncApp,
) -> Result<OwnedMutexGuard<()>> {
    let Changes { lock, present } = cx.update(|cx| {
        let changes = &mut cx.default_global::<HostedProjects>().changes;
        changes.retain(|_, changes| Arc::strong_count(&changes.lock) > 1);
        changes.entry(project.entity_id()).or_default().clone()
    });
    let time_left = deadline.saturating_duration_since(cx.background_executor().now());
    let mut time_is_up = cx.background_executor().timer(time_left).fuse();
    let mut locked = lock.lock_owned().fuse();
    select_biased! {
        guard = locked => {
            *present.borrow_mut() = change;
            Ok(guard)
        }
        _ = time_is_up => bail!(
            "Nothing was changed: {} still runs. Try again later.",
            present.borrow()
        ),
    }
}

fn keep(kept: impl FnOnce(usize, &mut App) -> Kept, cx: &mut App) -> usize {
    let last_use = cx.background_executor().now();
    let hosted = cx.default_global::<HostedProjects>();
    let id = hosted.next_id;
    hosted.next_id += 1;
    let kept = kept(id, cx);
    cx.default_global::<HostedProjects>()
        .keepings
        .push(Keeping {
            id,
            kept,
            users: Rc::default(),
            last_use,
            ending: None,
        });
    id
}

/// Windows does not delete the folder in which a language server runs. So the servers end as soon
/// as someone begins to delete the worktree, also when a call still uses the project.
fn end_with_worktree(id: usize, root: &Path, cx: &mut App) -> Task<()> {
    let Some(app_state) = AppState::try_global(cx) else {
        return Task::ready(());
    };
    let dot_git = root.join(".git");
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor()
                .timer(WORKTREE_CHECK_INTERVAL)
                .await;
            // An error says nothing about the file.
            if let Ok(None) = app_state.fs.metadata(&dot_git).await {
                break;
            }
        }
        cx.update(|cx| {
            let keepings = &mut cx.default_global::<HostedProjects>().keepings;
            if let Some(index) = keepings.iter().position(|keeping| keeping.id == id) {
                let keeping = keepings.remove(index);
                end(keeping, cx);
            }
        });
    })
}

fn use_kept(id: usize, cx: &mut App) -> Result<InUse> {
    let async_cx = cx.to_async();
    let keeping = cx
        .default_global::<HostedProjects>()
        .keepings
        .iter_mut()
        .find(|keeping| keeping.id == id)
        .ok_or_else(|| anyhow!("Feather has just let go of this project. Try again."))?;
    keeping.ending = None;
    keeping.users.set(keeping.users.get() + 1);
    Ok(InUse {
        id,
        users: keeping.users.clone(),
        cx: async_cx,
    })
}

fn became_idle(id: usize, cx: &mut App) {
    let now = cx.background_executor().now();
    let ending = cx.spawn(async move |cx| {
        cx.background_executor().timer(IDLE_TIME).await;
        cx.update(|cx| {
            let keepings = &mut cx.default_global::<HostedProjects>().keepings;
            let index = keepings
                .iter()
                .position(|keeping| keeping.id == id && keeping.users.get() == 0);
            if let Some(index) = index {
                let keeping = keepings.remove(index);
                end(keeping, cx);
            }
        });
    });
    if let Some(keeping) = cx
        .default_global::<HostedProjects>()
        .keepings
        .iter_mut()
        .find(|keeping| keeping.id == id && keeping.users.get() == 0)
    {
        keeping.last_use = now;
        keeping.ending = Some(ending);
    }
}

fn end(keeping: Keeping, cx: &mut App) {
    match keeping.kept {
        Kept::Project { loading, .. } => {
            if let Some(Ok(project)) = loading.peek() {
                kept_files::let_go(project.entity_id(), cx);
                let lsp_store = project.read(cx).lsp_store();
                lsp_store.update(cx, |lsp_store, cx| lsp_store.stop_all_language_servers(cx));
            }
        }
        Kept::Servers(project) => {
            kept_files::let_go(project.entity_id(), cx);
            if let Some(project) = project.upgrade()
                && let Some(servers) = cx.try_global::<ClosedWindowServers>().copied()
            {
                (servers.sleep)(&project, cx);
            }
        }
    }
}

/// Each loaded project has its own language servers, which need much memory.
fn make_room(cx: &mut App) -> Result<()> {
    let keepings = &mut cx.default_global::<HostedProjects>().keepings;
    let loaded = keepings
        .iter()
        .enumerate()
        .filter(|(_, keeping)| matches!(keeping.kept, Kept::Project { .. }))
        .collect::<Vec<_>>();
    if loaded.len() < MAX_LOADED_PROJECTS {
        return Ok(());
    }
    let longest_idle = loaded
        .into_iter()
        .filter(|(_, keeping)| keeping.users.get() == 0)
        .min_by_key(|(_, keeping)| keeping.last_use)
        .map(|(index, _)| index);
    let Some(index) = longest_idle else {
        bail!(
            "Feather has loaded {MAX_LOADED_PROJECTS} other Git worktrees for its tools, and calls \
             use them right now. Try again when those have ended."
        );
    };
    let keeping = keepings.remove(index);
    end(keeping, cx);
    Ok(())
}

fn load(root: PathBuf, cx: &mut App) -> Task<Result<Entity<Project>, SharedString>> {
    let Some(app_state) = AppState::try_global(cx) else {
        return Task::ready(Err("Feather is still starting.".into()));
    };
    cx.spawn(async move |cx| {
        load_project(root, app_state, cx)
            .await
            .map_err(|error| SharedString::from(format!("{error:#}")))
    })
}

async fn load_project(
    root: PathBuf,
    app_state: Arc<AppState>,
    cx: &mut AsyncApp,
) -> Result<Entity<Project>> {
    let project = cx.update(|cx| {
        Project::local(
            app_state.client.clone(),
            app_state.managed_resources.clone(),
            app_state.user_store.clone(),
            app_state.languages.clone(),
            app_state.fs.clone(),
            None,
            LocalProjectFlags {
                init_worktree_trust: false,
                ..Default::default()
            },
            cx,
        )
    });
    // An invisible worktree would skip the check of the trust, and Feather ignores it for symbols
    // and problems.
    let worktree = project
        .update(cx, |project, cx| project.create_worktree(&root, true, cx))
        .await?;
    cx.update(|cx| {
        if ProjectSettings::get_global(cx).session.trust_all_worktrees {
            return;
        }
        // The user trusts the source, which every call checks. Nobody trusted this folder for ever,
        // so the trust must not be saved: it is not when `init_worktree_trust` is off.
        if let Some(trusted) = TrustedWorktrees::try_get_global(cx) {
            let worktree_store = project.read(cx).worktree_store();
            let paths = HashSet::from_iter([PathTrust::Worktree(worktree.read(cx).id())]);
            trusted.update(cx, |trusted, cx| trusted.trust(&worktree_store, paths, cx));
        }
    });
    // The root of a language server depends on the files of the project.
    project
        .read_with(cx, |project, cx| project.wait_for_initial_scan(cx))
        .await;
    Ok(project)
}
