//! The logs of the repositories that one view shows. Each has rows and lanes of its own, so that a
//! change of one repository leaves the others alone, and the view lists all rows by their dates.
//!
//! The same hash can be in several repositories, for example in two copies of one. So nothing here
//! names a commit without its repository.

use super::{
    AllCommitCount, CommitEntry, CommitLine, CommitLineSegment, GitGraph, GraphData, ItemEvent,
    feather_linear::LinearRows,
    feather_selection::{BranchHistory, CurrentBranch},
};
use crate::{
    feather_git_actions::GitActions,
    feather_git_window::LogViewOptions,
    feather_log_repositories::{LogRepository, repository_color},
};
use collections::HashMap;
use git::{
    Oid,
    repository::{InitialGraphCommitData, LogSource},
};
use gpui::{
    AnyElement, App, Context, Entity, Pixels, ScrollStrategy, SharedString, WeakEntity, Window,
    point,
};
use project::git_store::{GitStore, GraphDataResponse, Repository, RepositoryId};
use smallvec::SmallVec;
use std::{collections::BTreeSet, ops::Range, sync::Arc, time::Duration};
use ui::{Metrics, Tooltip, prelude::*};
use workspace::Workspace;

/// A commit of the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LogCommit {
    pub repository: RepositoryId,
    pub sha: Oid,
}

/// What the log shows of a repository.
pub(crate) struct ShownLog {
    pub repository: LogRepository,
    pub source: LogSource,
}

/// The room for the stripe that tells the repositories apart.
const STRIPE_WIDTH: Pixels = px(10.);

/// A view of several repositories makes rows of at most so many commits before it lets go of the main
/// thread. A project can have more commits than one repository.
const MOST_COMMITS_AT_ONCE: usize = 10_000;

/// A row of the view.
#[derive(Clone, Copy)]
pub(super) struct LogRow<'a> {
    pub repository: RepositoryId,
    pub data: &'a Arc<InitialGraphCommitData>,
    pub color_idx: usize,
}

impl LogRow<'_> {
    pub(super) fn commit(&self) -> LogCommit {
        LogCommit {
            repository: self.repository,
            sha: self.data.sha,
        }
    }
}

/// How many rows of a repository share an entry in the index of its lines.
const ROWS_IN_BLOCK: usize = 256;

/// What crosses some rows of a repository, so that drawing does not have to look at all lines of a
/// long log.
#[derive(Default)]
struct RowBlock {
    lines: Vec<usize>,
    lane_count: usize,
}

pub(super) struct RepositoryLog {
    pub repository: RepositoryId,
    pub source: LogSource,
    pub graph_data: GraphData,
    /// The number of the repository in the project, which chooses its colors.
    pub number: usize,
    /// The rows are from before a change of the repository. They stay until the new ones reach as far
    /// down, because the rows of the other repositories and the place in the list stay too.
    is_outdated: bool,
    pub linear: LinearRows,
    pub current_branch: CurrentBranch,
    pub branch_history: BranchHistory,
    /// Where its rows are in the view.
    rows: Vec<usize>,
    blocks: Vec<RowBlock>,
    indexed_commit_count: usize,
    indexed_line_count: usize,
}

impl RepositoryLog {
    pub(super) fn new(
        repository: RepositoryId,
        source: LogSource,
        number: usize,
        accent_colors_count: usize,
    ) -> Self {
        Self {
            repository,
            source,
            graph_data: GraphData::new(accent_colors_count),
            number,
            is_outdated: false,
            linear: LinearRows::default(),
            current_branch: CurrentBranch::default(),
            branch_history: BranchHistory::default(),
            rows: Vec::new(),
            blocks: Vec::new(),
            indexed_commit_count: 0,
            indexed_line_count: 0,
        }
    }

    pub(super) fn row_count(&self) -> usize {
        self.graph_data.commits.len()
    }

    /// How many commits of Git the rows are made of.
    pub(super) fn commit_count(&self) -> usize {
        self.linear.commit_count().max(self.row_count())
    }

    /// Whether new rows, made of so many commits, can take the place of the ones that are there.
    pub(super) fn can_be_replaced(&self, new_commit_count: usize) -> bool {
        self.is_outdated && new_commit_count >= self.commit_count()
    }

    pub(super) fn row_of(&self, sha: Oid) -> Option<usize> {
        self.graph_data
            .commits
            .iter()
            .position(|commit| commit.data.sha == sha)
    }

