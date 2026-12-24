//! The tool window "Git" at the bottom: the log with its branches, filters and actions, and the
//! history of single files and folders.

use crate::{
    feather_branch_tree::{BranchTree, BranchTreeEvent, default_favorites},
    feather_git_actions::GitActions,
    feather_log_filters::{LogFilterBar, LogFilterChanged},
    git_graph::{FocusSearch, GitGraph, open_or_reuse_graph_in_editor},
};
use anyhow::Result;
use db::kvp::KeyValueStore;
use git::{
    feather_log::LogFilter,
    repository::{LogSource, RepoPath},
};
use gpui::{
    Action, App, AsyncWindowContext, Context, Entity, EventEmitter, FocusHandle, Focusable,
    MouseButton, Pixels, SharedString, Subscription, WeakEntity, Window, actions, px,
};
use project::{
    Project,
    git_store::{GitStoreEvent, Repository, RepositoryEvent, RepositoryId},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use ui::{Metrics, ToolWindowHeader, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{
    Workspace,
    dock::{DockPosition, Panel, PanelEvent},
};

actions!(
    git_graph,
    [
        /// Opens the Git tool window, or goes back to the editor when it has the focus.
        ToggleFocus,
        /// Opens the log in a tab of the editor area.
        OpenLogInEditor,
        /// Shows or hides the branches beside the log.
        ToggleBranches,
        /// Goes to the next tab of the Git tool window.
        ActivateNextTab,
        /// Goes to the previous tab of the Git tool window.
        ActivatePreviousTab,
        /// Closes the history that the Git tool window shows.
        CloseHistory,
    ]
);

mod toolbar;

pub(crate) use toolbar::LogViewOptions;

const PANEL_KEY: &str = "GitWindow";
const STATE_NAMESPACE: &str = "feather_git_log";

/// What the window remembers for each repository.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct SavedState {
    filter: LogFilter,
    favorites: Option<Vec<String>>,
    hides_branches: bool,
    /// Branches are listed under their whole names and not in folders.
    flat_branches: bool,
    hides_tags: bool,
    shows_only_my_branches: bool,
}

pub struct GitWindow {
    focus_handle: FocusHandle,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    actions: Entity<GitActions>,
    /// The log is only read once somebody looks at it.
    is_active: bool,
    log: Option<Log>,
    histories: Vec<Entity<GitGraph>>,
    /// The log has the focus of the window when this is `None`.
    active_history: Option<usize>,
    hides_branches: bool,
    _subscription: Subscription,
}

struct Log {
    repository: Entity<Repository>,
    tree: Entity<BranchTree>,
    filters: Entity<LogFilterBar>,
    graph: Entity<GitGraph>,
    _subscriptions: Vec<Subscription>,
}

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, _: &ToggleFocus, window, cx| {
            workspace.toggle_panel_focus::<GitWindow>(window, cx);
        });
        workspace.register_action(|workspace, _: &OpenLogInEditor, window, cx| {
            let project = workspace.project().read(cx);
            let Some(repository) = project.active_repository(cx) else {
                return;
            };
            let git_store = project.git_store().clone();
            let repository_id = repository.read(cx).id;
            open_or_reuse_graph_in_editor(
                workspace,
                repository_id,
                git_store,
                LogSource::All,
                None,
                window,
                cx,
            );
        });
    })
    .detach();
}

/// The one object that runs Git operations for a workspace, so that they outlive the popups and
/// dialogs that start them.
pub(crate) fn git_actions(workspace: &Workspace, cx: &App) -> Option<Entity<GitActions>> {
    Some(workspace.panel::<GitWindow>(cx)?.read(cx).actions.clone())
}

