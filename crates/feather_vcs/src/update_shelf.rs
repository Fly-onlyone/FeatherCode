//! Lets uncommitted changes wait on the shelf while Update Project brings the incoming commits.

use crate::{changes::Changes, commit_panel::CommitPanel};
use anyhow::{Result, bail, ensure};
use git::repository::{RepoPath, TrackedChanges};
use git_ui::feather_update::{ShelfRestored, ShelvedChanges, UpdateShelf};
use gpui::{App, AsyncApp, Context, Entity, Task};
use project::git_store::Repository;
use std::time::Duration;
use workspace::Workspace;

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const POLL_COUNT: usize = 100;

pub(crate) fn init(cx: &mut App) {
    cx.set_global(UpdateShelf(shelve_for_update));
}

/// `None` when there is nothing to shelve.
fn shelve_for_update(
    repository: Entity<Repository>,
    description: String,
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Task<Result<Option<ShelvedChanges>>> {
    let Some(panel) = workspace.panel_of_project::<CommitPanel>(cx) else {
        return Task::ready(Err(anyhow::anyhow!("The Commit window is not there.")));
    };
    let changes = panel.read(cx).changes.clone();
    cx.spawn(async move |_, cx| {
        let tracked = known_changes(&changes, &repository, &[], cx).await?;
        if tracked.paths.is_empty() {
            return Ok(None);
        }
        ensure!(
            tracked.partly_staged.is_empty(),
            "The shelf cannot hold which part of the changes in these files is staged. Let them \
             wait in a stash instead, or commit or unstage them first:\n{}",
            names_of(&tracked.partly_staged)
        );
        let set_aside = changes
            .update(cx, |changes, cx| {
                let id = repository.read(cx).id;
                let paths = changes.paths_of(id, &tracked.paths);
                changes.set_aside(&paths, description.clone(), cx)
            })
            .await?;
        Ok(Some(ShelvedChanges::new(description, move |cx| {
            cx.spawn(async move |cx| {
                known_changes(&changes, &repository, &tracked.paths, cx).await?;
                changes
                    .update(cx, |changes, cx| changes.bring_back(set_aside, cx))
                    .await?;
                finish(&repository, tracked.staged, cx).await
            })
        })))
    })
}

/// The changes that Git lists now, once the Commit window knows them too. `shelved` are files that
/// may only be there when they were changed again.
async fn known_changes(
    changes: &Entity<Changes>,
    repository: &Entity<Repository>,
    shelved: &[RepoPath],
    cx: &mut AsyncApp,
) -> Result<TrackedChanges> {
    for _ in 0..POLL_COUNT {
        let tracked = repository.update(cx, |repository, cx| {
            repository.rescan(cx);
            repository.feather_job("read changes", None, |git, environment| async move {
                git.tracked_changes(&environment).await
            })
        });
        let tracked = tracked.await??;
        let unchanged: Vec<RepoPath> = shelved
            .iter()
            .filter(|path| !tracked.paths.contains(path))
            .cloned()
            .collect();
        let id = repository.read_with(cx, |repository, _| repository.id);
        let is_current = changes.read_with(cx, |changes, _| {
            changes.is_current(id, &tracked.paths, &unchanged)
        });
        // A partly staged file can be equal to the last commit, and then nothing lists it. It is
        // refused anyway. Changes only come back when it is known what else has changed.
        if is_current || (shelved.is_empty() && !tracked.partly_staged.is_empty()) {
            return Ok(tracked);
        }
        cx.background_executor().timer(POLL_INTERVAL).await;
    }
    bail!("The changes are still being read. Try again.")
}

/// Stages what was staged before, and looks for conflicts.
async fn finish(
    repository: &Entity<Repository>,
    staged: Vec<RepoPath>,
    cx: &mut AsyncApp,
) -> Result<ShelfRestored> {
    let finished = repository.update(cx, |repository, _| {
        repository.feather_job(
            "finish the update",
            Some("Unshelving".into()),
            move |git, environment| async move {
                // The changes are back by now, and an error must not say anything else.
                let is_staged: Result<bool> = async {
                    if !git.conflicts(&environment).await?.files.is_empty() {
                        return Ok(false);
                    }
                    git.stage_files(&staged, &environment).await?;
                    Ok(true)
                }
                .await;
                Ok(match is_staged {
                    Ok(true) => ShelfRestored::Restored,
                    Ok(false) => ShelfRestored::Conflicts,
                    Err(error) => ShelfRestored::NotStaged(format!("{error:#}")),
                })
            },
        )
    });
    let result = finished.await?;
    repository.update(cx, |repository, cx| repository.rescan(cx));
    result
}

fn names_of(paths: &[RepoPath]) -> String {
    paths
        .iter()
        .map(|path| path.as_unix_str())
        .collect::<Vec<_>>()
        .join("\n")
}
