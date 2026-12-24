//! What the log window can do to a repository: it asks where work can be lost, runs one operation
//! at a time, and says plainly how it ended.

use crate::{
    commit_view::CommitView,
    feather_fields_modal::{FieldsModal, ModalField, open_after_menu},
    feather_git_window::GitWindow,
    feather_history::HistoryEdits,
    feather_update::WaitingChanges,
    picker_prompt,
};
use anyhow::{Context as _, Result, anyhow, bail};
use askpass::AskPassDelegate;
use collections::{HashMap, HashSet};
use git::{
    Oid,
    feather_operations::{
        GitOperation, GitRequest, GitResetMode, GitResponse, OperationOutcome, PushPreview,
        StoppedOperation, StoppedOperationKind, files_git_would_overwrite, short_reference,
    },
    normalize_branch_name,
    repository::{
        Branch, ChangesAreAside, FetchOptions, PushOptions, Remote, RemoteCommandOutput, RepoPath,
        UpstreamTracking,
    },
};
use git_ui_core::{askpass_modal::AskPassModal, notifications::show_error_toast};
use gpui::{
    AnyWindowHandle, App, AsyncWindowContext, ClickEvent, Context, ElementId, Entity, EntityId,
    Global, PromptLevel, ScrollHandle, SharedString, Subscription, Task, WeakEntity, Window,
};
use notifications::status_toast::StatusToast;
use project::{
    Project,
    git_store::{GitStoreEvent, Repository, RepositoryEvent, RepositoryId},
    trusted_worktrees::TrustedWorktrees,
};
use std::time::Duration;
use ui::{Banner, CommonAnimationExt as _, Metrics, Tooltip, WithScrollbar as _, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    feather_side_windows::{main_window_of, side_workspace_in},
};

const MOST_NAMED_FILES: usize = 12;
pub(crate) const NOT_TRUSTED: &str =
    "This project is not trusted, so Feather sends nothing from it. Trust it first.";

/// Whether the user has not yet trusted the project, so that no remote of it may be contacted.
pub(crate) fn is_restricted(project: &Entity<Project>, cx: &App) -> bool {
    TrustedWorktrees::has_restricted_worktrees(&project.read(cx).worktree_store(), cx)
}

/// The Git operations of each project, by its main workspace. Every window of the project shares
/// them, so an operation that began in one window can end in another.
#[derive(Default)]
struct ActionsOfProjects(HashMap<EntityId, WeakEntity<GitActions>>);

impl Global for ActionsOfProjects {}

pub struct GitActions {
    pub(crate) project: Entity<Project>,
    /// The one of the main window. See `workspace_for`.
    pub(crate) workspace: WeakEntity<Workspace>,
    /// Where the last operation began, for what is said without a window at hand.
    last_workspace: WeakEntity<Workspace>,
    /// The main window, where an operation ends whose own window was closed.
    main_window: Option<AnyWindowHandle>,
    /// What Update Project put into a stash or on the shelf before an operation that stopped.
    pub(crate) saved_changes: HashMap<RepositoryId, WaitingChanges>,
    /// The repositories that were asked about an update that did not end.
    pub(crate) searched_for_waiting: HashSet<RepositoryId>,
    /// Which commits can be edited, and the rebases that wait.
    pub(crate) history: Entity<HistoryEdits>,
    /// Set from the first question to the last message, so that a second click does nothing.
    running: Option<&'static str>,
    waiting: Vec<WaitingOperation>,
    /// A repository is in here as soon as it was asked for the first time.
    reload_waiting: HashMap<RepositoryId, Task<()>>,
    _subscription: Subscription,
    _history_subscription: Subscription,
}

fn main_workspace_of(workspace: &Workspace) -> WeakEntity<Workspace> {
    workspace.main_workspace().map_or_else(
        || workspace.weak_handle(),
        |workspace| workspace.downgrade(),
    )
}

/// An operation that Git has stopped in the middle, and the repository where it waits for the user.
struct WaitingOperation {
    repository: Entity<Repository>,
    operation: StoppedOperation,
    /// The scroll position in the list of its files.
    scroll_handle: ScrollHandle,
}

pub(crate) enum Finished {
    Operation {
        outcome: OperationOutcome,
        done: SharedString,
    },
    /// The user gave up, or there was nothing to do and they know it.
    Nothing,
}

impl Finished {
    pub(crate) fn operation(
        outcome: OperationOutcome,
        done: impl Into<SharedString>,
    ) -> Result<Self> {
        Ok(Self::Operation {
            outcome,
            done: done.into(),
        })
    }

    pub(crate) fn message(done: impl Into<SharedString>) -> Result<Self> {
        Self::operation(
            OperationOutcome::Done {
                message: String::new(),
            },
            done,
        )
    }
}

pub(crate) trait UpdateGitActions {
    /// Like `update_in`, with the window that the operation began in. These actions are shared, so
    /// the window that drew them last can be another one.
    fn update_where_begun<R>(
        &self,
        cx: &mut AsyncWindowContext,
        update: impl FnOnce(&mut GitActions, &mut Window, &mut Context<GitActions>) -> R,
    ) -> Result<R>;
}

impl UpdateGitActions for WeakEntity<GitActions> {
    fn update_where_begun<R>(
        &self,
        cx: &mut AsyncWindowContext,
        update: impl FnOnce(&mut GitActions, &mut Window, &mut Context<GitActions>) -> R,
    ) -> Result<R> {
        let actions = self.upgrade().context("The project is closed.")?;
        let window = if cx.update(|_, _| ()).is_ok() {
            cx.window_handle()
        } else {
            actions
                .read_with(cx, |actions, _| actions.main_window)
                .context("The window is closed.")?
        };
        window.update(cx, |_, window, cx| {
            actions.update(cx, |actions, cx| update(actions, window, cx))
        })
    }
}

impl GitActions {
    /// Those of the project that this workspace or one of its other windows shows.
    pub(crate) fn of_project(workspace: &Workspace, cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<ActionsOfProjects>()?
            .0
            .get(&main_workspace_of(workspace).entity_id())?
            .upgrade()
    }