/// Shows a log in the tool window. `false` when the workspace has no such window.
pub(crate) fn show_log(
    workspace: &mut Workspace,
    repository_id: RepositoryId,
    log_source: &LogSource,
    commit: Option<&str>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    let Some(git_window) = workspace.panel_of_project::<GitWindow>(cx) else {
        return false;
    };
    let log_source = log_source.clone();
    let commit = commit.map(String::from);
    workspace.show_in_main_window(window, cx, move |workspace, window, cx| {
        workspace.focus_panel::<GitWindow>(window, cx);
        git_window.update(cx, |this, cx| match log_source {
            LogSource::Path(path) => this.show_history(repository_id, path, window, cx),
            _ => this.show_commit(repository_id, commit, window, cx),
        });
    });
    true
}

impl GitWindow {
    pub async fn load(
        workspace: WeakEntity<Workspace>,
        mut cx: AsyncWindowContext,
    ) -> Result<Entity<Self>> {
        workspace.update_in(&mut cx, |workspace, window, cx| {
            cx.new(|cx| Self::new(workspace, window, cx))
        })
    }

    pub(crate) fn new(workspace: &Workspace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let project = workspace.project().clone();
        let workspace = workspace.weak_handle();
        let git_store = project.read(cx).git_store().clone();
        let subscription =
            cx.subscribe_in(
                &git_store,
                window,
                |this, _, event, window, cx| match event {
                    GitStoreEvent::ActiveRepositoryChanged(_) | GitStoreEvent::RepositoryAdded => {
                        this.actions
                            .update(cx, |actions, cx| actions.look_for_waiting_changes(cx));
                        this.open_log(window, cx);
                    }
                    GitStoreEvent::RepositoryRemoved(repository_id) => {
                        this.forget_repository(*repository_id, cx);
                        this.open_log(window, cx);
                    }
                    _ => {}
                },
            );
        let actions = cx.new(|cx| {
            let mut actions = GitActions::new(project.clone(), workspace.clone(), cx);
            actions.look_for_waiting_changes(cx);
            actions
        });
        Self {
            focus_handle: cx.focus_handle(),
            project,
            workspace,
            actions,
            is_active: false,
            log: None,
            histories: Vec::new(),
            active_history: None,
            hides_branches: false,
            _subscription: subscription,
        }
    }

    /// The favorites of a repository, which the popup of the branch widget shows too.
    pub(crate) fn favorites(
        &self,
        repository: &Entity<Repository>,
        cx: &App,
    ) -> collections::HashSet<String> {
        let saved = match &self.log {
            Some(log) if log.repository == *repository => log.tree.read(cx).favorites(),
            _ => read_state(repository, cx).favorites,
        };
        saved.map_or_else(default_favorites, |favorites| {
            favorites.into_iter().collect()
        })
    }

    pub(crate) fn toggle_favorite(
        &mut self,
        repository: &Entity<Repository>,
        reference: &str,
        cx: &mut Context<Self>,
    ) {
        if let Some(log) = &self.log
            && log.repository == *repository
        {
            log.tree
                .update(cx, |tree, cx| tree.toggle_favorite(reference, cx));
            return;
        }
        let mut favorites = self.favorites(repository, cx);
        if !favorites.remove(reference) {
            favorites.insert(reference.to_string());
        }
        let mut favorites = favorites.into_iter().collect::<Vec<_>>();
        favorites.sort();
        let mut state = read_state(repository, cx);
        state.favorites = Some(favorites);
        write_state(state_key(repository, cx), state, cx);
    }

    fn forget_repository(&mut self, repository_id: RepositoryId, cx: &mut Context<Self>) {
        let active = self
            .active_history
            .and_then(|index| self.histories.get(index))
            .cloned();
        self.histories
            .retain(|graph| graph.read(cx).repository_id() != repository_id);
        self.active_history =
            active.and_then(|active| self.histories.iter().position(|graph| *graph == active));
        cx.notify();
    }

