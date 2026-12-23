//! Update Project, like in JetBrains IDEs: every repository of the project gets its incoming commits
//! by a merge or a rebase, uncommitted changes wait in a stash meanwhile, and a tab lists what came.
//! The same tab shows what two branches have that the other one does not.

use crate::{
    commit_view::{CommitView, CommitViewOptions},
    feather_git_actions::{Finished, GitActions, NOT_TRUSTED, is_restricted, save_unsaved_files},
    feather_git_window::git_actions,
    git_panel::GitPanel,
};
use anyhow::{Context as _, Result};
use collections::HashSet;
use db::kvp::KeyValueStore;
use git::repository::{
    ListedCommit, RepoPath, RestoredChanges, SavedChanges, UpdateMethod, UpdateOutcome,
};
use gpui::{
    App, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    ScrollHandle, SharedString, WeakEntity, Window, actions,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::git_store::Repository;
use ui::{ListItem, ListItemSpacing, Metrics, WithScrollbar as _, prelude::*};
use util::ResultExt as _;
use workspace::{ModalView, Workspace, item::Item};

actions!(
    git,
    [
        /// Brings the incoming commits into every repository of the project.
        UpdateProject
    ]
);

const STORE_NAMESPACE: &str = "feather_update";
const METHOD_KEY: &str = "method";

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &UpdateProject, window, cx| {
            open_update_project(workspace, window, cx);
        });
    })
    .detach();
}

/// The repositories of the project, in the order of their folders.
pub(crate) fn project_repositories(workspace: &Workspace, cx: &App) -> Vec<Entity<Repository>> {
    let mut repositories = workspace
        .project()
        .read(cx)
        .repositories(cx)
        .values()
        .cloned()
        .collect::<Vec<_>>();
    repositories.sort_by_key(|repository| repository.read(cx).work_directory_abs_path.clone());
    repositories
}

/// Merge or rebase, as the user chose the last time.
pub(crate) fn remembered_method(cx: &App) -> UpdateMethod {
    let method = KeyValueStore::global(cx)
        .scoped(STORE_NAMESPACE)
        .read(METHOD_KEY)
        .log_err()
        .flatten();
    match method.as_deref() {
        Some("rebase") => UpdateMethod::Rebase,
        _ => UpdateMethod::Merge,
    }
}

fn remember_method(method: UpdateMethod, cx: &App) {
    let store = KeyValueStore::global(cx);
    let method = match method {
        UpdateMethod::Merge => "merge",
        UpdateMethod::Rebase => "rebase",
    };
    db::write_and_log(cx, move || async move {
        store
            .scoped(STORE_NAMESPACE)
            .write(METHOD_KEY.to_string(), method.to_string())
            .await
    });
}

pub(crate) fn open_update_project(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if is_restricted(workspace.project(), cx) {
        workspace.show_error(NOT_TRUSTED, cx);
        return;
    }
    // The repositories of a project on another computer are updated by its server.
    if !workspace.project().read(cx).is_local() {
        if let Some(panel) = workspace.panel::<GitPanel>(cx) {
            panel.update(cx, |panel, cx| panel.pull(false, window, cx));
        }
        return;
    }
    let repositories = project_repositories(workspace, cx);
    if repositories.is_empty() {
        workspace.show_error("This project has no Git repository.", cx);
        return;
    }
    let Some(actions) = git_actions(workspace, cx) else {
        return;
    };
    if !actions.read(cx).are_available(cx) {
        return;
    }
    let method = remembered_method(cx);
    workspace.toggle_modal(window, cx, |_, cx| UpdateDialog {
        focus_handle: cx.focus_handle(),
        actions,
        repositories,
        method,
    });
}

pub(crate) struct UpdateDialog {
    focus_handle: FocusHandle,
    actions: Entity<GitActions>,
    repositories: Vec<Entity<Repository>>,
    method: UpdateMethod,
}

impl UpdateDialog {
    fn toggle(&mut self, cx: &mut Context<Self>) {
        self.method = match self.method {
            UpdateMethod::Merge => UpdateMethod::Rebase,
            UpdateMethod::Rebase => UpdateMethod::Merge,
        };
        cx.notify();
    }

    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let method = self.method;
        let repositories = self.repositories.clone();
        remember_method(method, cx);
        cx.emit(DismissEvent);
        self.actions.update(cx, |actions, cx| {
            actions.update_project(method, repositories, window, cx);
        });
    }

    fn render_choice(
        &self,
        method: UpdateMethod,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_chosen = self.method == method;
        ListItem::new(label)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(is_chosen)
            .start_slot(
                Icon::new(IconName::Check)
                    .size(IconSize::Small)
                    .color(if is_chosen {
                        Color::Accent
                    } else {
                        Color::Hidden
                    }),
            )
            .child(Label::new(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.method = method;
                cx.notify();
            }))
    }
}