    pub(crate) fn of_project_or_new(workspace: &Workspace, cx: &mut App) -> Entity<Self> {
        if let Some(actions) = Self::of_project(workspace, cx) {
            return actions;
        }
        let project = workspace.project().clone();
        let main_workspace = main_workspace_of(workspace);
        let key = main_workspace.entity_id();
        let actions = cx.new(|cx| Self::new(project, main_workspace, cx));
        let all_actions = &mut cx.default_global::<ActionsOfProjects>().0;
        all_actions.retain(|_, actions| actions.is_upgradable());
        all_actions.insert(key, actions.downgrade());
        actions
    }

    pub(crate) fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let subscription = cx.subscribe(&git_store, |this, _, event, cx| match event {
            GitStoreEvent::ActiveRepositoryChanged(_) | GitStoreEvent::RepositoryAdded => {
                this.look_for_waiting_operations(cx);
            }
            GitStoreEvent::RepositoryRemoved(repository_id) => {
                this.reload_waiting.remove(repository_id);
                this.waiting
                    .retain(|waiting| waiting.repository.read(cx).id != *repository_id);
                cx.notify();
            }
            GitStoreEvent::RepositoryUpdated(
                repository_id,
                RepositoryEvent::StatusesChanged
                | RepositoryEvent::HeadChanged
                | RepositoryEvent::BranchListChanged,
                _,
            ) => {
                let project = this.project.read(cx);
                if let Some(repository) = project.repositories(cx).get(repository_id).cloned() {
                    this.reload_waiting_operation(repository, cx);
                }
            }
            _ => {}
        });
        let history = cx.new(|cx| HistoryEdits::new(git_store, cx));
        let history_subscription = cx.subscribe(&history, |this, _, event, cx| {
            this.rebase_finished(event, cx);
        });
        let mut this = Self {
            project,
            last_workspace: workspace.clone(),
            workspace,
            main_window: None,
            history,
            running: None,
            saved_changes: HashMap::default(),
            searched_for_waiting: HashSet::default(),
            waiting: Vec::new(),
            reload_waiting: HashMap::default(),
            _subscription: subscription,
            _history_subscription: history_subscription,
        };
        this.look_for_waiting_operations(cx);
        this
    }

    /// The workspace that shows its dialogs and toasts in `window`.
    pub(crate) fn workspace_for(&self, window: &Window, cx: &App) -> WeakEntity<Workspace> {
        side_workspace_in(window.window_handle().window_id(), cx)
            .map_or_else(|| self.workspace.clone(), |workspace| workspace.downgrade())
    }

    /// For what is said without a window at hand. The one that the operation began in can be closed.
    pub(crate) fn last_workspace(&self) -> &WeakEntity<Workspace> {
        if self.last_workspace.is_upgradable() {
            &self.last_workspace
        } else {
            &self.workspace
        }
    }

    /// The server of a shared project does not know these requests, so nothing is offered there.
    pub(crate) fn are_available(&self, cx: &App) -> bool {
        let project = self.project.read(cx);
        !project.is_via_collab() && !project.is_read_only(cx)
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Set while a rebase or the like waits for the user in this repository.
    pub(crate) fn waiting_operation_name(
        &self,
        repository: &Entity<Repository>,
    ) -> Option<&'static str> {
        self.waiting
            .iter()
            .find(|waiting| waiting.repository == *repository)
            .map(|waiting| operation_name(waiting.operation.kind))
    }

    pub(crate) fn running(&self) -> Option<&'static str> {
        self.running
    }

    #[cfg(test)]
    pub(crate) fn stopped_operation(&self) -> Option<&StoppedOperation> {
        Some(&self.waiting.first()?.operation)
    }

    fn set_waiting(
        &mut self,
        repository: Entity<Repository>,
        operation: Option<StoppedOperation>,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .waiting
            .iter()
            .position(|waiting| waiting.repository == repository);
        match (index, operation) {
            (None, None) => return,
            (Some(index), None) => {
                self.waiting.remove(index);
            }
            (Some(index), Some(operation)) => {
                if let Some(waiting) = self.waiting.get_mut(index) {
                    if waiting.operation == operation {
                        return;
                    }
                    waiting.operation = operation;
                }
            }
            (None, Some(operation)) => {
                self.waiting.push(WaitingOperation {
                    repository,
                    operation,
                    scroll_handle: ScrollHandle::new(),
                });
                self.waiting.sort_by_key(|waiting| {
                    waiting.repository.read(cx).work_directory_abs_path.clone()
                });
            }
        }
        cx.notify();
    }

    /// Asks the repositories that were not asked yet.
    fn look_for_waiting_operations(&mut self, cx: &mut Context<Self>) {
        let repositories = self
            .project
            .read(cx)
            .repositories(cx)
            .iter()
            .filter(|(id, _)| !self.reload_waiting.contains_key(id))
            .map(|(_, repository)| repository.clone())
            .collect::<Vec<_>>();
        for repository in repositories {
            self.reload_waiting_operation(repository, cx);
        }
    }

    pub(crate) fn reload_waiting_operation(
        &mut self,
        repository: Entity<Repository>,
        cx: &mut Context<Self>,
    ) {
        const DELAY: Duration = Duration::from_millis(100);

        if !self.are_available(cx) {
            return;
        }
        let id = repository.read(cx).id;
        // One change of the repository comes as several events.
        let reload = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DELAY).await;
            let operation = stopped_operation(&repository, cx).await.log_err().flatten();
            this.update(cx, |this, cx| this.set_waiting(repository, operation, cx))
                .ok();
        });
        self.reload_waiting.insert(id, reload);
    }

    pub(crate) fn perform<Flow>(
        &mut self,
        name: &'static str,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
        flow: Flow,
    ) where
        Flow:
            AsyncFnOnce(Entity<Repository>, &mut AsyncWindowContext) -> Result<Finished> + 'static,
    {
        if self.running.is_some() || !self.are_available(cx) {
            return;
        }
        self.running = Some(name);
        cx.notify();

        let workspace = self.workspace_for(window, cx);
        self.last_workspace = workspace.clone();
        let handle = window.window_handle();
        self.main_window =
            Some(main_window_of(handle.window_id(), cx).map_or(handle, AnyWindowHandle::from));
        cx.spawn_in(window, async move |this, cx| {
            // Feather: Git reads and replaces files, so what is saved by itself is saved first.
            Workspace::save_automatically_first(&workspace, cx).await;
            let result = flow(repository.clone(), cx).await;
            this.update_where_begun(cx, |this, window, cx| {
                this.running = None;
                this.report(name, result, &repository, window, cx);
                this.reload_waiting_operation(repository, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn report(
        &mut self,
        name: &'static str,
        result: Result<Finished>,
        repository: &Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (outcome, done) = match result {
            Ok(Finished::Operation { outcome, done }) => (outcome, done),
            Ok(Finished::Nothing) => return,
            Err(error) => {
                self.report_error(name, error, window, cx);
                return;
            }
        };
        match outcome {
            OperationOutcome::Done { .. } => {
                self.set_waiting(repository.clone(), None, cx);
                if !done.is_empty() {
                    self.show_toast(done, cx);
                }
            }
            OperationOutcome::Stopped { operation, message } => {
                if operation.conflicted_files.is_empty() {
                    let is_empty = message.contains("is now empty");
                    let explanation = if is_empty {
                        "The commit brings no changes here, because they are there already. Skip it, or abort."
                    } else {
                        message.as_str()
                    };
                    self.explain(
                        PromptLevel::Warning,
                        &format!("Git stopped the {name}"),
                        explanation,
                        window,
                        cx,
                    );
                }
                if !operation.conflicted_files.is_empty() {
                    self.open_git_window(window, cx);
                }
                self.set_waiting(repository.clone(), Some(operation), cx);
            }
            OperationOutcome::WouldOverwrite { files, .. } => {
                self.explain_refusal(name, &files, window, cx);
            }
            OperationOutcome::StillInConflict { files } => self.explain(
                PromptLevel::Warning,
                "Some files still have conflicts",
                &format!(
                    "{}\n\nResolve them in the editor, or mark them as resolved in the list of the Git window.",
                    name_files(&files)
                ),
                window,
                cx,
            ),
        }
    }

    /// Says why and answers `true` when nothing may be sent from this project.
    pub(crate) fn refuses_to_send(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let is_restricted = is_restricted(&self.project, cx);
        if is_restricted {
            self.explain(
                PromptLevel::Warning,
                "The project is not trusted",
                NOT_TRUSTED,
                window,
                cx,
            );
        }
        is_restricted
    }

    /// Its bar lists the conflicted files and continues or aborts the operation.
    pub(crate) fn open_git_window(&self, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace_for(window, cx);
        // The window reads these actions when it opens.
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.open_panel::<GitWindow>(window, cx);
                })
                .log_err();
        });
    }

    pub(crate) fn report_error(
        &mut self,
        name: &'static str,
        error: anyhow::Error,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if error.downcast_ref::<ChangesAreAside>().is_some() {
            // A toast hides its details, and a refusal of Git is not all that happened here.
            self.explain(
                PromptLevel::Warning,
                &format!("The {name} failed, and your uncommitted changes need attention"),
                &format!("{error:#}"),
                window,
                cx,
            );
        } else if let Some(files) = files_git_would_overwrite(&format!("{error:#}")) {
            self.explain_refusal(name, &files, window, cx);
        } else if let Some(workspace) = self.workspace_for(window, cx).upgrade() {
            show_error_toast(workspace, name, error, cx);
        }
    }

    fn explain_refusal(
        &self,
        name: &str,
        files: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.explain(
            PromptLevel::Warning,
            "Your uncommitted changes are in the way",
            &format!(
                "Git did not start the {name}, because it would overwrite your changes in:\n{}\n\nCommit, stash or undo these changes first. Nothing was changed.",
                name_files(files)
            ),
            window,
            cx,
        );
    }

    pub(crate) fn explain(
        &self,
        level: PromptLevel,
        title: &str,
        detail: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = window.prompt(level, title, Some(detail), &["OK"], cx);
        cx.background_spawn(async move {
            answer.await.ok();
        })
        .detach();
    }

    pub(crate) fn show_toast(&self, message: SharedString, cx: &mut Context<Self>) {
        self.last_workspace()
            .clone()
            .update(cx, |workspace, cx| {
                let toast = StatusToast::new(message, cx, |this, _| {
                    this.icon(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::Small)
                            .color(Color::Muted),
                    )
                });
                workspace.toggle_status_toast(toast, cx);
            })
            .log_err();
    }

    fn run(
        &mut self,
        name: &'static str,
        done: impl Into<SharedString>,
        operation: GitOperation,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = done.into();
        self.perform(name, repository, window, cx, async move |repository, cx| {
            Finished::operation(run_operation(&repository, operation, cx).await?, done)
        });
    }

    /// For the operations that change files which an editor may have unsaved edits of.
    pub(crate) fn run_after_saving(
        &mut self,
        name: &'static str,
        done: impl Into<SharedString>,
        operation: GitOperation,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let done = done.into();
        let project = self.project.clone();
        self.perform(name, repository, window, cx, async move |repository, cx| {
            save_unsaved_files(project, cx).await?;
            Finished::operation(run_operation(&repository, operation, cx).await?, done)
        });
    }

    pub(crate) fn check_out_branch(
        &mut self,
        reference: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run(
            "checkout",
            format!("Checked out {}", short_reference(&reference)),
            GitOperation::CheckOutBranch {
                reference: reference.to_string(),
            },
            repository,
            window,
            cx,
        );
    }

    /// `commit` is a hash or a tag, and `label` is what the user sees of it.
    pub(crate) fn check_out_commit(
        &mut self,
        commit: String,
        label: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = self.place_of(&repository, cx);
        self.perform("checkout", repository, window, cx, async move |repository, cx| {
            let is_confirmed = ask(
                &format!("Check out {label}{place} without a branch?"),
                "You are then on no branch (a \"detached HEAD\"). New commits belong to no branch and are easily lost when you check out something else. To work from here, create a branch instead.",
                "Check Out",
                cx,
            )
            .await?;
            if !is_confirmed {
                return Ok(Finished::Nothing);
            }
            let operation = GitOperation::CheckOutCommit { commit };
            Finished::operation(
                run_operation(&repository, operation, cx).await?,
                format!("Checked out {label}"),
            )
        });
    }

    pub(crate) fn create_branch(
        &mut self,
        start: String,
        label: &str,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.are_available(cx) {
            return;
        }
        let actions = cx.weak_entity();
        let place = self.place_of(&repository, cx);
        self.show_name_form(
            format!("New Branch from {label}{place}"),
            "Branch name",
            String::new(),
            vec!["Create and Check Out", "Create"],
            move |name, button, window, cx| {
                actions.update(cx, |this, cx| {
                    let check_out = button == 0;
                    this.run(
                        "branch",
                        format!("Created {name}"),
                        GitOperation::CreateBranch {
                            name,
                            start: start.clone(),
                            check_out,
                        },
                        repository.clone(),
                        window,
                        cx,
                    );
                })
            },
            window,
            cx,
        );
    }

    pub(crate) fn rename_branch(
        &mut self,
        name: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.are_available(cx) {
            return;
        }
        let actions = cx.weak_entity();
        let place = self.place_of(&repository, cx);
        self.show_name_form(
            format!("Rename {name}{place}"),
            "New name",
            name.clone(),
            vec!["Rename"],
            move |new_name, _, window, cx| {
                if new_name == name {
                    return Ok(());
                }
                actions.update(cx, |this, cx| {
                    this.run(
                        "rename",
                        format!("Renamed {name} to {new_name}"),
                        GitOperation::RenameBranch {
                            name: name.clone(),
                            new_name,
                        },
                        repository.clone(),
                        window,
                        cx,
                    );
                })
            },
            window,
            cx,
        );
    }

    pub(crate) fn show_name_form(
        &self,
        title: String,
        label: &'static str,
        initial_text: String,
        buttons: Vec<&'static str>,
        submit: impl Fn(String, usize, &mut Window, &mut App) -> Result<()> + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        open_after_menu(
            self.workspace_for(window, cx),
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FieldsModal::new(
                        title,
                        vec![ModalField {
                            label,
                            placeholder: "feature/name",
                            initial_text,
                        }],
                        buttons,
                        move |texts, button, window, cx| {
                            let name =
                                normalize_branch_name(texts.first().map_or("", String::as_str));
                            anyhow::ensure!(!name.is_empty(), "Enter a name");
                            submit(name, button, window, cx)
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

    pub(crate) fn delete_branch(
        &mut self,
        name: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = self.place_of(&repository, cx);
        self.perform("delete", repository, window, cx, async move |repository, cx| {
            let request = GitRequest::BranchDeletionPreview { name: name.clone() };
            let GitResponse::BranchDeletionPreview(preview) =
                ask_git(&repository, request, cx).await?
            else {
                bail!("Git answered another question");
            };
            if !preview.is_merged {
                let detail = match preview.lost_commits {
                    0 => "It is not merged into the current branch, but other branches or tags have all of its commits.".to_string(),
                    count => format!(
                        "It is not merged. {} on no other branch and will be lost.",
                        commits_are(count)
                    ),
                };
                if !ask(&format!("Delete {name}{place}?"), &detail, "Delete", cx).await? {
                    return Ok(Finished::Nothing);
                }
            }
            let done = format!("Deleted {name}");
            let operation = GitOperation::DeleteBranch {
                name,
                // Git has its own idea of "merged", which looks at the upstream first.
                even_if_unmerged: true,
            };
            Finished::operation(run_operation(&repository, operation, cx).await?, done)
        });
    }

    pub(crate) fn delete_remote_branch(
        &mut self,
        reference: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let actions = cx.weak_entity();
        let place = self.place_of(&repository, cx);
        self.perform(
            "push",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let short_name = short_reference(&reference).to_string();
                let remotes = repository
                    .update(cx, |repository, _| repository.get_remotes(None, true))
                    .await??;
                let (remote, branch) = remotes
                    .iter()
                    .filter_map(|remote| {
                        let branch = short_name
                            .strip_prefix(remote.name.as_str())?
                            .strip_prefix('/')?;
                        Some((remote.name.clone(), branch.to_string()))
                    })
                    .min_by_key(|(_, branch)| branch.len())
                    .with_context(|| format!("{short_name} belongs to no remote"))?;
                let is_confirmed = ask(
                    &format!("Delete {branch} on {remote}{place}?"),
                    "It is deleted for everybody who uses this remote.",
                    "Delete",
                    cx,
                )
                .await?;
                if !is_confirmed {
                    return Ok(Finished::Nothing);
                }
                // Pushing nothing to a branch deletes it.
                push(
                    &actions,
                    &repository,
                    SharedString::default(),
                    format!("refs/heads/{branch}").into(),
                    remote.clone(),
                    None,
                    cx,
                )
                .await?;
                Finished::message(format!("Deleted {branch} on {remote}"))
            },
        );
    }

    pub(crate) fn merge(
        &mut self,
        reference: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_after_saving(
            "merge",
            format!("Merged {}", short_reference(&reference)),
            GitOperation::Merge {
                reference: reference.to_string(),
            },
            repository,
            window,
            cx,
        );
    }

    pub(crate) fn rebase_onto(
        &mut self,
        reference: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_after_saving(
            "rebase",
            format!("Rebased onto {}", short_reference(&reference)),
            GitOperation::Rebase {
                onto: reference.to_string(),
            },
            repository,
            window,
            cx,
        );
    }

    /// The oldest commit comes first.
    pub(crate) fn cherry_pick(
        &mut self,
        commits: Vec<Oid>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run(
            "cherry-pick",
            format!("Cherry-picked {}", count_commits(commits.len())),
            GitOperation::CherryPick {
                commits: commits.iter().map(Oid::to_string).collect(),
            },
            repository,
            window,
            cx,
        );
    }

    /// The newest commit comes first.
    pub(crate) fn revert(
        &mut self,
        commits: Vec<Oid>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run(
            "revert",
            format!("Reverted {}", count_commits(commits.len())),
            GitOperation::Revert {
                commits: commits.iter().map(Oid::to_string).collect(),
            },
            repository,
            window,
            cx,
        );
    }

    pub(crate) fn reset(
        &mut self,
        commit: Oid,
        mode: GitResetMode,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let branch = current_branch_name(&repository, cx);
        let place = self.place_of(&repository, cx);
        self.perform("reset", repository, window, cx, async move |repository, cx| {
            let label = commit.display_short();
            if mode == GitResetMode::Hard {
                let mut confirmed = None;
                loop {
                    let request = GitRequest::ResetPreview {
                        commit: commit.to_string(),
                    };
                    let GitResponse::ResetPreview(preview) =
                        ask_git(&repository, request, cx).await?
                    else {
                        bail!("Git answered another question");
                    };
                    // Files and commits may have changed while the question was open.
                    let lost = (preview.lost_files, preview.removed_commits);
                    if confirmed.as_ref() == Some(&lost) {
                        break;
                    }
                    let (lost_files, removed_commits) = &lost;
                    let mut detail = if lost_files.is_empty() {
                        "There are no uncommitted changes that would be lost.".to_string()
                    } else {
                        format!(
                            "Uncommitted changes in these files are lost and cannot be restored with Git:\n{}",
                            name_files(lost_files)
                        )
                    };
                    if *removed_commits > 0 {
                        detail.push_str(&format!(
                            "\n\n{} removed from {branch}.",
                            commits_are(*removed_commits)
                        ));
                    }
                    let title = format!("Reset {branch}{place} to {label} and discard all changes?");
                    if !ask(&title, &detail, "Reset", cx).await? {
                        return Ok(Finished::Nothing);
                    }
                    confirmed = Some(lost);
                }
            }
            let operation = GitOperation::Reset {
                commit: commit.to_string(),
                mode,
            };
            Finished::operation(
                run_operation(&repository, operation, cx).await?,
                format!("Reset {branch} to {label}"),
            )
        });
    }

    pub(crate) fn push_up_to(
        &mut self,
        commit: Oid,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let actions = cx.weak_entity();
        let place = self.place_of(&repository, cx);
        self.perform(
            "push",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let label = commit.display_short();
                let request = GitRequest::PushPreview {
                    commit: commit.to_string(),
                };
                let GitResponse::PushPreview(preview) = ask_git(&repository, request, cx).await?
                else {
                    bail!("Git answered another question");
                };
                let (remote, remote_branch, commits) = match preview {
                    PushPreview::Ready {
                        remote,
                        remote_branch,
                        commits,
                        ..
                    } => (remote, remote_branch, commits),
                    PushPreview::NoBranch => {
                        bail!("No branch is checked out, so there is nothing to push")
                    }
                    PushPreview::NoUpstream { branch } => {
                        bail!("{branch} has no remote branch yet. Push the whole branch first.")
                    }
                    PushPreview::NotInBranch { branch } => bail!("{label} is not in {branch}"),
                    PushPreview::AlreadyPushed { upstream } => {
                        return Finished::message(format!("{upstream} has {label} already"));
                    }
                    PushPreview::NotFastForward { upstream } => {
                        bail!("{upstream} has commits that {label} does not have. Pull first.")
                    }
                };
                let is_confirmed = ask(
                    &format!(
                        "Push {} to {remote}/{remote_branch}{place}?",
                        count_commits(commits)
                    ),
                    &format!("The commits up to {label} are pushed. Newer commits stay here."),
                    "Push",
                    cx,
                )
                .await?;
                if !is_confirmed {
                    return Ok(Finished::Nothing);
                }
                push(
                    &actions,
                    &repository,
                    commit.to_string().into(),
                    format!("refs/heads/{remote_branch}").into(),
                    remote.clone().into(),
                    None,
                    cx,
                )
                .await?;
                Finished::message(format!(
                    "Pushed {} to {remote}/{remote_branch}",
                    count_commits(commits)
                ))
            },
        );
    }

    pub(crate) fn push_branch(
        &mut self,
        branch: Branch,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        if self.project.read(cx).is_local() {
            crate::feather_push::open_after_menu_for_branch(
                self.workspace_for(window, cx),
                repository,
                branch.name().to_string(),
                window,
                cx,
            );
            return;
        }
        let actions = cx.weak_entity();
        self.perform(
            "push",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let name = branch.name().to_string();
                let Some(remote) = choose_remote(&actions, &repository, &name, true, cx).await?
                else {
                    return Ok(Finished::Nothing);
                };
                let upstream_name = branch
                    .upstream
                    .as_ref()
                    .filter(|upstream| matches!(upstream.tracking, UpstreamTracking::Tracked(_)))
                    .and_then(|upstream| upstream.branch_name());
                let options = upstream_name.is_none().then_some(PushOptions::SetUpstream);
                let remote_branch = upstream_name.unwrap_or(&name).to_string();
                let output = push(
                    &actions,
                    &repository,
                    name.clone().into(),
                    remote_branch.clone().into(),
                    remote.name.clone(),
                    options,
                    cx,
                )
                .await?;
                Finished::message(if output.stderr.contains("Everything up-to-date") {
                    format!("{}/{remote_branch} is up to date", remote.name)
                } else {
                    format!("Pushed {name} to {}/{remote_branch}", remote.name)
                })
            },
        );
    }

    /// Updates the current branch like Update Project. Another branch only moves forward, without
    /// being checked out.
    pub(crate) fn update_branch(
        &mut self,
        branch: Branch,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        if branch.is_head && self.project.read(cx).is_local() {
            let method = crate::feather_update::remembered_method(cx);
            let place = crate::feather_update::remembered_place(&self.project, cx);
            self.update_project(method, place, vec![repository], window, cx);
            return;
        }
        let actions = cx.weak_entity();
        self.perform(
            "pull",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let name = branch.name().to_string();
                let upstream = branch
                    .upstream
                    .clone()
                    .with_context(|| format!("{name} has no remote branch to pull from"))?;
                let Some(remote) = choose_remote(&actions, &repository, &name, false, cx).await?
                else {
                    return Ok(Finished::Nothing);
                };
                let operation_name = SharedString::from(format!("git pull {}", remote.name));
                let askpass = actions.update_where_begun(cx, |this, window, cx| {
                    this.askpass_delegate(operation_name, window, cx)
                })?;

                if branch.is_head {
                    let pull = repository.update(cx, |repository, cx| {
                        repository.pull(None, remote.name.clone(), false, askpass, cx)
                    });
                    return match pull.await? {
                        Ok(_) => Finished::message(format!("Pulled {name}")),
                        Err(error) => match stopped_operation(&repository, cx).await? {
                            Some(operation) => Finished::operation(
                                OperationOutcome::Stopped {
                                    operation,
                                    message: error.to_string(),
                                },
                                "",
                            ),
                            None => Err(error),
                        },
                    };
                }

                repository
                    .update(cx, |repository, cx| {
                        repository.fetch(FetchOptions::Remote(remote), Some(askpass), cx)
                    })
                    .await??;
                let operation = GitOperation::FastForwardBranch {
                    name: name.clone(),
                    reference: upstream.ref_name.to_string(),
                };
                Finished::operation(
                    run_operation(&repository, operation, cx).await?,
                    format!("Updated {name}"),
                )
            },
        );
    }

    pub(crate) fn askpass_delegate(
        &self,
        operation: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AskPassDelegate {
        let workspace = self.workspace_for(window, cx);
        let window = window.window_handle();
        AskPassDelegate::new_with_cancellation(
            &mut cx.to_async(),
            move |prompt, sender, cancellation, cx| {
                window
                    .update(cx, |_, window, cx| {
                        workspace.update(cx, |workspace, cx| {
                            workspace.toggle_modal(window, cx, |window, cx| {
                                AskPassModal::new(
                                    operation.clone(),
                                    prompt.into(),
                                    sender,
                                    cancellation,
                                    window,
                                    cx,
                                )
                            });
                        })
                    })
                    .log_err();
            },
        )
    }

    /// Continues, skips or aborts what waits in this repository.
    fn finish_operation(
        &mut self,
        operation: GitOperation,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(name) = self.waiting_operation_name(&repository) else {
            return;
        };
        let actions = cx.weak_entity();
        let repository_id = repository.read(cx).id;
        let place = self.place_of(&repository, cx);
        let done = match operation {
            GitOperation::Abort => format!("Aborted the {name}. Everything is as it was before."),
            _ => format!("Finished the {name}"),
        };
        self.perform(name, repository, window, cx, async move |repository, cx| {
            if operation == GitOperation::Abort
                && !ask(
                    &format!("Abort the {name}{place}?"),
                    "Everything goes back to the state before it. Conflicts that you have resolved since then are lost.",
                    "Abort",
                    cx,
                )
                .await?
            {
                return Ok(Finished::Nothing);
            }
            let outcome = run_operation(&repository, operation, cx).await?;
            if !matches!(outcome, OperationOutcome::Done { .. }) {
                return Finished::operation(outcome, done);
            }
            let saved = actions.update(cx, |this, _| this.saved_changes.remove(&repository_id))?;
            // The update can have been in another window, or before a restart.
            let saved = match saved {
                Some(saved) => Some(saved),
                None => crate::feather_update::find_waiting(&repository, cx).await,
            };
            let Some(saved) = saved else {
                return Finished::operation(outcome, done);
            };
            match crate::feather_update::restore_changes(&repository, saved, cx).await {
                Some(problem) => {
                    actions.update_where_begun(cx, |this, window, cx| {
                        this.explain(
                            PromptLevel::Warning,
                            "Your uncommitted changes need attention",
                            &problem,
                            window,
                            cx,
                        );
                    })?;
                    Finished::operation(outcome, done)
                }
                None => Finished::operation(
                    outcome,
                    format!("{done} Your uncommitted changes are back."),
                ),
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn abort_for_test(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(waiting) = self.waiting.first() {
            let repository = waiting.repository.clone();
            self.finish_operation(GitOperation::Abort, repository, window, cx);
        }
    }

    /// Where something happens, for a project with several repositories.
    pub(crate) fn place_of(&self, repository: &Entity<Repository>, cx: &App) -> String {
        self.name_among_several(repository, cx)
            .map(|name| format!(" in {name}"))
            .unwrap_or_default()
    }

    /// The name that tells a repository apart from the others. `None` when there are no others.
    fn name_among_several(
        &self,
        repository: &Entity<Repository>,
        cx: &App,
    ) -> Option<SharedString> {
        let project = self.project.read(cx);
        if project.repositories(cx).len() < 2 {
            return None;
        }
        let repository = repository.read(cx);
        let names = project.git_store().read(cx).display_names(cx);
        Some(
            names
                .get(&repository.id)
                .cloned()
                .unwrap_or_else(|| repository.display_name()),
        )
    }

    fn mark_resolved(
        &mut self,
        path: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.perform(
            "resolve",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let outcome =
                    run_operation(&repository, GitOperation::MarkResolved { path }, cx).await?;
                // The operation itself still waits, so this is not its end.
                match outcome {
                    OperationOutcome::Done { .. } => Ok(Finished::Nothing),
                    outcome => Finished::operation(outcome, ""),
                }
            },
        );
    }

    fn open_conflicted_file(
        &self,
        path: &str,
        repository: &Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_path = RepoPath::new(path)
            .log_err()
            .and_then(|path| repository.read(cx).repo_path_to_project_path(&path, cx));
        let Some(project_path) = project_path else {
            return;
        };
        let workspace = self.workspace_for(window, cx);
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .open_path(project_path, None, true, window, cx)
                        .detach_and_log_err(cx);
                })
                .log_err();
        });
    }

    pub(crate) fn compare(
        &mut self,
        from: Oid,
        to: Option<Oid>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace_for(window, cx);
        self.perform(
            "comparison",
            repository,
            window,
            cx,
            async move |repository, cx| {
                cx.update(|window, cx| {
                    CommitView::open_comparison(from, to, repository, workspace, window, cx)
                })?
                .await?;
                Ok(Finished::Nothing)
            },
        );
    }

    /// The bar about an operation that waits in the middle.
    fn render_waiting(
        &self,
        waiting: &WaitingOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_running = self.running.is_some();
        let stopped = &waiting.operation;
        let id = waiting.repository.entity_id();
        let this = cx.weak_entity();
        let finish = |operation: GitOperation| {
            let (this, repository) = (this.clone(), waiting.repository.clone());
            move |_: &ClickEvent, window: &mut Window, cx: &mut App| {
                this.update(cx, |this, cx| {
                    this.finish_operation(operation.clone(), repository.clone(), window, cx);
                })
                .ok();
            }
        };
        let mut buttons = h_flex().gap_2().child(
            Button::new(("continue-operation", id), "Continue")
                .style(ButtonStyle::Filled)
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .disabled(is_running)
                .on_click(finish(GitOperation::Continue)),
        );
        if !stopped.conflicted_files.is_empty() {
            buttons = buttons.child(
                Button::new(("resolve-conflicts", id), "Resolve Conflicts…")
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .disabled(is_running)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(
                            Box::new(zed_actions::feather_merge::ShowConflicts),
                            cx,
                        );
                    }),
            );
        }
        if stopped.can_skip {
            buttons = buttons.child(
                Button::new(("skip-commit", id), "Skip")
                    .label_size(LabelSize::Small)
                    .tab_index(0isize)
                    .disabled(is_running)
                    .tooltip(Tooltip::text("Leave this commit out and go on"))
                    .on_click(finish(GitOperation::Skip)),
            );
        }
        buttons = buttons.child(
            Button::new(("abort-operation", id), "Abort")
                .label_size(LabelSize::Small)
                .tab_index(0isize)
                .disabled(is_running)
                .tooltip(Tooltip::text("Go back to the state before"))
                .on_click(finish(GitOperation::Abort)),
        );
        let mut description = describe_stopped(stopped);
        if let Some(name) = self.name_among_several(&waiting.repository, cx) {
            description = format!("{name}: {description}");
        }
        v_flex()
            .gap(Metrics::get(cx).panel_toolbar_inset_y.rems())
            .px(Metrics::get(cx).panel_toolbar_inset_x.rems())
            .py(Metrics::get(cx).panel_toolbar_inset_y.rems())
            .child(
                Banner::new()
                    .severity(Severity::Warning)
                    .child(Label::new(description).size(LabelSize::Small))
                    .action_slot(buttons),
            )
            .when(!stopped.conflicted_files.is_empty(), |this| {
                this.child(self.render_conflicts(waiting, window, cx))
            })
    }

    fn render_conflicts(
        &self,
        waiting: &WaitingOperation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_running = self.running.is_some();
        let files = &waiting.operation.conflicted_files;
        let repository = &waiting.repository;
        let id = repository.entity_id();
        div()
            .child(
                v_flex()
                    .id(("conflicted-files", id))
                    .max_h(rems(8.))
                    .overflow_y_scroll()
                    .track_scroll(&waiting.scroll_handle)
                    .children(files.iter().enumerate().map(|(index, path)| {
                        h_flex()
                            .w_full()
                            .min_h(Metrics::get(cx).row_height.rems())
                            .px(Metrics::get(cx).header_inset.rems())
                            .gap_1p5()
                            .justify_between()
                            .child(
                                Button::new(
                                    ElementId::from((
                                        ElementId::from(("conflicted-file", id)),
                                        index.to_string(),
                                    )),
                                    path.clone(),
                                )
                                .label_size(LabelSize::Small)
                                .truncate(true)
                                .start_icon(
                                    Icon::new(IconName::GitMergeConflict)
                                        .size(IconSize::Small)
                                        .color(Color::Conflict),
                                )
                                .tab_index(0isize)
                                .tooltip(Tooltip::text("Open and Resolve"))
                                .on_click(cx.listener({
                                    let (path, repository) = (path.clone(), repository.clone());
                                    move |this, _, window, cx| {
                                        this.open_conflicted_file(&path, &repository, window, cx);
                                    }
                                })),
                            )
                            .child(
                                Button::new(
                                    ElementId::from((
                                        ElementId::from(("mark-resolved", id)),
                                        index.to_string(),
                                    )),
                                    "Mark as Resolved",
                                )
                                .label_size(LabelSize::Small)
                                .tab_index(0isize)
                                .disabled(is_running)
                                .tooltip(Tooltip::text(
                                    "Take the file as it is now, or its deletion when it is gone",
                                ))
                                .on_click(cx.listener({
                                    let (path, repository) = (path.clone(), repository.clone());
                                    move |this, _, window, cx| {
                                        this.mark_resolved(
                                            path.clone(),
                                            repository.clone(),
                                            window,
                                            cx,
                                        );
                                    }
                                })),
                            )
                    })),
            )
            .vertical_scrollbar_for(&waiting.scroll_handle, window, cx)
    }
}

