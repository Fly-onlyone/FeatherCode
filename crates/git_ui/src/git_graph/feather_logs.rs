//! The logs of the repositories that one view shows. Each has rows and lanes of its own, so that a
//! change of one repository leaves the others alone, and the view lists all rows by their dates.
//!
//! The same hash can be in several repositories, for example in two copies of one. So nothing here
//! names a commit without its repository.

use super::{
    AllCommitCount, CommitEntry, CommitLine, CommitLineSegment, GitGraph, GraphData,
    feather_linear::LinearRows,
    feather_selection::{BranchHistory, CurrentBranch},
};
use collections::HashMap;
use git::{
    Oid,
    repository::{InitialGraphCommitData, LogSource},
};
use gpui::{App, Context, Entity, ScrollStrategy, SharedString};
use project::git_store::{Repository, RepositoryId};
use smallvec::SmallVec;
use std::{ops::Range, sync::Arc};

/// A commit of the log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LogCommit {
    pub repository: RepositoryId,
    pub sha: Oid,
}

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
        let taken = log.row_count();
        let is_loading = repository.update(cx, |repository, cx| {
            let response = repository.graph_data(log_source, log_order, 0..usize::MAX, cx);
            self.add_loaded_commits(id, response.commits.get(taken..).unwrap_or_default());
            response.is_loading && !is_complete
        });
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
}

/// What the tests of a log with one repository need.
#[cfg(test)]
impl GitGraph {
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

    pub(super) fn set_repo_id(&mut self, repository: RepositoryId, cx: &mut Context<Self>) {
        use theme::ActiveTheme as _;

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