impl EventEmitter<DismissEvent> for UpdateDialog {}
impl ModalView for UpdateDialog {}

impl Focusable for UpdateDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UpdateDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("FeatherUpdateProject")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.toggle(cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.toggle(cx)))
            .elevation_2(cx)
            .w(rems(34.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_2()
            .child(Headline::new("Update Project").size(HeadlineSize::XSmall))
            .child(self.render_choice(
                UpdateMethod::Merge,
                "Merge incoming changes into the current branch",
                cx,
            ))
            .child(self.render_choice(
                UpdateMethod::Rebase,
                "Rebase the current branch on top of incoming changes",
                cx,
            ))
            .child(
                Label::new("Uncommitted changes wait in a stash and come back afterwards.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel", "Cancel")
                            .for_dialog()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("update", "OK")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.confirm(&Confirm, window, cx);
                            })),
                    ),
            )
    }
}

pub(crate) async fn update_repository(
    actions: &WeakEntity<GitActions>,
    repository: &Entity<Repository>,
    method: UpdateMethod,
    cx: &mut AsyncWindowContext,
) -> Result<UpdateOutcome> {
    let askpass = actions.update_in(cx, |this, window, cx| {
        this.askpass_delegate("git fetch".into(), window, cx)
    })?;
    let update = repository.update(cx, |repository, _| {
        repository.feather_job(
            "feather_update",
            Some("Updating the project".into()),
            move |git, environment| async move { git.update(method, askpass, &environment).await },
        )
    });
    let outcome = update.await.context("The Git job was dropped")?;
    repository.update(cx, |repository, cx| repository.rescan(cx));
    outcome
}

pub(crate) async fn restore_changes(
    repository: &Entity<Repository>,
    saved: SavedChanges,
    cx: &mut AsyncWindowContext,
) -> Result<RestoredChanges> {
    let restore = repository.update(cx, |repository, _| {
        repository.feather_job(
            "feather_restore_changes",
            Some("git stash pop".into()),
            move |git, environment| async move {
                git.restore_saved_changes(&saved, &environment).await
            },
        )
    });
    restore.await.context("The Git job was dropped")?
}

/// What the user has to know about changes that did not simply come back.
pub(crate) fn describe_restore(restored: &RestoredChanges) -> Option<String> {
    match restored {
        RestoredChanges::NothingSaved | RestoredChanges::Restored => None,
        RestoredChanges::Conflicts(saved) => Some(format!(
            "Your uncommitted changes are back with conflicts. Resolve them in the editor. A copy stays in the stash \"{}\" until you drop it.",
            saved.message
        )),
        RestoredChanges::Kept { saved, reason } => Some(format!(
            "Your uncommitted changes were not brought back and are in the stash \"{}\". Get them with Git, Uncommitted Changes, Unstash Changes.\n\n{reason}",
            saved.message
        )),
    }
}

impl GitActions {
    pub(crate) fn update_project(
        &mut self,
        method: UpdateMethod,
        repositories: Vec<Entity<Repository>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.refuses_to_send(window, cx) {
            return;
        }
        let Some(first) = repositories.first().cloned() else {
            return;
        };
        let actions = cx.weak_entity();
        let project = self.project.clone();
        self.perform("update", first, window, cx, async move |_, cx| {
            save_unsaved_files(project, cx).await?;
            let mut results = Vec::new();
            for repository in repositories {
                // One repository that fails does not keep the others from being updated.
                let outcome = update_repository(&actions, &repository, method, cx).await;
                results.push((repository, outcome));
            }
            actions.update_in(cx, |this, window, cx| {
                this.report_update(method, results, window, cx)
            })??;
            Ok(Finished::Nothing)
        });
    }

