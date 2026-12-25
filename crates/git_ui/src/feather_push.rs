//! "Push Commits" of JetBrains IDEs: what would be pushed, per repository, before anything leaves
//! this computer. The dialog only reads, so Cancel changes nothing.

use crate::{
    feather_fields_modal::open_after_menu,
    feather_git_actions::{
        Finished, GitActions, NOT_TRUSTED, UpdateGitActions as _, is_restricted,
    },
    feather_git_settings::FeatherGitSettings,
    feather_git_window::git_actions,
    feather_history::check_box_row,
    feather_update::{project_repositories, update_repository},
    git_panel::GitPanel,
};
use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use editor::{Editor, EditorEvent};
use git::repository::{
    ListedCommit, ListedFile, PushOutcome, PushPlan, PushRequest, PushTags, PushTarget,
    UpdateMethod, is_protected_branch,
};
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    PromptLevel, SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window,
    uniform_list,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::git_store::Repository;
use settings::Settings as _;
use std::{ops::Range, time::Duration};
use ui::{
    Checkbox, ListItem, ListItemSpacing, Metrics, Tooltip, WithScrollbar as _, field_shape,
    prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};
use zed_actions::feather_push::{FocusNextTabStop, FocusPreviousTabStop};

#[cfg(test)]
mod tests;

/// A new target is read once the user has stopped typing.
const TYPING_PAUSE: Duration = Duration::from_millis(300);
const MOST_NAMED_COMMITS: usize = 12;

/// The repository and, when it is not the current one, the branch to push.
pub(crate) type PushSubject = (Entity<Repository>, Option<String>);

/// "Push…": every repository of the project.
pub(crate) fn open_push(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !workspace.project().read(cx).is_local() {
        push_with_the_panel(workspace, false, false, window, cx);
        return;
    }
    let mut repositories = project_repositories(workspace, cx);
    let active = workspace.project().read(cx).active_repository(cx);
    repositories.sort_by_key(|repository| active.as_ref() != Some(repository));
    let subjects = repositories
        .into_iter()
        .map(|repository| (repository, None))
        .collect();
    open_push_dialog(workspace, subjects, window, cx);
}

/// The dialog needs the files of this computer, so a project on another one pushes at once.
pub(crate) fn push_with_the_panel(
    workspace: &mut Workspace,
    is_forced: bool,
    asks_for_remote: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if is_restricted(workspace.project(), cx) {
        workspace.show_error(NOT_TRUSTED, cx);
        return;
    }
    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
        if let Some(panel) = workspace.panel::<GitPanel>(cx) {
            panel.update(cx, |panel, cx| {
                panel.push(is_forced, asks_for_remote, window, cx)
            });
        }
    });
}

pub(crate) fn open_push_dialog(
    workspace: &mut Workspace,
    subjects: Vec<PushSubject>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if subjects.is_empty() {
        workspace.show_error("This project has no Git repository.", cx);
        return;
    }
    if is_restricted(workspace.project(), cx) {
        workspace.show_error(NOT_TRUSTED, cx);
        return;
    }
    let Some(actions) = git_actions(workspace, cx) else {
        workspace.show_error("The Git window is not ready yet. Try again.", cx);
        return;
    };
    if !actions.read(cx).are_available(cx) {
        return;
    }
    workspace.toggle_modal(window, cx, |window, cx| {
        PushDialog::new(actions, subjects, window, cx)
    });
}

/// "Push…" of one branch, chosen in a menu.
pub(crate) fn open_after_menu_for_branch(
    workspace: WeakEntity<Workspace>,
    repository: Entity<Repository>,
    branch: String,
    window: &mut Window,
    cx: &mut App,
) {
    open_after_menu(
        workspace,
        move |workspace, window, cx| {
            open_push_dialog(workspace, vec![(repository, Some(branch))], window, cx);
        },
        window,
        cx,
    );
}

struct PushRow {
    repository: Entity<Repository>,
    name: SharedString,
    branch: Option<String>,
    is_checked: bool,
    target_editor: Entity<Editor>,
    /// The target that the plan is for, or is being read for.
    requested: Option<PushTarget>,
    /// `None` while it is read.
    plan: Option<Result<PushPlan, SharedString>>,
    load: Task<()>,
    _subscription: Subscription,
}

