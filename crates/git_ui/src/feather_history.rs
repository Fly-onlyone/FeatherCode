//! Editing commits from the log: another message, fewer commits, one commit out of several. Every
//! edit ends with a notification that takes it back.

use crate::{
    feather_fields_modal::{FieldsModal, ModalField, open_after_menu},
    feather_git_actions::{
        Finished, GitActions, UpdateGitActions as _, ask, count_commits, current_branch_name,
        save_unsaved_files, stopped_operation,
    },
    feather_git_window::git_actions,
    feather_history_rebase::RebaseDialog,
    git_graph::{GitGraph, handler},
    git_panel::feather_commit_window::uses_commit_window,
};
use anyhow::{Result, anyhow, bail};
use collections::HashMap;
use editor::Editor;
use git::{
    Oid,
    feather_operations::OperationOutcome,
    repository::{
        EditableHistory, HistoryChange, HistoryEdit, HistoryOutcome, RepoPath, joined_message,
    },
};
use gpui::{
    Action, App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, PromptLevel, ScrollHandle, SharedString, Stateful, Subscription, Task, WeakEntity,
    Window, actions,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use notifications::status_toast::StatusToast;
use project::{
    Project,
    git_store::{GitStore, GitStoreEvent, Repository, RepositoryEvent, RepositoryId},
};
use std::{path::PathBuf, sync::Arc, time::Duration};
use ui::{
    Checkbox, ContextMenu, ContextMenuEntry, DocumentationSide, Metrics, WithScrollbar as _,
    field_shape, focus_ring_color, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};
use zed_actions::feather_history::{KeepUndoneCommit, WriteCommitMessage};

#[cfg(test)]
pub(crate) mod tests;

actions!(
    git_graph,
    [
        /// Changes the message of the selected commit.
        EditCommitMessage,
        /// Commits changes that a rebase later puts into the selected commit.
        FixupCommit,
        /// Like a fixup, with a message that is added to the one of the selected commit.
        SquashIntoCommit,
        /// Makes one commit of the selected ones.
        SquashCommits,
        /// Removes the selected commits from the branch.
        DropCommits,
        /// Takes the last commit back and keeps its changes in the files.
        UndoCommit,
        /// Puts some files of the selected commit into a commit of their own.
        ExtractChanges,
        /// Opens the dialog that rebases from the selected commit on.
        RebaseFromHere,
        /// Ticks the selected file of a list, or takes the tick away.
        ToggleChosenFile,
    ]
);

const NOTHING_CHANGED: &str = "Nothing changed";

/// Which commits of the opened repositories can be edited, and the rebases that wait.
pub(crate) struct HistoryEdits {
    git_store: Entity<GitStore>,
    histories: HashMap<RepositoryId, Result<Arc<EditableHistory>, SharedString>>,
    loads: HashMap<RepositoryId, Task<()>>,
    /// Where the branch was before a rebase that waits now.
    waiting: HashMap<RepositoryId, String>,
    _subscription: Subscription,
}

pub(crate) struct RebaseFinished {
    repository: Entity<Repository>,
    change: HistoryChange,
}

impl EventEmitter<RebaseFinished> for HistoryEdits {}

impl HistoryEdits {
    pub(crate) fn new(git_store: Entity<GitStore>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&git_store, |this, git_store, event, cx| match event {
            GitStoreEvent::RepositoryUpdated(
                repository_id,
                RepositoryEvent::HeadChanged | RepositoryEvent::BranchListChanged,
                _,
            ) if this.loads.contains_key(repository_id) => {
                // One change of the repository comes as several events.
                const DELAY: Duration = Duration::from_millis(100);

                let repository = git_store
                    .read(cx)
                    .repositories()
                    .get(repository_id)
                    .cloned();
                if let Some(repository) = repository {
                    this.load(repository, DELAY, cx);
                }
            }
            GitStoreEvent::RepositoryRemoved(repository_id) => {
                this.histories.remove(repository_id);
                this.loads.remove(repository_id);
                this.waiting.remove(repository_id);
            }
            _ => {}
        });
        Self {
            git_store,
            histories: HashMap::default(),
            loads: HashMap::default(),
            waiting: HashMap::default(),
            _subscription: subscription,
        }
    }

    /// Reads which commits can be edited, now and after every change.
    pub(crate) fn watch(&mut self, repository_id: RepositoryId, cx: &mut Context<Self>) {
        if self.loads.contains_key(&repository_id) {
            return;
        }
        let repository = self
            .git_store
            .read(cx)
            .repositories()
            .get(&repository_id)
            .cloned();
        if let Some(repository) = repository {
            self.load(repository, Duration::ZERO, cx);
        }
    }

    fn load(&mut self, repository: Entity<Repository>, delay: Duration, cx: &mut Context<Self>) {
        let id = repository.read(cx).id;
        let load = cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let history = repository
                .update(cx, |repository, cx| read_history(repository, cx))
                .await;
            let is_waiting = !matches!(&history, Ok(history) if history.unfinished.is_none());
            let previous = this
                .update(cx, |this, cx| {
                    this.histories.insert(
                        id,
                        history
                            .map(Arc::new)
                            .map_err(|error| error.to_string().into()),
                    );
                    cx.notify();
                    this.waiting.get(&id).cloned()
                })
                .ok()
                .flatten();
            let Some(previous) = previous.filter(|_| !is_waiting) else {
                return;
            };
            let finished = repository
                .update(cx, |repository, cx| {
                    repository.feather_question(
                        |git, environment| async move {
                            git.finished_rebase(&previous, &environment).await
                        },
                        cx,
                    )
                })
                .await;
            // An error means that the rebase waits again.
            let Ok(change) = finished else {
                return;
            };
            this.update(cx, |this, cx| {
                this.waiting.remove(&id);
                if let Some(change) = change {
                    cx.emit(RebaseFinished { repository, change });
                }
            })
            .ok();
        });
        self.loads.insert(id, load);
    }

    /// Why one of these commits cannot be edited. `None` also while that is not known yet, because
    /// it is checked again before anything happens.
    fn refusal(&self, repository_id: RepositoryId, commits: &[Oid]) -> Option<SharedString> {
        match self.histories.get(&repository_id)? {
            Ok(history) => refusal_of(history, commits).map(Into::into),
            Err(error) => Some(error.clone()),
        }
    }

    fn head(&self, repository_id: RepositoryId) -> Option<&str> {
        self.histories
            .get(&repository_id)?
            .as_ref()
            .ok()?
            .head
            .as_deref()
    }
}

