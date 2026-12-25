//! Update Project, like in JetBrains IDEs: every repository of the project gets its incoming commits
//! by a merge or a rebase, uncommitted changes wait in a stash meanwhile, and a tab lists what came.
//! The same tab shows what two branches have that the other one does not.

use crate::{
    commit_view::{CommitView, CommitViewOptions},
    feather_git_actions::{
        Finished, GitActions, NOT_TRUSTED, UpdateGitActions as _, is_restricted,
        save_unsaved_files, stopped_operation,
    },
    feather_git_window::git_actions,
    feather_history::{check_box_row, tab_stops},
    git_panel::{GitPanel, feather_commit_window::uses_commit_window},
};
use anyhow::{Context as _, Result};
use collections::HashSet;
use db::kvp::KeyValueStore;
use git::repository::{
    ChangesAreAside, ListedCommit, PreparedUpdate, RepoPath, RestoredChanges, SavedChanges,
    UpdateMethod, UpdateOutcome,
};
use gpui::{
    App, AsyncApp, AsyncWindowContext, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, Global, ScrollHandle, SharedString, Task, WeakEntity, Window, actions,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use project::{Project, git_store::Repository};
use time::{OffsetDateTime, UtcOffset};
use ui::{
    Checkbox, ListItem, ListItemSpacing, Metrics, ToggleState, WithScrollbar as _,
    focus_ring_color, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace, item::Item};

actions!(
    git,
    [
        /// Brings the incoming commits into every repository of the project.
        UpdateProject,
        /// Asks how Update Project works, also when it does not ask any more.
        UpdateProjectOptions,
    ]
);

const STORE_NAMESPACE: &str = "feather_update";
const METHOD_KEY: &str = "method";
const PLACE_KEY: &str = "uncommitted changes";
const SHELF: &str = "shelf";
const STASH: &str = "stash";
const SILENT_KEY: &str = "silent";
const SHELVED_CHANGES: &str = "Uncommitted changes before Update Project";

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &UpdateProject, window, cx| {
            open_update_project(workspace, window, cx);
        });
        workspace.register_action(|workspace, _: &UpdateProjectOptions, window, cx| {
            open_update(workspace, true, window, cx);
        });
    })
    .detach();
}

/// Where uncommitted changes wait during an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitingPlace {
    Stash,
    Shelf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShelfRestored {
    Restored,
    /// They are back, but what was staged could not be staged again. Holds the reason.
    NotStaged(String),
    /// They are in the files with conflicts, and the shelf still has them too.
    Conflicts,
}

type Restore = Box<dyn FnOnce(&mut App) -> Task<Result<ShelfRestored>>>;

/// Uncommitted changes that wait on the shelf of the Commit window.
pub struct ShelvedChanges {
    name: String,
    restore: Restore,
}

impl ShelvedChanges {
    pub fn new(
        name: String,
        restore: impl FnOnce(&mut App) -> Task<Result<ShelfRestored>> + 'static,
    ) -> Self {
        Self {
            name,
            restore: Box::new(restore),
        }
    }

    /// The answer is what the user has to know when they did not simply come back.
    pub async fn bring_back(self, cx: &mut AsyncApp) -> Option<String> {
        let Self { name, restore } = self;
        match cx.update(restore).await {
            Ok(ShelfRestored::Restored) => None,
            Ok(ShelfRestored::NotStaged(reason)) => Some(format!(
                "Your uncommitted changes are back, but Git does not have them as staged any more.\n\n{reason}"
            )),
            Ok(ShelfRestored::Conflicts) => Some(format!(
                "Your uncommitted changes are back with conflicts. Resolve them in the Commit window. \
                 The list \"{name}\" stays on the shelf until you delete it."
            )),
            Err(error) => Some(format!(
                "Your uncommitted changes are on the shelf in \"{name}\". Get them in the Commit \
                 window, Shelf.\n\n{error:#}"
            )),
        }
    }
}

/// The shelf belongs to the Commit window, which this crate cannot depend on.
#[derive(Clone, Copy)]
pub struct UpdateShelf(
    pub  fn(
        Entity<Repository>,
        String,
        &mut Workspace,
        &mut Context<Workspace>,
    ) -> Task<Result<Option<ShelvedChanges>>>,
);

impl Global for UpdateShelf {}

