//! The dialogs "Merge", "Rebase", "Pull" and "Reset HEAD" of JetBrains IDEs, and "New Branch" for
//! the main menu.

use crate::{
    feather_fields_modal::{FieldsModal, ModalField},
    feather_git_actions::{
        Finished, GitActions, NOT_TRUSTED, UpdateGitActions as _, ask_git, current_branch_name,
        is_restricted, run_operation, save_unsaved_files,
    },
    feather_git_window::git_actions,
    feather_history::{check_box_row, tab_stops},
};
use anyhow::{Context as _, Result, bail};
use collections::HashSet;
use editor::{Editor, EditorEvent};
use git::{
    Oid,
    feather_operations::{
        GitOperation, GitRequest, GitResetMode, GitResponse, MergeOption, RebaseOption,
        short_reference,
    },
    repository::{FetchOptions, Remote, UpdateMethod, split_remote_branch},
};
use git_ui_core::notifications::show_error_toast;
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Task, WeakEntity, Window, actions,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::git_store::Repository;
use ui::{Checkbox, ListItem, ListItemSpacing, Metrics, field_shape, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

actions!(
    git,
    [
        /// Merges a branch into the current one, after asking for it and for the options.
        MergeBranch,
        /// Rebases a branch, after asking where to and for the options.
        RebaseBranch,
        /// Moves the current branch to a commit that the user names.
        ResetHead,
        /// Creates a branch at the current commit.
        NewBranch,
        /// Creates a worktree for a branch.
        NewWorktree,
        /// Opens the dialog that reorders, joins and drops the commits that no remote branch has.
        InteractiveRebase,
    ]
);

const MOST_SUGGESTIONS: usize = 8;

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &MergeBranch, window, cx| {
            open_dialog(DialogKind::Merge, workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &RebaseBranch, window, cx| {
            open_dialog(DialogKind::Rebase, workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &ResetHead, window, cx| {
            open_reset_head(workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &NewBranch, window, cx| {
            let Some((actions, repository)) = actions_and_repository(workspace, cx) else {
                return;
            };
            let current = current_branch_name(&repository, cx);
            actions.update(cx, |actions, cx| {
                actions.create_branch("HEAD".into(), &current, repository, window, cx);
            });
        });
        workspace.register_action(|workspace, _: &NewWorktree, window, cx| {
            if let Some((actions, repository)) = actions_and_repository(workspace, cx) {
                actions.update(cx, |actions, cx| {
                    actions.ask_for_worktree(None, repository, window, cx);
                });
            }
        });
        workspace.register_action(|workspace, _: &InteractiveRebase, window, cx| {
            if let Some((actions, repository)) = actions_and_repository(workspace, cx) {
                actions.update(cx, |actions, cx| {
                    actions.rebase_unpushed(repository, window, cx);
                });
            }
        });
    })
    .detach();
}

/// What the actions of the Git menu work on. It says why when there is nothing to work on.
pub(crate) fn actions_and_repository(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<(Entity<GitActions>, Entity<Repository>)> {
    let Some(repository) = workspace.project().read(cx).active_repository(cx) else {
        workspace.show_error("This project has no Git repository.", cx);
        return None;
    };
    let actions = git_actions(workspace, cx)?;
    actions
        .read(cx)
        .are_available(cx)
        .then_some((actions, repository))
}

pub(crate) fn open_pull(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_dialog(DialogKind::Pull, workspace, window, cx);
}

fn open_dialog(
    kind: DialogKind,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((actions, repository)) = actions_and_repository(workspace, cx) else {
        return;
    };
    if kind == DialogKind::Pull && is_restricted(workspace.project(), cx) {
        workspace.show_error(NOT_TRUSTED, cx);
        return;
    }
    workspace.toggle_modal(window, cx, |window, cx| {
        GitOptionsDialog::new(kind, actions, repository, window, cx)
    });
}

fn open_reset_head(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some((actions, repository)) = actions_and_repository(workspace, cx) else {
        return;
    };
    const MODES: [GitResetMode; 4] = [
        GitResetMode::Mixed,
        GitResetMode::Soft,
        GitResetMode::Keep,
        GitResetMode::Hard,
    ];
    workspace.toggle_modal(window, cx, |window, cx| {
        FieldsModal::new(
            "Reset HEAD",
            vec![ModalField {
                label: "To commit",
                placeholder: "branch, tag or commit",
                initial_text: "HEAD".into(),
            }],
            vec!["Mixed", "Soft", "Keep", "Hard"],
            move |texts, button, window, cx| {
                let revision = texts.first().cloned().unwrap_or_default();
                anyhow::ensure!(!revision.is_empty(), "Enter a commit");
                let mode = MODES.get(button).copied().context("No such mode")?;
                actions.update(cx, |actions, cx| {
                    actions.reset_to_revision(revision, mode, repository.clone(), window, cx);
                });
                Ok(())
            },
            window,
            cx,
        )
        .with_notes(vec![
            "Mixed: your files stay as they are. The differences are not staged.",
            "Soft: your files stay as they are. The differences are staged for a commit.",
            "Keep: files go back to the commit. Your uncommitted changes stay.",
            "Hard: files go back to the commit. Your uncommitted changes are lost.",
        ])
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DialogKind {
    Merge,
    Rebase,
    Pull,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DialogOption {
    NoFastForward,
    FastForwardOnly,
    Squash,
    Message,
    NoCommit,
    NoVerify,
    UnrelatedHistories,
    Onto,
    RebaseMerges,
    KeepEmpty,
    Root,
    UpdateRefs,
    Rebase,
}

impl DialogOption {
    fn label(self) -> &'static str {
        match self {
            Self::NoFastForward => "--no-ff: create a merge commit even if not needed",
            Self::FastForwardOnly => "--ff-only: only if it can be fast-forwarded",
            Self::Squash => "--squash: put all the changes into the index, without a commit",
            Self::Message => "-m: a message for the merge commit",
            Self::NoCommit => "--no-commit: do not commit the result",
            Self::NoVerify => "--no-verify: skip the hooks",
            Self::UnrelatedHistories => "--allow-unrelated-histories",
            Self::Onto => "--onto: a new base for the commits",
            Self::RebaseMerges => "--rebase-merges: recreate the merge commits",
            Self::KeepEmpty => "--keep-empty",
            Self::Root => "--root: all commits of the branch",
            Self::UpdateRefs => "--update-refs: move branches that point to rebased commits",
            Self::Rebase => "--rebase: rebase instead of merging",
        }
    }

    /// Git refuses these together.
    fn excludes(self, other: DialogOption) -> bool {
        use DialogOption::*;
        let pairs = [
            (NoFastForward, FastForwardOnly),
            (NoFastForward, Squash),
            (FastForwardOnly, Squash),
            (Rebase, NoFastForward),
            (Rebase, FastForwardOnly),
            (Rebase, Squash),
            (Rebase, NoCommit),
            (Rebase, NoVerify),
        ];
        pairs.contains(&(self, other)) || pairs.contains(&(other, self))
    }

    fn merge_option(self) -> Option<MergeOption> {
        match self {
            Self::NoFastForward => Some(MergeOption::NoFastForward),
            Self::FastForwardOnly => Some(MergeOption::FastForwardOnly),
            Self::Squash => Some(MergeOption::Squash),
            Self::NoCommit => Some(MergeOption::NoCommit),
            Self::NoVerify => Some(MergeOption::NoVerify),
            Self::UnrelatedHistories => Some(MergeOption::AllowUnrelatedHistories),
            _ => None,
        }
    }

    fn rebase_option(self) -> Option<RebaseOption> {
        match self {
            Self::RebaseMerges => Some(RebaseOption::RebaseMerges),
            Self::KeepEmpty => Some(RebaseOption::KeepEmpty),
            Self::Root => Some(RebaseOption::Root),
            Self::UpdateRefs => Some(RebaseOption::UpdateRefs),
            _ => None,
        }
    }
}

impl DialogKind {
    fn options(self) -> &'static [DialogOption] {
        use DialogOption::*;
        match self {
            Self::Merge => &[
                NoFastForward,
                FastForwardOnly,
                Squash,
                Message,
                NoCommit,
                NoVerify,
                UnrelatedHistories,
            ],
            Self::Rebase => &[Onto, RebaseMerges, KeepEmpty, Root, UpdateRefs],
            Self::Pull => &[
                Rebase,
                FastForwardOnly,
                NoFastForward,
                Squash,
                NoCommit,
                NoVerify,
            ],
        }
    }

    fn button(self) -> &'static str {
        match self {
            Self::Merge => "Merge",
            Self::Rebase => "Rebase",
            Self::Pull => "Pull",
        }
    }
}

pub(crate) struct GitOptionsDialog {
    kind: DialogKind,
    actions: Entity<GitActions>,
    repository: Entity<Repository>,
    branch_editor: Entity<Editor>,
    onto_editor: Entity<Editor>,
    source_editor: Entity<Editor>,
    message_editor: Entity<Editor>,
    options: HashSet<DialogOption>,
    remotes: Vec<SharedString>,
    remote: usize,
    /// The suggestion that the arrows moved to.
    highlighted: Option<usize>,
    error: Option<SharedString>,
    _load_remotes: Task<()>,
    _subscription: Subscription,
}

impl EventEmitter<DismissEvent> for GitOptionsDialog {}
impl ModalView for GitOptionsDialog {}

impl Focusable for GitOptionsDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.branch_editor.focus_handle(cx)
    }
}

impl GitOptionsDialog {
    fn new(
        kind: DialogKind,
        actions: Entity<GitActions>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut field = |placeholder: &'static str, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text(placeholder, window, cx);
                editor
            })
        };
        let branch_editor = field("branch or commit", cx);
        let onto_editor = field("new base", cx);
        let source_editor = field("current branch", cx);
        let message_editor = field("message", cx);
        let upstream = repository
            .read(cx)
            .branch
            .as_ref()
            .and_then(|branch| branch.upstream.clone());
        let initial = match kind {
            DialogKind::Merge => None,
            DialogKind::Rebase => upstream
                .as_ref()
                .map(|upstream| short_reference(&upstream.ref_name).to_string()),
            DialogKind::Pull => upstream
                .as_ref()
                .and_then(|upstream| upstream.branch_name().map(String::from)),
        };
        if let Some(initial) = initial.clone() {
            branch_editor.update(cx, |editor, cx| {
                editor.set_text(initial, window, cx);
                editor.select_all(&Default::default(), window, cx);
            });
        }
        let subscription = cx.subscribe(&branch_editor, |this, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.highlighted = None;
                this.error = None;
                cx.notify();
            }
        });
        let load_remotes = if kind == DialogKind::Pull {
            let tracked_reference = upstream.map(|upstream| upstream.ref_name);
            let remotes =
                repository.update(cx, |repository, _| repository.get_remotes(None, false));
            cx.spawn_in(window, async move |this, cx| {
                let Some(remotes) = remotes
                    .await
                    .log_err()
                    .and_then(|remotes| remotes.log_err())
                else {
                    return;
                };
                this.update_in(cx, |this, window, cx| {
                    this.remotes = remotes.into_iter().map(|remote| remote.name).collect();
                    // The name of a remote may contain a slash, so only its names tell where the
                    // tracked branch begins.
                    let tracked = tracked_reference
                        .as_deref()
                        .and_then(|reference| reference.strip_prefix("refs/remotes/"))
                        .and_then(|name| {
                            split_remote_branch(name, this.remotes.iter().map(AsRef::as_ref))
                        });
                    let tracked_remote = tracked.map(|(remote, _)| remote);
                    this.remote = this
                        .remotes
                        .iter()
                        .position(|remote| Some(remote.as_ref()) == tracked_remote)
                        .unwrap_or_default();
                    // What the user has typed by now stays.
                    if let Some((_, branch)) = tracked
                        && initial.as_deref() != Some(branch)
                        && initial.as_deref() == Some(this.branch_editor.read(cx).text(cx).as_str())
                    {
                        this.branch_editor.update(cx, |editor, cx| {
                            editor.set_text(branch, window, cx);
                            editor.select_all(&Default::default(), window, cx);
                        });
                    }
                    cx.notify();
                })
                .log_err();
            })
        } else {
            Task::ready(())
        };
        Self {
            kind,
            actions,
            repository,
            branch_editor,
            onto_editor,
            source_editor,
            message_editor,
            options: HashSet::default(),
            remotes: Vec::new(),
            remote: 0,
            highlighted: None,
            error: None,
            _load_remotes: load_remotes,
            _subscription: subscription,
        }
    }

    #[cfg(test)]
    pub(crate) fn branch_editor(&self) -> Entity<Editor> {
        self.branch_editor.clone()
    }

    pub(crate) fn toggle_option(&mut self, option: DialogOption, cx: &mut Context<Self>) {
        if !self.options.remove(&option) {
            self.options.retain(|other| !option.excludes(*other));
            self.options.insert(option);
        }
        self.error = None;
        cx.notify();
    }

    /// The branches that fit what is typed. For a pull they are those of the chosen remote.
    fn suggestions(&self, cx: &App) -> Vec<String> {
        let typed = self.branch_editor.read(cx).text(cx).trim().to_lowercase();
        let remote_prefix = self
            .remotes
            .get(self.remote)
            .map(|remote| format!("refs/remotes/{remote}/"));
        let repository = self.repository.read(cx);
        let mut suggestions = repository
            .branch_list
            .iter()
            .filter(|branch| !branch.ref_name.ends_with("/HEAD"))
            .filter_map(|branch| match self.kind {
                DialogKind::Pull => branch
                    .ref_name
                    .strip_prefix(remote_prefix.as_deref()?)
                    .map(String::from),
                _ => (!branch.is_head).then(|| short_reference(&branch.ref_name).to_string()),
            })
            .filter(|name| name.to_lowercase().contains(&typed) && name.to_lowercase() != typed)
            .collect::<Vec<_>>();
        suggestions.sort();
        suggestions.truncate(MOST_SUGGESTIONS);
        suggestions
    }

    fn step(&mut self, forwards: bool, cx: &mut Context<Self>) {
        let count = self.suggestions(cx).len();
        if count == 0 {
            return;
        }
        self.highlighted = Some(match self.highlighted {
            Some(index) if forwards => (index + 1) % count,
            Some(index) => (index + count - 1) % count,
            None if forwards => 0,
            None => count - 1,
        });
        cx.notify();
    }

    fn choose(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.branch_editor
            .update(cx, |editor, cx| editor.set_text(name, window, cx));
        window.focus(&self.branch_editor.focus_handle(cx), cx);
    }

    pub(crate) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(name) = self
            .highlighted
            .and_then(|index| self.suggestions(cx).get(index).cloned())
        {
            self.highlighted = None;
            self.choose(name, window, cx);
            return;
        }
        match self.start(window, cx) {
            Ok(()) => cx.emit(DismissEvent),
            Err(error) => {
                self.error = Some(error.to_string().into());
                cx.notify();
            }
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
        let text = |editor: &Entity<Editor>, cx: &App| editor.read(cx).text(cx).trim().to_string();
        let branch = text(&self.branch_editor, cx);
        let has = |option| self.options.contains(&option);
        anyhow::ensure!(
            !branch.is_empty() || has(DialogOption::Root),
            "Enter a branch"
        );
        let merge_options = self
            .kind
            .options()
            .iter()
            .filter(|option| has(**option))
            .filter_map(|option| option.merge_option())
            .collect::<Vec<_>>();
        let rebase_options = self
            .kind
            .options()
            .iter()
            .filter(|option| has(**option))
            .filter_map(|option| option.rebase_option())
            .collect::<Vec<_>>();
        let repository = self.repository.clone();
        match self.kind {
            DialogKind::Merge => {
                let message = if has(DialogOption::Message) {
                    let message = text(&self.message_editor, cx);
                    anyhow::ensure!(!message.is_empty(), "Enter a message");
                    Some(message)
                } else {
                    None
                };
                self.actions.update(cx, |actions, cx| {
                    actions.merge_with(branch, merge_options, message, repository, window, cx);
                });
            }
            DialogKind::Rebase => {
                let onto = if has(DialogOption::Onto) {
                    let onto = text(&self.onto_editor, cx);
                    anyhow::ensure!(!onto.is_empty(), "Enter the new base");
                    Some(onto)
                } else {
                    None
                };
                let source = text(&self.source_editor, cx);
                let source = (!source.is_empty()).then_some(source);
                self.actions.update(cx, |actions, cx| {
                    actions.rebase_with(
                        branch,
                        onto,
                        source,
                        rebase_options,
                        repository,
                        window,
                        cx,
                    );
                });
            }
            DialogKind::Pull => {
                let remote = self
                    .remotes
                    .get(self.remote)
                    .cloned()
                    .context("The repository has no remote to pull from")?;
                let method = if has(DialogOption::Rebase) {
                    UpdateMethod::Rebase
                } else {
                    UpdateMethod::Merge
                };
                self.actions.update(cx, |actions, cx| {
                    actions.pull_with(
                        remote,
                        branch,
                        method,
                        merge_options,
                        repository,
                        window,
                        cx,
                    );
                });
            }
        }
        Ok(())
    }

    fn render_field(
        label: &'static str,
        editor: &Entity<Editor>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let metrics = Metrics::get(cx);
        let is_focused = editor.focus_handle(cx).is_focused(window);
        v_flex()
            .gap(metrics.dialog_label_gap.rems())
            .child(Label::new(label).size(LabelSize::Small).color(Color::Muted))
            .child(
                h_flex()
                    // An editor is no tab stop by itself.
                    .track_focus(&editor.focus_handle(cx).tab_index(0).tab_stop(true))
                    .min_h(metrics.control_height.rems())
                    .px(metrics.control_inset.rems())
                    .map(|this| field_shape(this, is_focused, cx))
                    .child(editor.clone()),
            )
    }
}