fn read_history(
    repository: &Repository,
    cx: &Context<Repository>,
) -> Task<Result<EditableHistory>> {
    repository.feather_question(
        |git, environment| async move { git.editable_history(&environment).await },
        cx,
    )
}

fn refusal_of(history: &EditableHistory, commits: &[Oid]) -> Option<String> {
    commits
        .iter()
        .find_map(|commit| history.refusal(&commit.to_string()))
}

fn hashes_of(commits: &[Oid]) -> Vec<String> {
    commits.iter().map(Oid::to_string).collect()
}

/// The second half of "Commit and Rebase": puts the commit that was just made into its target.
pub(crate) fn rebase_into_target(
    workspace: &mut Workspace,
    repository: Entity<Repository>,
    target: String,
    commit: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(actions) = git_actions(workspace, cx) {
        actions.update(cx, |actions, cx| {
            actions.put_last_commit_into(target, commit, repository, window, cx);
        });
    }
}

impl GitActions {
    /// Reads the commits, and opens something with them when all of `commits` can be edited.
    fn with_history(
        &mut self,
        commits: Vec<Oid>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
        open: impl FnOnce(
            &mut Self,
            Arc<EditableHistory>,
            Entity<Repository>,
            &mut Window,
            &mut Context<Self>,
        ) + 'static,
    ) {
        if self.is_running() || !self.are_available(cx) || commits.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let history = repository
                .update(cx, |repository, cx| read_history(repository, cx))
                .await
                .and_then(|history| match refusal_of(&history, &commits) {
                    Some(refusal) => Err(anyhow!(refusal)),
                    None => Ok(history),
                });
            this.update_where_begun(cx, |this, window, cx| match history {
                Ok(history) => open(this, Arc::new(history), repository, window, cx),
                Err(error) => this.explain(
                    PromptLevel::Warning,
                    "This commit cannot be edited",
                    &format!("{error:#}"),
                    window,
                    cx,
                ),
            })
            .ok();
        })
        .detach();
    }

    /// Runs an edit that the user has decided on.
    pub(crate) fn edit_history(
        &mut self,
        done: impl Into<SharedString>,
        edit: Result<HistoryEdit>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = done.into();
        let project = self.project.clone();
        let actions = cx.weak_entity();
        self.perform(
            "rebase",
            repository,
            window,
            cx,
            async move |repository, cx| {
                run_edit(project, &actions, repository, edit?, done, cx).await
            },
        );
    }

    pub(crate) fn edit_commit_message(
        &mut self,
        commit: Oid,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_history(
            vec![commit],
            repository,
            window,
            cx,
            move |this, history, repository, window, cx| {
                let sha = commit.to_string();
                let Some(details) = history.commit(&sha) else {
                    return;
                };
                let old_message = details.message.clone();
                let modal = CommitMessage {
                    title: "Edit Commit Message".into(),
                    description: format!(
                        "Edit message for commit {} by {}",
                        details.short_sha(),
                        details.author_name
                    )
                    .into(),
                    button: "OK",
                    text: old_message.clone(),
                    files: Vec::new(),
                };
                let history = history.clone();
                this.ask_for_message(
                    modal,
                    move |this, message, _, window, cx| {
                        if message.trim() == old_message.trim() {
                            return;
                        }
                        let edit = history.reword(&sha, message);
                        this.edit_history("Commit message changed", edit, repository, window, cx);
                    },
                    window,
                    cx,
                );
            },
        );
    }

    /// The newest commit comes first.
    pub(crate) fn squash_commits(
        &mut self,
        commits: Vec<Oid>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if commits.len() < 2 {
            return;
        }
        self.with_history(
            commits.clone(),
            repository,
            window,
            cx,
            move |this, history, repository, window, cx| {
                let shas = hashes_of(&commits);
                let message = joined_message(
                    history
                        .commits
                        .iter()
                        .rev()
                        .filter(|commit| shas.contains(&commit.sha))
                        .map(|commit| commit.message.as_str()),
                );
                let modal = CommitMessage {
                    title: "Squashed Commit Message".into(),
                    description: "Edit message for squashed commit".into(),
                    button: "Squash",
                    text: message,
                    files: Vec::new(),
                };
                this.ask_for_message(
                    modal,
                    move |this, message, _, window, cx| {
                        let edit = history.squash(&shas, message);
                        this.edit_history("Commits squashed", edit, repository, window, cx);
                    },
                    window,
                    cx,
                );
            },
        );
    }

    pub(crate) fn drop_commits(
        &mut self,
        commits: Vec<Oid>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_history(
            commits.clone(),
            repository,
            window,
            cx,
            move |this, history, repository, window, cx| {
                const MOST_NAMED_COMMITS: usize = 10;

                let shas = hashes_of(&commits);
                let mut names = shas
                    .iter()
                    .filter_map(|sha| history.commit(sha))
                    .take(MOST_NAMED_COMMITS)
                    .map(|commit| format!("• {} {}", commit.short_sha(), commit.subject()))
                    .collect::<Vec<_>>()
                    .join("\n");
                if shas.len() > MOST_NAMED_COMMITS {
                    names.push_str(&format!("\n… and {} more", shas.len() - MOST_NAMED_COMMITS));
                }
                let count = count_commits(shas.len());
                let title = format!(
                    "Drop {count} from {}{}?",
                    current_branch_name(&repository, cx),
                    this.place_of(&repository, cx)
                );
                let project = this.project.clone();
                let actions = cx.weak_entity();
                this.perform(
                    "rebase",
                    repository,
                    window,
                    cx,
                    async move |repository, cx| {
                        let detail = format!("Their changes leave the files too:\n{names}");
                        if !ask(&title, &detail, "Drop", cx).await? {
                            return Ok(Finished::Nothing);
                        }
                        let edit = history.drop_commits(&shas)?;
                        let done = format!("Dropped {count}").into();
                        run_edit(project, &actions, repository, edit, done, cx).await
                    },
                );
            },
        );
    }

    /// Opens the Commit window for a commit that a later rebase puts into `commit`.
    pub(crate) fn write_fixup(
        &mut self,
        mark: &'static str,
        commit: Oid,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_history(
            vec![commit],
            repository,
            window,
            cx,
            move |_, history, repository, window, cx| {
                if let Some(commit) = history.commit(&commit.to_string()) {
                    let write = WriteCommitMessage {
                        message: format!("{mark}! {}", commit.subject()),
                        repository_id: repository.read(cx).id.to_proto(),
                        target: commit.sha.clone(),
                    };
                    window.dispatch_action(write.boxed_clone(), cx);
                }
            },
        );
    }

    /// Puts the last commit into an earlier one. When that is not possible, the commit stays as it
    /// is, and the message says why.
    fn put_last_commit_into(
        &mut self,
        target: String,
        commit: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let short_commit = commit.get(..8).unwrap_or(&commit).to_string();
        if let Some(running) = self.running() {
            self.explain(
                PromptLevel::Warning,
                "The commit is made, but not rebased",
                &format!(
                    "Wait for the {running}, then squash {short_commit} into its commit in the log."
                ),
                window,
                cx,
            );
            return;
        }
        let project = self.project.clone();
        let actions = cx.weak_entity();
        self.perform(
            "rebase",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let put = async {
                    let history = repository
                        .update(cx, |repository, cx| read_history(repository, cx))
                        .await?;
                    let edit = history.put_into(&target, &commit)?;
                    let done = match history.commit(&target) {
                        Some(target) => format!("Put {short_commit} into \"{}\"", target.subject()),
                        None => format!("Put {short_commit} into its commit"),
                    };
                    run_edit(project, &actions, repository, edit, done.into(), cx).await
                };
                let error = match put.await {
                    Ok(finished) => return Ok(finished),
                    Err(error) => error,
                };
                actions.update_where_begun(cx, |this, window, cx| {
                    this.explain(
                        PromptLevel::Warning,
                        "The commit is made, but not rebased",
                        &format!("{short_commit} stays the last commit. {error:#}"),
                        window,
                        cx,
                    );
                })?;
                Ok(Finished::Nothing)
            },
        );
    }

    pub(crate) fn undo_commit(
        &mut self,
        commit: Oid,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_history(
            vec![commit],
            repository,
            window,
            cx,
            move |this, history, repository, window, cx| {
                let sha = commit.to_string();
                let Some(details) = history.commit(&sha) else {
                    return;
                };
                let message = details.message.clone();
                if !uses_commit_window(this.project.read(cx), cx) {
                    this.undo_commit_into(sha, message, None, repository, window, cx);
                    return;
                }
                let title = format!("Undo Commit \"{}\"", details.subject());
                let actions = cx.weak_entity();
                open_after_menu(
                    this.workspace_for(window, cx),
                    move |workspace, window, cx| {
                        workspace.toggle_modal(window, cx, |window, cx| {
                            FieldsModal::new(
                                title,
                                vec![ModalField {
                                    label: "Changelist for the changes, an existing or a new one",
                                    placeholder: "The active changelist",
                                    initial_text: String::new(),
                                }],
                                vec!["Undo Commit"],
                                move |texts, _, window, cx| {
                                    let changelist =
                                        texts.first().filter(|name| !name.is_empty()).cloned();
                                    actions.update(cx, |actions, cx| {
                                        actions.undo_commit_into(
                                            sha.clone(),
                                            message.clone(),
                                            changelist,
                                            repository.clone(),
                                            window,
                                            cx,
                                        );
                                    })
                                },
                                window,
                                cx,
                            )
                        });
                    },
                    window,
                    cx,
                );
            },
        );
    }

    fn undo_commit_into(
        &mut self,
        sha: String,
        message: String,
        changelist: Option<String>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = cx.weak_entity();
        self.perform(
            "undo",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let (change, paths) = repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            "feather_undo_commit",
                            Some("undoing the last commit".into()),
                            move |git, environment| async move {
                                git.undo_last_commit(&sha, &environment).await
                            },
                        )
                    })
                    .await??;
                actions.update_where_begun(cx, |this, window, cx| {
                    let paths = repository.update(cx, |repository, cx| {
                        repository.rescan(cx);
                        paths
                            .iter()
                            .map(|path| repository.repo_path_to_abs_path(path))
                            .collect::<Vec<PathBuf>>()
                    });
                    this.offer_undo("Undo commit successful".into(), change, &repository, cx);
                    let keep = KeepUndoneCommit {
                        paths,
                        changelist,
                        message,
                    };
                    window.dispatch_action(keep.boxed_clone(), cx);
                })?;
                Ok(Finished::Nothing)
            },
        );
    }

    pub(crate) fn extract_changes(
        &mut self,
        commit: Oid,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extract_with_chosen(commit, Vec::new(), repository, window, cx);
    }

    /// Opens the dialog with these files ticked.
    fn extract_with_chosen(
        &mut self,
        commit: Oid,
        chosen: Vec<RepoPath>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_history(
            vec![commit],
            repository,
            window,
            cx,
            move |_, history, repository, window, cx| {
                cx.spawn_in(window, async move |this, cx| {
                    let sha = commit.to_string();
                    let files = repository
                        .update(cx, |repository, cx| {
                            let sha = sha.clone();
                            repository.feather_question(
                                |git, environment| async move {
                                    git.changed_paths(&sha, &environment).await
                                },
                                cx,
                            )
                        })
                        .await;
                    this.update_where_begun(cx, |this, window, cx| {
                        let files: Vec<(RepoPath, bool)> = match files {
                            Ok(files) => files
                                .into_iter()
                                .map(|file| {
                                    let is_chosen = chosen.contains(&file);
                                    (file, is_chosen)
                                })
                                .collect(),
                            Err(error) => {
                                this.report_error("rebase", error, window, cx);
                                return;
                            }
                        };
                        this.choose_extracted_files(sha, files, history, repository, window, cx);
                    })
                    .ok();
                })
                .detach();
            },
        );
    }

    fn choose_extracted_files(
        &mut self,
        sha: String,
        files: Vec<(RepoPath, bool)>,
        history: Arc<EditableHistory>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(details), Some(head)) = (history.commit(&sha), history.head.clone()) else {
            return;
        };
        if files.len() < 2 {
            self.explain(
                PromptLevel::Warning,
                "There is nothing to extract",
                "The commit changes only one file, so nothing would be left in it.",
                window,
                cx,
            );
            return;
        }
        let modal = CommitMessage {
            title: "New Commit Message".into(),
            description: format!(
                "Changes extracted from commit {} by {}",
                details.short_sha(),
                details.author_name
            )
            .into(),
            button: "Extract",
            text: details.message.clone(),
            files,
        };
        self.ask_for_message(
            modal,
            move |this, message, paths, window, cx| {
                let actions = cx.weak_entity();
                this.perform(
                    "rebase",
                    repository,
                    window,
                    cx,
                    async move |repository, cx| {
                        let change = repository
                            .update(cx, |repository, _| {
                                repository.feather_job(
                                    "feather_extract_changes",
                                    Some("extracting changes".into()),
                                    move |git, environment| async move {
                                        git.extract_from_commit(
                                            &sha,
                                            &paths,
                                            &message,
                                            &head,
                                            &environment,
                                        )
                                        .await
                                    },
                                )
                            })
                            .await??;
                        actions.update(cx, |this, cx| {
                            repository.update(cx, |repository, cx| repository.rescan(cx));
                            this.offer_undo("Changes extracted".into(), change, &repository, cx);
                        })?;
                        Ok(Finished::Nothing)
                    },
                );
            },
            window,
            cx,
        );
    }

    pub(crate) fn rebase_from(
        &mut self,
        commit: Oid,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.with_history(
            vec![commit],
            repository,
            window,
            cx,
            move |this, history, repository, window, cx| {
                let actions = cx.weak_entity();
                open_after_menu(
                    this.workspace_for(window, cx),
                    move |workspace, window, cx| {
                        let sha = commit.to_string();
                        workspace.toggle_modal(window, cx, |window, cx| {
                            RebaseDialog::new(&sha, history, actions, repository, window, cx)
                        });
                    },
                    window,
                    cx,
                );
            },
        );
    }

    /// Opens the dialog for an interactive rebase with every commit that can be edited.
    pub(crate) fn rebase_unpushed(
        &mut self,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_running() || !self.are_available(cx) {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let oldest = repository
                .update(cx, |repository, cx| read_history(repository, cx))
                .await
                .and_then(|history| {
                    let oldest = history.commits.last().map(|commit| commit.sha.clone());
                    match (oldest, history.head) {
                        (Some(oldest), _) => oldest.parse::<Oid>(),
                        // The commit says itself why it cannot be edited.
                        (None, Some(head)) => head.parse::<Oid>(),
                        (None, None) => Err(anyhow!("There is no commit yet.")),
                    }
                });
            this.update_where_begun(cx, |this, window, cx| match oldest {
                Ok(oldest) => this.rebase_from(oldest, repository, window, cx),
                Err(error) => this.report_error("rebase", error, window, cx),
            })
            .ok();
        })
        .detach();
    }

    fn ask_for_message(
        &self,
        modal: CommitMessage,
        confirm: impl FnOnce(&mut Self, String, Vec<RepoPath>, &mut Window, &mut Context<Self>)
        + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let actions = cx.weak_entity();
        open_after_menu(
            self.workspace_for(window, cx),
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    CommitMessageModal::new(
                        modal,
                        move |message, files, window, cx| {
                            actions
                                .update(cx, |actions, cx| {
                                    confirm(actions, message, files, window, cx);
                                })
                                .log_err();
                        },
                        window,
                        cx,
                    )
                });
            },
            window,
            cx,
        );
    }

    /// Says that an edit is done. The message stays until it is closed, because it is the way back.
    pub(crate) fn offer_undo(
        &mut self,
        done: SharedString,
        change: HistoryChange,
        repository: &Entity<Repository>,
        cx: &mut Context<Self>,
    ) {
        let actions = cx.weak_entity();
        let repository = repository.downgrade();
        let text = match change.left_out.as_slice() {
            [] => done,
            [commit] => {
                format!("{done}. \"{commit}\" changed nothing any more and is left out").into()
            }
            commits => format!(
                "{done}. {} changed nothing any more and are left out",
                count_commits(commits.len())
            )
            .into(),
        };
        self.last_workspace()
            .clone()
            .update(cx, |workspace, cx| {
                let toast = StatusToast::new(text, cx, |this, _| {
                    this.icon(
                        Icon::new(IconName::GitCommit)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                    .auto_dismiss(false)
                    .dismiss_button(true)
                    .action("Undo", move |window, cx| {
                        let Some(repository) = repository.upgrade() else {
                            return;
                        };
                        actions
                            .update(cx, |actions, cx| {
                                actions.take_back(change.clone(), repository, window, cx);
                            })
                            .log_err();
                    })
                });
                workspace.toggle_status_toast(toast, cx);
            })
            .log_err();
    }

    pub(crate) fn take_back(
        &mut self,
        change: HistoryChange,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let actions = cx.weak_entity();
        self.perform(
            "undo",
            repository,
            window,
            cx,
            async move |repository, cx| {
                save_unsaved_files(project, cx).await?;
                let done = format!("Taken back: {}", change.reason);
                let warning = repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            "feather_rebase_undo",
                            Some("undoing".into()),
                            move |git, environment| async move {
                                git.undo_history_change(&change, &environment).await
                            },
                        )
                    })
                    .await??;
                repository.update(cx, |repository, cx| repository.rescan(cx));
                if let Some(warning) = warning {
                    explain_warning(&actions, &warning, cx)?;
                }
                Finished::message(done)
            },
        );
    }

    pub(crate) fn rebase_finished(&mut self, event: &RebaseFinished, cx: &mut Context<Self>) {
        self.offer_undo(
            "Rebase successful".into(),
            event.change.clone(),
            &event.repository,
            cx,
        );
    }
}