/// What waits for the end of a merge or a rebase that stopped.
pub(crate) enum WaitingChanges {
    Stash(SavedChanges),
    Shelf(ShelvedChanges),
    /// They were put on the shelf before a restart, and only the Commit window can look there.
    ShelfBeforeRestart,
}

impl WaitingChanges {
    fn place(&self) -> String {
        match self {
            Self::Stash(saved) => format!("in the stash \"{}\"", saved.message),
            Self::Shelf(shelved) => format!("on the shelf in \"{}\"", shelved.name),
            Self::ShelfBeforeRestart => format!("on the shelf in \"{SHELVED_CHANGES}\""),
        }
    }

    /// For changes that nobody brings back any more.
    fn way_back(&self) -> String {
        match self {
            Self::Stash(_) => format!(
                "Your uncommitted changes are {}. Get them with Git, Uncommitted Changes, Unstash Changes.",
                self.place()
            ),
            Self::Shelf(_) | Self::ShelfBeforeRestart => format!(
                "Uncommitted changes that you do not find in your files are {}. Get them in the Commit window, Shelf.",
                self.place()
            ),
        }
    }
}

fn waiting_key(repository: &Entity<Repository>, cx: &App) -> String {
    let folder = &repository.read(cx).work_directory_abs_path;
    format!("waiting {}", folder.display())
}

/// Keeps where uncommitted changes wait as long as an update is not finished. Without that nobody
/// would bring them back after the program was closed or has crashed in between.
async fn remember_waiting(
    repository: &Entity<Repository>,
    place: Option<String>,
    cx: &mut AsyncApp,
) {
    let (store, key) = cx.update(|cx| (KeyValueStore::global(cx), waiting_key(repository, cx)));
    let store = store.scoped(STORE_NAMESPACE);
    let written = match place {
        Some(place) => store.write(key, place).await,
        None => store.delete(key).await,
    };
    written.log_err();
}

/// The uncommitted changes of an update that this window knows nothing about.
pub(crate) async fn find_waiting(
    repository: &Entity<Repository>,
    cx: &mut AsyncApp,
) -> Option<WaitingChanges> {
    let place = cx.update(|cx| remembered(&waiting_key(repository, cx), cx))?;
    if place == SHELF {
        return Some(WaitingChanges::ShelfBeforeRestart);
    }
    let sha = place
        .strip_prefix(STASH)
        .map(|sha| sha.trim().to_string())
        .filter(|sha| !sha.is_empty());
    let stash = repository.update(cx, |repository, _| {
        repository.feather_job("find a stash", None, move |git, environment| async move {
            git.stash_of_update(sha.as_deref(), &environment).await
        })
    });
    let stash = stash.await.ok()?.log_err()?;
    if stash.is_none() {
        remember_waiting(repository, None, cx).await;
    }
    stash.map(WaitingChanges::Stash)
}

pub(crate) struct RepositoryUpdate {
    pub outcome: UpdateOutcome,
    /// What the user has to know about shelved changes.
    shelf_note: Option<String>,
    waiting: Option<ShelvedChanges>,
}

impl RepositoryUpdate {
    /// The repository has all incoming commits, and the uncommitted changes are back as they were.
    pub(crate) fn is_clean(&self) -> bool {
        self.shelf_note.is_none()
            && match &self.outcome {
                UpdateOutcome::Updated { changes, .. } => describe_restore(changes).is_none(),
                UpdateOutcome::UpToDate { .. } => true,
                UpdateOutcome::Skipped { .. } | UpdateOutcome::Stopped { .. } => false,
            }
    }
}