    /// Makes the log belong to the active repository.
    fn open_log(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_active {
            // It is opened with the window. What it showed before may be out of date by then.
            self.log = None;
            return;
        }
        let repository = self.project.read(cx).active_repository(cx);
        if self.log.as_ref().map(|log| &log.repository) == repository.as_ref() {
            return;
        }
        self.log = repository.map(|repository| self.build_log(repository, window, cx));
        cx.notify();
    }

    fn build_log(
        &mut self,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Log {
        let state = read_state(&repository, cx);
        self.hides_branches = state.hides_branches;

        let repository_id = repository.read(cx).id;
        let git_store = self.project.read(cx).git_store().clone();
        let workspace = self.workspace.clone();
        let filters = cx.new(|cx| {
            LogFilterBar::new(
                state.filter,
                repository.clone(),
                workspace.clone(),
                window,
                cx,
            )
        });
        remove_missing_branches(&filters, &repository, cx);
        let filter = filters.read(cx).filter().clone();
        let tree = cx.new(|cx| {
            let mut tree = BranchTree::new(
                repository.clone(),
                self.actions.clone(),
                state.favorites,
                window,
                cx,
            );
            tree.set_shown_references(filter.references.clone(), cx);
            tree.set_view_options(state.flat_branches, state.hides_tags, cx);
            tree.set_shows_only_mine(state.shows_only_my_branches, cx);
            tree
        });
        let graph = cx.new(|cx| {
            let mut graph = GitGraph::new(
                repository_id,
                git_store,
                workspace,
                Some(log_source_of(&filter)),
                window,
                cx,
            );
            graph.set_git_actions(self.actions.clone(), true, cx);
            graph.set_view_options(LogViewOptions::load(cx), cx);
            graph
        });

        let subscriptions = vec![
            // A button of the toolbar depends on the selection.
            cx.observe(&graph, |_, _, cx| cx.notify()),
            cx.subscribe(&filters, |this, _, _: &LogFilterChanged, cx| {
                this.apply_filter(cx);
            }),
            cx.subscribe(&tree, |this, _, event, cx| match event {
                BranchTreeEvent::Selected(reference) => {
                    if let Some(log) = &this.log {
                        log.filters.update(cx, |filters, cx| {
                            filters.update_filter(
                                |filter| {
                                    filter.references =
                                        reference.iter().map(SharedString::to_string).collect();
                                },
                                cx,
                            );
                        });
                    }
                }
                BranchTreeEvent::StateChanged => this.save_state(cx),
            }),
            cx.subscribe(&repository, |this, repository, event, cx| {
                if matches!(event, RepositoryEvent::BranchListChanged)
                    && let Some(log) = &this.log
                {
                    remove_missing_branches(&log.filters, &repository, cx);
                }
            }),
        ];
        Log {
            repository,
            tree,
            filters,
            graph,
            _subscriptions: subscriptions,
        }
    }

    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let Some(log) = &self.log else {
            return;
        };
        let filter = log.filters.read(cx).filter().clone();
        log.graph.update(cx, |graph, cx| {
            graph.set_log_source(log_source_of(&filter), cx);
        });
        log.tree.update(cx, |tree, cx| {
            tree.set_shown_references(filter.references, cx);
        });
        self.save_state(cx);
        cx.notify();
    }

    fn save_state(&self, cx: &App) {
        let Some(log) = &self.log else {
            return;
        };
        let tree = log.tree.read(cx);
        let (flat_branches, hides_tags) = tree.view_options();
        let state = SavedState {
            filter: log.filters.read(cx).filter().clone(),
            favorites: tree.favorites(),
            hides_branches: self.hides_branches,
            flat_branches,
            hides_tags,
            shows_only_my_branches: tree.shows_only_mine(),
        };
        write_state(state_key(&log.repository, cx), state, cx);
    }