fn explain_warning(
    actions: &WeakEntity<GitActions>,
    warning: &str,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    actions.update_where_begun(cx, |this, window, cx| {
        this.explain(
            PromptLevel::Warning,
            "Your uncommitted changes need attention",
            warning,
            window,
            cx,
        );
    })
}

async fn run_edit(
    project: Entity<Project>,
    actions: &WeakEntity<GitActions>,
    repository: Entity<Repository>,
    edit: HistoryEdit,
    done: SharedString,
    cx: &mut AsyncWindowContext,
) -> Result<Finished> {
    save_unsaved_files(project, cx).await?;
    let outcome = repository
        .update(cx, |repository, _| {
            // The name says that this can end with conflicts, and that files can change.
            repository.feather_job(
                "feather_rebase_history",
                Some("git rebase".into()),
                move |git, environment| async move { git.edit_history(edit, &environment).await },
            )
        })
        .await??;
    let repository_id = repository.update(cx, |repository, cx| {
        repository.rescan(cx);
        repository.id
    });
    match outcome {
        HistoryOutcome::Unchanged => Finished::message(NOTHING_CHANGED),
        HistoryOutcome::Changed(change) => {
            let warning = change.warning.clone();
            actions.update(cx, |this, cx| {
                this.offer_undo(done, change, &repository, cx);
            })?;
            if let Some(warning) = warning {
                explain_warning(actions, &warning, cx)?;
            }
            Ok(Finished::Nothing)
        }
        HistoryOutcome::Stopped { previous, message } => {
            actions.update(cx, |this, cx| {
                this.history.update(cx, |history, _| {
                    history.waiting.insert(repository_id, previous);
                });
            })?;
            match stopped_operation(&repository, cx).await? {
                Some(operation) => {
                    Finished::operation(OperationOutcome::Stopped { operation, message }, "")
                }
                None => bail!(message),
            }
        }
    }
}