impl Render for GitActions {
    /// The bar about an operation that waits in the middle. Empty when there is none.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.running.map(|name| {
            h_flex()
                .px(Metrics::get(cx).header_inset.rems())
                .py_1p5()
                .gap_1p5()
                .child(
                    Icon::new(IconName::LoadCircle)
                        .size(IconSize::Small)
                        .color(Color::Accent)
                        .with_rotate_animation(3),
                )
                .child(
                    Label::new(format!("Running the {name}"))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
        });
        let waiting = self
            .waiting
            .iter()
            .map(|waiting| self.render_waiting(waiting, window, cx).into_any_element())
            .collect::<Vec<_>>();
        v_flex().w_full().children(running).children(waiting)
    }
}

pub(crate) async fn ask_git(
    repository: &Entity<Repository>,
    request: GitRequest,
    cx: &mut AsyncWindowContext,
) -> Result<GitResponse> {
    repository
        .update(cx, |repository, cx| repository.ask_git(request, cx))
        .await
}

pub(crate) async fn stopped_operation(
    repository: &Entity<Repository>,
    cx: &mut gpui::AsyncApp,
) -> Result<Option<StoppedOperation>> {
    let response = repository
        .update(cx, |repository, cx| {
            repository.ask_git(GitRequest::StoppedOperation, cx)
        })
        .await?;
    match response {
        GitResponse::StoppedOperation(stopped) => Ok(stopped),
        _ => bail!("Git answered another question"),
    }
}

