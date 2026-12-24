//! Several selected commits and the actions of the log window, on top of the upstream graph.

use super::{
    ChangedFileEntry, GRAPH_COLUMN_INDEX, GitGraph, GitGraphSettings, LANE_WIDTH, LEFT_PADDING,
    REFS_COLUMN_INDEX, ScrollStrategy,
    feather_linear::{CollapseLinearBranches, ExpandLinearBranches, LinearBranches},
    format_timestamp,
};
use crate::{
    commit_context_menu::{git_context_menu_tasks, git_task_context},
    create_tag_at_commit,
    feather_fields_modal::open_after_menu,
    feather_git_actions::{GitActions, current_branch_name},
    feather_git_window::LogViewOptions,
    feather_history::HistoryEntries,
};
use anyhow::Result;
use collections::HashSet;
use git::{
    BuildCommitPermalinkParams, GitHostingProviderRegistry, Oid, ParsedGitRemote,
    feather_operations::{ChangeKind, ChangedFile, GitRequest, GitResetMode, GitResponse},
    parse_git_remote_url,
    repository::{Branch, LogOrder, LogSource, RepoPath},
    status::{FileStatus, StatusCode, TrackedStatus},
};
use gpui::{
    Action as _, AnyElement, App, ClipboardItem, Context, DefiniteLength, Entity, Focusable as _,
    FontWeight, Hsla, Modifiers, Pixels, SharedString, Task, TextRun, UniformListScrollHandle,
    Window, actions, point, px, uniform_list,
};
use project::git_store::{CommitDataState, Repository, RepositoryId};
use settings::{GitDateStyle, Settings as _};
use std::{collections::BTreeSet, ops::Range, rc::Rc, str::FromStr as _, time::Duration};
use theme_settings::ThemeSettings;
use time::{OffsetDateTime, UtcOffset};
use ui::{ContextMenu, Metrics, WithScrollbar as _, prelude::*, table_row::TableRow};
use util::ResultExt as _;

actions!(
    git_graph,
    [
        /// Checks out the selected commit without a branch.
        CheckOutCommit,
        /// Creates a branch at the selected commit.
        CreateBranchHere,
        /// Creates a tag at the selected commit.
        CreateTagHere,
        /// Applies the changes of the selected commits to the current branch, the oldest first.
        CherryPickCommits,
        /// Undoes the selected commits with new commits, the newest first.
        RevertCommits,
        /// Moves the current branch to the selected commit and keeps all changes staged.
        ResetSoft,
        /// Moves the current branch to the selected commit and keeps all changes in the files.
        ResetMixed,
        /// Moves the current branch to the selected commit and keeps only uncommitted changes.
        ResetKeep,
        /// Moves the current branch to the selected commit and discards all changes.
        ResetHard,
        /// Pushes the current branch up to the selected commit.
        PushUpToHere,
        /// Compares the two selected commits.
        CompareVersions,
        /// Compares the selected commit with the files on disk.
        CompareWithLocal,
        /// Opens the selected commit on the website of the remote.
        OpenCommitOnHost,
        /// Opens the menu of the selected commits.
        OpenContextMenu,
        /// Adds the commit above to the selection.
        ExtendSelectionUp,
        /// Adds the commit below to the selection.
        ExtendSelectionDown,
    ]
);

const MOST_COMMITS_WITH_FILES: usize = 200;
/// A fitted graph is at least as wide as its heading, and takes at most this share of the width of
/// the commits.
const FITTED_GRAPH_MIN_REMS: f32 = 3.5;
const FITTED_GRAPH_MAX_SHARE: f32 = 0.25;

/// Below this width the details go under the commits, and the first column is left out.
const WIDE_LOG_REMS: f32 = 50.;
const REFS_COLUMN_MIN_REMS: f32 = 42.;
const AUTHOR_COLUMN_MIN_REMS: f32 = 34.;
const LONG_DATE_MIN_REMS: f32 = 28.;
/// The room of the column of the authors, with their pictures.
const AUTHOR_COLUMN_REMS: f32 = 9.;
/// What a cell of the table has beside its text.
const CELL_PADDING_REMS: f32 = 1.25;
/// The description is never narrower than this share of the commits.
const LEAST_DESCRIPTION_SHARE: f32 = 0.2;
/// 28 December 2000, a date with wide digits.
const SAMPLE_TIMESTAMP: i64 = 978_037_080;
/// The details beside the commits are never narrower.
const DETAILS_MIN_WIDTH: Pixels = px(300.);

/// What the log shows in the width that it has. The default is a log with room for everything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LogLayout {
    has_details_below: bool,
    hides_commit: bool,
    has_refs_in_description: bool,
    hides_author: bool,
    has_short_date: bool,
}

impl LogLayout {
    /// `details` is the share of the width that the user gave to the details, or `None` when they
    /// are closed.
    fn new(width: Pixels, details: Option<f32>, rem_size: Pixels) -> Self {
        let has_details_below = details.is_some() && width < rem_size * WIDE_LOG_REMS;
        let commits_width = Self::commits_width(width, details, rem_size);
        Self {
            has_details_below,
            hides_commit: commits_width < rem_size * WIDE_LOG_REMS,
            has_refs_in_description: commits_width < rem_size * REFS_COLUMN_MIN_REMS,
            hides_author: commits_width < rem_size * AUTHOR_COLUMN_MIN_REMS,
            has_short_date: commits_width < rem_size * LONG_DATE_MIN_REMS,
        }
    }

    fn commits_width(width: Pixels, details: Option<f32>, rem_size: Pixels) -> Pixels {
        match details {
            Some(share) if width >= rem_size * WIDE_LOG_REMS => {
                width - (width * share).max(DETAILS_MIN_WIDTH)
            }
            _ => width,
        }
    }
}

/// The shares of all columns, those that are not shown included. `date` and `author` are the shares
/// of the shown width that they ask for, and `description` is where their columns start. The other
/// columns keep the shares that they start with.
fn column_shares(
    initial: &[f32],
    hidden: &[bool],
    description: usize,
    date: f32,
    author: f32,
) -> Vec<f32> {
    let is_shown = |column: usize| !hidden.get(column).copied().unwrap_or(false);
    let shown_total: f32 = initial
        .iter()
        .enumerate()
        .filter(|(column, _)| is_shown(*column))
        .map(|(_, share)| share)
        .sum();
    if shown_total <= 0. || !is_shown(description) {
        return initial.to_vec();
    }
    let date_column = description + 1;
    let author_column = description + 2;
    let others: f32 = initial
        .iter()
        .enumerate()
        .filter(|(column, _)| {
            is_shown(*column) && ![description, date_column, author_column].contains(column)
        })
        .map(|(_, share)| share / shown_total)
        .sum();
    let date = if is_shown(date_column) { date } else { 0. };
    let author = if is_shown(author_column) { author } else { 0. };
    // In a narrow log both give way, so that the description can still be read.
    let room = (1. - others - LEAST_DESCRIPTION_SHARE).max(0.);
    let scale = if date + author > room {
        room / (date + author)
    } else {
        1.
    };
    let rest = 1. - others - (date + author) * scale;

    initial
        .iter()
        .enumerate()
        .map(|(column, &share)| {
            if !is_shown(column) {
                share
            } else if column == description {
                rest * shown_total
            } else if column == date_column {
                date * scale * shown_total
            } else if column == author_column {
                author * scale * shown_total
            } else {
                share
            }
        })
        .collect()
}