/// Makes an entry gray and lets it say why.
fn refuse(entry: ContextMenuEntry, refusal: SharedString) -> ContextMenuEntry {
    entry
        .disabled(true)
        .documentation_aside(DocumentationSide::Left, move |_| {
            Label::new(refusal.clone()).into_any_element()
        })
}

/// An entry that does nothing for what is selected now.
pub(crate) fn refused_entry(
    label: impl Into<SharedString>,
    action: Box<dyn Action>,
    refusal: SharedString,
) -> ContextMenuEntry {
    refuse(ContextMenuEntry::new(label).action(action), refusal)
}

/// The entries of the log's menu that edit commits. Those that cannot be used say why.
pub(crate) struct HistoryEntries {
    actions: Entity<GitActions>,
    repository: Entity<Repository>,
    /// The newest first.
    commits: Vec<Oid>,
    refusal: Option<SharedString>,
    undo_refusal: Option<SharedString>,
    fixup_refusal: Option<SharedString>,
}

impl HistoryEntries {
    pub(crate) fn new(
        commits: Vec<Oid>,
        actions: &Entity<GitActions>,
        repository: &Entity<Repository>,
        cx: &App,
    ) -> Self {
        let state = actions.read(cx);
        let history = state.history.read(cx);
        let repository_id = repository.read(cx).id;
        let refusal = match state.waiting_operation_name(repository) {
            Some(name) => Some(SharedString::from(format!("Finish the {name} first."))),
            None => history.refusal(repository_id, &commits),
        };
        let is_last = match (history.head(repository_id), commits.first()) {
            (Some(head), Some(commit)) => head == commit.to_string(),
            // It is checked again before anything happens.
            _ => true,
        };
        let has_commit_window = uses_commit_window(state.project.read(cx), cx);
        Self {
            actions: actions.clone(),
            repository: repository.clone(),
            commits,
            undo_refusal: refusal.clone().or_else(|| {
                (!is_last)
                    .then(|| "The selected commit is not the last in the current branch.".into())
            }),
            fixup_refusal: refusal
                .clone()
                .or_else(|| (!has_commit_window).then(|| "This needs the Commit window.".into())),
            refusal,
        }
    }

