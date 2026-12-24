//! "Resolve All Simple Conflicts": finds the files whose sides changed different words, resolves them
//! as a whole after the user has seen which ones they are, and brings the conflicts back.

use crate::{
    ConflictsDialog, merge_window,
    versions::{Versions, is_edited_by_hand},
};
use anyhow::{Context as _, Result};
use git::repository::{
    ConflictContents, ConflictVersions, ConflictedFile, ResolvedConflict, StagedVersion,
};
use gpui::{App, AsyncApp, Context, Entity, SharedString, Window};
use notifications::status_toast::StatusToast;
use project::git_store::Repository;
use std::rc::Rc;
use ui::prelude::*;
use util::ResultExt as _;
use workspace::Workspace;

/// A file with its merged text, which is not written yet.
#[derive(Clone)]
pub(crate) struct SolvedFile {
    pub repository: Entity<Repository>,
    pub file: ConflictedFile,
    content: Vec<u8>,
    /// The file as it was when it was solved. Nothing is written over another one.
    working_file: Option<Vec<u8>>,
}

#[derive(Default)]
pub(crate) struct Proposal {
    pub solved: Vec<SolvedFile>,
    /// Files that stay as they are, and why.
    pub others: Vec<(Entity<Repository>, ConflictedFile, &'static str)>,
}

pub(crate) type Resolved = Vec<(Entity<Repository>, ResolvedConflict)>;

/// The merged file, or why somebody has to look at it.
pub(crate) fn solve(contents: &ConflictContents) -> Result<Vec<u8>, &'static str> {
    if is_edited_by_hand(contents) {
        return Err("edited after the conflict");
    }
    let versions = Versions::new(contents).map_err(|_| "not a text on both sides")?;
    if !versions.has_base {
        return Err("both sides added it");
    }
    if versions.has_mixed_line_breaks {
        return Err("mixed line breaks");
    }
    let text = versions
        .three_way
        .resolve_wholly()
        .ok_or("both sides changed the same words")?;
    versions
        .form
        .encode(&text)
        .map_err(|_| "characters that its encoding cannot hold")
}

/// Changes nothing, apart from saving files that are open in an editor.
pub(crate) async fn propose(
    files: Vec<(Entity<Repository>, ConflictedFile)>,
    cx: &mut AsyncApp,
) -> Result<Proposal> {
    let mut proposal = Proposal::default();
    for (repository, file) in files {
        let is_regular = [&file.yours, &file.theirs]
            .into_iter()
            .all(|version| version.as_ref().is_some_and(StagedVersion::is_regular_file));
        if !is_regular {
            proposal
                .others
                .push((repository, file, "not a file on both sides"));
            continue;
        }
        if cx.update(|cx| merge_window::is_open_for(&repository, &file, cx)) {
            proposal
                .others
                .push((repository, file, "open in the merge window"));
            continue;
        }
        let path = file.path.clone();
        repository
            .update(cx, |repository, cx| repository.save_open_files(&[path], cx))
            .await?;
        let versions = repository.update(cx, |repository, _| {
            let file = file.clone();
            repository.feather_job("read conflicts", None, move |git, environment| async move {
                git.conflict_versions(&file, &environment).await
            })
        });
        let ConflictVersions::Loaded(contents) = versions.await?? else {
            proposal.others.push((repository, file, "too long"));
            continue;
        };
        let (solution, contents) = cx
            .background_executor()
            .spawn(async move { (solve(&contents), contents) })
            .await;
        match solution {
            Ok(content) => proposal.solved.push(SolvedFile {
                repository,
                file,
                content,
                working_file: contents.working_file,
            }),
            Err(reason) => proposal.others.push((repository, file, reason)),
        }
    }
    Ok(proposal)
}