/// The room of the lanes of a graph in a narrow log.
fn graph_width_of_lanes(lane_count: usize, commits_width: Pixels, rem_size: Pixels) -> Pixels {
    let lanes = LEFT_PADDING * 2.0 + LANE_WIDTH * lane_count.max(1) as f32;
    lanes
        .min(commits_width * FITTED_GRAPH_MAX_SHARE)
        .max(rem_size * FITTED_GRAPH_MIN_REMS)
}

/// The day of a commit of this year, the month of an older one.
fn short_date(date: OffsetDateTime, now: OffsetDateTime) -> String {
    let month = date.month().to_string().chars().take(3).collect::<String>();
    if date.year() == now.year() {
        format!("{} {month}", date.day())
    } else {
        format!("{month} {}", date.year())
    }
}

/// What Feather adds to the state of the graph.
#[derive(Default)]
pub(super) struct FeatherGraph {
    pub(super) actions: Option<Entity<GitActions>>,
    is_in_tool_window: bool,
    /// Empty unless several rows are selected. The row whose details the graph knows is in it too.
    rows: Rc<BTreeSet<usize>>,
    /// The end of the range that Shift moves. The other end is the row of the graph.
    range_end: Option<usize>,
    files: SelectionFiles,
    files_scroll_handle: UniformListScrollHandle,
    load_files: Option<Task<()>>,
    layout: LogLayout,
    /// The width of the commits and the size of a rem, when the graph is fitted to its lanes.
    fitted_graph: Option<(Pixels, Pixels)>,
    view: LogViewOptions,
    current_branch: CurrentBranch,
    branch_history: BranchHistory,
    pub(super) linear: LinearBranches,
    /// The address in the commits of the user, once it is needed.
    own_email: Option<SharedString>,
    load_own_email: Option<Task<()>>,
}

/// The rows of the commits that the current branch has. Commits are added as the log loads.
#[derive(Default)]
struct CurrentBranch {
    head: Option<Oid>,
    /// How many commits of the log were looked at.
    row_count: usize,
    /// The parents of the commits so far, which come later in the log.
    expected: HashSet<Oid>,
    rows: Rc<HashSet<usize>>,
}

/// All commits of the current branch. A log with a filter leaves some out, and then the parents of the
/// others do not lead to all rows of the branch.
#[derive(Default)]
struct BranchHistory {
    head: Option<Oid>,
    /// `None` until Git has answered.
    commits: Option<Rc<HashSet<Oid>>>,
    load: Option<Task<()>>,
}

/// How the view options change the text of a commit.
#[derive(Clone, Copy, Default)]
pub(super) struct CommitHighlight {
    is_mine: bool,
    is_merge: bool,
}

impl CommitHighlight {
    pub(super) fn apply(self, label: Label, is_selected: bool) -> Label {
        label
            .when(self.is_mine, |label| label.weight(FontWeight::BOLD))
            .when(self.is_merge && !is_selected, |label| {
                label.color(Color::Disabled)
            })
    }
}

/// The background of the commits of the current branch, when they are highlighted.
pub(super) fn current_branch_tint(cx: &App) -> Hsla {
    cx.theme().colors().text_accent.opacity(0.08)
}

/// A column of the log for the menu that shows and hides columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ColumnChoice {
    pub index: usize,
    pub label: &'static str,
    pub is_shown: bool,
    /// The last column stays.
    pub can_change: bool,
}

#[derive(Default)]
enum SelectionFiles {
    #[default]
    Loading,
    Loaded(Rc<Vec<SelectionFile>>),
    Failed(SharedString),
}

struct SelectionFile {
    entry: ChangedFileEntry,
    commits: Vec<String>,
}

impl SelectionFile {
    fn new(file: ChangedFile) -> Result<Self> {
        let path = RepoPath::new(&file.path)?;
        let status = match file.kind {
            ChangeKind::Added => StatusCode::Added,
            ChangeKind::Modified => StatusCode::Modified,
            ChangeKind::Deleted => StatusCode::Deleted,
        };
        Ok(Self {
            entry: ChangedFileEntry {
                status: FileStatus::Tracked(TrackedStatus {
                    index_status: status,
                    worktree_status: StatusCode::Unmodified,
                }),
                file_name: path.file_name().unwrap_or_default().to_string().into(),
                dir_path: path
                    .parent()
                    .map(|parent| parent.as_unix_str().to_string())
                    .unwrap_or_default()
                    .into(),
                repo_path: path,
            },
            commits: file.commits,
        })
    }
}

impl FeatherGraph {
    pub(super) fn is_in_tool_window(&self) -> bool {
        self.is_in_tool_window
    }

    pub(super) fn has_details_below(&self) -> bool {
        self.layout.has_details_below
    }

    pub(super) fn is_selected(&self, row: usize) -> bool {
        self.rows.contains(&row)
    }

    pub(super) fn selected_rows(&self) -> Rc<BTreeSet<usize>> {
        self.rows.clone()
    }

    /// The commits are read again, so the rows are other ones.
    pub(super) fn forget_rows(&mut self) {
        self.current_branch = CurrentBranch::default();
        self.linear.forget_rows();
        self.clear_selection();
    }

    /// Empty unless the current branch is highlighted.
    pub(super) fn current_branch_rows(&self) -> Rc<HashSet<usize>> {
        self.current_branch.rows.clone()
    }

    /// Whether a line between two commits is drawn, although neither of them may be in view.
    pub(super) fn draws_line(&self, line: &Range<usize>, viewport: &Range<usize>) -> bool {
        !self.view.hides_long_edges || line.start >= viewport.start || line.end <= viewport.end
    }

    /// Puts the tags behind the branches when they are listed without their names.
    pub(super) fn arrange_references(&self, names: &mut [SharedString]) {
        if self.view.hides_tag_names {
            names.sort_by_key(|name| name.starts_with("tag: "));
        }
    }

    /// How many branches and tags of a commit may have their names in the list. The others are
    /// counted, and the count names them.
    pub(super) fn most_named_references(&self, names: &[SharedString]) -> usize {
        let count = if self.view.hides_tag_names {
            names
                .iter()
                .filter(|name| !name.starts_with("tag: "))
                .count()
        } else {
            names.len()
        };
        if self.view.compact_references {
            count.min(1)
        } else {
            count
        }
    }