pub(crate) async fn run_operation(
    repository: &Entity<Repository>,
    operation: GitOperation,
    cx: &mut AsyncWindowContext,
) -> Result<OperationOutcome> {
    repository
        .update(cx, |repository, cx| {
            repository.run_git_operation(operation, cx)
        })
        .await
}

/// Git works on the files on disk, so the edits of the editors have to be there first.
pub(crate) async fn save_unsaved_files(
    project: Entity<Project>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let save = cx.update(|_, cx| {
        project.update(cx, |project, cx| {
            let mut buffers = HashSet::default();
            for buffer in project.opened_buffers(cx) {
                let state = buffer.read(cx);
                let Some(file) = state.file() else {
                    continue;
                };
                if !state.is_dirty() || !file.disk_state().exists() {
                    continue;
                }
                // Saving would overwrite what is on disk now.
                anyhow::ensure!(
                    !state.has_conflict(),
                    "{} was changed on disk while it has unsaved changes. Save or reload it first.",
                    file.full_path(cx).display()
                );
                buffers.insert(buffer.clone());
            }
            anyhow::Ok(project.save_buffers(buffers, cx))
        })
    })??;
    save.await
}

/// Whether the user presses `confirm`.
pub(crate) async fn ask(
    title: &str,
    detail: &str,
    confirm: &'static str,
    cx: &mut AsyncWindowContext,
) -> Result<bool> {
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Warning,
            title,
            Some(detail),
            &[confirm, "Cancel"],
            cx,
        )
    })?;
    // The prompt can also be closed without an answer.
    Ok(answer.await == Ok(0))
}