/// Writes the solved files. What was done until an error comes back with it.
pub(crate) async fn resolve_all(
    files: Vec<SolvedFile>,
    cx: &mut AsyncApp,
) -> (Resolved, Result<()>) {
    let mut resolved = Resolved::new();
    let mut changed = Vec::new();
    for solved in files {
        let name = solved.file.path.as_unix_str().to_string();
        let repository = solved.repository.clone();
        match resolve_one(solved, cx).await {
            Ok(Some(conflict)) => resolved.push((repository, conflict)),
            Ok(None) => changed.push(name),
            Err(error) => {
                return (
                    resolved,
                    Err(error.context(format!("{name} was not resolved"))),
                );
            }
        }
    }
    let result = if changed.is_empty() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "These files were changed at the same time and stay as they are:\n{}",
            changed.join("\n")
        ))
    };
    (resolved, result)
}

async fn resolve_one(solved: SolvedFile, cx: &mut AsyncApp) -> Result<Option<ResolvedConflict>> {
    let path = solved.file.path.clone();
    solved
        .repository
        .update(cx, |repository, cx| repository.save_open_files(&[path], cx))
        .await
        .context("The open file could not be saved first")?;
    let job = solved.repository.update(cx, |repository, _| {
        repository.feather_job(
            "resolve conflicts",
            Some("Resolving conflicts".into()),
            move |git, environment| async move {
                git.resolve_conflict_for_now(
                    &solved.file,
                    solved.content,
                    solved.working_file,
                    &environment,
                )
                .await
            },
        )
    });
    let result = job.await?;
    solved
        .repository
        .update(cx, |repository, cx| repository.rescan(cx));
    result
}

/// Says what was resolved. The message stays until it is closed, because it is the way back.
pub(crate) fn offer_way_back(
    workspace: &mut Workspace,
    resolved: Rc<Resolved>,
    cx: &mut Context<Workspace>,
) {
    let handle = cx.weak_entity();
    let text = format!("Resolved the conflicts of {}", count_files(resolved.len()));
    let toast = StatusToast::new(text, cx, |this, _| {
        this.icon(
            Icon::new(IconName::GitMergeConflict)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
        .auto_dismiss(false)
        .dismiss_button(true)
        .action("Undo", move |window, cx| {
            handle
                .update(cx, |_, cx| bring_back(resolved.clone(), window, cx))
                .log_err();
        })
    });
    workspace.toggle_status_toast(toast, cx);
}

/// Brings the conflicts back and shows them. A file that changed since then stays as it is.
pub(crate) fn bring_back(resolved: Rc<Resolved>, window: &mut Window, cx: &mut Context<Workspace>) {
    cx.spawn_in(window, async move |workspace, cx| {
        let mut problems = Vec::new();
        for (repository, conflict) in resolved.iter() {
            let conflict = conflict.clone();
            let path = conflict.file.path.clone();
            let restored: Result<()> = async {
                repository
                    .update(cx, |repository, cx| repository.save_open_files(&[path], cx))
                    .await?;
                repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            "bring conflicts back",
                            Some("Undoing".into()),
                            move |git, environment| async move {
                                git.restore_conflict(&conflict, &environment).await
                            },
                        )
                    })
                    .await?
            }
            .await;
            if let Err(error) = restored {
                problems.push(format!("{error:#}"));
            }
            repository.update(cx, |repository, cx| repository.rescan(cx));
        }
        workspace.update_in(cx, |workspace, window, cx| {
            if problems.len() < resolved.len() {
                ConflictsDialog::show(workspace, window, cx);
            }
            if !problems.is_empty() {
                workspace.show_error(problems.join("\n"), cx);
            }
        })
    })
    .detach_and_log_err(cx);
}

pub(crate) fn count_files(count: usize) -> String {
    match count {
        1 => "1 file".to_string(),
        count => format!("{count} files"),
    }
}

/// The name of a file in a list, with its repository when there are several.
pub(crate) fn name_of(
    repository: Option<&Entity<Repository>>,
    file: &ConflictedFile,
    cx: &App,
) -> SharedString {
    match repository {
        Some(repository) => format!(
            "{}/{}",
            repository.read(cx).display_name(),
            file.path.as_unix_str()
        )
        .into(),
        None => file.path.as_unix_str().to_string().into(),
    }
}