    pub(super) fn highlight(&self, commit: &CommitDataState) -> CommitHighlight {
        let CommitDataState::Loaded(commit) = commit else {
            return CommitHighlight::default();
        };
        CommitHighlight {
            is_mine: self.view.highlights_mine
                && self
                    .own_email
                    .as_ref()
                    .is_some_and(|email| email.eq_ignore_ascii_case(&commit.author_email)),
            is_merge: self.view.highlights_merges && commit.parents.len() > 1,
        }
    }

    /// Whether there was a selection of several rows.
    pub(super) fn clear_selection(&mut self) -> bool {
        self.range_end = None;
        self.load_files = None;
        self.files = SelectionFiles::Loading;
        !std::mem::take(&mut self.rows).is_empty()
    }
}

impl GitGraph {
    pub(crate) fn set_git_actions(
        &mut self,
        actions: Entity<GitActions>,
        is_in_tool_window: bool,
        cx: &mut Context<Self>,
    ) {
        // The menu says at once which commits can be edited.
        let history = actions.read(cx).history.clone();
        let repository_id = self.repo_id;
        history.update(cx, |history, cx| history.watch(repository_id, cx));
        self.feather.actions = Some(actions);
        self.feather.is_in_tool_window = is_in_tool_window;
    }

    pub(crate) fn shows(&self, repository_id: RepositoryId, log_source: &LogSource) -> bool {
        self.repo_id == repository_id && self.log_source == *log_source
    }

    pub(crate) fn view_options(&self) -> LogViewOptions {
        self.feather.view
    }

    pub(crate) fn set_view_options(&mut self, view: LogViewOptions, cx: &mut Context<Self>) {
        self.feather.view = view;
        self.feather.current_branch = CurrentBranch::default();
        if view.highlights_mine && self.feather.load_own_email.is_none() {
            self.load_own_email(cx);
        }
        let log_order = if view.is_topological {
            LogOrder::TopoOrder
        } else {
            LogOrder::DateOrder
        };
        if log_order != self.log_order {
            let old_order = std::mem::replace(&mut self.log_order, log_order);
            if let Some(repository) = self.get_repository(cx) {
                let log_source = self.log_source.clone();
                repository.update(cx, |repository, _| {
                    repository.release_filtered_log(&log_source, old_order);
                });
            }
            self.invalidate_state(cx);
        }
        cx.notify();
    }

