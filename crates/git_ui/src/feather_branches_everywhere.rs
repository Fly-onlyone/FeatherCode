//! What happens to a branch in all repositories that have it: in one after the other, until one of
//! them refuses. The user then hears where it was done and where not.

use crate::{
    feather_branch_tree::Group,
    feather_branches::BranchCommand,
    feather_git_actions::{
        Finished, GitActions, UpdateGitActions as _, ask, ask_git, commits_are, name_files,
        run_operation,
    },
    feather_log_repositories::LogRepository,
    feather_update::{remembered_method, remembered_place},
};
use anyhow::{Result, bail, ensure};
use git::{
    feather_operations::{
        GitOperation, GitRequest, GitResponse, OperationOutcome, short_reference,
    },
    repository::{Branch, FetchOptions},
};
use gpui::{App, AsyncWindowContext, Context, PromptLevel, SharedString, WeakEntity, Window};

fn branch_in(repository: &LogRepository, reference: &str, cx: &App) -> Option<Branch> {
    repository
        .entity
        .read(cx)
        .branch_list
        .iter()
        .find(|branch| branch.ref_name.as_str() == reference)
        .cloned()
}

fn is_checked_out(repository: &LogRepository, reference: &str, cx: &App) -> bool {
    repository
        .entity
        .read(cx)
        .branch
        .as_ref()
        .is_some_and(|branch| branch.ref_name.as_str() == reference)
}

/// The actions on a branch or a tag in all of these repositories. The others need a decision for each
/// repository, so they are only offered there.
pub(crate) fn commands_everywhere(
    reference: &str,
    repositories: &[LogRepository],
    cx: &App,
) -> Vec<(BranchCommand, String)> {
    let kind = Group::of(reference);
    let heads = repositories
        .iter()
        .filter(|repository| is_checked_out(repository, reference, cx))
        .count();
    let mut commands = Vec::new();
    if kind != Some(Group::Tags) && heads < repositories.len() {
        commands.push((BranchCommand::Checkout, "Checkout".to_string()));
    }
    commands.push((
        BranchCommand::NewBranch,
        format!("New Branch from {}…", short_reference(reference)),
    ));
    if kind == Some(Group::Local) {
        let has_upstreams = repositories.iter().all(|repository| {
            branch_in(repository, reference, cx).is_some_and(|branch| branch.upstream.is_some())
        });
        if has_upstreams && heads == repositories.len() {
            commands.push((BranchCommand::Update, "Update".to_string()));
        }
        commands.push((BranchCommand::Rename, "Rename…".to_string()));
        if heads == 0 {
            commands.push((BranchCommand::Delete, "Delete".to_string()));
        }
    }
    commands
}

pub(crate) fn run_everywhere(
    actions: &mut GitActions,
    command: BranchCommand,
    reference: SharedString,
    repositories: Vec<LogRepository>,
    window: &mut Window,
    cx: &mut Context<GitActions>,
) {
    if !commands_everywhere(&reference, &repositories, cx)
        .iter()
        .any(|(offered, _)| *offered == command)
    {
        // A branch can be gone, or checked out, since the menu was opened.
        return;
    }
    let name = short_reference(&reference).to_string();
    match command {
        BranchCommand::Checkout => {
            let steps = repositories
                .into_iter()
                .filter(|repository| !is_checked_out(repository, &reference, cx))
                .map(|repository| {
                    let operation = GitOperation::CheckOutBranch {
                        reference: reference.to_string(),
                    };
                    (repository, operation)
                })
                .collect();
            let done = format!("Checked out {name} in all repositories");
            actions.run_steps("checkout", done, steps, window, cx);
        }
        BranchCommand::NewBranch => {
            actions.create_branch_everywhere(
                reference.to_string(),
                &name,
                repositories,
                window,
                cx,
            );
        }
        BranchCommand::Update => {
            let method = remembered_method(cx);
            let place = remembered_place(&actions.project, cx);
            let repositories = repositories
                .into_iter()
                .map(|repository| repository.entity)
                .collect();
            actions.update_project(method, place, repositories, window, cx);
        }
        BranchCommand::Rename => actions.rename_everywhere(name, repositories, window, cx),
        BranchCommand::Delete => actions.delete_everywhere(name, repositories, window, cx),
        _ => {}
    }
}