pub(crate) async fn choose_remote(
    actions: &WeakEntity<GitActions>,
    repository: &Entity<Repository>,
    branch: &str,
    is_push: bool,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Remote>> {
    let remotes = repository
        .update(cx, |repository, _| {
            repository.get_remotes(Some(branch.to_string()), is_push)
        })
        .await??;
    anyhow::ensure!(!remotes.is_empty(), "The repository has no remote");
    let names = remotes
        .iter()
        .map(|remote| remote.name.clone())
        .collect::<Vec<_>>();
    let choice = actions
        .update_where_begun(cx, |this, window, cx| {
            let workspace = this.workspace_for(window, cx);
            picker_prompt::prompt("Choose the remote", names, workspace, window, cx)
        })?
        .await;
    Ok(choice.and_then(|index| remotes.get(index).cloned()))
}

pub(crate) async fn push(
    actions: &WeakEntity<GitActions>,
    repository: &Entity<Repository>,
    source: SharedString,
    remote_branch: SharedString,
    remote: SharedString,
    options: Option<PushOptions>,
    cx: &mut AsyncWindowContext,
) -> Result<RemoteCommandOutput> {
    let operation = SharedString::from(format!("git push {remote}"));
    let askpass = actions.update_where_begun(cx, |this, window, cx| {
        this.askpass_delegate(operation, window, cx)
    })?;
    repository
        .update(cx, |repository, cx| {
            repository.push(source, remote_branch, remote, options, askpass, cx)
        })
        .await
        .map_err(|_| anyhow!("the push was dropped"))?
}

pub(crate) fn current_branch_name(repository: &Entity<Repository>, cx: &App) -> SharedString {
    repository
        .read(cx)
        .branch
        .as_ref()
        .map_or("HEAD".into(), |branch| branch.name().to_string().into())
}

fn operation_name(kind: StoppedOperationKind) -> &'static str {
    match kind {
        StoppedOperationKind::CherryPick => "cherry-pick",
        StoppedOperationKind::Revert => "revert",
        StoppedOperationKind::Merge => "merge",
        StoppedOperationKind::Rebase => "rebase",
    }
}