    fn show_commit(
        &mut self,
        repository_id: RepositoryId,
        commit: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_active = true;
        self.active_history = None;
        let repository = self
            .project
            .read(cx)
            .repositories(cx)
            .get(&repository_id)
            .cloned();
        if let Some(repository) = repository
            && self.project.read(cx).active_repository(cx).as_ref() != Some(&repository)
        {
            repository.update(cx, |repository, cx| repository.set_as_active_repository(cx));
        }
        self.open_log(window, cx);

        // Selecting a commit reads the workspace, which is being updated right now.
        cx.defer_in(window, move |this, window, cx| {
            let Some(log) = &this.log else {
                return;
            };
            if let Some(commit) = commit {
                // The commit may not be among the filtered ones.
                log.filters
                    .update(cx, |filters, cx| filters.clear(window, cx));
                log.graph.update(cx, |graph, cx| {
                    graph.select_commit_by_sha(commit.as_str(), cx);
                });
            }
            window.focus(&log.graph.focus_handle(cx), cx);
        });
        cx.notify();
    }

    fn show_history(
        &mut self,
        repository_id: RepositoryId,
        path: RepoPath,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let log_source = LogSource::Path(path);
        let existing = self
            .histories
            .iter()
            .position(|graph| graph.read(cx).shows(repository_id, &log_source));
        let index = match existing {
            Some(index) => index,
            None => {
                let git_store = self.project.read(cx).git_store().clone();
                let workspace = self.workspace.clone();
                let graph = cx.new(|cx| {
                    let mut graph = GitGraph::new(
                        repository_id,
                        git_store,
                        workspace,
                        Some(log_source),
                        window,
                        cx,
                    );
                    graph.set_git_actions(self.actions.clone(), false, cx);
                    graph
                });
                self.histories.push(graph);
                self.histories.len() - 1
            }
        };
        self.activate_tab(Some(index), window, cx);
    }

    fn activate_tab(
        &mut self,
        history: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_history = history;
        window.focus(&self.activation_focus_handle(cx), cx);
        cx.notify();
    }