impl PushRow {
    fn plan(&self) -> Option<&PushPlan> {
        self.plan.as_ref()?.as_ref().ok()
    }
}

struct ShownDifference {
    path: SharedString,
    lines: Vec<SharedString>,
}

pub(crate) struct PushDialog {
    focus_handle: FocusHandle,
    actions: Entity<GitActions>,
    rows: Vec<PushRow>,
    /// A repository and one of its commits, or all of them.
    selected: (usize, Option<usize>),
    selected_file: Option<SharedString>,
    difference: Option<ShownDifference>,
    load_difference: Task<()>,
    pushes_tags: bool,
    tags: PushTags,
    difference_scroll_handle: UniformListScrollHandle,
    /// The setting as it was when the dialog opened.
    protected_branches: Vec<String>,
}

impl EventEmitter<DismissEvent> for PushDialog {}
impl ModalView for PushDialog {}

impl Focusable for PushDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

pub(crate) struct PushJob {
    repository: Entity<Repository>,
    request: PushRequest,
    commits: usize,
}

impl PushDialog {
    fn new(
        actions: Entity<GitActions>,
        subjects: Vec<PushSubject>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let rows = subjects
            .into_iter()
            .enumerate()
            .map(|(index, (repository, branch))| {
                let target_editor = cx.new(|cx| {
                    let mut editor = Editor::single_line(window, cx);
                    editor.set_placeholder_text("remote branch", window, cx);
                    editor
                });
                let subscription =
                    cx.subscribe_in(&target_editor, window, move |this, _, event, window, cx| {
                        if matches!(event, EditorEvent::BufferEdited) {
                            this.target_edited(index, window, cx);
                        }
                    });
                PushRow {
                    name: repository.read(cx).display_name(),
                    repository,
                    branch,
                    is_checked: true,
                    target_editor,
                    requested: None,
                    plan: None,
                    load: Task::ready(()),
                    _subscription: subscription,
                }
            })
            .collect::<Vec<_>>();
        let mut this = Self {
            focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
            actions,
            rows,
            selected: (0, None),
            selected_file: None,
            difference: None,
            load_difference: Task::ready(()),
            pushes_tags: false,
            tags: PushTags::CurrentBranch,
            difference_scroll_handle: UniformListScrollHandle::new(),
            protected_branches: FeatherGitSettings::get_global(cx)
                .protected_branches
                .clone(),
        };
        for index in 0..this.rows.len() {
            this.load_plan(index, None, false, window, cx);
        }
        this
    }

    fn load_plan(
        &mut self,
        index: usize,
        target: Option<PushTarget>,
        waits: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        row.plan = None;
        row.requested = target.clone();
        let repository = row.repository.clone();
        let branch = row.branch.clone();
        row.load = cx.spawn_in(window, async move |this, cx| {
            if waits {
                cx.background_executor().timer(TYPING_PAUSE).await;
            }
            let plan = repository.update(cx, |repository, _| {
                repository.feather_job(
                    "feather_push_preview",
                    None,
                    move |git, environment| async move {
                        git.push_plan(branch.as_deref(), target, &environment).await
                    },
                )
            });
            let plan = plan
                .await
                .context("The Git job was dropped")
                .and_then(|plan| plan);
            this.update_in(cx, |this, window, cx| {
                this.set_plan(index, plan, window, cx);
            })
            .log_err();
        });
        self.difference = None;
        self.selected_file = None;
        cx.notify();
    }