    pub(crate) fn report_update(
        &mut self,
        method: UpdateMethod,
        results: Vec<(Entity<Repository>, Result<UpdateOutcome>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let method_name = match method {
            UpdateMethod::Merge => "merge",
            UpdateMethod::Rebase => "rebase",
        };
        let is_only_one = results.len() == 1;
        let mut sections = Vec::new();
        let mut up_to_date = 0;
        let mut has_stopped = false;
        let count = results.len();
        for (repository, outcome) in results {
            let name = repository.read(cx).display_name();
            let weak = repository.downgrade();
            let section = |heading: String, note: Option<String>, commits| CommitSection {
                heading: heading.into(),
                note: note.map(SharedString::from),
                repository: Some(weak.clone()),
                commits,
            };
            match outcome {
                Ok(UpdateOutcome::UpToDate { upstream }) => {
                    up_to_date += 1;
                    sections.push(section(
                        format!("{name}: up to date with {upstream}"),
                        None,
                        Vec::new(),
                    ));
                }
                Ok(UpdateOutcome::Skipped { reason }) => {
                    sections.push(section(
                        format!("{name}: not updated"),
                        Some(reason),
                        Vec::new(),
                    ));
                }
                Ok(UpdateOutcome::Updated {
                    upstream,
                    commits,
                    changes,
                }) => {
                    let heading = format!(
                        "{name}: {} from {upstream}",
                        match commits.len() {
                            1 => "1 commit".to_string(),
                            count => format!("{count} commits"),
                        }
                    );
                    sections.push(section(heading, describe_restore(&changes), commits));
                }
                Ok(UpdateOutcome::Stopped {
                    upstream,
                    saved,
                    message,
                }) => {
                    has_stopped = true;
                    let mut note = format!(
                        "The {method_name} stopped. Resolve the conflicts, then press Continue in the Git window, or Abort."
                    );
                    if let Some(saved) = saved {
                        note.push_str(&format!(
                            " Your uncommitted changes wait in the stash \"{}\" and come back after that.",
                            saved.message
                        ));
                        let repository_id = repository.read(cx).id;
                        self.saved_changes.insert(repository_id, saved);
                    }
                    note.push_str("\n\n");
                    note.push_str(&message);
                    sections.push(section(
                        format!("{name}: conflicts with {upstream}"),
                        Some(note),
                        Vec::new(),
                    ));
                    // The bar of the Git window belongs to the active repository.
                    repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
                }
                Err(error) => {
                    if is_only_one {
                        return Err(error);
                    }
                    sections.push(section(
                        format!("{name}: failed"),
                        Some(format!("{error:#}")),
                        Vec::new(),
                    ));
                }
            }
        }
        if up_to_date == count {
            self.show_toast("All files are up to date".into(), cx);
            return Ok(());
        }
        if has_stopped {
            self.open_git_window(window, cx);
        }
        self.show_commit_list("Update Info".into(), sections, window, cx)
    }

    pub(crate) fn show_commit_list(
        &mut self,
        title: SharedString,
        sections: Vec<CommitSection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let weak_workspace = self.workspace.clone();
        self.workspace.update(cx, |workspace, cx| {
            let view = cx.new(|cx| CommitListView::new(title, sections, weak_workspace, cx));
            workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
        })
    }

    /// Shows what a branch and the current branch have that the other one does not.
    pub(crate) fn compare_with_current(
        &mut self,
        reference: SharedString,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((current_reference, current)) = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| (branch.ref_name.to_string(), branch.name().to_string()))
        else {
            return;
        };
        let other = git::feather_operations::short_reference(&reference).to_string();
        let actions = cx.weak_entity();
        self.perform(
            "comparison",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let comparison = repository.update(cx, |repository, _| {
                    repository.feather_job("feather_compare", None, {
                        let reference = reference.to_string();
                        move |git, environment| async move {
                            let theirs = git
                                .commits_between(&current_reference, &reference, &environment)
                                .await?;
                            let ours = git
                                .commits_between(&reference, &current_reference, &environment)
                                .await?;
                            Ok((theirs, ours))
                        }
                    })
                });
                let (theirs, ours) = comparison.await.context("The Git job was dropped")??;
                let weak = repository.downgrade();
                let section = |heading: String, commits: Vec<ListedCommit>| CommitSection {
                    note: commits.is_empty().then(|| "No commits".into()),
                    heading: heading.into(),
                    repository: Some(weak.clone()),
                    commits,
                };
                let sections = vec![
                    section(format!("In {other} and not in {current}"), theirs),
                    section(format!("In {current} and not in {other}"), ours),
                ];
                actions.update_in(cx, |this, window, cx| {
                    let title = format!("Compare {other} with {current}");
                    this.show_commit_list(title.into(), sections, window, cx)
                })??;
                Ok(Finished::Nothing)
            },
        );
    }
}

pub(crate) struct CommitSection {
    pub heading: SharedString,
    pub note: Option<SharedString>,
    pub repository: Option<WeakEntity<Repository>>,
    pub commits: Vec<ListedCommit>,
}

/// A tab with commits in sections, such as what Update Project brought.
pub(crate) struct CommitListView {
    title: SharedString,
    sections: Vec<CommitSection>,
    /// The commits whose files are listed, by their section and their place in it.
    expanded: HashSet<(usize, usize)>,
    selected: Option<(usize, usize)>,
    focus_handle: FocusHandle,
    workspace: WeakEntity<Workspace>,
    scroll_handle: ScrollHandle,
}

