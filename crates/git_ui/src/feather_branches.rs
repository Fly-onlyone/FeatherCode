//! The popup of the branch widget, with the entries of JetBrains IDEs in their order, and the
//! actions on one branch, which the tree of the Git window offers too.

use crate::{
    commit_view::CommitView,
    feather_branch_tree::{Group, Row, build_rows, default_favorites},
    feather_fields_modal::{FieldsModal, ModalField, open_after_menu},
    feather_git_actions::{
        Finished, GitActions, UpdateGitActions as _, ask, ask_git, choose_remote,
        current_branch_name, is_restricted, push, run_operation, save_unsaved_files,
    },
    feather_git_window::{GitWindow, git_actions},
    git_graph::handler,
};
use anyhow::{Result, bail, ensure};
use collections::{HashMap, HashSet};
use editor::{Editor, EditorEvent};
use git::{
    feather_operations::{GitOperation, GitRequest, GitResponse, RebaseOption, short_reference},
    repository::{Branch, CreateWorktreeTarget, FetchOptions, UpdateMethod},
};
use git_ui_core::worktree_picker::open_worktree_paths_in_new_window;
use gpui::{
    Action, App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, Global,
    ListSizingBehavior, Pixels, Point, PromptLevel, ScrollStrategy, SharedString, Subscription,
    Task, UniformListScrollHandle, WeakEntity, Window, anchored, deferred, point, uniform_list,
};
use menu::{
    Cancel, Confirm, SelectChild, SelectFirst, SelectLast, SelectNext, SelectParent, SelectPrevious,
};
use project::{
    git_store::{Repository, RepositoryEvent},
    project_settings::ProjectSettings,
};
use settings::Settings as _;
use std::{
    ops::Range,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};
use ui::{
    ContextMenu, Divider, KeyBinding, ListItem, ListItemSpacing, Metrics, WithScrollbar as _,
    field_shape, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

/// The popup asks the remotes about new commits at most this often.
const FETCH_AGAIN_AFTER: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BranchCommand {
    Checkout,
    NewBranch,
    NewWorktree,
    CheckoutAndRebase,
    Compare,
    ShowDifference,
    Rebase,
    Merge,
    Update,
    PullWithRebase,
    PullWithMerge,
    Push,
    PushTag,
    Rename,
    Delete,
}

/// The actions on a branch or a tag, in groups. `current` is `None` when no branch is checked out.
pub(crate) fn branch_commands(
    reference: &str,
    is_head: bool,
    has_upstream: bool,
    current: Option<&str>,
) -> Vec<Vec<(BranchCommand, String)>> {
    use BranchCommand::*;

    let Some(kind) = Group::of(reference) else {
        return Vec::new();
    };
    let name = short_reference(reference);
    let entry = |command, label: &str| (command, label.to_string());
    let other = current.filter(|_| !is_head);
    let mut groups = Vec::new();

    let mut checkout = Vec::new();
    if !is_head {
        checkout.push(entry(Checkout, "Checkout"));
    }
    checkout.push((NewBranch, format!("New Branch from {name}…")));
    if let Some(current) = other
        && kind != Group::Tags
    {
        checkout.push((
            CheckoutAndRebase,
            format!("Checkout and Rebase onto {current}"),
        ));
    }
    checkout.push((NewWorktree, format!("New Worktree from {name}…")));
    groups.push(checkout);

    let mut compare = Vec::new();
    if let Some(current) = other {
        compare.push((Compare, format!("Compare with {current}")));
    }
    compare.push(entry(ShowDifference, "Show Diff with Working Tree"));
    groups.push(compare);

    if let Some(current) = other {
        let mut combine = Vec::new();
        if kind != Group::Tags {
            combine.push((Rebase, format!("Rebase {current} onto {name}")));
        }
        combine.push((Merge, format!("Merge {name} into {current}")));
        groups.push(combine);
    }

    match kind {
        Group::Local => {
            let mut share = Vec::new();
            if has_upstream {
                share.push(entry(Update, "Update"));
            }
            share.push(entry(Push, "Push…"));
            groups.push(share);
            let mut change = vec![entry(Rename, "Rename…")];
            if !is_head {
                change.push(entry(Delete, "Delete"));
            }
            groups.push(change);
        }
        Group::Remote => {
            if let Some(current) = current {
                groups.push(vec![
                    (PullWithRebase, format!("Pull into {current} Using Rebase")),
                    (PullWithMerge, format!("Pull into {current} Using Merge")),
                ]);
            }
            groups.push(vec![entry(Delete, "Delete on the Remote…")]);
        }
        Group::Tags => groups.push(vec![
            entry(PushTag, "Push to Remote…"),
            entry(Delete, "Delete"),
        ]),
    }
    groups
}

pub(crate) fn run_branch_command(
    actions: &mut GitActions,
    command: BranchCommand,
    reference: SharedString,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut Context<GitActions>,
) {
    let name = short_reference(&reference).to_string();
    let branch = repository
        .read(cx)
        .branch_list
        .iter()
        .find(|branch| branch.ref_name == reference)
        .cloned();
    match command {
        BranchCommand::Checkout if Group::of(&reference) == Some(Group::Tags) => {
            actions.check_out_commit(reference.to_string(), name.into(), repository, window, cx);
        }
        BranchCommand::Checkout => actions.check_out_branch(reference, repository, window, cx),
        BranchCommand::NewBranch => {
            actions.create_branch(reference.to_string(), &name, repository, window, cx);
        }
        BranchCommand::NewWorktree => {
            actions.ask_for_worktree(Some(reference), repository, window, cx);
        }
        BranchCommand::CheckoutAndRebase => {
            actions.check_out_and_rebase(reference, repository, window, cx);
        }
        BranchCommand::Compare => {
            actions.compare_with_current(reference, repository, window, cx);
        }
        BranchCommand::ShowDifference => {
            actions.compare_with_worktree(reference, repository, window, cx);
        }
        BranchCommand::Rebase => actions.rebase_onto(reference, repository, window, cx),
        BranchCommand::Merge => actions.merge(reference, repository, window, cx),
        BranchCommand::Update => {
            if let Some(branch) = branch {
                actions.update_branch(branch, repository, window, cx);
            }
        }
        BranchCommand::PullWithRebase => {
            actions.pull_remote_branch(reference, UpdateMethod::Rebase, repository, window, cx);
        }
        BranchCommand::PullWithMerge => {
            actions.pull_remote_branch(reference, UpdateMethod::Merge, repository, window, cx);
        }
        BranchCommand::Push => {
            if let Some(branch) = branch {
                actions.push_branch(branch, repository, window, cx);
            }
        }
        BranchCommand::PushTag => actions.push_tag(reference, repository, window, cx),
        BranchCommand::Rename => actions.rename_branch(name, repository, window, cx),
        BranchCommand::Delete => match Group::of(&reference) {
            Some(Group::Tags) => actions.delete_tag(name, repository, window, cx),
            Some(Group::Remote) => {
                actions.delete_remote_branch(reference, repository, window, cx);
            }
            _ => actions.delete_branch(name, repository, window, cx),
        },
    }
}

/// The submenu with the actions on the remote branch that a local one follows. `before_run` closes
/// what the menu belongs to.
pub(crate) fn add_tracked_branch(
    menu: ContextMenu,
    upstream: Option<SharedString>,
    current: Option<&str>,
    actions: &Entity<GitActions>,
    repository: &Entity<Repository>,
    before_run: impl Fn(&mut Window, &mut App) + 'static,
) -> ContextMenu {
    let Some(upstream) = upstream.filter(|upstream| Group::of(upstream) == Some(Group::Remote))
    else {
        return menu;
    };
    let commands = branch_commands(&upstream, false, false, current);
    let (actions, repository) = (actions.clone(), repository.clone());
    let before_run = Rc::new(before_run);
    menu.submenu(
        format!("Tracked Branch '{}'", short_reference(&upstream)),
        move |mut menu, _, _| {
            for (index, group) in commands.iter().enumerate() {
                if index > 0 {
                    menu = menu.separator();
                }
                for (command, label) in group {
                    let command = *command;
                    let upstream = upstream.clone();
                    let run = handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            run_branch_command(
                                actions,
                                command,
                                upstream.clone(),
                                repository,
                                window,
                                cx,
                            );
                        },
                    );
                    let before_run = before_run.clone();
                    menu = menu.entry(label.clone(), None, move |window, cx| {
                        before_run(window, cx);
                        run(window, cx);
                    });
                }
            }
            menu
        },
    )
    .separator()
}