    fn index_new_lines(&mut self) {
        let commits = &self.graph_data.commits;
        self.blocks
            .resize_with(commits.len().div_ceil(ROWS_IN_BLOCK), RowBlock::default);
        for (row, commit) in commits.iter().enumerate().skip(self.indexed_commit_count) {
            if let Some(block) = self.blocks.get_mut(row / ROWS_IN_BLOCK) {
                block.lane_count = block.lane_count.max(commit.lane + 1);
            }
        }
        for (index, line) in self
            .graph_data
            .lines
            .iter()
            .enumerate()
            .skip(self.indexed_line_count)
        {
            let lane_count = line
                .segments
                .iter()
                .filter_map(|segment| match segment {
                    CommitLineSegment::Straight { .. } => None,
                    CommitLineSegment::Curve { to_column, .. } => Some(*to_column),
                })
                .fold(line.child_column, usize::max)
                .saturating_add(1);
            let first = line.full_interval.start / ROWS_IN_BLOCK;
            let last = line.full_interval.end / ROWS_IN_BLOCK;
            for block in self.blocks.iter_mut().take(last + 1).skip(first) {
                block.lines.push(index);
                block.lane_count = block.lane_count.max(lane_count);
            }
        }
        self.indexed_commit_count = commits.len();
        self.indexed_line_count = self.graph_data.lines.len();
    }

    /// The blocks with all rows and lines that can be seen in these rows of the view.
    fn blocks_near(&self, viewport: &Range<usize>) -> &[RowBlock] {
        let first = self
            .rows
            .partition_point(|row| *row < viewport.start)
            .saturating_sub(1)
            / ROWS_IN_BLOCK;
        let last = self.rows.partition_point(|row| *row <= viewport.end) / ROWS_IN_BLOCK;
        let end = (last + 1).min(self.blocks.len());
        self.blocks.get(first.min(end)..end).unwrap_or_default()
    }

    /// Counted for whole blocks, so that the lanes do not move with every row that is scrolled.
    fn lane_count_near(&self, viewport: &Range<usize>) -> usize {
        self.blocks_near(viewport)
            .iter()
            .map(|block| block.lane_count)
            .max()
            .unwrap_or(0)
    }

    /// A line with the rows of the view and the lanes of this repository.
    fn line_in_view(&self, line: &CommitLine, first_lane: usize) -> Option<CommitLine> {
        let mut line = line.clone();
        let row_in_view = |row: usize| self.rows.get(row).copied();
        line.full_interval =
            row_in_view(line.full_interval.start)?..row_in_view(line.full_interval.end)?;
        line.child_column += first_lane;
        for segment in &mut line.segments {
            match segment {
                CommitLineSegment::Straight { to_row } => *to_row = row_in_view(*to_row)?,
                CommitLineSegment::Curve {
                    to_column, on_row, ..
                } => {
                    *on_row = row_in_view(*on_row)?;
                    *to_column += first_lane;
                }
            }
        }
        Some(line)
    }
}

/// A commit and its row in its repository. The row says quickly where the commit is, unless the
/// repository has other rows now.
struct Place {
    commit: LogCommit,
    row: usize,
}

/// What has to stay on its commits when rows are added above or between them.
struct Places {
    selected: Option<Place>,
    rows: Vec<Place>,
    range_end: Option<Place>,
    menu: Option<Place>,
    /// The commit at the top of the list and some below it, each with its distance to the top. Empty
    /// when the list is not scrolled, so that new commits are seen.
    top: Vec<(LogCommit, Pixels)>,
}

#[derive(Clone, Copy)]
struct RowPlace {
    log: usize,
    row: usize,
}

/// What the graph paints in some rows of the view.
pub(super) struct VisibleGraph {
    pub rows: Vec<CommitEntry>,
    pub lines: Vec<CommitLine>,
}

pub(super) struct Logs {
    logs: Vec<RepositoryLog>,
    rows: Vec<RowPlace>,
    accent_colors_count: usize,
}

impl Logs {
    pub(super) fn new(logs: Vec<RepositoryLog>, accent_colors_count: usize) -> Self {
        let mut this = Self {
            logs,
            rows: Vec::new(),
            accent_colors_count: accent_colors_count.max(1),
        };
        this.order_rows_from(0);
        this
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &RepositoryLog> {
        self.logs.iter()
    }

    pub(super) fn has_several(&self) -> bool {
        self.logs.len() > 1
    }

    pub(super) fn repositories(&self) -> Vec<RepositoryId> {
        self.logs.iter().map(|log| log.repository).collect()
    }

    pub(super) fn get(&self, repository: RepositoryId) -> Option<&RepositoryLog> {
        self.logs.iter().find(|log| log.repository == repository)
    }

    pub(super) fn get_mut(&mut self, repository: RepositoryId) -> Option<&mut RepositoryLog> {
        self.logs
            .iter_mut()
            .find(|log| log.repository == repository)
    }

    pub(super) fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub(super) fn row(&self, row: usize) -> Option<LogRow<'_>> {
        let place = self.rows.get(row)?;
        let log = self.logs.get(place.log)?;
        let commit = log.graph_data.commits.get(place.row)?;
        Some(LogRow {
            repository: log.repository,
            data: &commit.data,
            color_idx: self.color_of(log, commit.color_idx),
        })
    }

    pub(super) fn commit_at(&self, row: usize) -> Option<LogCommit> {
        Some(self.row(row)?.commit())
    }

    pub(super) fn row_of(&self, commit: LogCommit) -> Option<usize> {
        let log = self.get(commit.repository)?;
        log.rows.get(log.row_of(commit.sha)?).copied()
    }