    fn entry<Run>(
        &self,
        label: impl Into<SharedString>,
        action: Box<dyn Action>,
        refusal: &Option<SharedString>,
        run: Run,
    ) -> ContextMenuEntry
    where
        Run: Fn(&mut GitActions, Entity<Repository>, &mut Window, &mut Context<GitActions>)
            + 'static,
    {
        ContextMenuEntry::new(label)
            .action(action)
            .handler(handler(&self.actions, &self.repository, run))
            .when_some(refusal.clone(), refuse)
    }

    pub(crate) fn add_undo(&self, menu: ContextMenu) -> ContextMenu {
        let [commit] = *self.commits.as_slice() else {
            return menu;
        };
        menu.item(self.entry(
            "Undo Commit…",
            UndoCommit.boxed_clone(),
            &self.undo_refusal,
            move |actions, repository, window, cx| {
                actions.undo_commit(commit, repository, window, cx);
            },
        ))
    }

    /// For the menu of a file of the commit.
    pub(crate) fn add_extract_file(&self, menu: ContextMenu, path: RepoPath) -> ContextMenu {
        let [commit] = *self.commits.as_slice() else {
            return menu;
        };
        menu.item(self.entry(
            "Extract Selected Changes to Separate Commit…",
            ExtractChanges.boxed_clone(),
            &self.refusal,
            move |actions, repository, window, cx| {
                actions.extract_with_chosen(commit, vec![path.clone()], repository, window, cx);
            },
        ))
    }