/// The incoming and the outgoing commits of a branch, as of the last fetch. Of a branch that several
/// repositories have, all of them.
pub(crate) fn tracking_arrows<'a>(
    branches: impl IntoIterator<Item = &'a Branch>,
) -> Option<AnyElement> {
    let (mut ahead, mut behind) = (0, 0);
    for branch in branches {
        let tracking = branch.upstream.as_ref().map(|upstream| upstream.tracking);
        if let Some(status) = tracking.and_then(|tracking| tracking.status()) {
            ahead += status.ahead;
            behind += status.behind;
        }
    }
    if ahead == 0 && behind == 0 {
        return None;
    }
    let count = |icon: IconName, color: Color, count: u32| {
        h_flex()
            .child(Icon::new(icon).size(IconSize::XSmall).color(color))
            .child(
                Label::new(count.to_string())
                    .size(LabelSize::XSmall)
                    .color(color),
            )
    };
    Some(
        h_flex()
            .flex_none()
            .gap_1()
            .when(behind > 0, |this| {
                this.child(count(IconName::ArrowDownRight, Color::Accent, behind))
            })
            .when(ahead > 0, |this| {
                this.child(count(IconName::ArrowUpRight, Color::Success, ahead))
            })
            .into_any_element(),
    )
}

#[derive(Default)]
struct LastFetches(HashMap<Arc<Path>, Instant>);

impl Global for LastFetches {}

/// Fetches without asking for anything, so that the arrows are right. A repository of a project
/// that is not trusted is left alone.
fn fetch_quietly(repository: &Entity<Repository>, cx: &mut App) {
    if !ProjectSettings::get_global(cx).git.auto_fetch.enabled || !repository.read(cx).is_trusted()
    {
        return;
    }
    let path = repository.read(cx).work_directory_abs_path.clone();
    let now = Instant::now();
    let fetches = cx.default_global::<LastFetches>();
    if fetches
        .0
        .get(&path)
        .is_some_and(|last| now.duration_since(*last) < FETCH_AGAIN_AFTER)
    {
        return;
    }
    fetches.0.insert(path, now);
    let fetch = repository.update(cx, |repository, cx| {
        repository.fetch(FetchOptions::All, None, cx)
    });
    cx.spawn(async move |_| {
        // Nobody asked for this fetch, so a remote that wants a password is only noted.
        if let Ok(Err(error)) = fetch.await {
            log::debug!("fetching for the branch popup failed: {error:#}");
        }
    })
    .detach();
}