    /// The row in the view of a row of a repository.
    pub(super) fn row_in_view(&self, repository: RepositoryId, row: usize) -> Option<usize> {
        self.get(repository)?.rows.get(row).copied()
    }

    pub(super) fn is_in_current_branch(&self, row: usize) -> bool {
        self.rows.get(row).is_some_and(|place| {
            self.logs
                .get(place.log)
                .is_some_and(|log| log.current_branch.rows.contains(&place.row))
        })
    }

    fn place_of(&self, row: usize) -> Option<Place> {
        Some(Place {
            commit: self.commit_at(row)?,
            row: self.rows.get(row)?.row,
        })
    }

    /// Where the commit of a place is now.
    fn find_place(&self, place: &Place) -> Option<usize> {
        let row = self.row_in_view(place.commit.repository, place.row)?;
        (self.commit_at(row)? == place.commit).then_some(row)
    }

    /// The first color of each repository is another one, which the stripe at the left has too.
    fn color_of(&self, log: &RepositoryLog, color_idx: usize) -> usize {
        (color_idx + log.number) % self.accent_colors_count
    }

    pub(super) fn add_commits(
        &mut self,
        repository: RepositoryId,
        commits: &[Arc<InitialGraphCommitData>],
    ) {
        let Some(log) = self.get_mut(repository) else {
            return;
        };
        log.graph_data.add_commits(commits);
        log.index_new_lines();
        // Up to its last row the repository took part in the order already.
        let first_row = log.rows.last().map_or(0, |row| row + 1);
        self.order_rows_from(first_row);
    }

    /// Takes the rows of a repository out, to load them again.
    pub(super) fn clear(&mut self, repository: RepositoryId) {
        let Some(log) = self.get_mut(repository) else {
            return;
        };
        log.is_outdated = false;
        log.graph_data.clear();
        log.linear.forget_rows();
        log.current_branch = CurrentBranch::default();
        log.rows.clear();
        log.blocks.clear();
        log.indexed_commit_count = 0;
        log.indexed_line_count = 0;
        self.order_rows_from(0);
    }

    /// The commit of all repositories with the latest date comes next, like in `git log
    /// --date-order`. The order inside each repository is the one of Git, so a commit never comes
    /// below its parents, whatever its date is.
    fn order_rows_from(&mut self, first_row: usize) {
        self.rows.truncate(first_row);
        let mut next_dates = SmallVec::<[Option<i64>; 8]>::new();
        for log in &mut self.logs {
            let kept = log.rows.partition_point(|row| *row < first_row);
            log.rows.truncate(kept);
            next_dates.push(next_date(log));
        }
        self.rows.reserve(
            self.logs
                .iter()
                .map(|log| log.row_count() - log.rows.len())
                .sum(),
        );
        loop {
            let mut newest: Option<(usize, i64)> = None;
            for (index, date) in next_dates.iter().enumerate() {
                if let Some(date) = date
                    && newest.is_none_or(|(_, newest)| *date > newest)
                {
                    newest = Some((index, *date));
                }
            }
            let Some((index, _)) = newest else {
                break;
            };
            let (Some(log), Some(date)) = (self.logs.get_mut(index), next_dates.get_mut(index))
            else {
                break;
            };
            self.rows.push(RowPlace {
                log: index,
                row: log.rows.len(),
            });
            log.rows.push(self.rows.len() - 1);
            *date = next_date(log);
        }
    }

    /// The room for the lanes of all repositories beside each other.
    pub(super) fn lane_count(&self) -> usize {
        self.logs.iter().map(|log| log.graph_data.max_lanes).sum()
    }

    pub(super) fn visible_graph(
        &self,
        viewport: Range<usize>,
        draws_line: impl Fn(&Range<usize>, &Range<usize>) -> bool,
    ) -> VisibleGraph {
        let mut first_lanes = SmallVec::<[usize; 8]>::new();
        let mut lines = Vec::new();
        let mut first_lane = 0;
        for log in &self.logs {
            first_lanes.push(first_lane);
            let blocks = log.blocks_near(&viewport);
            let mut candidates = blocks
                .iter()
                .flat_map(|block| block.lines.iter().copied())
                .collect::<Vec<_>>();
            candidates.sort_unstable();
            candidates.dedup();
            for line in candidates
                .into_iter()
                .filter_map(|index| log.graph_data.lines.get(index))
            {
                let Some(mut line) = log.line_in_view(line, first_lane) else {
                    continue;
                };
                if line.full_interval.start <= viewport.end
                    && line.full_interval.end >= viewport.start
                    && draws_line(&line.full_interval, &viewport)
                {
                    line.color_idx = self.color_of(log, line.color_idx);
                    lines.push(line);
                }
            }
            first_lane += log.lane_count_near(&viewport);
        }

        let rows = self
            .rows
            .get(viewport)
            .unwrap_or_default()
            .iter()
            .filter_map(|place| {
                let log = self.logs.get(place.log)?;
                let commit = log.graph_data.commits.get(place.row)?;
                Some(CommitEntry {
                    data: commit.data.clone(),
                    lane: commit.lane + first_lanes.get(place.log)?,
                    color_idx: self.color_of(log, commit.color_idx),
                })
            })
            .collect();
        VisibleGraph { rows, lines }
    }
}