    fn step_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.histories.len() as isize + 1;
        let current = self.active_history.map_or(0, |index| index as isize + 1);
        let next = (current + step).rem_euclid(count);
        self.activate_tab((next > 0).then(|| next as usize - 1), window, cx);
    }

    fn close_history(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.histories.len() {
            return;
        }
        self.histories.remove(index);
        match self.active_history {
            Some(active) if active == index => {
                let next = index.min(self.histories.len().saturating_sub(1));
                self.activate_tab((!self.histories.is_empty()).then_some(next), window, cx);
            }
            Some(active) if active > index => self.active_history = Some(active - 1),
            _ => {}
        }
        cx.notify();
    }

    fn toggle_branches(&mut self, _: &ToggleBranches, _: &mut Window, cx: &mut Context<Self>) {
        self.hides_branches = !self.hides_branches;
        self.save_state(cx);
        cx.notify();
    }

    fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_history.is_none()
            && let Some(log) = &self.log
        {
            window.focus(&log.filters.focus_handle(cx), cx);
        }
    }

    fn render_tab(
        &self,
        history: Option<usize>,
        title: SharedString,
        tooltip: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let is_active = self.active_history == history;
        let id = history.map_or(0, |index| index + 1);
        h_flex()
            .id(("git-window-tab", id))
            .debug_selector(move || format!("git-window-tab-{id}"))
            .h_full()
            .px(Metrics::get(cx).tab_inset.rems())
            .gap_1()
            .border_b_2()
            .border_color(if is_active {
                Color::Accent.color(cx)
            } else {
                gpui::transparent_black()
            })
            .child(
                Button::new(("git-window-tab-button", id), title)
                    .color(if is_active {
                        Color::Default
                    } else {
                        Color::Muted
                    })
                    .tab_index(0isize)
                    .when_some(tooltip, |button, tooltip| {
                        button.tooltip(Tooltip::text(tooltip))
                    })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_tab(history, window, cx);
                    })),
            )
            .when_some(history, |tab, index| {
                tab.child(
                    IconButton::new(("close-history", index), IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .aria_label("Close the history")
                        .tooltip(Tooltip::text("Close"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.close_history(index, window, cx);
                        })),
                )
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, window, cx| {
                        this.close_history(index, window, cx);
                    }),
                )
            })
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut tabs = vec![
            self.render_tab(None, "Log".into(), None, cx)
                .into_any_element(),
        ];
        for (index, graph) in self.histories.iter().enumerate() {
            let LogSource::Path(path) = graph.read(cx).log_source().clone() else {
                continue;
            };
            let whole_path = SharedString::from(path.as_unix_str().to_string());
            let name = path
                .file_name()
                .map_or_else(|| whole_path.clone(), |name| name.to_string().into());
            tabs.push(
                self.render_tab(Some(index), name, Some(whole_path), cx)
                    .into_any_element(),
            );
        }
        let shows_log = self.active_history.is_none();
        let other_repository_name = (self.project.read(cx).repositories(cx).len() > 1)
            .then(|| {
                let path = self
                    .log
                    .as_ref()?
                    .repository
                    .read(cx)
                    .work_directory_abs_path
                    .clone();
                Some(SharedString::from(
                    path.file_name()?.to_string_lossy().into_owned(),
                ))
            })
            .flatten();
        // Not a `ToolWindowHeader`: these tabs scroll and close with the middle button. The height
        // is the same.
        h_flex()
            .w_full()
            .h(ToolWindowHeader::height(cx))
            .flex_none()
            .justify_between()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(
                h_flex()
                    .id("git-window-tabs")
                    .h_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .children(tabs),
            )
            .child(
                h_flex()
                    .flex_none()
                    .pr_2()
                    .gap_1()
                    .when_some(other_repository_name, |this, name| {
                        this.child(
                            Button::new("git-window-repository", name)
                                .label_size(LabelSize::Small)
                                .tab_index(0isize)
                                .start_icon(Icon::new(IconName::Folder).size(IconSize::Small))
                                .tooltip(Tooltip::text("Show Another Repository"))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        zed_actions::git::SelectRepo.boxed_clone(),
                                        cx,
                                    );
                                }),
                        )
                    })
                    .when(shows_log, |this| {
                        this.children(
                            self.log
                                .as_ref()
                                .map(|log| self.render_log_toolbar(log, cx)),
                        )
                    })
                    .when(shows_log && self.log.is_some(), |this| {
                        this.child(
                            ToolWindowHeader::button("toggle-branches", IconName::ListTree)
                                .toggle_state(!self.hides_branches)
                                .tab_index(0isize)
                                .aria_label("Show the branches")
                                .tooltip(Tooltip::for_action_title("Branches", &ToggleBranches))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_branches(&ToggleBranches, window, cx);
                                })),
                        )
                    })
                    // Options and Hide, as every tool window has them.
                    .child(workspace::tool_window_actions(cx.entity_id(), cx)),
            )
    }

    fn render_log(&self, log: &Log, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let is_simplified = log.filters.read(cx).filter().is_simplified();
        h_flex()
            .size_full()
            .items_start()
            .when(!self.hides_branches, |this| {
                this.child(
                    div()
                        .flex_none()
                        .w(rems(15.))
                        .max_w(relative(0.3))
                        .h_full()
                        .border_r_1()
                        .border_color(cx.theme().colors().border_variant)
                        .child(log.tree.clone()),
                )
            })
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(log.filters.clone())
                    .when(is_simplified, |this| {
                        this.child(
                            h_flex()
                                .px(Metrics::get(cx).header_inset.rems())
                                .pb_1p5()
                                .gap_1p5()
                                .debug_selector(|| "simplified-log-note".into())
                                .child(
                                    Icon::new(IconName::Info)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Label::new(
                                            "Only matching commits are listed, so the graph has no lines.",
                                        )
                                        .size(LabelSize::Small)
                                        .color(Color::Muted),
                                    ),
                                ),
                        )
                    })
                    // The graph takes the height of this room. As an ordinary child it would take
                    // that of the column with the filters, and reach below the window.
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .relative()
                            .child(div().absolute().inset_0().child(log.graph.clone())),
                    ),
            )
    }
}