/// Refuses a name that one of the repositories has already, before anything happens in the others.
fn ensure_is_new(name: &str, repositories: &[LogRepository], cx: &App) -> Result<()> {
    let reference = format!("refs/heads/{name}");
    let places = repositories
        .iter()
        .filter(|repository| branch_in(repository, &reference, cx).is_some())
        .map(|repository| repository.name.as_str())
        .collect::<Vec<_>>();
    ensure!(
        places.is_empty(),
        "{name} exists already in {}",
        places.join(", ")
    );
    Ok(())
}

impl GitActions {
    fn run_steps(
        &mut self,
        name: &'static str,
        done: String,
        steps: Vec<(LogRepository, GitOperation)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((first, _)) = steps.first() else {
            return;
        };
        let first = first.entity.clone();
        let actions = cx.weak_entity();
        self.perform(name, first, window, cx, async move |_, cx| {
            run_steps(&actions, name, done, steps, cx).await
        });
    }

    pub(crate) fn create_branch_everywhere(
        &mut self,
        start: String,
        label: &str,
        repositories: Vec<LogRepository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.are_available(cx) {
            return;
        }
        let actions = cx.weak_entity();
        self.show_name_form(
            format!("New Branch from {label} in All Repositories"),
            "Branch name",
            String::new(),
            vec!["Create and Check Out", "Create"],
            move |name, button, window, cx| {
                ensure_is_new(&name, &repositories, cx)?;
                let steps = repositories
                    .iter()
                    .map(|repository| {
                        let operation = GitOperation::CreateBranch {
                            name: name.clone(),
                            start: start.clone(),
                            check_out: button == 0,
                        };
                        (repository.clone(), operation)
                    })
                    .collect();
                let done = format!("Created {name} in all repositories");
                actions.update(cx, |this, cx| {
                    this.run_steps("branch", done, steps, window, cx);
                })
            },
            window,
            cx,
        );
    }

    fn rename_everywhere(
        &mut self,
        name: String,
        repositories: Vec<LogRepository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.are_available(cx) {
            return;
        }
        let actions = cx.weak_entity();
        self.show_name_form(
            format!("Rename {name} in All Repositories"),
            "New name",
            name.clone(),
            vec!["Rename"],
            move |new_name, _, window, cx| {
                if new_name == name {
                    return Ok(());
                }
                ensure_is_new(&new_name, &repositories, cx)?;
                let steps = repositories
                    .iter()
                    .map(|repository| {
                        let operation = GitOperation::RenameBranch {
                            name: name.clone(),
                            new_name: new_name.clone(),
                        };
                        (repository.clone(), operation)
                    })
                    .collect();
                let done = format!("Renamed {name} to {new_name} in all repositories");
                actions.update(cx, |this, cx| {
                    this.run_steps("rename", done, steps, window, cx);
                })
            },
            window,
            cx,
        );
    }

    fn delete_everywhere(
        &mut self,
        name: String,
        repositories: Vec<LogRepository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = repositories.first() else {
            return;
        };
        let first = first.entity.clone();
        let actions = cx.weak_entity();
        self.perform("delete", first, window, cx, async move |_, cx| {
            let mut warnings = Vec::new();
            for repository in &repositories {
                let request = GitRequest::BranchDeletionPreview { name: name.clone() };
                let GitResponse::BranchDeletionPreview(preview) =
                    ask_git(&repository.entity, request, cx).await?
                else {
                    bail!("Git answered another question");
                };
                if preview.is_merged {
                    continue;
                }
                warnings.push(match preview.lost_commits {
                    0 => format!(
                        "{}: not merged, but other branches or tags have all of its commits.",
                        repository.name
                    ),
                    count => format!(
                        "{}: not merged. {} on no other branch and will be lost.",
                        repository.name,
                        commits_are(count)
                    ),
                });
            }
            if !warnings.is_empty() {
                let title = format!("Delete {name} in all repositories?");
                if !ask(&title, &warnings.join("\n"), "Delete", cx).await? {
                    return Ok(Finished::Nothing);
                }
            }
            let done = format!("Deleted {name} in all repositories");
            let steps = repositories
                .into_iter()
                .map(|repository| {
                    let operation = GitOperation::DeleteBranch {
                        name: name.clone(),
                        // The question above was about just that.
                        even_if_unmerged: true,
                    };
                    (repository, operation)
                })
                .collect();
            run_steps(&actions, "delete", done, steps, cx).await
        });
    }