impl Render for GitOptionsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let kind = self.kind;
        let current = current_branch_name(&self.repository, cx);
        let title = match kind {
            DialogKind::Merge => format!("Merge into {current}"),
            DialogKind::Rebase => "Rebase".to_string(),
            DialogKind::Pull => format!("Pull to {current}"),
        };
        let main_label = match kind {
            DialogKind::Merge => "Branch to merge",
            DialogKind::Rebase => "Rebase onto, or from with --onto",
            DialogKind::Pull => "Remote branch",
        };
        let suggestions = self.suggestions(cx);
        v_flex()
            .key_context("GitFieldsModal")
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Enter on a button or a check box presses it and nothing else.
                let is_on_field = [
                    &this.branch_editor,
                    &this.onto_editor,
                    &this.source_editor,
                    &this.message_editor,
                ]
                .into_iter()
                .any(|editor| editor.focus_handle(cx).is_focused(window));
                if is_on_field {
                    this.confirm(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .map(tab_stops)
            .elevation_2(cx)
            .w(rems(36.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_2()
            .child(Headline::new(title).size(HeadlineSize::XSmall))
            .children(
                self.remotes
                    .get(self.remote)
                    .filter(|_| kind == DialogKind::Pull)
                    .map(|remote| {
                        h_flex()
                            .gap_2()
                            .child(
                                Label::new("Remote")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(
                                Button::new("pull-remote", remote.clone())
                                    .tab_index(0isize)
                                    .disabled(self.remotes.len() < 2)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.remote = (this.remote + 1) % this.remotes.len().max(1);
                                        cx.notify();
                                    })),
                            )
                    }),
            )
            .child(Self::render_field(
                main_label,
                &self.branch_editor,
                window,
                cx,
            ))
            .child(
                v_flex().children(suggestions.into_iter().enumerate().map(|(index, name)| {
                    ListItem::new(("suggestion", index))
                        .aria_label(name.clone())
                        .spacing(ListItemSpacing::Dense)
                        .toggle_state(self.highlighted == Some(index))
                        .child(Label::new(name.clone()).size(LabelSize::Small))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose(name.clone(), window, cx);
                        }))
                })),
            )
            .children(kind.options().iter().enumerate().map(|(index, option)| {
                let option = *option;
                check_box_row(
                    ("git-option", index),
                    Checkbox::new("git-option-box", self.options.contains(&option).into())
                        .label(option.label()),
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_option(option, cx);
                }))
            }))
            .when(self.options.contains(&DialogOption::Message), |this| {
                this.child(Self::render_field(
                    "Message",
                    &self.message_editor,
                    window,
                    cx,
                ))
            })
            .when(self.options.contains(&DialogOption::Onto), |this| {
                this.child(Self::render_field(
                    "New base",
                    &self.onto_editor,
                    window,
                    cx,
                ))
            })
            .when(kind == DialogKind::Rebase, |this| {
                this.child(Self::render_field(
                    "Branch to rebase",
                    &self.source_editor,
                    window,
                    cx,
                ))
            })
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("start", kind.button())
                            .for_dialog()
                            .tab_index(0isize)
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(window, cx);
                            })),
                    ),
            )
    }
}