impl From<UpdateOutcome> for RepositoryUpdate {
    fn from(outcome: UpdateOutcome) -> Self {
        Self {
            outcome,
            shelf_note: None,
            waiting: None,
        }
    }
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

fn remembered(key: &str, cx: &App) -> Option<String> {
    KeyValueStore::global(cx)
        .scoped(STORE_NAMESPACE)
        .read(key)
        .log_err()
        .flatten()
}

/// Merge or rebase, as the user chose the last time.
pub(crate) fn remembered_method(cx: &App) -> UpdateMethod {
    match remembered(METHOD_KEY, cx).as_deref() {
        Some("rebase") => UpdateMethod::Rebase,
        _ => UpdateMethod::Merge,
    }
}

/// Only the Commit window has a shelf.
fn has_shelf(project: &Entity<Project>, cx: &App) -> bool {
    cx.try_global::<UpdateShelf>().is_some() && uses_commit_window(project.read(cx), cx)
}

pub(crate) fn remembered_place(project: &Entity<Project>, cx: &App) -> WaitingPlace {
    if has_shelf(project, cx) && remembered(PLACE_KEY, cx).as_deref() == Some(SHELF) {
        WaitingPlace::Shelf
    } else {
        WaitingPlace::Stash
    }
}

fn remember_choices(method: UpdateMethod, place: WaitingPlace, is_silent: bool, cx: &App) {
    let choices = [
        (
            METHOD_KEY,
            match method {
                UpdateMethod::Merge => "merge",
                UpdateMethod::Rebase => "rebase",
            },
        ),
        (
            PLACE_KEY,
            match place {
                WaitingPlace::Stash => "stash",
                WaitingPlace::Shelf => SHELF,
            },
        ),
        (SILENT_KEY, if is_silent { "true" } else { "false" }),
    ];
    for (key, value) in choices {
        let store = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            store
                .scoped(STORE_NAMESPACE)
                .write(key.to_string(), value.to_string())
                .await
        });
    }
}

pub(crate) fn open_update_project(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_update(workspace, false, window, cx);
}