impl CommitListView {
    fn new(
        title: SharedString,
        sections: Vec<CommitSection>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            title,
            sections,
            expanded: HashSet::default(),
            selected: None,
            focus_handle: cx.focus_handle(),
            workspace,
            scroll_handle: ScrollHandle::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn sections(&self) -> &[CommitSection] {
        &self.sections
    }

    fn positions(&self) -> Vec<(usize, usize)> {
        self.sections
            .iter()
            .enumerate()
            .flat_map(|(section, content)| {
                (0..content.commits.len()).map(move |commit| (section, commit))
            })
            .collect()
    }

    fn step(&mut self, forwards: bool, cx: &mut Context<Self>) {
        let positions = self.positions();
        let current = self
            .selected
            .and_then(|selected| positions.iter().position(|position| *position == selected));
        let next = match current {
            Some(current) if forwards => (current + 1).min(positions.len().saturating_sub(1)),
            Some(current) => current.saturating_sub(1),
            None => 0,
        };
        self.selected = positions.get(next).copied();
        cx.notify();
    }

    fn open(
        &mut self,
        (section, commit): (usize, usize),
        file: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = self.sections.get(section) else {
            return;
        };
        let (Some(repository), Some(commit)) =
            (section.repository.clone(), section.commits.get(commit))
        else {
            return;
        };
        let options = CommitViewOptions {
            file_filter: file.and_then(|path| RepoPath::new(path).log_err()),
            ..CommitViewOptions::default()
        };
        CommitView::open(
            commit.sha.clone(),
            repository,
            self.workspace.clone(),
            options,
            window,
            cx,
        );
    }

    fn render_commit(
        &self,
        position: (usize, usize),
        commit: &ListedCommit,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_expanded = self.expanded.contains(&position);
        let (section, index) = position;
        let short = commit.sha.get(..8).unwrap_or(&commit.sha).to_string();
        let files = match commit.files.len() {
            1 => "1 file".to_string(),
            count => format!("{count} files"),
        };
        v_flex()
            .child(
                ListItem::new(SharedString::from(format!("commit-{section}-{index}")))
                    .spacing(ListItemSpacing::Dense)
                    .toggle_state(self.selected == Some(position))
                    .toggle(is_expanded)
                    .always_show_disclosure_icon(true)
                    .on_toggle(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&position) {
                            this.expanded.insert(position);
                        }
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.selected = Some(position);
                        this.open(position, None, window, cx);
                        cx.notify();
                    }))
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .child(Label::new(commit.subject.clone()).truncate())
                            .child(
                                Label::new(format!("{short} · {} · {files}", commit.author))
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            ),
                    ),
            )
            .when(is_expanded, |this| {
                this.children(commit.files.iter().enumerate().map(|(file_index, file)| {
                    let path = file.path.clone();
                    let color = match file.status {
                        'A' => Color::Created,
                        'D' => Color::Deleted,
                        _ => Color::Modified,
                    };
                    ListItem::new(SharedString::from(format!(
                        "file-{section}-{index}-{file_index}"
                    )))
                    .spacing(ListItemSpacing::Dense)
                    .indent_level(2)
                    .child(
                        Label::new(path.clone())
                            .size(LabelSize::Small)
                            .color(color)
                            .truncate(),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open(position, Some(&path), window, cx);
                    }))
                }))
            })
    }
}

impl EventEmitter<()> for CommitListView {}

impl Focusable for CommitListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for CommitListView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.title.clone()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::GitCommit).color(Color::Muted))
    }
}

impl Render for CommitListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut content = Vec::new();
        for (section_index, section) in self.sections.iter().enumerate() {
            content.push(
                v_flex()
                    .px_2()
                    .pt_2()
                    .child(Label::new(section.heading.clone()))
                    .children(
                        section.note.clone().map(|note| {
                            Label::new(note).size(LabelSize::Small).color(Color::Muted)
                        }),
                    )
                    .into_any_element(),
            );
            for (index, commit) in section.commits.iter().enumerate() {
                content.push(
                    self.render_commit((section_index, index), commit, cx)
                        .into_any_element(),
                );
            }
        }
        div()
            .key_context("FeatherCommitList")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                if let Some(position) = this.selected {
                    this.open(position, None, window, cx);
                }
            }))
            .child(
                v_flex()
                    .id("commit-list")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .children(content),
            )
            .vertical_scrollbar_for(&self.scroll_handle, window, cx)
    }
}