fn log_source_of(filter: &LogFilter) -> LogSource {
    if filter.is_empty() {
        LogSource::All
    } else {
        LogSource::Filtered(Arc::new(filter.clone()))
    }
}

/// A deleted branch would leave the log with an error instead of commits.
fn remove_missing_branches(
    filters: &Entity<LogFilterBar>,
    repository: &Entity<Repository>,
    cx: &mut App,
) {
    let branches = repository.read(cx).branch_list.clone();
    if branches.is_empty() {
        // The branches are not read yet.
        return;
    }
    filters.update(cx, |filters, cx| {
        filters.update_filter(
            |filter| {
                filter.references.retain(|reference| {
                    reference.starts_with("refs/tags/")
                        || branches
                            .iter()
                            .any(|branch| branch.ref_name.as_str() == reference)
                });
            },
            cx,
        );
    });
}

fn write_state(key: String, state: SavedState, cx: &App) {
    let store = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        let state = serde_json::to_string(&state)?;
        store.scoped(STATE_NAMESPACE).write(key, state).await
    });
}

fn state_key(repository: &Entity<Repository>, cx: &App) -> String {
    repository
        .read(cx)
        .work_directory_abs_path
        .to_string_lossy()
        .into_owned()
}

fn read_state(repository: &Entity<Repository>, cx: &App) -> SavedState {
    KeyValueStore::global(cx)
        .scoped(STATE_NAMESPACE)
        .read(&state_key(repository, cx))
        .log_err()
        .flatten()
        .and_then(|state| serde_json::from_str(&state).log_err())
        .unwrap_or_default()
}

impl EventEmitter<PanelEvent> for GitWindow {}

impl Focusable for GitWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for GitWindow {
    fn persistent_name() -> &'static str {
        "GitWindow"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn activation_focus_handle(&self, cx: &App) -> FocusHandle {
        let graph = match self.active_history {
            Some(index) => self.histories.get(index),
            None => self.log.as_ref().map(|log| &log.graph),
        };
        graph.map_or_else(|| self.focus_handle.clone(), |graph| graph.focus_handle(cx))
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        // The branches, the graph and the details need the width.
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(340.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::GitGraph)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Git")
    }

    fn toggle_action(&self) -> Box<dyn Action> {
        ToggleFocus.boxed_clone()
    }

    fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.is_active = active;
        if active {
            self.open_log(window, cx);
        }
    }

    fn activation_priority(&self) -> u32 {
        10
    }
}

impl Render for GitWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let history = self
            .active_history
            .and_then(|index| self.histories.get(index));
        let content = match (history, &self.log) {
            (Some(graph), _) => graph.clone().into_any_element(),
            (None, Some(log)) => self.render_log(log, cx).into_any_element(),
            (None, None) => h_flex()
                .size_full()
                .justify_center()
                .child(Label::new("This project has no Git repository").color(Color::Muted))
                .into_any_element(),
        };
        v_flex()
            .key_context("GitWindow")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().panel_background)
            .on_action(cx.listener(Self::toggle_branches))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::refresh_log))
            .on_action(cx.listener(Self::ask_for_reference))
            .on_action(cx.listener(|this, _: &ActivateNextTab, window, cx| {
                this.step_tab(1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ActivatePreviousTab, window, cx| {
                this.step_tab(-1, window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseHistory, window, cx| {
                if let Some(index) = this.active_history {
                    this.close_history(index, window, cx);
                }
            }))
            .child(self.render_tabs(cx))
            .child(self.actions.clone())
            // As in `render_log`: the content has the height that the tabs leave.
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .relative()
                    .child(div().absolute().inset_0().child(content)),
            )
    }
}

#[cfg(test)]
mod tests;