    fn set_plan(
        &mut self,
        index: usize,
        plan: Result<PushPlan>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let several = self.rows.len() > 1;
        let Some(row) = self.rows.get_mut(index) else {
            return;
        };
        match plan {
            Ok(plan) => {
                let is_first = row.requested.is_none();
                row.requested = Some(plan.target.clone());
                if is_first {
                    // A repository with nothing to push is not ticked among others.
                    row.is_checked = !several
                        || !plan.commits.is_empty()
                        || plan.is_new_branch
                        || !plan.overwritten.is_empty();
                    let branch = plan.target.branch.clone();
                    row.target_editor
                        .update(cx, |editor, cx| editor.set_text(branch, window, cx));
                }
                row.plan = Some(Ok(plan));
            }
            Err(error) => {
                if several && row.requested.is_none() {
                    row.is_checked = false;
                }
                row.plan = Some(Err(format!("{error:#}").into()));
            }
        }
        cx.notify();
    }

    fn target_edited(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let branch = row.target_editor.read(cx).text(cx).trim().to_string();
        let Some(requested) = &row.requested else {
            return;
        };
        if requested.branch == branch {
            return;
        }
        let target = PushTarget {
            remote: requested.remote.clone(),
            branch,
        };
        self.load_plan(index, Some(target), true, window, cx);
    }

    fn choose_next_remote(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.rows.get(index).and_then(PushRow::plan) else {
            return;
        };
        let position = plan
            .remotes
            .iter()
            .position(|remote| *remote == plan.target.remote)
            .unwrap_or_default();
        let Some(remote) = plan.remotes.get((position + 1) % plan.remotes.len().max(1)) else {
            return;
        };
        let target = PushTarget {
            remote: remote.clone(),
            branch: plan.target.branch.clone(),
        };
        self.load_plan(index, Some(target), false, window, cx);
    }

    /// Whether a push of this repository would do something.
    fn has_something(&self, row: &PushRow) -> bool {
        row.plan().is_some_and(|plan| {
            !plan.commits.is_empty()
                || plan.is_new_branch
                || !plan.overwritten.is_empty()
                || self.pushes_tags
        })
    }

    fn chosen(&self) -> impl Iterator<Item = &PushRow> {
        self.rows.iter().filter(|row| row.is_checked)
    }

    pub(crate) fn can_push(&self) -> bool {
        // Nothing is pushed while a target is read, which would push to the old one.
        self.chosen().all(|row| row.plan.is_some())
            && self.chosen().any(|row| self.has_something(row))
    }

    pub(crate) fn can_force_push(&self) -> bool {
        let overwrites =
            |row: &PushRow| row.plan().is_some_and(|plan| !plan.overwritten.is_empty());
        self.can_push()
            && self.chosen().any(overwrites)
            && !self.chosen().any(|row| {
                overwrites(row)
                    && row.plan().is_some_and(|plan| {
                        is_protected_branch(&plan.target.branch, &self.protected_branches)
                    })
            })
    }

    fn jobs(&self, is_forced: bool) -> Vec<PushJob> {
        self.chosen()
            .filter(|row| self.has_something(row))
            .filter_map(|row| {
                let plan = row.plan()?;
                Some(PushJob {
                    repository: row.repository.clone(),
                    commits: plan.commits.len(),
                    request: PushRequest {
                        remote: plan.target.remote.clone(),
                        source: format!("refs/heads/{}", plan.branch),
                        destination: format!("refs/heads/{}", plan.target.branch),
                        set_upstream: !plan.has_upstream,
                        protected_branches: self.protected_branches.clone(),
                        force_from: (is_forced && !plan.overwritten.is_empty())
                            .then(|| plan.remote_commit.clone())
                            .flatten(),
                        tags: self.pushes_tags.then_some(self.tags),
                    },
                })
            })
            .collect()
    }

    fn start(&mut self, jobs: Vec<PushJob>, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        self.actions.update(cx, |actions, cx| {
            actions.push_commits(jobs, window, cx);
        });
    }