    /// Fetches all remotes of these repositories. One that does not answer keeps the others from
    /// nothing.
    pub(crate) fn fetch_everywhere(
        &mut self,
        repositories: Vec<LogRepository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let Some(first) = repositories.first() else {
            return;
        };
        let first = first.entity.clone();
        let actions = cx.weak_entity();
        self.perform("fetch", first, window, cx, async move |_, cx| {
            let mut problems = Vec::new();
            for repository in repositories {
                let askpass = actions.update_where_begun(cx, |this, window, cx| {
                    let operation = format!("git fetch --all in {}", repository.name);
                    this.askpass_delegate(operation.into(), window, cx)
                })?;
                let fetch = repository.entity.update(cx, |repository, cx| {
                    repository.fetch(FetchOptions::All, Some(askpass), cx)
                });
                let problem = match fetch.await {
                    Ok(Ok(_)) => continue,
                    Ok(Err(error)) => format!("{error:#}"),
                    Err(_) => "The fetch was dropped.".to_string(),
                };
                problems.push(format!("{}: {}", repository.name, problem.trim()));
            }
            if problems.is_empty() {
                return Finished::message("Fetched all remotes");
            }
            actions.update_where_begun(cx, |this, window, cx| {
                this.explain(
                    PromptLevel::Warning,
                    "Not every repository could be fetched",
                    &problems.join("\n\n"),
                    window,
                    cx,
                );
            })?;
            Ok(Finished::Nothing)
        });
    }
}

async fn run_steps(
    actions: &WeakEntity<GitActions>,
    name: &'static str,
    done: String,
    steps: Vec<(LogRepository, GitOperation)>,
    cx: &mut AsyncWindowContext,
) -> Result<Finished> {
    let mut finished = Vec::new();
    let mut steps = steps.into_iter();
    while let Some((repository, operation)) = steps.next() {
        let reason = match run_operation(&repository.entity, operation, cx).await {
            Ok(OperationOutcome::Done { .. }) => {
                finished.push(repository.name.to_string());
                continue;
            }
            Ok(OperationOutcome::WouldOverwrite { files, .. }) => format!(
                "Git would overwrite your uncommitted changes in:\n{}",
                name_files(&files)
            ),
            Ok(OperationOutcome::Stopped { message, .. }) => message,
            Ok(OperationOutcome::StillInConflict { files }) => {
                format!("Some files have conflicts:\n{}", name_files(&files))
            }
            Err(error) => format!("{error:#}"),
        };
        let place = repository.name;
        let left = std::iter::once(place.to_string())
            .chain(steps.map(|(repository, _)| repository.name.to_string()))
            .collect::<Vec<_>>()
            .join(", ");
        let detail = if finished.is_empty() {
            format!("{reason}\n\nNothing was changed in any repository.")
        } else {
            format!(
                "{reason}\n\nDone in: {}\nNot done in: {left}",
                finished.join(", ")
            )
        };
        actions.update_where_begun(cx, |this, window, cx| {
            this.explain(
                PromptLevel::Warning,
                &format!("The {name} did not work in {place}"),
                &detail,
                window,
                cx,
            );
        })?;
        return Ok(Finished::Nothing);
    }
    Finished::message(done)
}