fn describe_stopped(stopped: &StoppedOperation) -> String {
    let mut text = format!("The {} waits", operation_name(stopped.kind));
    if let Some(commit) = &stopped.commit {
        text.push_str(&format!(" at \"{commit}\""));
    }
    text.push_str(&match stopped.conflicted_files.len() {
        0 => ". No file has conflicts".to_string(),
        1 => ". 1 file has conflicts".to_string(),
        count => format!(". {count} files have conflicts"),
    });
    match stopped.remaining {
        0 => {}
        1 => text.push_str(", 1 more commit follows"),
        count => text.push_str(&format!(", {count} more commits follow")),
    }
    text.push('.');
    text
}

pub(crate) fn count_commits(count: usize) -> String {
    match count {
        1 => "1 commit".into(),
        count => format!("{count} commits"),
    }
}

pub(crate) fn commits_are(count: usize) -> String {
    match count {
        1 => "1 commit is".into(),
        count => format!("{count} commits are"),
    }
}

pub(crate) fn name_files(files: &[String]) -> String {
    if files.is_empty() {
        return "• files with uncommitted changes".into();
    }
    let mut text = files
        .iter()
        .take(MOST_NAMED_FILES)
        .map(|file| format!("• {file}"))
        .collect::<Vec<_>>()
        .join("\n");
    if files.len() > MOST_NAMED_FILES {
        text.push_str(&format!("\n… and {} more", files.len() - MOST_NAMED_FILES));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_a_long_list_of_files_says_how_many_are_left_out() {
        let files = (0..MOST_NAMED_FILES + 3)
            .map(|index| format!("{index}.txt"))
            .collect::<Vec<_>>();
        let text = name_files(&files);
        assert!(text.starts_with("• 0.txt\n"));
        assert!(text.ends_with("… and 3 more"), "{text}");
        assert_eq!(name_files(&files[..2]), "• 0.txt\n• 1.txt");
    }

    #[test]
    fn test_the_bar_tells_where_an_operation_waits() {
        let mut stopped = StoppedOperation {
            kind: StoppedOperationKind::CherryPick,
            commit: Some("Add ünï".into()),
            remaining: 2,
            conflicted_files: vec!["a.txt".into()],
            can_skip: true,
        };
        assert_eq!(
            describe_stopped(&stopped),
            "The cherry-pick waits at \"Add ünï\". 1 file has conflicts, 2 more commits follow."
        );
        stopped.commit = None;
        stopped.remaining = 0;
        stopped.conflicted_files.clear();
        assert_eq!(
            describe_stopped(&stopped),
            "The cherry-pick waits. No file has conflicts."
        );
    }
}