    pub(crate) fn push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.can_push() {
            let jobs = self.jobs(false);
            self.start(jobs, window, cx);
        }
    }

    pub(crate) fn force_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_force_push() {
            return;
        }
        // What is pushed is what was shown in the question, also when a plan is read again.
        let jobs = self.jobs(true);
        let targets = self
            .chosen()
            .filter_map(PushRow::plan)
            .filter(|plan| !plan.overwritten.is_empty())
            .map(|plan| format!("{}/{}", plan.target.remote, plan.target.branch))
            .collect::<Vec<_>>()
            .join(", ");
        let lost = self
            .chosen()
            .filter_map(PushRow::plan)
            .flat_map(|plan| &plan.overwritten)
            .collect::<Vec<_>>();
        let answer = window.prompt(
            PromptLevel::Warning,
            &format!("Force push to {targets}?"),
            Some(&describe_overwritten(&lost)),
            &["Force Push", "Cancel"],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.start(jobs, window, cx))
                    .log_err();
            }
        })
        .detach();
    }

    /// The commits of the list, one after the other: the repository and the commit in it.
    fn positions(&self) -> Vec<(usize, Option<usize>)> {
        self.rows
            .iter()
            .enumerate()
            .flat_map(|(index, row)| {
                let commits = row.plan().map_or(0, |plan| plan.commits.len());
                std::iter::once((index, None))
                    .chain((0..commits).map(move |commit| (index, Some(commit))))
            })
            .collect()
    }

    fn select(&mut self, position: (usize, Option<usize>), cx: &mut Context<Self>) {
        self.selected = position;
        self.selected_file = None;
        self.difference = None;
        cx.notify();
    }

    fn step(&mut self, forwards: bool, cx: &mut Context<Self>) {
        let positions = self.positions();
        let current = positions
            .iter()
            .position(|position| *position == self.selected)
            .unwrap_or_default();
        let next = if forwards {
            (current + 1).min(positions.len().saturating_sub(1))
        } else {
            current.saturating_sub(1)
        };
        if let Some(position) = positions.get(next) {
            self.select(*position, cx);
        }
    }

    /// The files of what is selected, each with the newest commit that changed it.
    fn selected_files(&self) -> Vec<(ListedFile, String)> {
        let (index, commit) = self.selected;
        let Some(plan) = self.rows.get(index).and_then(PushRow::plan) else {
            return Vec::new();
        };
        let commits = match commit {
            Some(commit) => plan
                .commits
                .get(commit)
                .map_or(&[][..], std::slice::from_ref),
            None => &plan.commits[..],
        };
        let mut files = HashMap::default();
        for commit in commits {
            for file in &commit.files {
                files
                    .entry(file.path.clone())
                    .or_insert_with(|| (file.clone(), commit.sha.clone()));
            }
        }
        let mut files = files.into_values().collect::<Vec<_>>();
        files.sort_by(|(left, _), (right, _)| left.path.cmp(&right.path));
        files
    }

    fn show_difference(&mut self, path: String, sha: String, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(self.selected.0) else {
            return;
        };
        let repository = row.repository.clone();
        self.selected_file = Some(path.clone().into());
        self.load_difference = cx.spawn(async move |this, cx| {
            let difference = repository.update(cx, |repository, _| {
                let path = path.clone();
                repository.feather_job(
                    "feather_push_preview",
                    None,
                    move |git, environment| async move {
                        git.commit_difference(&sha, &path, &environment).await
                    },
                )
            });
            let difference = difference
                .await
                .context("The Git job was dropped")
                .and_then(|difference| difference)
                .unwrap_or_else(|error| format!("{error:#}"));
            this.update(cx, |this, cx| {
                this.difference = Some(ShownDifference {
                    path: path.into(),
                    lines: difference
                        .lines()
                        .map(|line| SharedString::from(line.replace('\t', "    ")))
                        .collect(),
                });
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn plan(&self, index: usize) -> Option<Result<PushPlan, SharedString>> {
        self.rows.get(index)?.plan.clone()
    }

    #[cfg(test)]
    pub(crate) fn difference(&self) -> Option<Vec<SharedString>> {
        Some(self.difference.as_ref()?.lines.clone())
    }

    #[cfg(test)]
    pub(crate) fn show_first_difference(&mut self, cx: &mut Context<Self>) {
        if let Some((file, sha)) = self.selected_files().into_iter().next() {
            self.show_difference(file.path, sha, cx);
        }
    }

    fn render_repository(
        &self,
        index: usize,
        row: &PushRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let metrics = Metrics::get(cx);
        let plan = row.plan();
        let branch = plan
            .map(|plan| plan.branch.clone())
            .or_else(|| row.branch.clone())
            .unwrap_or_default();
        let remote = plan
            .map(|plan| plan.target.remote.clone())
            .or_else(|| row.requested.as_ref().map(|target| target.remote.clone()));
        let has_remotes_to_choose = plan.is_some_and(|plan| plan.remotes.len() > 1);
        let is_focused = row.target_editor.focus_handle(cx).is_focused(window);
        let problem = match &row.plan {
            Some(Err(error)) => Some((error.clone(), Color::Error)),
            None => Some(("Reading the commits…".into(), Color::Muted)),
            Some(Ok(plan)) if !plan.overwritten.is_empty() => {
                if is_protected_branch(&plan.target.branch, &self.protected_branches) {
                    Some((
                        format!(
                            "{} has commits that are not here. It is protected: update the project before pushing.",
                            plan.target.branch
                        )
                        .into(),
                        Color::Warning,
                    ))
                } else {
                    Some((
                        format!(
                            "{}/{} has commits that are not here.",
                            plan.target.remote, plan.target.branch
                        )
                        .into(),
                        Color::Warning,
                    ))
                }
            }
            Some(Ok(plan)) if plan.commits.is_empty() && !plan.is_new_branch => {
                Some(("Nothing to push".into(), Color::Muted))
            }
            Some(Ok(_)) => None,
        };
        let is_selected = self.selected == (index, None);

        v_flex()
            .child(
                h_flex()
                    .id(("push-repository", index))
                    .w_full()
                    .px_2()
                    .py_1()
                    .gap_1p5()
                    .when(is_selected, |this| {
                        this.bg(cx.theme().colors().element_selected)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.select((index, None), cx)))
                    .when(self.rows.len() > 1, |this| {
                        this.child(
                            Checkbox::new(("push-checked", index), row.is_checked.into()).on_click(
                                cx.listener(move |this, state: &ToggleState, _, cx| {
                                    if let Some(row) = this.rows.get_mut(index) {
                                        row.is_checked = state.selected();
                                        cx.notify();
                                    }
                                }),
                            ),
                        )
                        .child(Label::new(row.name.clone()))
                    })
                    .child(Label::new(format!("{branch} →")).color(Color::Muted))
                    .children(remote.map(|remote| {
                        // A disabled button cannot be read on this row, so the only remote is
                        // plain text.
                        if !has_remotes_to_choose {
                            return Label::new(remote).into_any_element();
                        }
                        Button::new(("push-remote", index), remote)
                            .label_size(LabelSize::Small)
                            .tab_index(0isize)
                            .tooltip(Tooltip::text("Push to the Next Remote"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_next_remote(index, window, cx);
                            }))
                            .into_any_element()
                    }))
                    .child(Label::new(":").color(Color::Muted))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            // An editor is no tab stop by itself.
                            .track_focus(
                                &row.target_editor
                                    .focus_handle(cx)
                                    .tab_index(0)
                                    .tab_stop(true),
                            )
                            .min_h(metrics.control_height.rems())
                            .px(metrics.control_inset.rems())
                            .map(|this| field_shape(this, is_focused, cx))
                            .child(row.target_editor.clone()),
                    )
                    .when(plan.is_some_and(|plan| plan.is_new_branch), |this| {
                        this.child(
                            Label::new("New")
                                .size(LabelSize::Small)
                                .color(Color::Accent),
                        )
                    }),
            )
            .children(problem.map(|(text, color)| {
                div()
                    .px_4()
                    .child(Label::new(text).size(LabelSize::Small).color(color))
            }))
            .children(plan.into_iter().flat_map(|plan| {
                plan.commits
                    .iter()
                    .enumerate()
                    .map(|(commit_index, commit)| {
                        let position = (index, Some(commit_index));
                        ListItem::new(SharedString::from(format!(
                            "push-commit-{index}-{commit_index}"
                        )))
                        .aria_label(commit.subject.clone())
                        .spacing(ListItemSpacing::Dense)
                        .toggle_state(self.selected == position)
                        .indent_level(1)
                        .child(
                            Label::new(commit.subject.clone())
                                .size(LabelSize::Small)
                                .truncate(),
                        )
                        .end_slot(
                            Label::new(commit.sha.get(..8).unwrap_or(&commit.sha).to_string())
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.select(position, cx)))
                    })
                    .collect::<Vec<_>>()
            }))
    }

    fn render_files(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let files = self.selected_files();
        v_flex()
            .id("push-files")
            .h(rems(10.))
            .min_h(rems(3.))
            .overflow_y_scroll()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .children(files.into_iter().enumerate().map(|(index, (file, sha))| {
                let color = match file.status {
                    'A' => Color::Created,
                    'D' => Color::Deleted,
                    _ => Color::Modified,
                };
                let is_selected = self
                    .selected_file
                    .as_ref()
                    .is_some_and(|path| path.as_str() == file.path);
                ListItem::new(("push-file", index))
                    .aria_label(file.path.clone())
                    .spacing(ListItemSpacing::Dense)
                    .toggle_state(is_selected)
                    .child(
                        Label::new(file.path.clone())
                            .size(LabelSize::Small)
                            .color(color)
                            .truncate_start(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.show_difference(file.path.clone(), sha.clone(), cx);
                    }))
            }))
    }

    fn render_difference_lines(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Some(difference) = &self.difference else {
            return Vec::new();
        };
        difference
            .lines
            .get(range)
            .unwrap_or_default()
            .iter()
            .map(|line| {
                let color = match line.chars().next() {
                    Some('+') => Color::Created,
                    Some('-') => Color::Deleted,
                    Some('@') => Color::Accent,
                    _ => Color::Default,
                };
                div()
                    .px_2()
                    .child(
                        Label::new(line.clone())
                            .size(LabelSize::Small)
                            .color(color)
                            .buffer_font(cx)
                            .single_line(),
                    )
                    .into_any_element()
            })
            .collect()
    }

    fn render_difference(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let container = div().flex_1().min_h(rems(4.));
        match &self.difference {
            None => container
                .child(
                    div().p_2().child(
                        Label::new("Select a file to see what changes in it")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
                .into_any_element(),
            Some(difference) => container
                .child(
                    uniform_list(
                        SharedString::from(format!("push-difference-{}", difference.path)),
                        difference.lines.len(),
                        cx.processor(Self::render_difference_lines),
                    )
                    .size_full()
                    .track_scroll(&self.difference_scroll_handle),
                )
                .vertical_scrollbar_for(&self.difference_scroll_handle, window, cx)
                .into_any_element(),
        }
    }
}

impl Render for PushDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let can_push = self.can_push();
        let can_force_push = self.can_force_push();
        // In pixels, because a height with a maximum in percent counts in full for the height of
        // the dialog.
        let lists_height = (window.rem_size() * 28.).min(window.viewport_size().height * 0.65);
        let repositories = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                self.render_repository(index, row, window, cx)
                    .into_any_element()
            })
            .collect::<Vec<_>>();
        v_flex()
            .key_context("FeatherPushDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Enter on a button presses that button and nothing else.
                let is_on_field = this.focus_handle.is_focused(window)
                    || this
                        .rows
                        .iter()
                        .any(|row| row.target_editor.focus_handle(cx).is_focused(window));
                if is_on_field {
                    this.push(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|_, _: &FocusNextTabStop, window, cx| window.focus_next(cx)))
            .on_action(cx.listener(|_, _: &FocusPreviousTabStop, window, cx| {
                window.focus_prev(cx);
            }))
            .elevation_2(cx)
            .w(rems(60.))
            .max_w(vw(0.95, window))
            .max_h(modal_max_height(window))
            .child(
                div()
                    .flex_none()
                    .px(metrics.dialog_inset_x.rems())
                    .pt(metrics.dialog_inset_y.rems())
                    .pb_2()
                    .debug_selector(|| "push-title".into())
                    .child(Headline::new("Push Commits").size(HeadlineSize::XSmall)),
            )
            .child(
                h_flex()
                    .debug_selector(|| "push-lists".into())
                    .h(lists_height)
                    .min_h_0()
                    .items_stretch()
                    .border_y_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        v_flex()
                            .id("push-commits")
                            .w(gpui::relative(0.5))
                            .overflow_y_scroll()
                            .border_r_1()
                            .border_color(cx.theme().colors().border_variant)
                            .children(repositories),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .child(self.render_files(cx))
                            .child(self.render_difference(window, cx)),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    // The buttons get a line of their own where one line cannot hold everything.
                    .flex_wrap()
                    .px(metrics.dialog_inset_x.rems())
                    .py(metrics.dialog_inset_y.rems())
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        check_box_row(
                            "push-tags",
                            Checkbox::new("push-tags-box", self.pushes_tags.into())
                                .label("Push tags"),
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.pushes_tags = !this.pushes_tags;
                            cx.notify();
                        })),
                    )
                    .child(
                        Button::new(
                            "push-tags-mode",
                            match self.tags {
                                PushTags::All => "All",
                                PushTags::CurrentBranch => "Current Branch",
                            },
                        )
                        .label_size(LabelSize::Small)
                        .tab_index(0isize)
                        .disabled(!self.pushes_tags)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tags = match this.tags {
                                PushTags::All => PushTags::CurrentBranch,
                                PushTags::CurrentBranch => PushTags::All,
                            };
                            cx.notify();
                        })),
                    )
                    .child(
                        h_flex()
                            .ml_auto()
                            .flex_wrap()
                            .justify_end()
                            .gap(metrics.dialog_button_gap.rems())
                            .child(
                                Button::new("push-cancel", "Cancel")
                                    .for_dialog()
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                            )
                            .child(
                                Button::new("push-force", "Force Push")
                                    .for_dialog()
                                    .tab_index(0isize)
                                    .disabled(!can_force_push)
                                    .tooltip(Tooltip::text(
                                        "Replace commits of the remote branch, only while it is as it was last fetched",
                                    ))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.force_push(window, cx);
                                    })),
                            )
                            .child(
                                div().debug_selector(|| "push-button".into()).child(
                                    Button::new("push", "Push")
                                        .for_dialog()
                                        .style(ButtonStyle::Filled)
                                        .tab_index(0isize)
                                        .disabled(!can_push)
                                        .on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.push(window, cx)
                                            }),
                                        ),
                                ),
                            ),
                    ),
            )
    }
}