/// Fetches from `remote` and then merges or rebases onto its branch.
async fn fetch_and_combine(
    actions: WeakEntity<GitActions>,
    repository: Entity<Repository>,
    remote: SharedString,
    branch: String,
    method: UpdateMethod,
    options: Vec<MergeOption>,
    cx: &mut AsyncWindowContext,
) -> Result<Finished> {
    let askpass = actions.update_where_begun(cx, |this, window, cx| {
        this.askpass_delegate(format!("git fetch {remote}").into(), window, cx)
    })?;
    repository
        .update(cx, |repository, cx| {
            let remote = Remote {
                name: remote.clone(),
            };
            repository.fetch(FetchOptions::Remote(remote), Some(askpass), cx)
        })
        .await??;
    let name = format!("{remote}/{branch}");
    let is_committed = !options
        .iter()
        .any(|option| matches!(option, MergeOption::Squash | MergeOption::NoCommit));
    let operation = match method {
        UpdateMethod::Rebase => GitOperation::RebaseWith {
            upstream: format!("refs/remotes/{name}"),
            onto: None,
            branch: None,
            options: Vec::new(),
        },
        UpdateMethod::Merge => GitOperation::MergeWith {
            reference: name.clone(),
            options,
            message: None,
        },
    };
    let done = if is_committed {
        format!("Pulled {name}")
    } else {
        format!("Merged {name} without a commit. Commit the result.")
    };
    Finished::operation(run_operation(&repository, operation, cx).await?, done)
}