fn next_date(log: &RepositoryLog) -> Option<i64> {
    Some(log.graph_data.commits.get(log.rows.len())?.data.commit_time)
}

impl GitGraph {
    /// The log of the tool window, which can show several repositories.
    pub(crate) fn for_tool_window(
        log_source: LogSource,
        shown: Vec<ShownLog>,
        is_one_of_several: bool,
        actions: Entity<GitActions>,
        view: LogViewOptions,
        git_store: Entity<GitStore>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let accent_colors_count = super::accent_colors_count(cx.theme().accents());
        let logs = Logs::new(Vec::new(), accent_colors_count);
        let mut this = Self::with_logs(logs, log_source.clone(), git_store, workspace, window, cx);
        this.set_git_actions(actions, true, cx);
        this.set_view_options(view, cx);
        this.set_logs(log_source, shown, is_one_of_several, cx);
        this
    }

    /// The repository of a view that shows only one, such as the history of a file.
    pub(super) fn only_repository(&self, cx: &App) -> Option<Entity<Repository>> {
        match self.logs.repositories().as_slice() {
            [repository] => self.repository(*repository, cx),
            _ => None,
        }
    }

    pub(super) fn head_branch_names(&self, cx: &App) -> HashMap<RepositoryId, SharedString> {
        self.logs
            .repositories()
            .into_iter()
            .filter_map(|id| {
                let repository = self.repository(id, cx)?;
                let branch = repository.read(cx).branch.as_ref()?;
                Some((id, SharedString::from(branch.name().to_string())))
            })
            .collect()
    }

    /// Reads the log of a repository unless that has begun. Answers whether more is to come.
    pub(super) fn start_loading(&mut self, id: RepositoryId, cx: &mut Context<Self>) -> bool {
        let Some(log) = self.logs.get(id) else {
            return false;
        };
        match log.graph_data.max_commit_count {
            AllCommitCount::FullyLoaded => false,
            AllCommitCount::NotLoaded => self.take_commits(id, false, cx),
            AllCommitCount::Loading => {
                let (log_source, log_order) = (log.source.clone(), self.log_order);
                self.repository(id, cx).is_some_and(|repository| {
                    repository.update(cx, |repository, cx| {
                        repository
                            .graph_data(log_source, log_order, 0..0, cx)
                            .is_loading
                    })
                })
            }
        }
    }

    /// Makes rows of the commits that Git has listed since the last time. Answers whether more is to
    /// come, which `is_complete` rules out.
    pub(super) fn take_commits(
        &mut self,
        id: RepositoryId,
        is_complete: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let (Some(repository), Some(log)) = (self.repository(id, cx), self.logs.get(id)) else {
            return false;
        };
        let (log_source, log_order) = (log.source.clone(), self.log_order);
        // The rows of a collapsed log need all commits at once.
        let limit = if self.logs.has_several() && !self.feather.is_collapsed {
            MOST_COMMITS_AT_ONCE
        } else {
            usize::MAX
        };
        let (is_loading, has_more) = self.keep_places(cx, |this, cx| {
            repository.update(cx, |repository, cx| {
                let GraphDataResponse {
                    commits,
                    is_loading,
                    error: _,
                } = repository.graph_data(log_source, log_order, 0..usize::MAX, cx);
                let is_loading = is_loading && !is_complete;
                let mut limit = limit;
                if let Some(log) = this.logs.get_mut(id)
                    && log.is_outdated
                {
                    if is_loading && !log.can_be_replaced(commits.len()) {
                        log.graph_data.max_commit_count = AllCommitCount::Loading;
                        return (true, false);
                    }
                    this.logs.clear(id);
                    limit = usize::MAX;
                }
                let taken = this.logs.get(id).map_or(0, RepositoryLog::row_count);
                let new_commits = commits.get(taken..).unwrap_or_default();
                let piece = new_commits.get(..limit).unwrap_or(new_commits);
                this.add_loaded_commits(id, piece);
                (is_loading, piece.len() < new_commits.len())
            })
        });
        let is_loading = is_loading || has_more;
        if has_more {
            self.take_more_soon(cx);
        }
        if !is_loading && let Some(log) = self.logs.get_mut(id) {
            log.graph_data.max_commit_count = AllCommitCount::FullyLoaded;
        }

        if let Some(commit) = self.pending_select.filter(|commit| commit.repository == id) {
            match self.row_of(commit) {
                Some(row) => self.select_entry(row, ScrollStrategy::Nearest, cx),
                None if is_loading => {}
                None if self.is_hidden(commit) => {
                    self.select_in_collapsed_rows(commit, cx);
                }
                None => self.pending_selection_not_found(),
            }
        }
        is_loading
    }