fn describe_overwritten(commits: &[&ListedCommit]) -> String {
    let mut text = format!(
        "{} on the remote {} overwritten and lost for everybody who uses it:",
        count_commits(commits.len()),
        if commits.len() == 1 { "is" } else { "are" }
    );
    for commit in commits.iter().take(MOST_NAMED_COMMITS) {
        let short = commit.sha.get(..8).unwrap_or(&commit.sha);
        text.push_str(&format!(
            "\n• {short} {} ({})",
            commit.subject, commit.author
        ));
    }
    if commits.len() > MOST_NAMED_COMMITS {
        text.push_str(&format!(
            "\n… and {} more",
            commits.len() - MOST_NAMED_COMMITS
        ));
    }
    text
}

fn count_commits(count: usize) -> String {
    match count {
        1 => "1 commit".into(),
        count => format!("{count} commits"),
    }
}

async fn push_once(
    actions: &WeakEntity<GitActions>,
    repository: &Entity<Repository>,
    request: PushRequest,
    cx: &mut AsyncWindowContext,
) -> Result<PushOutcome> {
    let status = SharedString::from(format!("git push {}", request.remote));
    let askpass = actions.update_where_begun(cx, |this, window, cx| {
        this.askpass_delegate(status.clone(), window, cx)
    })?;
    let push =
        repository.update(cx, |repository, _| {
            repository.feather_job("feather_push", Some(status), move |git, environment| {
            async move { git.push(request, askpass, &environment).await }
        })
        });
    let outcome = push.await.context("The Git job was dropped")?;
    repository.update(cx, |repository, cx| repository.rescan(cx));
    outcome
}