impl GitActions {
    pub(crate) fn fetch_all(
        &mut self,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let actions = cx.weak_entity();
        self.perform(
            "fetch",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let askpass = actions.update_where_begun(cx, |this, window, cx| {
                    this.askpass_delegate("git fetch --all".into(), window, cx)
                })?;
                repository
                    .update(cx, |repository, cx| {
                        repository.fetch(FetchOptions::All, Some(askpass), cx)
                    })
                    .await??;
                Finished::message("Fetched all remotes")
            },
        );
    }

    /// Checks out a branch and rebases it onto the branch that was checked out before.
    pub(crate) fn check_out_and_rebase(
        &mut self,
        reference: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(onto) = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.name().to_string())
        else {
            return;
        };
        let name = short_reference(&reference).to_string();
        let is_remote = Group::of(&reference) == Some(Group::Remote);
        let project = self.project.clone();
        self.perform(
            "rebase",
            repository,
            window,
            cx,
            async move |repository, cx| {
                save_unsaved_files(project, cx).await?;
                let done = format!("Checked out {name} and rebased it onto {onto}");
                // A branch of a remote gets its local branch first.
                let branch = if is_remote {
                    let checkout = GitOperation::CheckOutBranch {
                        reference: reference.to_string(),
                    };
                    let outcome = run_operation(&repository, checkout, cx).await?;
                    if !matches!(
                        outcome,
                        git::feather_operations::OperationOutcome::Done { .. }
                    ) {
                        return Finished::operation(outcome, "");
                    }
                    None
                } else {
                    Some(name)
                };
                let rebase = GitOperation::RebaseWith {
                    upstream: onto,
                    onto: None,
                    branch,
                    options: Vec::<RebaseOption>::new(),
                };
                Finished::operation(run_operation(&repository, rebase, cx).await?, done)
            },
        );
    }

    pub(crate) fn compare_with_worktree(
        &mut self,
        reference: SharedString,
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
                let name = short_reference(&reference).to_string();
                cx.update(|window, cx| {
                    CommitView::open_comparison_of(
                        reference.to_string(),
                        name,
                        None,
                        repository,
                        workspace,
                        window,
                        cx,
                    )
                })?
                .await?;
                Ok(Finished::Nothing)
            },
        );
    }

    pub(crate) fn delete_tag(
        &mut self,
        name: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = self.place_of(&repository, cx);
        self.perform(
            "delete",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let is_confirmed = ask(
                    &format!("Delete the tag {name}{place}?"),
                    "It is deleted here only. A remote that has it keeps it.",
                    "Delete",
                    cx,
                )
                .await?;
                if !is_confirmed {
                    return Ok(Finished::Nothing);
                }
                let done = format!("Deleted the tag {name}");
                let operation = GitOperation::DeleteTag { name };
                Finished::operation(run_operation(&repository, operation, cx).await?, done)
            },
        );
    }

    pub(crate) fn push_tag(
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
        self.perform(
            "push",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let Some(remote) = choose_remote(&actions, &repository, "HEAD", true, cx).await?
                else {
                    return Ok(Finished::Nothing);
                };
                push(
                    &actions,
                    &repository,
                    reference.clone(),
                    reference.clone(),
                    remote.name.clone(),
                    None,
                    cx,
                )
                .await?;
                Finished::message(format!(
                    "Pushed {} to {}",
                    short_reference(&reference),
                    remote.name
                ))
            },
        );
    }

    /// Asks for the branch and the folder of a new worktree. `start` is a branch or a tag, and the
    /// last commit without it.
    pub(crate) fn ask_for_worktree(
        &mut self,
        start: Option<SharedString>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.are_available(cx) {
            return;
        }
        // A checkout runs hooks and filters of the repository.
        if is_restricted(&self.project, cx) {
            self.explain(
                PromptLevel::Warning,
                "The project is not trusted",
                "Feather makes no worktree of a project that is not trusted. Trust it first.",
                window,
                cx,
            );
            return;
        }
        // The files of a remote branch are here already, and only a local branch can be checked out.
        let existing = start
            .as_ref()
            .filter(|start| Group::of(start) == Some(Group::Local))
            .map(|start| short_reference(start).to_string())
            .filter(|name| {
                let repository = repository.read(cx);
                let branch = repository.branch.as_ref();
                branch.is_none_or(|branch| branch.name() != name)
            });
        let label = match &start {
            Some(start) => short_reference(start).to_string(),
            None => current_branch_name(&repository, cx).to_string(),
        };
        let name = existing.unwrap_or_default();
        let folder = {
            let root = repository.read(cx).work_directory_abs_path.clone();
            let suffix = label.replace(|character: char| !character.is_alphanumeric(), "-");
            let name = root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            root.with_file_name(format!("{name}-{suffix}"))
        };
        let actions = cx.weak_entity();
        open_after_menu(
            self.workspace_for(window, cx),
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FieldsModal::new(
                        format!("New Worktree from {label}"),
                        vec![
                            ModalField {
                                label: "Branch for the worktree, an existing or a new one",
                                placeholder: "Branch name",
                                initial_text: name,
                            },
                            ModalField {
                                label: "Location, a folder that is empty or not there yet",
                                placeholder: "Folder",
                                initial_text: folder.to_string_lossy().into_owned(),
                            },
                        ],
                        vec!["Create and Open", "Create"],
                        move |texts, button, window, cx| {
                            let [name, folder] = texts else {
                                return Ok(());
                            };
                            actions.update(cx, |actions, cx| {
                                actions.create_worktree(
                                    name,
                                    PathBuf::from(folder),
                                    start.clone(),
                                    button == 0,
                                    repository.clone(),
                                    window,
                                    cx,
                                )
                            })?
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

    #[allow(clippy::too_many_arguments)]
    fn create_worktree(
        &mut self,
        name: &str,
        folder: PathBuf,
        start: Option<SharedString>,
        is_opened: bool,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        ensure!(!name.is_empty(), "Enter a name for the branch.");
        ensure!(
            folder.is_absolute(),
            "Enter the whole path of the folder, from the drive on."
        );
        let reference = format!("refs/heads/{name}");
        let is_existing = repository
            .read(cx)
            .branch_list
            .iter()
            .any(|branch| branch.ref_name.as_str() == reference);
        let target = if is_existing {
            // A new start for a branch that is there already would be left out without a word.
            ensure!(
                start.as_ref().is_none_or(|start| *start == reference),
                "The branch {name} exists already. Choose another name, or make the worktree from {name}."
            );
            CreateWorktreeTarget::ExistingBranch {
                branch_name: name.to_string(),
            }
        } else {
            let name = git::normalize_branch_name(name);
            CreateWorktreeTarget::NewBranch {
                branch_name: name,
                base_sha: start.as_ref().map(|start| start.to_string()),
            }
        };
        if self.is_running() {
            bail!("Another Git operation is running. Wait until it has ended.");
        }
        let workspace = self.workspace_for(window, cx);
        self.perform(
            "worktree",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let created = repository.update(cx, |repository, _| {
                    repository.create_worktree(target, folder.clone())
                });
                created.await??;
                let done = format!("The worktree is in {}", folder.display());
                if is_opened {
                    workspace.update_in(cx, |workspace, window, cx| {
                        open_worktree_paths_in_new_window(workspace, vec![folder], window, cx);
                    })?;
                }
                Finished::message(done)
            },
        );
        Ok(())
    }

    /// Asks for a tag, a hash or anything else that names a commit, and checks it out.
    pub(crate) fn ask_for_revision(
        &mut self,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.are_available(cx) {
            return;
        }
        let actions = cx.weak_entity();
        open_after_menu(
            self.workspace_for(window, cx),
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FieldsModal::new(
                        "Checkout Tag or Revision",
                        vec![ModalField {
                            label: "Git reference",
                            placeholder: "branch, tag or commit",
                            initial_text: String::new(),
                        }],
                        vec!["Checkout"],
                        move |texts, _, window, cx| {
                            let revision = texts.first().cloned().unwrap_or_default();
                            anyhow::ensure!(!revision.is_empty(), "Enter a tag or a revision");
                            actions.update(cx, |this, cx| {
                                this.check_out_revision(revision, repository.clone(), window, cx);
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
    }

    fn check_out_revision(
        &mut self,
        revision: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let local = format!("refs/heads/{revision}");
        let is_branch = repository
            .read(cx)
            .branch_list
            .iter()
            .any(|branch| branch.ref_name.as_str() == local);
        if is_branch {
            self.check_out_branch(local.into(), repository, window, cx);
            return;
        }
        self.perform("checkout", repository, window, cx, async move |repository, cx| {
            let request = GitRequest::ResolveRevision {
                revision: revision.clone(),
            };
            let GitResponse::Revision(_) = ask_git(&repository, request, cx).await? else {
                bail!("Git answered another question");
            };
            let is_confirmed = ask(
                &format!("Check out {revision} without a branch?"),
                "You are then on no branch (a \"detached HEAD\"). New commits belong to no branch and are easily lost when you check out something else.",
                "Check Out",
                cx,
            )
            .await?;
            if !is_confirmed {
                return Ok(Finished::Nothing);
            }
            let done = format!("Checked out {revision}");
            let operation = GitOperation::CheckOutCommit { commit: revision };
            Finished::operation(run_operation(&repository, operation, cx).await?, done)
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PopupAction {
    UpdateProject,
    Commit,
    Push,
    NewBranch,
    NewWorktree,
    CheckoutRevision,
}

impl PopupAction {
    fn label(self) -> &'static str {
        match self {
            Self::UpdateProject => "Update Project…",
            Self::Commit => "Commit…",
            Self::Push => "Push…",
            Self::NewBranch => "New Branch…",
            Self::NewWorktree => "New Worktree…",
            Self::CheckoutRevision => "Checkout Tag or Revision…",
        }
    }

    fn icon(self) -> IconName {
        match self {
            Self::UpdateProject => IconName::Download,
            Self::Commit => IconName::GitCommit,
            Self::Push => IconName::ArrowUpRight,
            Self::NewBranch => IconName::Plus,
            Self::NewWorktree => IconName::GitWorktree,
            Self::CheckoutRevision => IconName::Hash,
        }
    }

    fn action(self) -> Option<Box<dyn Action>> {
        match self {
            Self::UpdateProject => Some(crate::feather_update::UpdateProject.boxed_clone()),
            Self::Commit => Some(crate::git_panel::FocusEditor.boxed_clone()),
            Self::Push => Some(git::Push.boxed_clone()),
            Self::NewBranch | Self::NewWorktree | Self::CheckoutRevision => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PopupRow {
    Action(PopupAction),
    Separator,
    Tree(Row),
}

impl PopupRow {
    /// Whether two rows stand for the same thing, also when one was opened or closed since.
    fn is_same(&self, other: &PopupRow) -> bool {
        match (self, other) {
            (Self::Tree(Row::Folder { key, .. }), Self::Tree(Row::Folder { key: other, .. })) => {
                key == other
            }
            (
                Self::Tree(Row::Reference { reference, .. }),
                Self::Tree(Row::Reference {
                    reference: other, ..
                }),
            ) => reference == other,
            (Self::Action(action), Self::Action(other)) => action == other,
            _ => false,
        }
    }
}

const RECENT: &str = "Recent";

/// Everything the popup lists, for the text in its search field.
fn popup_rows(
    offers_actions: bool,
    recent: &[String],
    references: &[SharedString],
    favorites: &HashSet<String>,
    closed: &HashSet<SharedString>,
    head: Option<&str>,
    search: &str,
) -> Vec<PopupRow> {
    let text = search.trim().to_lowercase();
    let mut rows = Vec::new();
    if offers_actions {
        for group in [
            [
                PopupAction::UpdateProject,
                PopupAction::Commit,
                PopupAction::Push,
            ]
            .as_slice(),
            [
                PopupAction::NewBranch,
                PopupAction::NewWorktree,
                PopupAction::CheckoutRevision,
            ]
            .as_slice(),
        ] {
            let matching = group
                .iter()
                .filter(|action| action.label().to_lowercase().contains(&text))
                .map(|action| PopupRow::Action(*action))
                .collect::<Vec<_>>();
            if !matching.is_empty() {
                rows.extend(matching);
                rows.push(PopupRow::Separator);
            }
        }
    }
    // While the user searches, a branch is listed once, in its group.
    if text.is_empty() && !recent.is_empty() {
        let key = SharedString::from(RECENT);
        let is_open = !closed.contains(&key);
        rows.push(PopupRow::Tree(Row::Folder {
            key: key.clone(),
            name: key,
            depth: 0,
            is_open,
        }));
        if is_open {
            rows.extend(recent.iter().map(|name| {
                let reference = format!("refs/heads/{name}");
                PopupRow::Tree(Row::Reference {
                    is_favorite: favorites.contains(&reference),
                    is_head: head == Some(reference.as_str()),
                    reference: reference.into(),
                    name: name.clone().into(),
                    depth: 1,
                })
            }));
        }
    }
    rows.extend(
        build_rows(references, favorites, closed, head, search, true)
            .into_iter()
            .filter(|row| !matches!(row, Row::AllBranches))
            .map(PopupRow::Tree),
    );
    rows
}

pub(crate) struct BranchesPopup {
    workspace: WeakEntity<Workspace>,
    repository: Option<Entity<Repository>>,
    actions: Option<Entity<GitActions>>,
    search_editor: Entity<Editor>,
    /// The name of the repository, when the project has several.
    repository_name: Option<SharedString>,
    recent: Vec<String>,
    tags: Vec<SharedString>,
    favorites: HashSet<String>,
    closed: HashSet<SharedString>,
    rows: Vec<PopupRow>,
    selected: Option<usize>,
    submenu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    scroll_handle: UniformListScrollHandle,
    load: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for BranchesPopup {}
impl ModalView for BranchesPopup {}

impl Focusable for BranchesPopup {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search_editor.focus_handle(cx)
    }
}

/// Opens the popup in the middle of the window, for the keyboard.
pub(crate) fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let repository = workspace.project().read(cx).active_repository(cx);
    let handle = workspace.weak_handle();
    workspace.toggle_modal(window, cx, |window, cx| {
        BranchesPopup::new(handle, repository, window, cx)
    });
}

impl BranchesPopup {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        repository: Option<Entity<Repository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Search for branches and actions", window, cx);
            editor
        });
        let mut subscriptions = vec![cx.subscribe(&search_editor, |this, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.selected = None;
                this.rebuild(cx);
            }
        })];
        if let Some(repository) = &repository {
            subscriptions.push(cx.subscribe(repository, |this, _, event, cx| {
                if matches!(
                    event,
                    RepositoryEvent::BranchListChanged | RepositoryEvent::HeadChanged
                ) {
                    this.rebuild(cx);
                }
            }));
        }
        // The workspace may be in the middle of an update, so it is read afterwards.
        cx.defer_in(window, |this, _, cx| this.load(cx));
        Self {
            workspace,
            repository,
            actions: None,
            search_editor,
            repository_name: None,
            recent: Vec::new(),
            tags: Vec::new(),
            favorites: default_favorites(),
            closed: HashSet::from_iter([SharedString::from("Tags")]),
            rows: Vec::new(),
            selected: None,
            submenu: None,
            scroll_handle: UniformListScrollHandle::new(),
            load: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        {
            let workspace = workspace.read(cx);
            self.actions = git_actions(workspace, cx);
            if let Some(repository) = &self.repository {
                if let Some(git_window) = workspace.panel::<GitWindow>(cx) {
                    self.favorites = git_window.read(cx).favorites(repository, cx);
                }
                if workspace.project().read(cx).repositories(cx).len() > 1 {
                    self.repository_name = Some(repository.read(cx).display_name());
                }
            }
        }
        self.rebuild(cx);

        let Some(repository) = self.repository.clone() else {
            return;
        };
        if !self.offers_actions(cx) {
            return;
        }
        let recent = repository.update(cx, |repository, cx| {
            repository.ask_git(GitRequest::RecentBranches, cx)
        });
        let tags = repository.update(cx, |repository, cx| {
            repository.ask_git(GitRequest::Tags, cx)
        });
        self.load = cx.spawn(async move |this, cx| {
            // Without them the branches are still useful.
            let recent = match recent.await.log_err() {
                Some(GitResponse::RecentBranches(recent)) => recent,
                _ => Vec::new(),
            };
            let tags = match tags.await.log_err() {
                Some(GitResponse::Tags(tags)) => tags,
                _ => Vec::new(),
            };
            this.update(cx, |this, cx| {
                this.recent = recent;
                this.tags = tags
                    .into_iter()
                    .map(|tag| format!("refs/tags/{tag}").into())
                    .collect();
                this.rebuild(cx);
            })
            .log_err();
        });
        fetch_quietly(&repository, cx);
    }

    #[cfg(test)]
    pub(crate) fn row_names(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|row| match row {
                PopupRow::Action(action) => Some(action.label().to_string()),
                PopupRow::Tree(Row::Folder { name, .. } | Row::Reference { name, .. }) => {
                    Some(name.to_string())
                }
                PopupRow::Tree(Row::AllBranches) | PopupRow::Separator => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn has_submenu(&self) -> bool {
        self.submenu.is_some()
    }

    /// Chooses a branch as a click on its row does.
    #[cfg(test)]
    pub(crate) fn activate_reference(
        &mut self,
        reference: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .rows
            .iter()
            .position(|row| {
                matches!(row, PopupRow::Tree(Row::Reference { reference: found, .. }) if found.as_str() == reference)
            })
            .expect("the branch is not in the popup");
        self.select(index, cx);
        self.activate(index, window, cx);
    }

    fn offers_actions(&self, cx: &App) -> bool {
        self.repository.is_some()
            && self
                .actions
                .as_ref()
                .is_some_and(|actions| actions.read(cx).are_available(cx))
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let previous = self
            .selected
            .and_then(|index| self.rows.get(index))
            .cloned();
        let search = self.search_editor.read(cx).text(cx);
        let (references, head) = match &self.repository {
            Some(repository) => {
                let repository = repository.read(cx);
                let mut references = repository
                    .branch_list
                    .iter()
                    .map(|branch| branch.ref_name.clone())
                    // "origin/HEAD" only repeats another remote branch.
                    .filter(|reference| {
                        !(reference.starts_with("refs/remotes/") && reference.ends_with("/HEAD"))
                    })
                    .collect::<Vec<_>>();
                references.sort_by_key(|reference| reference.to_lowercase());
                references.extend(self.tags.iter().cloned());
                let head = repository
                    .branch
                    .as_ref()
                    .map(|branch| branch.ref_name.clone());
                (references, head)
            }
            None => (Vec::new(), None),
        };
        // A branch that was deleted since is not recent any more.
        let recent = self
            .recent
            .iter()
            .filter(|name| {
                references
                    .iter()
                    .any(|reference| reference.strip_prefix("refs/heads/") == Some(name.as_str()))
            })
            .cloned()
            .collect::<Vec<_>>();
        self.rows = popup_rows(
            self.offers_actions(cx),
            &recent,
            &references,
            &self.favorites,
            &self.closed,
            head.as_deref(),
            &search,
        );
        self.selected = previous
            .and_then(|previous| self.rows.iter().position(|row| row.is_same(&previous)))
            .or_else(|| {
                // A search is mostly for a branch, so Enter opens the first one that matches.
                let branch = (!search.trim().is_empty()).then(|| {
                    self.rows
                        .iter()
                        .position(|row| matches!(row, PopupRow::Tree(Row::Reference { .. })))
                });
                branch
                    .flatten()
                    .or_else(|| self.rows.iter().position(|row| *row != PopupRow::Separator))
            });
        cx.notify();
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self
            .rows
            .get(index)
            .is_some_and(|row| *row != PopupRow::Separator)
        {
            self.selected = Some(index);
            self.scroll_handle
                .scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, forwards: bool, cx: &mut Context<Self>) {
        let count = self.rows.len();
        if count == 0 {
            return;
        }
        let mut index = self
            .selected
            .unwrap_or(if forwards { count - 1 } else { 0 });
        for _ in 0..count {
            index = if forwards {
                (index + 1) % count
            } else {
                (index + count - 1) % count
            };
            if self.rows.get(index) != Some(&PopupRow::Separator) {
                self.select(index, cx);
                return;
            }
        }
    }

    fn set_folder_open(&mut self, key: SharedString, is_open: bool, cx: &mut Context<Self>) {
        if is_open {
            self.closed.remove(&key);
        } else {
            self.closed.insert(key);
        }
        self.rebuild(cx);
    }

    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The focus goes back to where it was only from here.
        window.focus(&self.search_editor.focus_handle(cx), cx);
        cx.emit(DismissEvent);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.rows.get(index).cloned() {
            Some(PopupRow::Action(action)) => self.run(action, window, cx),
            Some(PopupRow::Tree(Row::Folder { key, is_open, .. })) => {
                self.set_folder_open(key, !is_open, cx);
            }
            Some(PopupRow::Tree(Row::Reference { reference, .. })) => {
                self.open_submenu(index, reference, window, cx);
            }
            Some(PopupRow::Tree(Row::AllBranches) | PopupRow::Separator) | None => {}
        }
    }

    fn run(&mut self, action: PopupAction, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let repository = self.repository.clone();
        self.dismiss(window, cx);
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    run_popup_action(action, repository, workspace, window, cx);
                })
                .log_err();
        });
    }

    fn open_submenu(
        &mut self,
        index: usize,
        reference: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(repository), Some(actions)) = (self.repository.clone(), self.actions.clone())
        else {
            return;
        };
        if !actions.read(cx).are_available(cx) {
            return;
        }
        let (branch, current) = {
            let repository = repository.read(cx);
            (
                repository
                    .branch_list
                    .iter()
                    .find(|branch| branch.ref_name == reference)
                    .cloned(),
                repository
                    .branch
                    .as_ref()
                    .map(|branch| branch.name().to_string()),
            )
        };
        let is_head = branch.as_ref().is_some_and(|branch| branch.is_head);
        let upstream = branch
            .and_then(|branch| branch.upstream)
            .map(|upstream| upstream.ref_name);
        let commands = branch_commands(&reference, is_head, upstream.is_some(), current.as_deref());
        let is_favorite = self.favorites.contains(reference.as_str());
        let popup = cx.weak_entity();
        let header = SharedString::from(short_reference(&reference).to_string());

        let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
            menu = menu.header(header);
            for group in &commands {
                for (command, label) in group {
                    let command = *command;
                    let run = handler(&actions, &repository, {
                        let reference = reference.clone();
                        move |actions: &mut GitActions,
                              repository: Entity<Repository>,
                              window: &mut Window,
                              cx: &mut Context<GitActions>| {
                            run_branch_command(
                                actions,
                                command,
                                reference.clone(),
                                repository,
                                window,
                                cx,
                            );
                        }
                    });
                    let popup = popup.clone();
                    menu = menu.entry(label.clone(), None, move |window, cx| {
                        popup
                            .update(cx, |popup, cx| popup.dismiss(window, cx))
                            .log_err();
                        run(window, cx);
                    });
                }
                menu = menu.separator();
            }
            menu = add_tracked_branch(menu, upstream, current.as_deref(), &actions, &repository, {
                let popup = popup.clone();
                move |window, cx| {
                    popup
                        .update(cx, |popup, cx| popup.dismiss(window, cx))
                        .log_err();
                }
            });
            menu.entry(
                if is_favorite {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                },
                None,
                move |_, cx| {
                    popup
                        .update(cx, |popup, cx| popup.toggle_favorite(&reference, cx))
                        .log_err();
                },
            )
        });

        // Beside the row that it belongs to.
        let position = {
            let state = self.scroll_handle.0.borrow();
            let bounds = state.base_handle.bounds();
            let row_height = state.last_item_size.map_or(gpui::px(0.), |size| {
                size.contents.height / self.rows.len().max(1) as f32
            });
            point(
                bounds.right(),
                bounds.top() + state.base_handle.offset().y + row_height * index as f32,
            )
        };
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                this.close_submenu(window, cx);
            });
        self.submenu = Some((menu, position, subscription));
        cx.notify();
    }

    fn close_submenu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((menu, _, _)) = self.submenu.take()
            && menu.focus_handle(cx).contains_focused(window, cx)
        {
            window.focus(&self.search_editor.focus_handle(cx), cx);
        }
        cx.notify();
    }

    fn toggle_favorite(&mut self, reference: &str, cx: &mut Context<Self>) {
        if !self.favorites.remove(reference) {
            self.favorites.insert(reference.to_string());
        }
        if let Some(repository) = &self.repository
            && let Some(workspace) = self.workspace.upgrade()
            && let Some(git_window) = workspace.read(cx).panel::<GitWindow>(cx)
        {
            git_window.update(cx, |git_window, cx| {
                git_window.toggle_favorite(repository, reference, cx);
            });
        }
        self.rebuild(cx);
    }

    fn expand(&mut self, _: &SelectChild, window: &mut Window, cx: &mut Context<Self>) {
        let row = self
            .selected
            .and_then(|index| self.rows.get(index))
            .cloned();
        match (self.selected, row) {
            (
                _,
                Some(PopupRow::Tree(Row::Folder {
                    key,
                    is_open: false,
                    ..
                })),
            ) => self.set_folder_open(key, true, cx),
            (Some(index), Some(PopupRow::Tree(Row::Reference { reference, .. }))) => {
                self.open_submenu(index, reference, window, cx);
            }
            // The arrow then moves in the search field.
            _ => cx.propagate(),
        }
    }

    fn collapse(&mut self, _: &SelectParent, window: &mut Window, cx: &mut Context<Self>) {
        if self.submenu.is_some() {
            self.close_submenu(window, cx);
            return;
        }
        match self.selected.and_then(|index| self.rows.get(index)) {
            Some(PopupRow::Tree(Row::Folder {
                key, is_open: true, ..
            })) => {
                let key = key.clone();
                self.set_folder_open(key, false, cx);
            }
            _ => cx.propagate(),
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let indent = Metrics::get(cx).tree_indent.pixels();
        range
            .filter_map(|index| Some((index, self.rows.get(index)?)))
            .map(|(index, row)| {
                let item = ListItem::new(("branches-popup-row", index))
                    .spacing(ListItemSpacing::Dense)
                    .indent_step_size(indent)
                    .toggle_state(self.selected == Some(index))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select(index, cx);
                        this.activate(index, window, cx);
                    }));
                match row {
                    PopupRow::Separator => ListItem::new(("branches-popup-row", index))
                        .spacing(ListItemSpacing::Dense)
                        .selectable(false)
                        .child(Divider::horizontal())
                        .into_any_element(),
                    PopupRow::Action(action) => item
                        .aria_label(action.label())
                        .start_slot(
                            Icon::new(action.icon())
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                        .child(Label::new(action.label()).size(LabelSize::Small))
                        .end_slot::<KeyBinding>(
                            action
                                .action()
                                .map(|action| KeyBinding::for_action(&*action, cx)),
                        )
                        .into_any_element(),
                    PopupRow::Tree(Row::Folder {
                        key,
                        name,
                        depth,
                        is_open,
                    }) => {
                        let (key, is_open) = (key.clone(), *is_open);
                        item.indent_level(*depth + 1)
                            .aria_label(name.clone())
                            .toggle(is_open)
                            .always_show_disclosure_icon(true)
                            .on_toggle(cx.listener(move |this, _, _, cx| {
                                this.set_folder_open(key.clone(), !is_open, cx);
                            }))
                            .child(
                                Label::new(name.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                            .into_any_element()
                    }
                    PopupRow::Tree(Row::Reference {
                        reference,
                        name,
                        depth,
                        is_favorite,
                        is_head,
                    }) => {
                        let (icon, color) = if *is_favorite {
                            (IconName::StarFilled, Color::Warning)
                        } else if *is_head {
                            (IconName::Check, Color::Accent)
                        } else {
                            (IconName::GitBranch, Color::Muted)
                        };
                        let arrows = self.repository.as_ref().and_then(|repository| {
                            repository
                                .read(cx)
                                .branch_list
                                .iter()
                                .find(|branch| branch.ref_name == *reference)
                                .and_then(|branch| tracking_arrows([branch]))
                        });
                        item.indent_level(*depth + 1)
                            .aria_label(name.clone())
                            .start_slot(Icon::new(icon).size(IconSize::Small).color(color))
                            .child(
                                Label::new(name.clone())
                                    .size(LabelSize::Small)
                                    .when(*is_head, |label| label.color(Color::Accent))
                                    .truncate(),
                            )
                            .end_slot(
                                h_flex().gap_1().children(arrows).child(
                                    Icon::new(IconName::ChevronRight)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                ),
                            )
                            .into_any_element()
                    }
                    PopupRow::Tree(Row::AllBranches) => item.into_any_element(),
                }
            })
            .collect()
    }
}

fn run_popup_action(
    action: PopupAction,
    repository: Option<Entity<Repository>>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match action {
        PopupAction::UpdateProject => {
            crate::feather_update::open_update_project(workspace, window, cx);
        }
        PopupAction::Commit => {
            window.dispatch_action(crate::git_panel::FocusEditor.boxed_clone(), cx);
        }
        PopupAction::Push => crate::feather_push::open_push(workspace, window, cx),
        PopupAction::NewBranch | PopupAction::NewWorktree | PopupAction::CheckoutRevision => {
            let (Some(actions), Some(repository)) = (git_actions(workspace, cx), repository) else {
                return;
            };
            actions.update(cx, |actions, cx| match action {
                PopupAction::CheckoutRevision => {
                    actions.ask_for_revision(repository, window, cx);
                }
                PopupAction::NewWorktree => {
                    actions.ask_for_worktree(None, repository, window, cx);
                }
                _ => {
                    let current = current_branch_name(&repository, cx);
                    actions.create_branch("HEAD".into(), &current, repository, window, cx);
                }
            });
        }
    }
}

impl Render for BranchesPopup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let row_count = self.rows.len();
        let is_focused = self.search_editor.focus_handle(cx).is_focused(window);
        // One limit for the list and its frame. With two, the frame kept room for rows that the
        // list did not draw, so that a group seemed to be empty.
        let most_rows_height = rems(30.)
            .to_pixels(window.rem_size())
            .min(window.viewport_size().height * 0.7);
        v_flex()
            .key_context("FeatherBranchesPopup")
            .elevation_2(cx)
            .w(rems(26.))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.select(0, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                this.select(this.rows.len().saturating_sub(1), cx);
            }))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                if let Some(index) = this.selected {
                    this.activate(index, window, cx);
                }
            }))
            .on_action(cx.listener(Self::expand))
            .on_action(cx.listener(Self::collapse))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| this.dismiss(window, cx)))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                // The menu beside the popup closes itself.
                if this.submenu.is_none() {
                    cx.emit(DismissEvent);
                }
            }))
            .child(
                h_flex()
                    .px(metrics.panel_toolbar_inset_x.rems())
                    .py(metrics.panel_toolbar_inset_y.rems())
                    .child(
                        h_flex()
                            .w_full()
                            .min_h(metrics.control_height.rems())
                            .px(metrics.control_inset.rems())
                            .map(|this| field_shape(this, is_focused, cx))
                            .child(self.search_editor.clone()),
                    ),
            )
            .children(self.repository_name.clone().map(|name| {
                h_flex().px(metrics.header_inset.rems()).child(
                    Button::new("branches-popup-repository", name)
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .start_icon(Icon::new(IconName::Folder).size(IconSize::Small))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss(window, cx);
                            window.dispatch_action(zed_actions::git::SelectRepo.boxed_clone(), cx);
                        })),
                )
            }))
            .child(
                // As high as its rows, up to a limit, so that a search leaves no empty room.
                v_flex()
                    .debug_selector(|| "branches-popup-rows".into())
                    .min_h_0()
                    .max_h(most_rows_height)
                    .child(
                        uniform_list(
                            "branches-popup-rows",
                            row_count,
                            cx.processor(Self::render_rows),
                        )
                        .with_sizing_behavior(ListSizingBehavior::Infer)
                        .w_full()
                        .min_h_0()
                        .max_h(most_rows_height)
                        .py_1()
                        .track_scroll(&self.scroll_handle),
                    )
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
            .when(self.repository.is_none(), |this| {
                this.child(
                    h_flex().p_2().child(
                        Label::new("This project has no Git repository").color(Color::Muted),
                    ),
                )
            })
            .children(self.submenu.as_ref().map(|(menu, position, _)| {
                deferred(
                    anchored()
                        .position(*position)
                        .snap_to_window_with_margin(gpui::px(8.))
                        .child(div().occlude().child(menu.clone())),
                )
                .with_priority(2)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use BranchCommand::*;

    fn commands(groups: &[Vec<(BranchCommand, String)>]) -> Vec<Vec<BranchCommand>> {
        groups
            .iter()
            .map(|group| group.iter().map(|(command, _)| *command).collect())
            .collect()
    }

    #[test]
    fn test_the_actions_of_a_branch_follow_the_order_of_jetbrains() {
        let other = branch_commands("refs/heads/topic", false, true, Some("main"));
        assert_eq!(
            commands(&other),
            [
                vec![Checkout, NewBranch, CheckoutAndRebase, NewWorktree],
                vec![Compare, ShowDifference],
                vec![Rebase, Merge],
                vec![Update, Push],
                vec![Rename, Delete],
            ]
        );
        assert_eq!(other[2][0].1, "Rebase main onto topic");
        assert_eq!(other[2][1].1, "Merge topic into main");

        // The current branch can neither be deleted nor merged into itself.
        assert_eq!(
            commands(&branch_commands(
                "refs/heads/main",
                true,
                false,
                Some("main")
            )),
            [
                vec![NewBranch, NewWorktree],
                vec![ShowDifference],
                vec![Push],
                vec![Rename],
            ]
        );
        assert_eq!(
            commands(&branch_commands(
                "refs/remotes/origin/topic",
                false,
                false,
                Some("main")
            )),
            [
                vec![Checkout, NewBranch, CheckoutAndRebase, NewWorktree],
                vec![Compare, ShowDifference],
                vec![Rebase, Merge],
                vec![PullWithRebase, PullWithMerge],
                vec![Delete],
            ]
        );
        assert_eq!(
            commands(&branch_commands("refs/tags/v1", false, false, None)),
            [
                vec![Checkout, NewBranch, NewWorktree],
                vec![ShowDifference],
                vec![PushTag, Delete],
            ]
        );
    }

    fn names(rows: &[PopupRow]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                PopupRow::Action(action) => action.label().to_string(),
                PopupRow::Separator => "-".to_string(),
                PopupRow::Tree(Row::Folder { name, .. }) => format!("[{name}]"),
                PopupRow::Tree(Row::Reference { name, .. }) => name.to_string(),
                PopupRow::Tree(Row::AllBranches) => "*".to_string(),
            })
            .collect()
    }

    #[test]
    fn test_the_popup_lists_actions_recent_branches_and_the_groups() {
        let references = [
            "refs/heads/feature/one",
            "refs/heads/main",
            "refs/remotes/origin/main",
            "refs/tags/v1",
        ]
        .map(SharedString::from);
        let closed = HashSet::from_iter([SharedString::from("Tags")]);
        let rows = popup_rows(
            true,
            &["feature/one".to_string()],
            &references,
            &default_favorites(),
            &closed,
            Some("refs/heads/main"),
            "",
        );
        assert_eq!(
            names(&rows),
            [
                "Update Project…",
                "Commit…",
                "Push…",
                "-",
                "New Branch…",
                "New Worktree…",
                "Checkout Tag or Revision…",
                "-",
                "[Recent]",
                "feature/one",
                "[Local]",
                "main",
                "[feature]",
                "one",
                "[Remote]",
                "[origin]",
                "main",
                "[Tags]",
            ]
        );

        // A search filters the actions too, and lists a branch once.
        let rows = popup_rows(
            true,
            &["feature/one".to_string()],
            &references,
            &default_favorites(),
            &closed,
            None,
            "push",
        );
        assert_eq!(names(&rows), ["Push…", "-"]);
    }
}