    fn load_own_email(&mut self, cx: &mut Context<Self>) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let email = repository.update(cx, |repository, cx| {
            repository.feather_question(
                |git, environment| async move { git.own_email(&environment).await },
                cx,
            )
        });
        self.feather.load_own_email = Some(cx.spawn(async move |this, cx| {
            let email = email.await.log_err().flatten();
            this.update(cx, |this, cx| {
                this.feather.own_email = email.map(Into::into);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Finds the rows of the current branch among the commits that were loaded since the last time.
    pub(super) fn update_current_branch(&mut self, cx: &mut Context<Self>) {
        if !self.feather.view.highlights_current_branch {
            return;
        }
        let head = self.get_repository(cx).and_then(|repository| {
            let head = repository.read(cx).head_commit.as_ref()?.sha.clone();
            Oid::from_str(&head).ok()
        });
        let history = if self.log_source == LogSource::All {
            None
        } else {
            if self.feather.branch_history.head != head {
                self.load_branch_history(head, cx);
            }
            self.feather.branch_history.commits.clone()
        };
        let branch = &mut self.feather.current_branch;
        if branch.head != head || branch.row_count > self.graph_data.commits.len() {
            *branch = CurrentBranch {
                head,
                expected: head.into_iter().collect(),
                ..CurrentBranch::default()
            };
        }
        if branch.row_count == self.graph_data.commits.len() {
            return;
        }
        let rows = Rc::make_mut(&mut branch.rows);
        for (row, commit) in self
            .graph_data
            .commits
            .iter()
            .enumerate()
            .skip(branch.row_count)
        {
            let is_expected = branch.expected.remove(&commit.data.sha);
            let is_in_branch = match &history {
                Some(history) => history.contains(&commit.data.sha),
                None => is_expected,
            };
            if is_in_branch {
                rows.insert(row);
                branch.expected.extend(commit.data.parents.iter().copied());
            }
        }
        branch.row_count = self.graph_data.commits.len();
    }

    /// In a project on another computer nobody answers, and there the parents have to do.
    fn load_branch_history(&mut self, head: Option<Oid>, cx: &mut Context<Self>) {
        self.feather.branch_history = BranchHistory {
            head,
            ..BranchHistory::default()
        };
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let commits = repository.update(cx, |repository, cx| {
            repository.feather_question(
                |git, environment| async move { git.commits_of_head(&environment).await },
                cx,
            )
        });
        self.feather.branch_history.load = Some(cx.spawn(async move |this, cx| {
            let Some(commits) = commits.await.log_err() else {
                return;
            };
            this.update(cx, |this, cx| {
                this.feather.branch_history.commits = Some(Rc::new(commits));
                this.feather.current_branch = CurrentBranch::default();
                cx.notify();
            })
            .ok();
        }));
    }

    pub(crate) fn has_selection(&self) -> bool {
        self.selected_entry_idx.is_some()
    }

    /// Whether the commit is in the log as it is filtered now.
    pub(crate) fn lists(&self, commit: Oid) -> bool {
        self.feather.linear.hides(commit)
            || self
                .graph_data
                .commits
                .iter()
                .any(|listed| listed.data.sha == commit)
    }

    pub(crate) fn columns_to_choose(&self) -> Vec<ColumnChoice> {
        let labels: &[&'static str] = if self.is_path_history() {
            &["Description", "Date", "Author", "Commit"]
        } else {
            &["Refs", "Graph", "Description", "Date", "Author", "Commit"]
        };
        let hidden = self.column_visibility.as_slice();
        let shown_count = hidden.iter().filter(|is_hidden| !**is_hidden).count();
        labels
            .iter()
            .zip(hidden)
            .enumerate()
            .map(|(index, (&label, &is_hidden))| ColumnChoice {
                index,
                label,
                is_shown: !is_hidden,
                can_change: is_hidden || shown_count > 1,
            })
            .collect()
    }

    pub(crate) fn toggle_column(&mut self, index: usize, cx: &mut Context<Self>) {
        self.toggle_column_visibility(index, cx);
        cx.notify();
    }

    pub(crate) fn repository_id(&self) -> RepositoryId {
        self.repo_id
    }

    pub(crate) fn log_source(&self) -> &LogSource {
        &self.log_source
    }

    /// Shows another log in the same view. The old one stops loading.
    pub(crate) fn set_log_source(&mut self, log_source: LogSource, cx: &mut Context<Self>) {
        if self.log_source == log_source {
            return;
        }
        let old_log_source = std::mem::replace(&mut self.log_source, log_source);
        if let Some(repository) = self.get_repository(cx) {
            let log_order = self.log_order;
            repository.update(cx, |repository, _| {
                repository.release_filtered_log(&old_log_source, log_order);
            });
        }
        self.invalidate_state(cx);
    }

    /// The rows an action works on, the newest commit first.
    pub(super) fn rows_to_act_on(&self) -> Vec<usize> {
        if self.feather.rows.is_empty() {
            self.selected_entry_idx.into_iter().collect()
        } else {
            self.feather.rows.iter().copied().collect()
        }
    }

    pub(super) fn commits_of(&self, rows: &[usize]) -> Vec<Oid> {
        rows.iter()
            .filter_map(|row| Some(self.graph_data.commits.get(*row)?.data.sha))
            .collect()
    }

    pub(super) fn set_selected_rows(&mut self, rows: BTreeSet<usize>, cx: &mut Context<Self>) {
        const DELAY: Duration = Duration::from_millis(150);

        let range_end = self.feather.range_end;
        self.feather.clear_selection();
        self.feather.range_end = range_end;
        if rows.len() < 2 {
            if let Some(row) = rows.first() {
                self.select_entry(*row, ScrollStrategy::Nearest, cx);
            }
            cx.notify();
            return;
        }
        let commits = self.commits_of(&rows.iter().copied().collect::<Vec<_>>());
        self.feather.rows = Rc::new(rows);
        cx.notify();

        if commits.len() > MOST_COMMITS_WITH_FILES {
            self.feather.files = SelectionFiles::Failed(
                format!("Select at most {MOST_COMMITS_WITH_FILES} commits to see their files")
                    .into(),
            );
            return;
        }
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        let request = GitRequest::ChangedFiles {
            commits: commits.iter().map(Oid::to_string).collect(),
        };
        self.feather.load_files = Some(cx.spawn(async move |this, cx| {
            // The selection grows step by step while a key is held down.
            cx.background_executor().timer(DELAY).await;
            let response = repository
                .update(cx, |repository, cx| repository.ask_git(request, cx))
                .await;
            let files = response.and_then(|response| match response {
                GitResponse::ChangedFiles(files) => files
                    .into_iter()
                    .map(SelectionFile::new)
                    .collect::<Result<Vec<_>>>(),
                _ => anyhow::bail!("Git answered another question"),
            });
            this.update(cx, |this, cx| {
                this.feather.files = match files {
                    Ok(files) => SelectionFiles::Loaded(Rc::new(files)),
                    Err(error) => SelectionFiles::Failed(error.to_string().into()),
                };
                cx.notify();
            })
            .ok();
        }));
    }

    /// Whether the click changed a selection of several rows, so that it is no plain selection.
    pub(super) fn extend_selection_by_click(
        &mut self,
        row: usize,
        modifiers: Modifiers,
        cx: &mut Context<Self>,
    ) -> bool {
        let toggles = modifiers.secondary(cx);
        if self.feather.actions.is_none() || !(toggles || modifiers.shift) {
            return false;
        }
        let Some(first_row) = self.selected_entry_idx else {
            return false;
        };
        if modifiers.shift {
            self.select_range_to(row, cx);
            return true;
        }

        let mut rows = self.feather.rows.as_ref().clone();
        rows.insert(first_row);
        if !rows.remove(&row) {
            rows.insert(row);
        }
        self.feather.range_end = None;
        if !rows.contains(&first_row)
            && let Some(new_first_row) = rows.first().copied()
        {
            self.select_entry(new_first_row, ScrollStrategy::Nearest, cx);
        }
        if rows.is_empty() {
            // The last row stays selected, like in other lists.
            rows.insert(first_row);
        }
        self.set_selected_rows(rows, cx);
        true
    }

    fn select_range_to(&mut self, row: usize, cx: &mut Context<Self>) {
        let (Some(first_row), Some(last_row)) = (
            self.selected_entry_idx,
            self.graph_data.commits.len().checked_sub(1),
        ) else {
            return;
        };
        let row = row.min(last_row);
        self.feather.range_end = Some(row);
        self.table_interaction_state.update(cx, |state, _| {
            state
                .scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        });
        self.set_selected_rows((first_row.min(row)..=first_row.max(row)).collect(), cx);
    }

    fn extend_selection_by_key(&mut self, moves_down: bool, cx: &mut Context<Self>) {
        if self.feather.actions.is_none() {
            return;
        }
        let Some(end) = self.feather.range_end.or(self.selected_entry_idx) else {
            return;
        };
        let row = if moves_down {
            end.saturating_add(1)
        } else {
            end.saturating_sub(1)
        };
        self.select_range_to(row, cx);
    }

    pub(crate) fn act(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(
            &mut GitActions,
            Vec<Oid>,
            Entity<Repository>,
            &mut Window,
            &mut Context<GitActions>,
        ),
    ) {
        let commits = self.commits_of(&self.rows_to_act_on());
        let (Some(actions), Some(repository)) =
            (self.feather.actions.clone(), self.get_repository(cx))
        else {
            cx.propagate();
            return;
        };
        if commits.is_empty() {
            return;
        }
        actions.update(cx, |actions, cx| {
            run(actions, commits, repository, window, cx);
        });
    }

    pub(super) fn register_feather_actions(&self, element: Div, cx: &mut Context<Self>) -> Div {
        if self.feather.actions.is_none() {
            return element;
        }
        self.register_history_actions(element, cx)
            .on_action(cx.listener(|this, _: &CheckOutCommit, window, cx| {
                this.act(window, cx, |actions, commits, repository, window, cx| {
                    if let [commit] = commits.as_slice() {
                        check_out_commit(actions, *commit, repository, window, cx);
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &CreateBranchHere, window, cx| {
                this.act(window, cx, |actions, commits, repository, window, cx| {
                    if let [commit] = commits.as_slice() {
                        create_branch(actions, *commit, repository, window, cx);
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &CreateTagHere, window, cx| {
                if let [commit] = this.commits_of(&this.rows_to_act_on()).as_slice() {
                    this.create_tag(*commit, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CherryPickCommits, window, cx| {
                this.act(
                    window,
                    cx,
                    |actions, mut commits, repository, window, cx| {
                        commits.reverse();
                        actions.cherry_pick(commits, repository, window, cx);
                    },
                );
            }))
            .on_action(cx.listener(|this, _: &RevertCommits, window, cx| {
                this.act(window, cx, |actions, commits, repository, window, cx| {
                    actions.revert(commits, repository, window, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ResetSoft, window, cx| {
                this.reset_to_selected(GitResetMode::Soft, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ResetMixed, window, cx| {
                this.reset_to_selected(GitResetMode::Mixed, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ResetKeep, window, cx| {
                this.reset_to_selected(GitResetMode::Keep, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ResetHard, window, cx| {
                this.reset_to_selected(GitResetMode::Hard, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PushUpToHere, window, cx| {
                this.act(window, cx, |actions, commits, repository, window, cx| {
                    if let [commit] = commits.as_slice() {
                        actions.push_up_to(*commit, repository, window, cx);
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &CompareVersions, window, cx| {
                this.act(window, cx, |actions, commits, repository, window, cx| {
                    if let [newer, older] = commits.as_slice() {
                        actions.compare(*older, Some(*newer), repository, window, cx);
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &CompareWithLocal, window, cx| {
                this.act(window, cx, |actions, commits, repository, window, cx| {
                    if let [commit] = commits.as_slice() {
                        actions.compare(*commit, None, repository, window, cx);
                    }
                });
            }))
            .on_action(cx.listener(|this, _: &OpenCommitOnHost, _, cx| {
                if let [commit] = this.commits_of(&this.rows_to_act_on()).as_slice()
                    && let Some((_, url)) = this.commit_on_host(*commit, cx)
                {
                    cx.open_url(&url);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenContextMenu, window, cx| {
                this.open_context_menu_of_selection(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CollapseLinearBranches, _, cx| {
                this.set_linear_branches_collapsed(true, cx);
            }))
            .on_action(cx.listener(|this, _: &ExpandLinearBranches, _, cx| {
                this.set_linear_branches_collapsed(false, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionUp, _, cx| {
                this.extend_selection_by_key(false, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendSelectionDown, _, cx| {
                this.extend_selection_by_key(true, cx);
            }))
    }

    fn reset_to_selected(&self, mode: GitResetMode, window: &mut Window, cx: &mut Context<Self>) {
        self.act(window, cx, |actions, commits, repository, window, cx| {
            if let [commit] = commits.as_slice() {
                actions.reset(*commit, mode, repository, window, cx);
            }
        });
    }

    fn create_tag(&self, commit: Oid, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.get_repository(cx) else {
            return;
        };
        open_after_menu(
            self.workspace.clone(),
            move |workspace, window, cx| {
                create_tag_at_commit(commit, false, repository, workspace, window, cx);
            },
            window,
            cx,
        );
    }

    fn commit_on_host(&self, commit: Oid, cx: &App) -> Option<(String, String)> {
        let remote_url = self.get_repository(cx)?.read(cx).default_remote_url()?;
        let registry = GitHostingProviderRegistry::try_global(cx)?;
        let (provider, remote) = parse_git_remote_url(registry, &remote_url)?;
        let sha = commit.to_string();
        let url = provider.build_commit_permalink(
            &ParsedGitRemote {
                owner: remote.owner,
                repo: remote.repo,
            },
            BuildCommitPermalinkParams { sha: &sha },
        );
        Some((provider.name(), url.to_string()))
    }

    fn open_context_menu_of_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(row) = self
            .feather
            .range_end
            .filter(|row| self.feather.is_selected(*row))
            .or(self.selected_entry_idx)
        else {
            return;
        };
        let row_height = Self::row_height(window, cx);
        let scroll_offset = self.table_interaction_state.read(cx).scroll_offset();
        let position = self
            .graph_canvas_bounds
            .get()
            .or_else(|| self.ref_labels_bounds.get())
            .map(|bounds| {
                let below_row = row_height * (row + 1) as f32 + scroll_offset.y;
                point(
                    bounds.origin.x + px(24.),
                    bounds.origin.y + below_row.clamp(px(0.), bounds.size.height),
                )
            })
            .unwrap_or_else(|| {
                let size = window.viewport_size();
                point(size.width / 2., size.height / 2.)
            });
        self.deploy_entry_context_menu(position, row, None, window, cx);
    }

    /// `None` where the actions are not available, which leaves the menu of upstream.
    pub(super) fn build_feather_context_menu(
        &self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ContextMenu>> {
        let actions = self.feather.actions.clone()?;
        if !actions.read(cx).are_available(cx) {
            return None;
        }
        let repository = self.get_repository(cx)?;
        if self.feather.is_selected(row) {
            let commits = self.commits_of(&self.rows_to_act_on());
            return Some(self.build_menu_of_commits(commits, actions, repository, window, cx));
        }

        let graph_commit = self.graph_data.commits.get(row)?;
        let commit = graph_commit.data.sha;
        let label = SharedString::from(commit.display_short());
        let tags = graph_commit
            .data
            .tag_names()
            .into_iter()
            .map(|tag| SharedString::from(tag.to_string()))
            .collect::<Vec<_>>();
        let branches = self.branches_at(row, &repository, cx);
        let current_branch = current_branch_name(&repository, cx);
        let host = self.commit_on_host(commit, cx);
        let git_tasks = git_context_menu_tasks(
            git_task_context(&Some(repository.downgrade()), commit, None, cx),
            &self.workspace,
            cx,
        );
        let history_entries = HistoryEntries::new(vec![commit], &actions, &repository, cx);
        let graph = cx.entity();
        let graph_for_tasks = graph.clone();
        let focus_handle = self.focus_handle(cx);

        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu
                .context(focus_handle)
                .header(format!("Commit {label}"))
                .entry("View Changes", Some(super::OpenCommitView.boxed_clone()), {
                    let graph = graph.clone();
                    move |window, cx| {
                        graph.update(cx, |graph, cx| {
                            // The rows can be other ones since the menu was opened.
                            if let Some(row) = graph.row_of(commit) {
                                graph.open_commit_view(row, window, cx);
                            }
                        });
                    }
                })
                .entry(
                    "Copy Hash",
                    Some(super::CopyCommitSha.boxed_clone()),
                    move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(commit.to_string()));
                    },
                );
            for tag in tags {
                menu = menu.entry(format!("Copy Tag {tag}"), None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(tag.to_string()));
                });
            }
            if let Some((name, url)) = host {
                menu = menu.entry(
                    format!("Open on {name}"),
                    Some(OpenCommitOnHost.boxed_clone()),
                    move |_, cx| cx.open_url(&url),
                );
            }

            menu = menu.separator();
            for branch in branches {
                let reference = branch.ref_name.clone();
                menu = menu.entry(
                    format!("Check Out {}", branch.name()),
                    None,
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.check_out_branch(reference.clone(), repository, window, cx);
                        },
                    ),
                );
            }
            menu = menu
                .entry(
                    "Check Out Commit…",
                    Some(CheckOutCommit.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            check_out_commit(actions, commit, repository, window, cx);
                        },
                    ),
                )
                .entry(
                    "New Branch from Here…",
                    Some(CreateBranchHere.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            create_branch(actions, commit, repository, window, cx);
                        },
                    ),
                )
                .entry(
                    "New Tag…",
                    Some(CreateTagHere.boxed_clone()),
                    move |window, cx| {
                        graph.update(cx, |graph, cx| graph.create_tag(commit, window, cx));
                    },
                )
                .separator()
                .entry(
                    "Cherry-Pick",
                    Some(CherryPickCommits.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.cherry_pick(vec![commit], repository, window, cx);
                        },
                    ),
                )
                .entry(
                    "Revert",
                    Some(RevertCommits.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.revert(vec![commit], repository, window, cx);
                        },
                    ),
                )
                .submenu(format!("Reset {current_branch} to Here"), {
                    let actions = actions.clone();
                    let repository = repository.clone();
                    move |mut menu, _, _| {
                        for (label, action, mode) in [
                            (
                                "Soft: Keep Changes Staged",
                                ResetSoft.boxed_clone(),
                                GitResetMode::Soft,
                            ),
                            (
                                "Mixed: Keep Changes in the Files",
                                ResetMixed.boxed_clone(),
                                GitResetMode::Mixed,
                            ),
                            (
                                "Keep: Keep Only Uncommitted Changes",
                                ResetKeep.boxed_clone(),
                                GitResetMode::Keep,
                            ),
                            (
                                "Hard: Discard All Changes…",
                                ResetHard.boxed_clone(),
                                GitResetMode::Hard,
                            ),
                        ] {
                            menu = menu.entry(
                                label,
                                Some(action),
                                handler(
                                    &actions,
                                    &repository,
                                    move |actions, repository, window, cx| {
                                        actions.reset(commit, mode, repository, window, cx);
                                    },
                                ),
                            );
                        }
                        menu
                    }
                })
                .map(|menu| history_entries.add_undo(menu))
                .separator()
                .map(|menu| history_entries.add_edits(menu))
                .entry(
                    "Push up to Here…",
                    Some(PushUpToHere.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.push_up_to(commit, repository, window, cx);
                        },
                    ),
                )
                .separator()
                .entry(
                    "Compare with Local",
                    Some(CompareWithLocal.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.compare(commit, None, repository, window, cx);
                        },
                    ),
                );

            if !git_tasks.is_empty() {
                menu = menu.separator().header("Custom Commands");
            }
            for (source, task) in git_tasks {
                let graph = graph_for_tasks.clone();
                menu = menu.entry(task.display_label().to_string(), None, move |window, cx| {
                    graph.update(cx, |graph, cx| {
                        graph.schedule_git_task(source.clone(), task.clone(), window, cx);
                    });
                });
            }
            menu
        }))
    }

    fn build_menu_of_commits(
        &self,
        commits: Vec<Oid>,
        actions: Entity<GitActions>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let focus_handle = self.focus_handle(cx);
        let history_entries = HistoryEntries::new(commits.clone(), &actions, &repository, cx);
        ContextMenu::build(window, cx, move |menu, _, _| {
            let hashes = commits
                .iter()
                .map(Oid::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            let oldest_first = commits.iter().rev().copied().collect::<Vec<_>>();
            let menu = menu
                .context(focus_handle)
                .header(format!("{} Commits", commits.len()))
                .entry("Copy Hashes", None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(hashes.clone()));
                });
            let menu = match *commits.as_slice() {
                [newer, older] => menu.entry(
                    "Compare Versions",
                    Some(CompareVersions.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.compare(older, Some(newer), repository, window, cx);
                        },
                    ),
                ),
                _ => menu,
            };
            menu.separator()
                .entry(
                    "Cherry-Pick",
                    Some(CherryPickCommits.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.cherry_pick(oldest_first.clone(), repository, window, cx);
                        },
                    ),
                )
                .entry(
                    "Revert",
                    Some(RevertCommits.boxed_clone()),
                    handler(
                        &actions,
                        &repository,
                        move |actions, repository, window, cx| {
                            actions.revert(commits.clone(), repository, window, cx);
                        },
                    ),
                )
                .separator()
                .map(|menu| history_entries.add_edits(menu))
        })
    }

    /// The branches that point to the commit of `row` and are not checked out.
    fn branches_at(&self, row: usize, repository: &Entity<Repository>, cx: &App) -> Vec<Branch> {
        let Some(commit) = self.graph_data.commits.get(row) else {
            return Vec::new();
        };
        repository
            .read(cx)
            .branch_list
            .iter()
            .filter(|branch| {
                !branch.is_head
                    && commit
                        .data
                        .ref_names
                        .iter()
                        .any(|name| name.as_str() == branch.name())
            })
            .cloned()
            .collect()
    }

    /// Decides what the log shows in this width.
    pub(super) fn fit_into(&mut self, width: Pixels, window: &Window, cx: &mut App) {
        let details = self
            .selected_entry_idx
            .is_some()
            .then(|| self.commit_details_split_state.read(cx).right_ratio());
        let rem_size = window.rem_size();
        self.feather.layout = LogLayout::new(width, details, rem_size);
        // Without the column of the branches the graph is the first one, and the text beside it
        // needs the room that the graph does not.
        let is_fitted = self.feather.layout.has_refs_in_description
            && self.is_graph_column_visible()
            && self.is_column_visible(self.table_column_offset());
        self.feather.fitted_graph =
            is_fitted.then(|| (LogLayout::commits_width(width, details, rem_size), rem_size));
        self.fit_columns(
            LogLayout::commits_width(width, details, rem_size),
            window,
            cx,
        );
    }

    /// Gives the date the room of its text, the author a fixed one and the description the rest.
    fn fit_columns(&self, commits_width: Pixels, window: &Window, cx: &mut App) {
        let width = commits_width - self.fitted_graph_width().unwrap_or_default();
        if width <= px(0.) {
            return;
        }
        let initial = self
            .column_widths
            .read(cx)
            .initial_widths()
            .as_slice()
            .iter()
            .map(|length| match length {
                DefiniteLength::Fraction(fraction) => *fraction,
                DefiniteLength::Absolute(_) => 0.,
            })
            .collect::<Vec<_>>();
        let hidden = self.hidden_shared_columns();
        let date = self.date_column_width(window, cx);
        let author = window.rem_size() * AUTHOR_COLUMN_REMS;
        let shares = column_shares(
            &initial,
            hidden.as_slice(),
            self.table_column_offset(),
            date / width,
            author / width,
        );
        self.column_widths
            .update(cx, |columns, _| columns.fit(&shares));
    }

    /// The width of a wide date in the form that the log shows now.
    fn date_column_width(&self, window: &Window, cx: &App) -> Pixels {
        let text = self.short_date(SAMPLE_TIMESTAMP).unwrap_or_else(|| {
            let style = GitGraphSettings::get_global(cx).date_style;
            let sample = if style == GitDateStyle::Relative {
                // "11 months ago"
                OffsetDateTime::now_utc().unix_timestamp() - 330 * 24 * 60 * 60
            } else {
                SAMPLE_TIMESTAMP
            };
            format_timestamp(sample, style, cx)
        });
        let run = TextRun {
            len: text.len(),
            font: ThemeSettings::get_global(cx).ui_font.clone(),
            ..TextRun::default()
        };
        let font_size = TextSize::Default.rems(cx).to_pixels(window.rem_size());
        let text_width = window
            .text_system()
            .shape_line(text.into(), font_size, &[run], None)
            .width();
        text_width + window.rem_size() * CELL_PADDING_REMS
    }

    pub(super) fn fitted_graph_width(&self) -> Option<Pixels> {
        let (commits_width, rem_size) = self.feather.fitted_graph?;
        Some(graph_width_of_lanes(
            self.graph_data.max_lanes,
            commits_width,
            rem_size,
        ))
    }

    /// The columns that take no share of the width: those that are not shown, and a fitted graph,
    /// which has its own place.
    pub(super) fn hidden_shared_columns(&self) -> TableRow<bool> {
        let mut hidden = self.hidden_columns();
        if self.feather.fitted_graph.is_some()
            && let Some(is_hidden) = hidden.as_mut_slice().get_mut(GRAPH_COLUMN_INDEX)
        {
            *is_hidden = true;
        }
        hidden
    }

    /// Puts the heading of a fitted graph before the headings of the other columns.
    pub(super) fn with_fitted_graph_header(
        &self,
        fitted_graph_width: Option<Pixels>,
        header: AnyElement,
        cx: &App,
    ) -> AnyElement {
        let Some(width) = fitted_graph_width else {
            return header;
        };
        h_flex()
            .w_full()
            .child(
                div()
                    .flex_none()
                    .w(width)
                    .px_1()
                    // As high as a heading of the table, which has padding on two levels.
                    .py_1p5()
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(Label::new("Graph").color(Color::Muted).truncate()),
            )
            .child(div().flex_1().min_w_0().child(header))
            .into_any_element()
    }

    /// The columns that are not shown: those that the user hid, and those without room.
    pub(super) fn hidden_columns(&self) -> TableRow<bool> {
        let mut hidden = self.column_visibility.clone();
        let description = self.table_column_offset();
        // Without the description nothing else could take the room.
        if hidden.get(description).copied().unwrap_or(true) {
            return hidden;
        }
        let layout = self.feather.layout;
        for (column, is_left_out) in [
            (
                REFS_COLUMN_INDEX,
                layout.has_refs_in_description && !self.is_path_history(),
            ),
            (description + 2, layout.hides_author),
            (description + 3, layout.hides_commit),
        ] {
            if is_left_out && let Some(is_hidden) = hidden.as_mut_slice().get_mut(column) {
                *is_hidden = true;
            }
        }
        hidden
    }

    /// `None` when there is room for the date in the form that the settings ask for.
    pub(super) fn short_date(&self, timestamp: i64) -> Option<String> {
        if !self.feather.layout.has_short_date {
            return None;
        }
        let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
        let date = OffsetDateTime::from_unix_timestamp(timestamp).ok()?;
        Some(short_date(
            date.to_offset(offset),
            OffsetDateTime::now_utc().to_offset(offset),
        ))
    }

    /// The branches and tags of a commit, when they have no column of their own.
    pub(super) fn render_refs_in_description(
        &self,
        row: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let is_hidden_by_user = self
            .column_visibility
            .get(REFS_COLUMN_INDEX)
            .copied()
            .unwrap_or(false);
        if !self.feather.layout.has_refs_in_description
            || self.is_path_history()
            || is_hidden_by_user
        {
            return None;
        }
        let commit = self.graph_data.commits.get(row)?;
        let mut names = commit.data.ref_names.clone();
        let head_branch = self.get_repository(cx).and_then(|repository| {
            let repository = repository.read(cx);
            Some(SharedString::from(
                repository.branch.as_ref()?.name().to_string(),
            ))
        });
        Self::prioritize_head_ref(&mut names, &head_branch);
        self.feather.arrange_references(&mut names);
        let first = names.first()?.clone();
        let has_named_reference = self.feather.most_named_references(&names) > 0;
        let accent_color = cx
            .theme()
            .accents()
            .color_for_index(commit.color_idx as u32);
        let background = cx.theme().colors().editor_background;
        let is_head = Self::is_head_ref(&first, &head_branch);
        let others = names.split_off(usize::from(has_named_reference));
        Some(
            h_flex()
                .flex_none()
                .max_w(relative(0.5))
                .gap_1()
                .overflow_hidden()
                .when(has_named_reference, |this| {
                    this.child(div().min_w_0().child(self.render_ref_chip(
                        first,
                        accent_color,
                        is_head,
                        row,
                        background,
                        cx,
                    )))
                })
                .when(!others.is_empty(), |this| {
                    this.child(self.render_ref_count_chip(others, accent_color, row, cx))
                })
                .into_any_element(),
        )
    }

    /// The details under the commits. They scroll as a whole, because a tool window at the bottom
    /// is rarely tall enough for them.
    pub(super) fn render_details_below(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        div()
            .id("commit-details-below")
            .debug_selector(|| "commit-details-below".into())
            .flex_none()
            .w_full()
            .h(relative(0.55))
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .h_full()
                    .min_h(rems(26.))
                    .child(self.render_commit_detail_panel(window, cx)),
            )
    }

    /// The details of several selected commits. `None` when at most one is selected.
    pub(super) fn render_selection_panel(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.feather.rows.len() < 2 {
            return None;
        }
        let commit_count = self.feather.rows.len();
        let content = match &self.feather.files {
            SelectionFiles::Loading => v_flex()
                .px(Metrics::get(cx).header_inset.rems())
                .py_2()
                .child(
                    Label::new("Reading the changed files…")
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
            SelectionFiles::Failed(error) => v_flex()
                .px(Metrics::get(cx).header_inset.rems())
                .py_2()
                .child(
                    Label::new(error.clone())
                        .size(LabelSize::Small)
                        .color(Color::Error),
                )
                .into_any_element(),
            SelectionFiles::Loaded(files) => {
                let count = files.len();
                let files = files.clone();
                let repository = self.get_repository(cx)?.downgrade();
                let workspace = self.workspace.clone();
                let git_graph = cx.weak_entity();
                let list = uniform_list("selection-files", count, move |range, _, cx| {
                    range
                        .filter_map(|index| {
                            let file = files.get(index)?;
                            // The newest commit that changed the file is the one to look at first.
                            let newest = SharedString::from(file.commits.first()?.clone());
                            let details = match file.commits.len() {
                                1 => file.entry.dir_path.clone(),
                                commits => {
                                    format!("{} ({commits} commits)", file.entry.dir_path).into()
                                }
                            };
                            Some(file.entry.render(
                                index,
                                0,
                                Some(details),
                                newest,
                                repository.clone(),
                                workspace.clone(),
                                git_graph.clone(),
                                cx,
                            ))
                        })
                        .collect()
                })
                .size_full()
                .track_scroll(&self.feather.files_scroll_handle);
                v_flex()
                    .size_full()
                    .child(
                        div().px(Metrics::get(cx).header_inset.rems()).py_2().child(
                            Label::new(match count {
                                1 => "1 changed file".to_string(),
                                count => format!("{count} changed files"),
                            })
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                        ),
                    )
                    .child(div().flex_1().min_h_0().child(list).vertical_scrollbar_for(
                        &self.feather.files_scroll_handle,
                        window,
                        cx,
                    ))
                    .into_any_element()
            }
        };

        Some(
            v_flex()
                .min_w(px(300.))
                .h_full()
                .bg(cx.theme().colors().editor_background)
                .flex_basis(gpui::DefiniteLength::Fraction(
                    self.commit_details_split_state.read(cx).right_ratio(),
                ))
                .child(
                    h_flex()
                        .px(Metrics::get(cx).header_inset.rems())
                        .py_2()
                        .gap_2()
                        .justify_between()
                        .child(Label::new(format!("{commit_count} commits selected")))
                        .when(commit_count == 2, |this| {
                            this.child(
                                Button::new("compare-versions", "Compare Versions")
                                    .label_size(LabelSize::Small)
                                    .tab_index(0isize)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.act(
                                            window,
                                            cx,
                                            |actions, commits, repository, window, cx| {
                                                if let [newer, older] = commits.as_slice() {
                                                    actions.compare(
                                                        *older,
                                                        Some(*newer),
                                                        repository,
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            },
                                        );
                                    })),
                            )
                        }),
                )
                .child(div().flex_1().min_h_0().child(content))
                .into_any_element(),
        )
    }

    #[cfg(test)]
    pub(crate) fn selected_commits_for_test(&self) -> Vec<Oid> {
        self.commits_of(&self.rows_to_act_on())
    }

    #[cfg(test)]
    pub(crate) fn selection_files_for_test(&self) -> Option<Vec<(SharedString, usize)>> {
        match &self.feather.files {
            SelectionFiles::Loaded(files) => Some(
                files
                    .iter()
                    .map(|file| (file.entry.file_name.clone(), file.commits.len()))
                    .collect(),
            ),
            _ => None,
        }
    }
}

fn check_out_commit(
    actions: &mut GitActions,
    commit: Oid,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut Context<GitActions>,
) {
    actions.check_out_commit(
        commit.to_string(),
        commit.display_short().into(),
        repository,
        window,
        cx,
    );
}

fn create_branch(
    actions: &mut GitActions,
    commit: Oid,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut Context<GitActions>,
) {
    actions.create_branch(
        commit.to_string(),
        &commit.display_short(),
        repository,
        window,
        cx,
    );
}

/// The handler of a menu entry that runs one of the actions.
pub(crate) fn handler<Run>(
    actions: &Entity<GitActions>,
    repository: &Entity<Repository>,
    run: Run,
) -> impl Fn(&mut Window, &mut App) + 'static + use<Run>
where
    Run: Fn(&mut GitActions, Entity<Repository>, &mut Window, &mut Context<GitActions>) + 'static,
{
    let actions = actions.clone();
    let repository = repository.clone();
    move |window, cx| {
        actions.update(cx, |actions, cx| {
            run(actions, repository.clone(), window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Month;

    #[test]
    fn test_date_and_author_get_their_room_and_the_description_the_rest() {
        // Refs, graph, description, date, author and commit, of which the commit is not shown.
        let initial = [0.2, 0.1, 0.3, 0.2, 0.1, 0.1];
        let hidden = [false, false, false, false, false, true];
        // The shares of the shown width, as the table makes them.
        let shown = |date, author| {
            let shares = column_shares(&initial, &hidden, 2, date, author);
            let total: f32 = shares[..5].iter().sum();
            assert!(
                (shares.iter().sum::<f32>() - 1.).abs() < 0.001,
                "{shares:?}"
            );
            shares
                .iter()
                .take(5)
                .map(|share| (share / total * 1000.).round() / 1000.)
                .collect::<Vec<_>>()
        };

        assert_eq!(shown(0.15, 0.1), [0.222, 0.111, 0.417, 0.15, 0.1]);
        // Where there is no room for both, the description keeps its least share.
        assert_eq!(shown(0.6, 0.6), [0.222, 0.111, 0.2, 0.233, 0.233]);
    }

    #[test]
    fn test_a_narrow_log_leaves_out_one_column_after_the_other() {
        let rem_size = px(16.);
        let layout = |width: f32| LogLayout::new(px(width), None, rem_size);
        assert_eq!(layout(1200.), LogLayout::default());

        let without_commit = LogLayout {
            hides_commit: true,
            ..LogLayout::default()
        };
        assert_eq!(layout(700.), without_commit);
        let without_refs = LogLayout {
            has_refs_in_description: true,
            ..without_commit
        };
        assert_eq!(layout(600.), without_refs);
        let without_author = LogLayout {
            hides_author: true,
            ..without_refs
        };
        assert_eq!(layout(500.), without_author);
        assert_eq!(
            layout(350.),
            LogLayout {
                has_short_date: true,
                ..without_author
            }
        );
    }

    #[test]
    fn test_details_take_no_width_from_a_narrow_log() {
        let rem_size = px(16.);
        let narrow = LogLayout::new(px(600.), Some(0.5), rem_size);
        assert!(narrow.has_details_below);
        assert!(!narrow.hides_author);

        let wide = LogLayout::new(px(1000.), Some(0.), rem_size);
        assert!(!wide.has_details_below);
        // The commits have 700 pixels beside the details.
        assert!(wide.hides_commit);
        assert!(!wide.has_refs_in_description);
        assert_eq!(
            LogLayout::new(px(1200.), Some(0.), rem_size),
            LogLayout::default()
        );
    }

    #[test]
    fn test_a_fitted_graph_has_the_room_of_its_lanes() {
        let rem_size = px(16.);
        let width = |lanes, commits| graph_width_of_lanes(lanes, px(commits), rem_size);
        // One lane is narrower than the heading.
        assert_eq!(width(1, 400.), px(56.));
        assert_eq!(width(2, 400.), px(60.));
        // Many lanes leave the text its room.
        assert_eq!(width(12, 400.), px(100.));
    }

    #[test]
    fn test_short_dates() {
        let date = |year, month, day| {
            time::Date::from_calendar_date(year, month, day)
                .expect("the date exists")
                .midnight()
                .assume_utc()
        };
        let now = date(2026, Month::December, 23);
        assert_eq!(short_date(date(2026, Month::January, 4), now), "4 Jan");
        assert_eq!(short_date(date(2025, Month::May, 31), now), "May 2025");
    }
}