/// "Push Rejected": merge or rebase what the remote has, and push again. `None` when the user
/// gives up, or when the update stopped and was reported.
async fn update_and_push(
    actions: &WeakEntity<GitActions>,
    repository: &Entity<Repository>,
    request: PushRequest,
    cx: &mut AsyncWindowContext,
) -> Result<Option<PushOutcome>> {
    let answer = cx.update(|window, cx| {
        window.prompt(
            PromptLevel::Warning,
            "Push Rejected",
            Some("Remote changes need to be merged before pushing."),
            &["Merge", "Rebase", "Cancel"],
            cx,
        )
    })?;
    let method = match answer.await {
        Ok(0) => UpdateMethod::Merge,
        Ok(1) => UpdateMethod::Rebase,
        _ => return Ok(None),
    };
    let current = repository.read_with(cx, |repository, _| {
        repository
            .branch
            .as_ref()
            .map(|branch| branch.ref_name.to_string())
    });
    if current.as_deref() != Some(request.source.as_str()) {
        bail!("Check out the branch and update it first. Only the current branch can be updated.");
    }
    let place = actions.read_with(cx, |this, cx| {
        crate::feather_update::remembered_place(&this.project, cx)
    })?;
    let update = update_repository(actions, repository, method, place, cx).await?;
    if !update.is_clean() {
        actions.update_where_begun(cx, |this, window, cx| {
            this.report_update(method, vec![(repository.clone(), Ok(update))], window, cx)
        })??;
        return Ok(None);
    }
    push_once(actions, repository, request, cx).await.map(Some)
}