    pub(crate) fn add_edits(&self, menu: ContextMenu) -> ContextMenu {
        let commits = self.commits.clone();
        let drop_commits = move |actions: &mut GitActions,
                                 repository: Entity<Repository>,
                                 window: &mut Window,
                                 cx: &mut Context<GitActions>| {
            actions.drop_commits(commits.clone(), repository, window, cx);
        };
        let refusal = &self.refusal;
        let [commit] = *self.commits.as_slice() else {
            let commits = self.commits.clone();
            return menu
                .item(self.entry(
                    "Drop Commits",
                    DropCommits.boxed_clone(),
                    refusal,
                    drop_commits,
                ))
                .item(self.entry(
                    "Squash Commits…",
                    SquashCommits.boxed_clone(),
                    refusal,
                    move |actions, repository, window, cx| {
                        actions.squash_commits(commits.clone(), repository, window, cx);
                    },
                ));
        };
        menu.item(self.entry(
            "Edit Commit Message…",
            EditCommitMessage.boxed_clone(),
            refusal,
            move |actions, repository, window, cx| {
                actions.edit_commit_message(commit, repository, window, cx);
            },
        ))
        .item(self.entry(
            "Fixup…",
            FixupCommit.boxed_clone(),
            &self.fixup_refusal,
            move |actions, repository, window, cx| {
                actions.write_fixup("fixup", commit, repository, window, cx);
            },
        ))
        .item(self.entry(
            "Squash Into…",
            SquashIntoCommit.boxed_clone(),
            &self.fixup_refusal,
            move |actions, repository, window, cx| {
                actions.write_fixup("squash", commit, repository, window, cx);
            },
        ))
        .item(self.entry(
            "Drop Commit",
            DropCommits.boxed_clone(),
            refusal,
            drop_commits,
        ))
        .item(self.entry(
            "Extract Selected Changes to Separate Commit…",
            ExtractChanges.boxed_clone(),
            refusal,
            move |actions, repository, window, cx| {
                actions.extract_changes(commit, repository, window, cx);
            },
        ))
        .item(self.entry(
            "Interactively Rebase from Here…",
            RebaseFromHere.boxed_clone(),
            refusal,
            move |actions, repository, window, cx| {
                actions.rebase_from(commit, repository, window, cx);
            },
        ))
    }
}