impl GitActions {
    pub(crate) fn merge_with(
        &mut self,
        reference: String,
        options: Vec<MergeOption>,
        message: Option<String>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_committed = !options
            .iter()
            .any(|option| matches!(option, MergeOption::Squash | MergeOption::NoCommit));
        let done = if is_committed {
            format!("Merged {reference}")
        } else {
            format!("Merged {reference} without a commit. Commit the result.")
        };
        let operation = GitOperation::MergeWith {
            reference,
            options,
            message,
        };
        self.run_after_saving("merge", done, operation, repository, window, cx);
    }

    pub(crate) fn rebase_with(
        &mut self,
        upstream: String,
        onto: Option<String>,
        branch: Option<String>,
        options: Vec<RebaseOption>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = onto.clone().unwrap_or_else(|| upstream.clone());
        let done = if target.is_empty() {
            "Rebased".to_string()
        } else {
            format!("Rebased onto {target}")
        };
        let operation = GitOperation::RebaseWith {
            upstream,
            onto,
            branch,
            options,
        };
        self.run_after_saving("rebase", done, operation, repository, window, cx);
    }

    pub(crate) fn pull_with(
        &mut self,
        remote: SharedString,
        branch: String,
        method: UpdateMethod,
        options: Vec<MergeOption>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let actions = cx.weak_entity();
        let project = self.project.clone();
        self.perform(
            "pull",
            repository,
            window,
            cx,
            async move |repository, cx| {
                save_unsaved_files(project, cx).await?;
                fetch_and_combine(actions, repository, remote, branch, method, options, cx).await
            },
        );
    }