impl GitActions {
    pub(crate) fn push_commits(
        &mut self,
        jobs: Vec<PushJob>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let Some(first) = jobs.first().map(|job| job.repository.clone()) else {
            return;
        };
        let actions = cx.weak_entity();
        let project = self.project.clone();
        self.perform("push", first, window, cx, async move |_, cx| {
            let mut done = Vec::new();
            let mut failed = Vec::new();
            for job in jobs {
                let PushJob {
                    repository,
                    request,
                    commits,
                } = job;
                let target = format!(
                    "{}/{}",
                    request.remote,
                    git::feather_operations::short_reference(&request.destination)
                );
                let mut outcome = push_once(&actions, &repository, request.clone(), cx).await;
                if let Ok(PushOutcome::Rejected {
                    is_stale: false, ..
                }) = &outcome
                    && request.force_from.is_none()
                {
                    // An update may change files that have unsaved edits.
                    if let Err(error) =
                        crate::feather_git_actions::save_unsaved_files(project.clone(), cx).await
                    {
                        // Returning here would not say what was pushed already.
                        failed.push(format!(
                            "Nothing was pushed to {target}, because the files could not be \
                             saved for the update.\n{error:#}"
                        ));
                        continue;
                    }
                    outcome = match update_and_push(&actions, &repository, request, cx).await {
                        Ok(Some(outcome)) => Ok(outcome),
                        Ok(None) => continue,
                        Err(error) => Err(error),
                    };
                }
                match outcome {
                    Ok(PushOutcome::Pushed) if commits == 0 => {
                        done.push(format!("Pushed to {target}"));
                    }
                    Ok(PushOutcome::Pushed) => {
                        done.push(format!("Pushed {} to {target}", count_commits(commits)));
                    }
                    Ok(PushOutcome::UpToDate) => done.push(format!("{target} is up to date")),
                    Ok(PushOutcome::Rejected { is_stale: true, .. }) => failed.push(format!(
                        "{target} changed after it was last fetched, so nothing was overwritten. Fetch, and look at Push again."
                    )),
                    Ok(PushOutcome::Rejected { message, .. }) => {
                        failed.push(format!("Nothing was pushed to {target}.\n{message}"));
                    }
                    Err(error) => failed.push(format!("{target}: {error:#}")),
                }
            }
            if !failed.is_empty() {
                failed.extend(done);
                bail!(failed.join("\n\n"));
            }
            if done.is_empty() {
                return Ok(Finished::Nothing);
            }
            Finished::message(done.join(". "))
        });
    }
}