impl GitGraph {
    pub(crate) fn register_history_actions(&self, element: Div, cx: &mut Context<Self>) -> Div {
        element
            .on_action(cx.listener(|this, _: &EditCommitMessage, window, cx| {
                this.act_on_one(window, cx, GitActions::edit_commit_message);
            }))
            .on_action(cx.listener(|this, _: &FixupCommit, window, cx| {
                this.act_on_one(window, cx, |actions, commit, repository, window, cx| {
                    actions.write_fixup("fixup", commit, repository, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &SquashIntoCommit, window, cx| {
                this.act_on_one(window, cx, |actions, commit, repository, window, cx| {
                    actions.write_fixup("squash", commit, repository, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &UndoCommit, window, cx| {
                this.act_on_one(window, cx, GitActions::undo_commit);
            }))
            .on_action(cx.listener(|this, _: &ExtractChanges, window, cx| {
                this.act_on_one(window, cx, GitActions::extract_changes);
            }))
            .on_action(cx.listener(|this, _: &RebaseFromHere, window, cx| {
                this.act_on_one(window, cx, GitActions::rebase_from);
            }))
            .on_action(cx.listener(|this, _: &SquashCommits, window, cx| {
                this.act(window, cx, GitActions::squash_commits);
            }))
            .on_action(cx.listener(|this, _: &DropCommits, window, cx| {
                this.act(window, cx, GitActions::drop_commits);
            }))
    }

    fn act_on_one(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(
            &mut GitActions,
            Oid,
            Entity<Repository>,
            &mut Window,
            &mut Context<GitActions>,
        ),
    ) {
        self.act(window, cx, |actions, commits, repository, window, cx| {
            if let [commit] = commits.as_slice() {
                run(actions, *commit, repository, window, cx);
            }
        });
    }
}

/// What the dialog for a commit message shows.
struct CommitMessage {
    title: SharedString,
    description: SharedString,
    button: &'static str,
    text: String,
    /// Files to choose from, and whether they are chosen already. Without any, there is no list.
    files: Vec<(RepoPath, bool)>,
}

type OnMessage = Box<dyn FnOnce(String, Vec<RepoPath>, &mut Window, &mut App)>;

/// Asks for the message of a commit. Enter starts a new line, Ctrl+Enter confirms.
pub(crate) struct CommitMessageModal {
    title: SharedString,
    description: SharedString,
    button: &'static str,
    editor: Entity<Editor>,
    files: Vec<(RepoPath, bool)>,
    selected_file: usize,
    list_focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    error: Option<SharedString>,
    confirm: Option<OnMessage>,
}

impl CommitMessageModal {
    fn new(
        message: CommitMessage,
        confirm: impl FnOnce(String, Vec<RepoPath>, &mut Window, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title: message.title,
            description: message.description,
            button: message.button,
            editor: message_editor(&message.text, window, cx),
            selected_file: message
                .files
                .iter()
                .position(|(_, is_chosen)| *is_chosen)
                .unwrap_or(0),
            files: message.files,
            list_focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            error: None,
            confirm: Some(Box::new(confirm)),
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    pub(crate) fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.editor.read(cx).text(cx);
        let chosen: Vec<RepoPath> = self
            .files
            .iter()
            .filter(|(_, is_chosen)| *is_chosen)
            .map(|(path, _)| path.clone())
            .collect();
        let problem = if message.trim().is_empty() {
            Some("Write a commit message first.")
        } else if !self.files.is_empty() && chosen.is_empty() {
            Some("Choose the files for the new commit.")
        } else if !self.files.is_empty() && chosen.len() == self.files.len() {
            Some("Leave at least one file in the commit. It would be empty otherwise.")
        } else {
            None
        };
        if let Some(problem) = problem {
            self.error = Some(problem.into());
            cx.notify();
            return;
        }
        cx.emit(DismissEvent);
        if let Some(confirm) = self.confirm.take() {
            confirm(message, chosen, window, cx);
        }
    }

    pub(crate) fn toggle_file(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some((_, is_chosen)) = self.files.get_mut(index) {
            *is_chosen = !*is_chosen;
            self.selected_file = index;
            self.error = None;
            cx.notify();
        }
    }

    fn select_file(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected_file = index.min(self.files.len().saturating_sub(1));
        self.scroll_handle.scroll_to_item(self.selected_file);
        cx.notify();
    }

    fn render_files(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let has_focus = self.list_focus_handle.is_focused(window);
        v_flex()
            .gap(metrics.dialog_label_gap.rems())
            .child(
                Label::new("Files for the new commit")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .key_context("GitFileList")
                    .track_focus(&self.list_focus_handle.clone().tab_index(0).tab_stop(true))
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                        this.select_file(this.selected_file + 1, cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| {
                        this.select_file(this.selected_file.saturating_sub(1), cx);
                    }))
                    .on_action(cx.listener(|this, _: &ToggleChosenFile, _, cx| {
                        this.toggle_file(this.selected_file, cx);
                    }))
                    .border_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        v_flex()
                            .id("extracted-files")
                            .max_h(rems(14.))
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll_handle)
                            .children(self.files.iter().enumerate().map(
                                |(index, (path, is_chosen))| {
                                    let is_focused = has_focus && index == self.selected_file;
                                    h_flex()
                                        .id(("extracted-file", index))
                                        .flex_none()
                                        .w_full()
                                        .h(metrics.row_height.rems())
                                        .px_2()
                                        .gap(metrics.row_icon_gap.rems())
                                        .border_1()
                                        .border_color(if is_focused {
                                            focus_ring_color(cx)
                                        } else {
                                            gpui::transparent_black()
                                        })
                                        .child(
                                            Checkbox::new(
                                                ("extract-file", index),
                                                (*is_chosen).into(),
                                            )
                                            .visualization_only(true),
                                        )
                                        .child(
                                            Label::new(path.as_unix_str().to_string())
                                                .truncate_start(),
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.toggle_file(index, cx);
                                        }))
                                },
                            )),
                    )
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
    }

    #[cfg(test)]
    pub(crate) fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

/// A field for a message of several lines.
pub(crate) fn message_editor(text: &str, window: &mut Window, cx: &mut App) -> Entity<Editor> {
    cx.new(|cx| {
        let mut editor = Editor::auto_height(6, 14, window, cx);
        editor.set_placeholder_text("Commit message", window, cx);
        editor.set_show_wrap_guides(false, cx);
        editor.set_show_indent_guides(false, cx);
        editor.set_use_autoclose(false);
        editor.set_text(text, window, cx);
        editor
    })
}

/// The box around [`message_editor`], which Tab reaches.
pub(crate) fn message_field(editor: &Entity<Editor>, window: &Window, cx: &App) -> Div {
    let metrics = Metrics::get(cx);
    let focus_handle = editor.focus_handle(cx);
    let is_focused = focus_handle.is_focused(window);
    field_shape(
        v_flex()
            .track_focus(&focus_handle.tab_index(0).tab_stop(true))
            .px(metrics.commit_message_inset_x.rems())
            .py(metrics.commit_message_inset_y.rems()),
        is_focused,
        cx,
    )
    .child(editor.clone())
}

impl EventEmitter<DismissEvent> for CommitMessageModal {}
impl ModalView for CommitMessageModal {}

impl Focusable for CommitMessageModal {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for CommitMessageModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("GitMessageDialog")
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Enter on a button presses that button and nothing else.
                if this.editor.focus_handle(cx).is_focused(window)
                    || this.list_focus_handle.is_focused(window)
                {
                    this.confirm(&Confirm, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .map(tab_stops)
            .elevation_3(cx)
            .w(rems(40.))
            .max_w(vw(0.95, window))
            .max_h(modal_max_height(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .child(
                div()
                    .debug_selector(|| "message-title".into())
                    .flex_none()
                    .child(Headline::new(self.title.clone()).size(HeadlineSize::XSmall)),
            )
            .child(
                // What a small window cannot hold scrolls, between the title and the buttons.
                v_flex()
                    .id("message-content")
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Label::new(self.description.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(message_field(&self.editor, window, cx))
                    .when(!self.files.is_empty(), |this| {
                        this.child(self.render_files(window, cx))
                    })
                    .children(
                        self.error.clone().map(|error| {
                            Label::new(error).size(LabelSize::Small).color(Color::Error)
                        }),
                    ),
            )
            .child(
                h_flex()
                    .debug_selector(|| "message-buttons".into())
                    .flex_none()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("confirm", self.button)
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&Confirm, window, cx);
                            })),
                    ),
            )
    }
}

/// Lets Tab go through the fields and buttons of a dialog.
pub(crate) fn tab_stops(dialog: Div) -> Div {
    use crate::git_graph::{FocusNextTabStop, FocusPreviousTabStop};

    dialog
        .on_action(|_: &FocusNextTabStop, window, cx| window.focus_next(cx))
        .on_action(|_: &FocusPreviousTabStop, window, cx| window.focus_prev(cx))
}

/// A check box in a row that Tab reaches and that Enter or Space presses: `Checkbox` has no tab
/// index of its own.
pub(crate) fn check_box_row(
    id: impl Into<ElementId>,
    check_box: Checkbox,
    cx: &App,
) -> Stateful<Div> {
    h_flex()
        .id(id)
        .tab_index(0)
        .gap(Metrics::get(cx).checkbox_gap.rems())
        .focus_visible(|style| style.border_color(focus_ring_color(cx)))
        .border_1()
        .border_color(gpui::transparent_black())
        .child(check_box.visualization_only(true))
}