fn open_update(
    workspace: &mut Workspace,
    always_asks: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if is_restricted(workspace.project(), cx) {
        workspace.show_error(NOT_TRUSTED, cx);
        return;
    }
    // The repositories of a project on another computer are updated by its server.
    if !workspace.project().read(cx).is_local() {
        workspace.show_in_main_window(window, cx, |workspace, window, cx| {
            if let Some(panel) = workspace.panel::<GitPanel>(cx) {
                panel.update(cx, |panel, cx| panel.pull(false, window, cx));
            }
        });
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
    let place = remembered_place(workspace.project(), cx);
    let is_silent = remembered(SILENT_KEY, cx).as_deref() == Some("true");
    if is_silent && !always_asks {
        actions.update(cx, |actions, cx| {
            actions.update_project(method, place, repositories, window, cx);
        });
        return;
    }
    let has_shelf = has_shelf(workspace.project(), cx);
    workspace.toggle_modal(window, cx, |_, cx| UpdateDialog {
        focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
        actions,
        repositories,
        method,
        place,
        is_silent,
        has_shelf,
    });
}

pub(crate) struct UpdateDialog {
    focus_handle: FocusHandle,
    actions: Entity<GitActions>,
    repositories: Vec<Entity<Repository>>,
    method: UpdateMethod,
    pub(crate) place: WaitingPlace,
    pub(crate) is_silent: bool,
    has_shelf: bool,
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
        let (method, place) = (self.method, self.place);
        let repositories = self.repositories.clone();
        remember_choices(method, place, self.is_silent, cx);
        cx.emit(DismissEvent);
        self.actions.update(cx, |actions, cx| {
            actions.update_project(method, place, repositories, window, cx);
        });
    }

    fn render_choice(
        &self,
        is_chosen: bool,
        label: &'static str,
        choose: fn(&mut Self),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let colors = cx.theme().colors();
        let (accent, outline) = (colors.text_accent, colors.text_muted);
        // A radio button: a ring, with a dot in the chosen one.
        let ring = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .size(rems(0.875))
            .rounded_full()
            .border_1()
            .border_color(if is_chosen { accent } else { outline })
            .when(is_chosen, |this| {
                this.child(div().size(rems(0.4375)).rounded_full().bg(accent))
            });
        // The row is around the item, because `ListItem` is no tab stop.
        div()
            .id(label)
            .tab_index(0)
            .cursor_pointer()
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(|style| style.border_color(focus_ring_color(cx)))
            .on_click(cx.listener(move |this, _, _, cx| {
                choose(this);
                cx.notify();
            }))
            .child(
                ListItem::new(label)
                    .aria_label(label)
                    .spacing(ListItemSpacing::Sparse)
                    .toggle_state(is_chosen)
                    .start_slot(ring)
                    .child(Label::new(label)),
            )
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        v_flex()
            .key_context("FeatherUpdateProject")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Enter on a choice or a button presses it and nothing else.
                if this.focus_handle.is_focused(window) {
                    this.confirm(&Confirm, window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.toggle(cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.toggle(cx)))
            .map(tab_stops)
            .elevation_2(cx)
            .w(rems(34.))
            .max_w(vw(0.95, window))
            .max_h(modal_max_height(window))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "update-title".into())
                    .flex_none()
                    .child(Headline::new("Update Project").size(HeadlineSize::XSmall)),
            )
            .child(
                // What a small window cannot hold scrolls, between the title and the buttons.
                v_flex()
                    .id("update-choices")
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap_2()
                    .child(self.render_choice(
                        self.method == UpdateMethod::Merge,
                        "Merge incoming changes into the current branch",
                        |this| this.method = UpdateMethod::Merge,
                        cx,
                    ))
                    .child(self.render_choice(
                        self.method == UpdateMethod::Rebase,
                        "Rebase the current branch on top of incoming changes",
                        |this| this.method = UpdateMethod::Rebase,
                        cx,
                    ))
                    .child(
                        Label::new("Uncommitted changes wait and come back afterwards. Clean the files with:")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(self.render_choice(
                        self.place == WaitingPlace::Stash,
                        "Stash",
                        |this| this.place = WaitingPlace::Stash,
                        cx,
                    ))
                    .when(self.has_shelf, |this| {
                        this.child(self.render_choice(
                            self.place == WaitingPlace::Shelf,
                            "Shelve",
                            |this| this.place = WaitingPlace::Shelf,
                            cx,
                        ))
                    })
                    .child(
                        check_box_row(
                            "update-silent",
                            Checkbox::new("update-silent-box", ToggleState::from(self.is_silent))
                                .label("Do not ask again")
                                .label_size(LabelSize::Small),
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.is_silent = !this.is_silent;
                            cx.notify();
                        })),
                    )
                    .when(self.is_silent, |this| {
                        this.child(
                            Label::new("To see this dialog again, choose Git | Update Project Options…")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .child(
                h_flex()
                    .debug_selector(|| "update-buttons".into())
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
                        Button::new("update", "OK")
                            .for_dialog()
                            .tab_index(0isize)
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
    place: WaitingPlace,
    cx: &mut AsyncWindowContext,
) -> Result<RepositoryUpdate> {
    // An earlier update can still wait, and then this one does nothing.
    let previous = {
        let cx: &mut AsyncApp = cx;
        cx.update(|cx| remembered(&waiting_key(repository, cx), cx))
    };
    let name = match place {
        WaitingPlace::Stash => STASH,
        WaitingPlace::Shelf => SHELF,
    };
    remember_waiting(repository, Some(name.to_string()), cx).await;
    let update = match place {
        WaitingPlace::Stash => update_with_stash(actions, repository, method, cx).await,
        WaitingPlace::Shelf => update_with_shelf(actions, repository, method, cx).await,
    };
    let waiting = match &update {
        Ok(RepositoryUpdate {
            waiting: Some(_), ..
        }) => Some(SHELF.to_string()),
        Ok(RepositoryUpdate {
            outcome: UpdateOutcome::Stopped {
                saved: Some(saved), ..
            },
            ..
        }) => Some(format!("{STASH} {}", saved.sha)),
        _ => previous,
    };
    remember_waiting(repository, waiting, cx).await;
    update
}

async fn update_with_stash(
    actions: &WeakEntity<GitActions>,
    repository: &Entity<Repository>,
    method: UpdateMethod,
    cx: &mut AsyncWindowContext,
) -> Result<RepositoryUpdate> {
    let askpass = actions.update_where_begun(cx, |this, window, cx| {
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
    outcome.map(RepositoryUpdate::from)
}

/// Like the update of the Git crate, but the uncommitted changes wait on the shelf. Every way out
/// after they are there brings them back or says where they are.
async fn update_with_shelf(
    actions: &WeakEntity<GitActions>,
    repository: &Entity<Repository>,
    method: UpdateMethod,
    cx: &mut AsyncWindowContext,
) -> Result<RepositoryUpdate> {
    let (askpass, workspace) = actions.update_where_begun(cx, |this, window, cx| {
        (
            this.askpass_delegate("git fetch".into(), window, cx),
            this.workspace_for(window, cx),
        )
    })?;
    let prepared = repository.update(cx, |repository, _| {
        repository.feather_job(
            "feather_prepare_update",
            Some("Updating the project".into()),
            move |git, environment| async move {
                git.prepare_update(method, askpass, &environment).await
            },
        )
    });
    let incoming = match prepared.await.context("The Git job was dropped")?? {
        PreparedUpdate::Done(outcome) => {
            repository.update(cx, |repository, cx| repository.rescan(cx));
            return Ok(outcome.into());
        }
        PreparedUpdate::Incoming(incoming) => incoming,
    };
    let shelve = workspace.update(cx, |workspace, cx| {
        let shelf = cx.try_global::<UpdateShelf>().copied();
        shelf.map(|shelf| (shelf.0)(repository.clone(), SHELVED_CHANGES.into(), workspace, cx))
    })?;
    let shelved = shelve
        .context("There is no shelf")?
        .await
        .context("Your uncommitted changes could not be shelved, so nothing was updated")?;

    let integrated = repository.update(cx, |repository, _| {
        repository.feather_job(
            "feather_update",
            Some("Updating the project".into()),
            move |git, environment| async move {
                git.integrate(method, &incoming, &environment).await
            },
        )
    });
    let integrated = match integrated.await {
        Ok(integrated) => integrated,
        Err(_) => Err(anyhow::anyhow!("The Git job was dropped")),
    };
    repository.update(cx, |repository, cx| repository.rescan(cx));
    match integrated {
        Ok(outcome @ UpdateOutcome::Stopped { .. }) => Ok(RepositoryUpdate {
            outcome,
            shelf_note: None,
            waiting: shelved,
        }),
        Ok(outcome) => Ok(RepositoryUpdate {
            outcome,
            shelf_note: match shelved {
                Some(shelved) => shelved.bring_back(cx).await,
                None => None,
            },
            waiting: None,
        }),
        Err(error) => {
            if let Some(shelved) = shelved
                && let Some(note) = shelved.bring_back(cx).await
            {
                return Err(ChangesAreAside(format!("{error:#}\n\n{note}")).into());
            }
            Err(error)
        }
    }
}

/// The answer is what the user has to know when the changes did not simply come back.
pub(crate) async fn restore_changes(
    repository: &Entity<Repository>,
    saved: WaitingChanges,
    cx: &mut AsyncApp,
) -> Option<String> {
    let way_back = saved.way_back();
    let note = match saved {
        WaitingChanges::Stash(saved) => match restore_stash(repository, saved, cx).await {
            Ok(note) => note,
            Err(error) => Some(format!("{way_back}\n\n{error:#}")),
        },
        WaitingChanges::Shelf(shelved) => shelved.bring_back(cx).await,
        WaitingChanges::ShelfBeforeRestart => Some(way_back),
    };
    remember_waiting(repository, None, cx).await;
    note
}

async fn restore_stash(
    repository: &Entity<Repository>,
    saved: SavedChanges,
    cx: &mut AsyncApp,
) -> Result<Option<String>> {
    let restore = repository.update(cx, |repository, _| {
        repository.feather_job(
            "feather_restore_changes",
            Some("git stash pop".into()),
            move |git, environment| async move {
                git.restore_saved_changes(&saved, &environment).await
            },
        )
    });
    let restored = restore.await.context("The Git job was dropped")??;
    Ok(describe_restore(&restored))
}

/// What the user has to know about changes that did not simply come back.
fn describe_restore(restored: &RestoredChanges) -> Option<String> {
    match restored {
        RestoredChanges::NothingSaved | RestoredChanges::Restored => None,
        RestoredChanges::Conflicts(saved) => Some(format!(
            "Your uncommitted changes are back with conflicts. Resolve them in the editor. A copy stays in the stash \"{}\" until you drop it.",
            saved.message
        )),
        RestoredChanges::NotStaged { saved, files } => Some(format!(
            "Your uncommitted changes are back, but nothing is staged any more, because what was staged of these files does not fit the new commits:\n{}\n\nThe staged version is in the stash \"{}\" until you drop it.",
            files.join("\n"),
            saved.message
        )),
        RestoredChanges::Kept { saved, reason } => Some(format!(
            "Your uncommitted changes were not brought back and are in the stash \"{}\". Get them with Git, Uncommitted Changes, Unstash Changes.\n\n{reason}",
            saved.message
        )),
    }
}

impl GitActions {
    /// Says where the uncommitted changes of an update are that did not end, because the program was
    /// closed or has crashed. While its merge or rebase still waits, the end of that brings them back.
    pub(crate) fn look_for_waiting_changes(&mut self, cx: &mut Context<Self>) {
        if !self.project.read(cx).is_local() {
            return;
        }
        let repositories: Vec<Entity<Repository>> = self
            .project
            .read(cx)
            .repositories(cx)
            .values()
            .cloned()
            .collect();
        for repository in repositories {
            let is_new = self.searched_for_waiting.insert(repository.read(cx).id);
            if !is_new || remembered(&waiting_key(&repository, cx), cx).is_none() {
                continue;
            }
            cx.spawn(async move |this, cx| {
                let Some(waiting) = find_waiting(&repository, cx).await else {
                    return;
                };
                let stopped = stopped_operation(&repository, cx).await.log_err();
                if !matches!(stopped, Some(None)) {
                    return;
                }
                let told = this.update(cx, |this, cx| {
                    this.workspace.update(cx, |workspace, cx| {
                        workspace.show_error(
                            format!("Update Project did not end. {}", waiting.way_back()),
                            cx,
                        );
                    })
                });
                if matches!(told, Ok(Ok(()))) {
                    remember_waiting(&repository, None, cx).await;
                }
            })
            .detach();
        }
    }

    pub(crate) fn update_project(
        &mut self,
        method: UpdateMethod,
        place: WaitingPlace,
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
                let outcome = update_repository(&actions, &repository, method, place, cx).await;
                results.push((repository, outcome));
            }
            actions.update_where_begun(cx, |this, window, cx| {
                this.report_update(method, results, window, cx)
            })??;
            Ok(Finished::Nothing)
        });
    }

    pub(crate) fn report_update(
        &mut self,
        method: UpdateMethod,
        results: Vec<(Entity<Repository>, Result<RepositoryUpdate>)>,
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
        for (repository, update) in results {
            let (outcome, shelf_note, waiting) = match update {
                Ok(update) => (Ok(update.outcome), update.shelf_note, update.waiting),
                Err(error) => (Err(error), None, None),
            };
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
                    let note = shelf_note.or_else(|| describe_restore(&changes));
                    sections.push(section(heading, note, commits));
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
                    let waiting = saved
                        .map(WaitingChanges::Stash)
                        .or(waiting.map(WaitingChanges::Shelf));
                    if let Some(waiting) = waiting {
                        note.push_str(&format!(
                            " Your uncommitted changes wait {} and come back after that.",
                            waiting.place()
                        ));
                        let repository_id = repository.read(cx).id;
                        if let Some(earlier) = self.saved_changes.insert(repository_id, waiting) {
                            note.push_str(&format!(
                                " The changes of an earlier update do not come back by themselves. {}",
                                earlier.way_back()
                            ));
                        }
                    }
                    note.push_str("\n\n");
                    note.push_str(&message);
                    sections.push(section(
                        format!("{name}: conflicts with {upstream}"),
                        Some(note),
                        Vec::new(),
                    ));
                    self.reload_waiting_operation(repository, cx);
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
        // The time tells the tabs of several updates apart.
        let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
        let now = OffsetDateTime::now_utc().to_offset(offset);
        let title = format!("Update Info {:02}:{:02}", now.hour(), now.minute());
        self.show_commit_list(title.into(), sections, window, cx)
    }

    pub(crate) fn show_commit_list(
        &mut self,
        title: SharedString,
        sections: Vec<CommitSection>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let workspace = self.workspace_for(window, cx);
        workspace.clone().update(cx, |this, cx| {
            let view = cx.new(|cx| CommitListView::new(title, sections, workspace, cx));
            this.add_item_to_active_pane(Box::new(view), None, true, window, cx);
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
                actions.update_where_begun(cx, |this, window, cx| {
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
                    .aria_label(commit.subject.clone())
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
                    .aria_label(path.clone())
                    .spacing(ListItemSpacing::Dense)
                    .indent_level(2)
                    .child(
                        Label::new(path.clone())
                            .size(LabelSize::Small)
                            .color(color)
                            .truncate_start(),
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
