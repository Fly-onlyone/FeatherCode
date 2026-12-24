//! The views of the Project tool window, as the switcher in its header lists them, and what the
//! panel keeps for the additions of Feather.

use std::{cmp::Ordering, sync::Arc};

use collections::{HashMap, HashSet};
use db::kvp::KeyValueStore;
use git::status::GitSummary;
use gpui::{Anchor, Context, Div, Subscription, Task, Window, actions};
use project::{GitEntry, GitEntryRef, ProjectEntryId, WorktreeId};
use settings::{ProjectPanelSortMode, ProjectPanelSortOrder};
use ui::{ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::{ResultExt as _, rel_path::RelPath};

use crate::{ProjectPanel, feather_nodes::ExtraNodes};

actions!(
    project_panel,
    [
        /// Shows the next view of the Project tool window.
        SelectNextView,
        /// Shows the previous view of the Project tool window.
        SelectPreviousView,
    ]
);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProjectView {
    /// All files, with the libraries and the scratch files.
    #[default]
    Project,
    /// The files of the project, without those that git ignores.
    ProjectFiles,
    OpenFiles,
    ChangedFiles,
}

impl ProjectView {
    pub const ALL: [Self; 4] = [
        Self::Project,
        Self::ProjectFiles,
        Self::OpenFiles,
        Self::ChangedFiles,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::ProjectFiles => "Project Files",
            Self::OpenFiles => "Open Files",
            Self::ChangedFiles => "Changed Files",
        }
    }

    /// Whether the view lists a few files, so that every folder of it is open from the start.
    pub fn expands_everything(self) -> bool {
        matches!(self, Self::OpenFiles | Self::ChangedFiles)
    }
}

/// Which entries a view shows.
#[derive(Clone)]
pub(crate) enum ViewFilter {
    ProjectFiles,
    /// The open files and the folders that they are in.
    OpenFiles(Arc<HashSet<(WorktreeId, Arc<RelPath>)>>),
    ChangedFiles,
}

impl ViewFilter {
    pub fn includes(&self, worktree_id: WorktreeId, entry: GitEntryRef) -> bool {
        match self {
            Self::ProjectFiles => !entry.is_ignored || entry.is_always_included,
            Self::OpenFiles(paths) => paths.contains(&(worktree_id, entry.path.clone())),
            Self::ChangedFiles => entry.git_summary != GitSummary::UNCHANGED,
        }
    }
}

/// Orders entries by the time their files changed. Folders stay in the order of their names, as
/// in a JetBrains IDE.
pub(crate) fn compare_by_time(
    left: &GitEntry,
    right: &GitEntry,
    mode: ProjectPanelSortMode,
    order: ProjectPanelSortOrder,
    newest_first: bool,
) -> Ordering {
    // Files and folders in one list have no order by time that agrees with their names.
    let mode = match mode {
        ProjectPanelSortMode::Mixed => ProjectPanelSortMode::DirectoriesFirst,
        mode => mode,
    };
    let mut left_parts = left.path.components();
    let mut right_parts = right.path.components();
    loop {
        let (left_part, right_part) = (left_parts.next(), right_parts.next());
        if left_part.is_none() || left_part != right_part {
            let are_two_files = left_part.is_some()
                && right_part.is_some()
                && left.is_file()
                && right.is_file()
                && left_parts.next().is_none()
                && right_parts.next().is_none();
            if are_two_files {
                let left_time = left.mtime.map(|time| time.timestamp_for_user());
                let right_time = right.mtime.map(|time| time.timestamp_for_user());
                let by_time = if newest_first {
                    right_time.cmp(&left_time)
                } else {
                    left_time.cmp(&right_time)
                };
                if by_time != Ordering::Equal {
                    return by_time;
                }
            }
            break;
        }
    }
    util::paths::compare_rel_paths_by(
        (&*left.path, left.is_file()),
        (&*right.path, right.is_file()),
        mode.into(),
        order.into(),
    )
}

/// What the panel keeps for what Feather adds to it.
#[derive(Default)]
pub(crate) struct FeatherState {
    pub view: ProjectView,
    /// Set once a view was chosen or the kept one was read.
    pub view_restored: bool,
    pub view_menu_handle: PopoverMenuHandle<ContextMenu>,
    /// The open folders of the other views, while a view is shown that opens all folders.
    pub stashed_expanded_dir_ids: Option<HashMap<WorktreeId, Vec<ProjectEntryId>>>,
    pub open_files: Arc<HashSet<(WorktreeId, Arc<RelPath>)>>,
    /// What was typed to search the tree.
    pub speed_search: Option<String>,
    pub extra: ExtraNodes,
    /// The search for usages that runs now. Dropping it cancels it.
    pub usage_search: Option<Task<()>>,
    pub _subscriptions: Vec<Subscription>,
}

impl ProjectPanel {
    pub(crate) fn view_filter(&self) -> Option<ViewFilter> {
        match self.feather.view {
            ProjectView::Project => None,
            ProjectView::ProjectFiles => Some(ViewFilter::ProjectFiles),
            ProjectView::OpenFiles => Some(ViewFilter::OpenFiles(self.feather.open_files.clone())),
            ProjectView::ChangedFiles => Some(ViewFilter::ChangedFiles),
        }
    }