    /// "Pull into the current branch" of a branch of a remote.
    pub(crate) fn pull_remote_branch(
        &mut self,
        reference: SharedString,
        method: UpdateMethod,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let actions = cx.weak_entity();
        let project = self.project.clone();
        self.perform(
            "pull",
            repository,
            window,
            cx,
            async move |repository, cx| {
                save_unsaved_files(project, cx).await?;
                let short_name = short_reference(&reference).to_string();
                let remotes = repository
                    .update(cx, |repository, _| repository.get_remotes(None, false))
                    .await??;
                // The name of a remote may contain a slash.
                let (remote, branch) = remotes
                    .into_iter()
                    .filter_map(|remote| {
                        let branch = short_name
                            .strip_prefix(remote.name.as_str())?
                            .strip_prefix('/')?
                            .to_string();
                        Some((remote.name, branch))
                    })
                    .min_by_key(|(_, branch)| branch.len())
                    .with_context(|| format!("{short_name} belongs to no remote"))?;
                fetch_and_combine(actions, repository, remote, branch, method, Vec::new(), cx).await
            },
        );
    }

    pub(crate) fn reset_to_revision(
        &mut self,
        revision: String,
        mode: GitResetMode,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace_for(window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let request = GitRequest::ResolveRevision { revision };
            let commit = async {
                let GitResponse::Revision(commit) = ask_git(&repository, request, cx).await? else {
                    bail!("Git answered another question");
                };
                Oid::try_from(commit.as_str())
            }
            .await;
            match commit {
                Ok(commit) => {
                    this.update_where_begun(cx, |this, window, cx| {
                        this.reset(commit, mode, repository, window, cx);
                    })
                    .log_err();
                }
                Err(error) => {
                    if let Some(workspace) = workspace.upgrade() {
                        cx.update(|_, cx| show_error_toast(workspace, "reset", error, cx))
                            .log_err();
                    }
                }
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_options_that_git_refuses_together_exclude_each_other() {
        use DialogOption::*;
        assert!(NoFastForward.excludes(FastForwardOnly));
        assert!(Squash.excludes(NoFastForward));
        assert!(Squash.excludes(Rebase));
        assert!(!NoCommit.excludes(Squash));
        assert!(!Onto.excludes(RebaseMerges));
    }
}