    /// Takes the next pieces of the logs that are read already, after other work had its turn.
    fn take_more_soon(&mut self, cx: &mut Context<Self>) {
        const PAUSE: Duration = Duration::from_millis(1);

        self.feather.take_more = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            this.update(cx, |this, cx| {
                for id in this.logs.repositories() {
                    let is_loading = this.logs.get(id).is_some_and(|log| {
                        matches!(log.graph_data.max_commit_count, AllCommitCount::Loading)
                    });
                    if is_loading && !this.feather.is_collapsed {
                        this.take_commits(id, false, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Reads the log of one repository again after it has changed. The rows of the others stay.
    pub(super) fn reload_log(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        if !self.logs.has_several() {
            self.invalidate_state(cx);
            return;
        }
        let Some(log) = self.logs.get_mut(id) else {
            return;
        };
        log.is_outdated = true;
        log.graph_data.max_commit_count = AllCommitCount::NotLoaded;
        log.branch_history = BranchHistory::default();
        self.search_state.matches.clear();
        self.search_state.selected_index = None;
        self.search_state.state.next_state();
        cx.emit(ItemEvent::Edit);
        cx.notify();
    }

    /// Whether the rows of the repository are from before its last change.
    pub(super) fn is_outdated(&self, id: RepositoryId) -> bool {
        self.logs.get(id).is_some_and(|log| log.is_outdated)
    }

    /// Shows the logs of these repositories. Those that were there already keep their rows, and the
    /// selection stays on its commits. `log_source` is the filter without regard to a repository.
    pub(crate) fn set_logs(
        &mut self,
        log_source: LogSource,
        shown: Vec<ShownLog>,
        is_one_of_several: bool,
        cx: &mut Context<Self>,
    ) {
        let places = self.places(cx);
        let accent_colors_count = self.logs.accent_colors_count;
        let mut old = std::mem::take(&mut self.logs.logs);
        let mut names = HashMap::default();
        let logs = shown
            .into_iter()
            .map(|ShownLog { repository, source }| {
                names.insert(repository.id, repository.name.clone());
                let kept = old
                    .iter()
                    .position(|log| log.repository == repository.id && log.source == source);
                match kept {
                    Some(index) => RepositoryLog {
                        number: repository.number,
                        ..old.swap_remove(index)
                    },
                    None => RepositoryLog::new(
                        repository.id,
                        source,
                        repository.number,
                        accent_colors_count,
                    ),
                }
            })
            .collect();
        for log in old {
            self.release_log(&log, cx);
        }
        self.logs = Logs::new(logs, accent_colors_count);
        self.log_source = log_source;
        self.feather.shows_repositories = is_one_of_several;
        self.feather.repository_names = names;
        self.search_state.matches.clear();
        self.search_state.selected_index = None;
        self.search_state.state.next_state();

        let is_shown = |commit: &LogCommit| self.logs.get(commit.repository).is_some();
        let has_menu_of_hidden = places
            .menu
            .as_ref()
            .is_some_and(|place| self.logs.find_place(place).is_none());
        if self.pending_select.is_some_and(|commit| !is_shown(&commit)) {
            self.pending_select = None;
        }
        if self
            .selected_commit
            .is_some_and(|commit| !is_shown(&commit))
        {
            let pending = self.pending_select;
            self.clear_selection();
            self.pending_select = pending;
        }
        if has_menu_of_hidden {
            // What it offers is about a commit that is not in the list any more.
            self.context_menu = None;
        }
        self.restore_places(places, cx);
        self.prepare_repositories(cx);
        cx.emit(ItemEvent::Edit);
        cx.notify();
    }

    /// Runs something that adds or removes rows, and keeps everything that is about a commit there.
    pub(super) fn keep_places<Answer>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Self, &mut Context<Self>) -> Answer,
    ) -> Answer {
        if !self.logs.has_several() {
            // New rows are below all others.
            return change(self, cx);
        }
        let places = self.places(cx);
        let answer = change(self, cx);
        self.restore_places(places, cx);
        answer
    }

    fn places(&self, cx: &App) -> Places {
        Places {
            selected: self
                .selected_entry_idx
                .and_then(|row| self.logs.place_of(row)),
            rows: self
                .feather
                .selected_rows()
                .iter()
                .filter_map(|row| self.logs.place_of(*row))
                .collect(),
            range_end: self
                .feather
                .range_end
                .and_then(|row| self.logs.place_of(row)),
            menu: self
                .context_menu
                .as_ref()
                .and_then(|menu| self.logs.place_of(menu.target_entry_index?)),
            top: self.top_commits(cx),
        }
    }

    fn restore_places(&mut self, places: Places, cx: &mut Context<Self>) {
        let mut searched = None;
        let mut find = |place: &Place| {
            self.logs.find_place(place).or_else(|| {
                // The repository has other rows, so the commit has to be looked for.
                let rows: &HashMap<LogCommit, usize> = searched.get_or_insert_with(|| {
                    (0..self.logs.row_count())
                        .filter_map(|row| Some((self.logs.commit_at(row)?, row)))
                        .collect()
                });
                rows.get(&place.commit).copied()
            })
        };
        let selected = places.selected.as_ref().map(&mut find);
        let rows: Option<BTreeSet<usize>> = places.rows.iter().map(&mut find).collect();
        let range_end = places.range_end.as_ref().and_then(&mut find);
        let menu = places.menu.as_ref().and_then(&mut find);

        self.hovered_entry_idx = None;
        if let Some(selected) = selected {
            self.selected_entry_idx = selected;
            if selected.is_none() && self.pending_select.is_none() {
                // It comes with the rest of the log, or it is gone.
                self.pending_select = self.selected_commit;
            }
        }
        match rows {
            Some(rows) => self.feather.move_selection(rows, range_end),
            // An action must not run for a part of what was selected.
            None => {
                self.feather.clear_selection();
            }
        }
        if let Some(open_menu) = &mut self.context_menu {
            open_menu.target_entry_index = menu;
        }
        self.restore_top(places.top, cx);
    }

    /// The commits at the top of the list, at least one of each repository if it has one nearby.
    pub(super) fn top_commits(&self, cx: &App) -> Vec<(LogCommit, Pixels)> {
        const MOST_ROWS: usize = 50;

        let row_height = self.feather.row_height;
        let offset = -self.table_interaction_state.read(cx).scroll_offset().y;
        if offset <= px(0.) || row_height <= px(0.) {
            return Vec::new();
        }
        let first_row = (offset / row_height).floor() as usize;
        let mut top: Vec<(LogCommit, Pixels)> = Vec::new();
        for row in first_row..first_row + MOST_ROWS {
            let Some(commit) = self.logs.commit_at(row) else {
                break;
            };
            if !top
                .iter()
                .any(|(known, _)| known.repository == commit.repository)
            {
                top.push((commit, row_height * row as f32 - offset));
            }
        }
        top
    }

    pub(crate) fn show_from_the_top(&self, cx: &App) {
        let state = self.table_interaction_state.read(cx);
        state.set_scroll_offset(point(state.scroll_offset().x, px(0.)));
    }

    pub(super) fn restore_top(&self, top: Vec<(LogCommit, Pixels)>, cx: &App) {
        let row_height = self.feather.row_height;
        let found = top.into_iter().find_map(|(commit, distance)| {
            let row = self.row_of(commit).or_else(|| {
                // It is hidden now, and another one stands for it.
                self.row_of(self.first_of_hidden(commit)?)
            })?;
            Some((row, distance))
        });
        if let Some((row, distance)) = found {
            let state = self.table_interaction_state.read(cx);
            let offset = (row_height * row as f32 - distance).max(px(0.));
            state.set_scroll_offset(point(state.scroll_offset().x, -offset));
        }
    }

    pub(super) fn repository_name(&self, id: RepositoryId) -> Option<SharedString> {
        if !self.feather.shows_repositories {
            return None;
        }
        self.feather.repository_names.get(&id).cloned()
    }

    /// Why the log of a repository could not be read. The others are listed all the same.
    pub(super) fn render_log_errors(&self, cx: &App) -> Vec<AnyElement> {
        self.logs
            .iter()
            .filter_map(|log| {
                let name = self.repository_name(log.repository)?;
                let repository = self.repository(log.repository, cx)?;
                let error = repository
                    .read(cx)
                    .get_graph_data(log.source.clone(), self.log_order)?
                    .error
                    .clone()?;
                Some(
                    h_flex()
                        .px(Metrics::get(cx).header_inset.rems())
                        .py_1()
                        .gap_1p5()
                        .child(
                            Icon::new(IconName::Warning)
                                .size(IconSize::Small)
                                .color(Color::Warning),
                        )
                        .child(
                            Label::new(format!("{name} could not be read: {error}"))
                                .size(LabelSize::Small)
                                .truncate(),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    /// The stripe at the left, which has the color of the repository of each commit.
    pub(super) fn render_repository_stripe(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.feather.shows_repositories {
            return None;
        }
        let row_height = Self::row_height(window, cx);
        let scroll_offset = -self.table_interaction_state.read(cx).scroll_offset().y;
        let first_row = (scroll_offset / row_height).floor().max(0.) as usize;
        let last_row = first_row + self.visible_row_count(window, cx) + 1;

        // Neighbors of one repository have one piece.
        let mut pieces: Vec<(RepositoryId, Range<usize>)> = Vec::new();
        for row in first_row..last_row {
            let Some(commit) = self.logs.commit_at(row) else {
                break;
            };
            match pieces.last_mut() {
                Some((repository, rows)) if *repository == commit.repository => rows.end = row + 1,
                _ => pieces.push((commit.repository, row..row + 1)),
            }
        }
        let pieces = pieces.into_iter().filter_map(|(id, rows)| {
            let color = repository_color(self.logs.get(id)?.number, cx);
            let name = self.repository_name(id)?;
            let selector = format!("repository-stripe-{}-{name}", rows.start);
            Some(
                div()
                    .id(("repository-stripe-piece", rows.start))
                    .debug_selector(move || selector)
                    .absolute()
                    .left_0()
                    .w_full()
                    .top(row_height * rows.start as f32 - scroll_offset)
                    .h(row_height * rows.len() as f32)
                    .px(px(3.))
                    .py(px(1.))
                    .child(div().size_full().rounded_xs().bg(color))
                    .tooltip(Tooltip::text(name)),
            )
        });
        let pieces = pieces.collect::<Vec<_>>();
        Some(
            self.with_graph_row_interactions(div().id("repository-stripe"), cx)
                .relative()
                .flex_none()
                .w(STRIPE_WIDTH)
                .h_full()
                .overflow_hidden()
                .children(pieces)
                .into_any_element(),
        )
    }

    /// Leaves the room of the stripe free above it.
    pub(super) fn with_stripe_header(&self, header: AnyElement, cx: &App) -> AnyElement {
        if !self.feather.shows_repositories {
            return header;
        }
        h_flex()
            .w_full()
            .items_stretch()
            .child(
                div()
                    .flex_none()
                    .w(STRIPE_WIDTH)
                    .border_b_1()
                    .border_color(cx.theme().colors().border_variant),
            )
            .child(div().flex_1().min_w_0().child(header))
            .into_any_element()
    }
}

#[cfg(test)]
impl GitGraph {
    pub(crate) fn commits_for_test(&self) -> Vec<LogCommit> {
        (0..self.logs.row_count())
            .filter_map(|row| self.logs.commit_at(row))
            .collect()
    }

    pub(crate) fn scroll_to_row_for_test(&self, row: usize, cx: &App) {
        let offset = self.feather.row_height * row as f32;
        self.table_interaction_state
            .read(cx)
            .set_scroll_offset(point(px(0.), -offset));
    }

    pub(crate) fn first_commit_in_view_for_test(&self, cx: &App) -> Option<LogCommit> {
        Some(self.top_commits(cx).first()?.0)
    }

    /// The only repository of the log is meant.
    #[track_caller]
    pub(crate) fn commit_for_test(&self, sha: Oid) -> LogCommit {
        let [repository] = *self.logs.repositories().as_slice() else {
            panic!("the log has not one repository");
        };
        LogCommit { repository, sha }
    }

    #[track_caller]
    pub(crate) fn select_commit_by_sha(
        &mut self,
        sha: impl TryInto<Oid, Error: std::fmt::Debug>,
        cx: &mut Context<Self>,
    ) {
        let commit = self.commit_for_test(sha.try_into().expect("this is a hash"));
        self.select_commit(commit, cx);
    }

    /// Shows another repository instead of the only one.
    pub(super) fn set_repo_id(&mut self, repository: RepositoryId, cx: &mut Context<Self>) {
        self.clear_selection();
        let accent_colors_count = super::accent_colors_count(cx.theme().accents());
        self.logs = Logs::new(
            vec![RepositoryLog::new(
                repository,
                self.log_source.clone(),
                0,
                accent_colors_count,
            )],
            accent_colors_count,
        );
        self.invalidate_state(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::super::generate_random_commit_dag;
    use super::*;
    use collections::HashSet;
    use pretty_assertions::assert_eq;
    use rand::{Rng as _, rngs::StdRng};

    const COLORS: usize = 6;

    /// A history whose dates mostly go down, as in a real one. Some are wrong, as in a real one too.
    fn random_log(rng: &mut StdRng, count: usize) -> Vec<Arc<InitialGraphCommitData>> {
        let mut time = 1_000_000;
        generate_random_commit_dag(rng, count, true)
            .iter()
            .map(|commit| {
                time -= rng.random_range(0..100);
                let is_wrong = rng.random_bool(0.05);
                Arc::new(InitialGraphCommitData {
                    sha: commit.sha,
                    parents: commit.parents.clone(),
                    ref_names: commit.ref_names.clone(),
                    commit_time: if is_wrong { time + 5_000 } else { time },
                })
            })
            .collect()
    }

    fn id(index: usize) -> RepositoryId {
        RepositoryId(index as u64)
    }

    fn empty_logs(count: usize) -> Logs {
        let logs = (0..count)
            .map(|index| RepositoryLog::new(id(index), LogSource::All, index, COLORS))
            .collect();
        Logs::new(logs, COLORS)
    }

    fn listed(logs: &Logs) -> Vec<LogCommit> {
        (0..logs.row_count())
            .map(|row| logs.commit_at(row).unwrap())
            .collect()
    }

    /// Of the commits whose children are all listed, the one with the latest date comes next. That is
    /// what Git does with `--date-order` for one repository.
    fn expected_order(histories: &[Vec<Arc<InitialGraphCommitData>>]) -> Vec<LogCommit> {
        let mut next = vec![0; histories.len()];
        let mut expected = Vec::new();
        loop {
            let newest = (0..histories.len())
                .filter_map(|index| Some((index, histories[index].get(next[index])?)))
                .fold(
                    None,
                    |newest: Option<(usize, i64)>, (index, commit)| match newest {
                        Some((_, time)) if time >= commit.commit_time => newest,
                        _ => Some((index, commit.commit_time)),
                    },
                );
            let Some((index, _)) = newest else {
                return expected;
            };
            expected.push(LogCommit {
                repository: id(index),
                sha: histories[index][next[index]].sha,
            });
            next[index] += 1;
        }
    }

    #[gpui::test(iterations = 30)]
    fn test_pieces_in_any_order_make_the_same_rows(mut rng: StdRng) {
        let histories = (0..3)
            .map(|_| {
                let count = rng.random_range(0..400);
                random_log(&mut rng, count)
            })
            .collect::<Vec<_>>();
        let expected = expected_order(&histories);

        let mut logs = empty_logs(histories.len());
        let mut taken = vec![0; histories.len()];
        while (0..histories.len()).any(|index| taken[index] < histories[index].len()) {
            let index = rng.random_range(0..histories.len());
            let end = (taken[index] + rng.random_range(1..120)).min(histories[index].len());
            logs.add_commits(id(index), &histories[index][taken[index]..end]);
            taken[index] = end;

            // Each row knows where it is, and so does the commit.
            for row in 0..logs.row_count() {
                let place = logs.place_of(row).unwrap();
                assert_eq!(logs.find_place(&place), Some(row));
            }
        }
        assert_eq!(listed(&logs), expected);

        let mut seen = HashSet::default();
        for row in (0..logs.row_count()).rev() {
            let commit = logs.row(row).unwrap();
            for parent in &commit.data.parents {
                let parent = LogCommit {
                    repository: commit.repository,
                    sha: *parent,
                };
                assert!(seen.contains(&parent), "a commit is below its parent");
            }
            seen.insert(commit.commit());
        }

        // One repository is read again, and the others keep their rows.
        logs.clear(id(1));
        let others = expected
            .iter()
            .copied()
            .filter(|commit| commit.repository != id(1))
            .collect::<Vec<_>>();
        assert_eq!(listed(&logs), others);
        logs.add_commits(id(1), &histories[1]);
        assert_eq!(listed(&logs), expected);
    }

    #[gpui::test(iterations = 30)]
    fn test_the_lines_in_view_are_all_lines_that_cross_it(mut rng: StdRng) {
        let mut logs = empty_logs(3);
        for index in 0..3 {
            let count = rng.random_range(1..900);
            let history = random_log(&mut rng, count);
            logs.add_commits(id(index), &history);
        }
        for _ in 0..20 {
            let start = rng.random_range(0..logs.row_count());
            let end = (start + rng.random_range(1..60)).min(logs.row_count());
            let viewport = start..end;
            let graph = logs.visible_graph(viewport.clone(), |_, _| true);
            assert_eq!(graph.rows.len(), viewport.len());

            let mut found = graph
                .lines
                .iter()
                .map(|line| (line.child, line.parent, line.full_interval.clone()))
                .collect::<Vec<_>>();
            let mut expected = Vec::new();
            for log in logs.iter() {
                for line in &log.graph_data.lines {
                    let rows = log.rows[line.full_interval.start]..log.rows[line.full_interval.end];
                    if rows.start <= viewport.end && rows.end >= viewport.start {
                        expected.push((line.child, line.parent, rows));
                    }
                }
            }
            let key = |line: &(Oid, Oid, Range<usize>)| {
                (
                    line.2.start,
                    line.2.end,
                    line.0.to_string(),
                    line.1.to_string(),
                )
            };
            found.sort_by_key(key);
            expected.sort_by_key(key);
            assert_eq!(found, expected);

            // A line ends at its commits, also with rows of other repositories between them.
            for line in &graph.lines {
                let ends = [
                    (line.full_interval.start, line.child),
                    (line.full_interval.end, line.parent),
                ];
                for (row, sha) in ends {
                    assert_eq!(logs.row(row).unwrap().data.sha, sha);
                }
            }
        }
    }

    #[test]
    fn test_each_repository_has_lanes_and_colors_of_its_own() {
        let commit = |number: u8, commit_time| {
            Arc::new(InitialGraphCommitData {
                sha: Oid::from_bytes(&[number; 20]).unwrap(),
                parents: SmallVec::new(),
                ref_names: Vec::<SharedString>::new(),
                commit_time,
            })
        };
        let mut logs = empty_logs(2);
        logs.add_commits(id(0), &[commit(1, 40), commit(2, 10)]);
        // The same hash in another repository is another commit.
        logs.add_commits(id(1), &[commit(3, 30), commit(1, 20)]);
        let order = listed(&logs)
            .iter()
            .map(|commit| (commit.repository.0, commit.sha.to_string()[..2].to_string()))
            .collect::<Vec<_>>();
        assert_eq!(
            order,
            [
                (0, "01".to_string()),
                (1, "03".to_string()),
                (1, "01".to_string()),
                (0, "02".to_string()),
            ]
        );
        let graph = logs.visible_graph(0..4, |_, _| true);
        let lanes = graph.rows.iter().map(|row| row.lane).collect::<Vec<_>>();
        assert_eq!(lanes, [0, 1, 1, 0]);
        assert_ne!(graph.rows[0].color_idx, graph.rows[1].color_idx);
        for repository in [id(0), id(1)] {
            let sha = Oid::from_bytes(&[1; 20]).unwrap();
            let row = logs.row_of(LogCommit { repository, sha }).unwrap();
            assert_eq!(logs.commit_at(row).unwrap().repository, repository);
        }
    }
}