    pub(crate) fn set_view(
        &mut self,
        view: ProjectView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.feather.view == view {
            return;
        }
        let previous = std::mem::replace(&mut self.feather.view, view);
        self.feather.view_restored = true;
        self.keep_view(cx);
        if view.expands_everything() {
            if !previous.expands_everything() {
                self.feather.stashed_expanded_dir_ids = Some(self.state.expanded_dir_ids.clone());
            }
        } else if let Some(expanded) = self.feather.stashed_expanded_dir_ids.take() {
            self.state.expanded_dir_ids = expanded;
        }
        self.state.view_seen_dirs.clear();
        self.feather.speed_search = None;
        self.feather.extra.selected = None;
        if view == ProjectView::OpenFiles {
            self.refresh_open_files(window, cx);
        } else {
            self.update_visible_entries(None, false, false, window, cx);
        }
        cx.notify();
    }

    /// Where the view of this project is kept: under its folders.
    fn view_key(&self, cx: &App) -> Option<String> {
        let mut folders: Vec<String> = self
            .project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path().to_string_lossy().into_owned())
            .collect();
        if folders.is_empty() {
            return None;
        }
        folders.sort();
        Some(format!("feather-project-view:{}", folders.join("\n")))
    }

    fn keep_view(&self, cx: &mut Context<Self>) {
        // Tests without a database of their own would share one, and so each other's views.
        if !cx.has_global::<db::AppDatabase>() {
            return;
        }
        let Some(key) = self.view_key(cx) else {
            return;
        };
        let store = KeyValueStore::global(cx);
        let view = self.feather.view.label().to_string();
        db::write_and_log(cx, move || async move { store.write_kvp(key, view).await });
    }

    /// Shows the view that this project was left in, once its folders are known.
    pub(crate) fn restore_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.feather.view_restored || !cx.has_global::<db::AppDatabase>() {
            return;
        }
        let Some(key) = self.view_key(cx) else {
            return;
        };
        let kept = KeyValueStore::global(cx)
            .read_kvp(&key)
            .log_err()
            .flatten()
            .and_then(|label| {
                ProjectView::ALL
                    .into_iter()
                    .find(|view| view.label() == label)
            });
        if let Some(view) = kept {
            self.set_view(view, window, cx);
        }
    }

    /// Reads which files are open, after the workspace is free to be read.
    pub(crate) fn refresh_open_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.defer_in(window, |this, window, cx| {
            let Some(workspace) = this.workspace.upgrade() else {
                return;
            };
            let workspace = match workspace.read(cx).own_tool_window() {
                Some(_) => workspace.read(cx).main_workspace().unwrap_or(workspace),
                None => workspace,
            };
            let mut paths = HashSet::default();
            for item in workspace.read(cx).items(cx) {
                if let Some(path) = item.project_path(cx) {
                    for ancestor in path.path.ancestors() {
                        paths.insert((path.worktree_id, Arc::<RelPath>::from(ancestor)));
                    }
                }
            }
            this.feather.open_files = Arc::new(paths);
            this.update_visible_entries(None, false, false, window, cx);
        });
    }

    fn step_view(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = ProjectView::ALL.len();
        let current = ProjectView::ALL
            .iter()
            .position(|view| *view == self.feather.view)
            .unwrap_or(0);
        let step = if forward { 1 } else { count - 1 };
        if let Some(view) = ProjectView::ALL.get((current + step) % count) {
            self.set_view(*view, window, cx);
        }
    }

    pub(crate) fn select_next_view(
        &mut self,
        _: &SelectNextView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_view(true, window, cx);
    }

    pub(crate) fn select_previous_view(
        &mut self,
        _: &SelectPreviousView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_view(false, window, cx);
    }

    /// What a view says that lists no file, where the tree has the project folders only.
    pub(crate) fn render_empty_view(&self) -> Option<Div> {
        let is_empty = self.feather.view == ProjectView::ChangedFiles
            && self
                .state
                .visible_entries
                .iter()
                .all(|worktree| worktree.entries.iter().all(|entry| entry.path.is_empty()));
        is_empty.then(|| {
            div()
                .debug_selector(|| "project-panel-empty-view".into())
                // Without an inset it would be laid out below the tree, out of sight.
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(Label::new("No changed files").color(Color::Muted))
        })
    }

    /// The title of the header, which opens the list of the views.
    pub(crate) fn render_view_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let panel = cx.weak_entity();
        let current = self.feather.view;
        let focus_handle = self.focus_handle.clone();
        PopoverMenu::new("project-view-menu")
            .with_handle(self.feather.view_menu_handle.clone())
            .trigger_with_tooltip(
                Button::new("project-view", current.label())
                    // A long name loses its end before the buttons of the header cover it.
                    .truncate(true)
                    .end_icon(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .tab_index(0isize),
                Tooltip::text("Select View"),
            )
            .anchor(Anchor::TopLeft)
            .menu(move |window, cx| {
                let panel = panel.clone();
                let focus_handle = focus_handle.clone();
                Some(ContextMenu::build(window, cx, move |mut menu, _, _| {
                    menu = menu.context(focus_handle);
                    for view in ProjectView::ALL {
                        let panel = panel.clone();
                        menu = menu.toggleable_entry(
                            view.label(),
                            view == current,
                            IconPosition::Start,
                            None,
                            move |window, cx| {
                                panel
                                    .update(cx, |panel, cx| {
                                        window.focus(&panel.focus_handle, cx);
                                        panel.set_view(view, window, cx);
                                    })
                                    .log_err();
                            },
                        );
                    }
                    menu
                }))
            })
    }
}
