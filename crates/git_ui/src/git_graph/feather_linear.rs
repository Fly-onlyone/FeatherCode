//! Linear branches of the log: rows of commits with one parent and one child each. Collapsed, only
//! their first and their last commit are shown, and the first one says how many are hidden.

use super::{AllCommitCount, GitGraph, LogCommit};
use collections::{HashMap, HashSet};
use git::{Oid, repository::InitialGraphCommitData};
use gpui::{AnyElement, Context, ScrollStrategy, actions};
use project::git_store::{GraphDataResponse, RepositoryId};
use smallvec::smallvec;
use std::{collections::BTreeSet, sync::Arc};
use ui::{Tooltip, prelude::*};

actions!(
    git_graph,
    [
        /// Shows only the first and the last commit of every linear branch.
        CollapseLinearBranches,
        /// Shows all commits of the linear branches again.
        ExpandLinearBranches,
    ]
);

/// The rows of one repository while the linear branches are collapsed.
#[derive(Default)]
pub(super) struct LinearRows {
    /// The first commits of the branches that the user has opened again.
    opened: HashSet<Oid>,
    /// How many commits are hidden below a commit.
    hidden_below: HashMap<Oid, usize>,
    /// The first commit of the branch that a hidden commit is in.
    hidden_in: HashMap<Oid, Oid>,
    rows: HashMap<Oid, usize>,
    /// How many commits of the log the rows were made of.
    commit_count: usize,
}

impl LinearRows {
    pub(super) fn commit_count(&self) -> usize {
        self.commit_count
    }

    /// The log is read again. The opened branches stay open.
    pub(super) fn forget_rows(&mut self) {
        self.hidden_below.clear();
        self.hidden_in.clear();
        self.rows.clear();
        self.commit_count = 0;
    }
}

#[derive(Default)]
struct CollapsedLog {
    commits: Vec<Arc<InitialGraphCommitData>>,
    hidden_below: HashMap<Oid, usize>,
    hidden_in: HashMap<Oid, Oid>,
}

/// Leaves out the commits between the ends of each linear branch. The first one gets the last one as
/// its parent, so that the graph draws a line between them. A commit with a branch or a tag always
/// stays. Git lists every commit before its parents.
fn collapse(commits: &[Arc<InitialGraphCommitData>], opened: &HashSet<Oid>) -> CollapsedLog {
    let mut listed: HashMap<Oid, &InitialGraphCommitData> = HashMap::default();
    let mut child_counts: HashMap<Oid, usize> = HashMap::default();
    for commit in commits {
        listed.insert(commit.sha, commit);
        for parent in &commit.parents {
            *child_counts.entry(*parent).or_default() += 1;
        }
    }
    let only_child_of = |parent: &Oid| {
        (child_counts.get(parent) == Some(&1))
            .then(|| listed.get(parent).copied())
            .flatten()
    };

    let mut collapsed = CollapsedLog::default();
    // Every commit of an opened branch would be the first one of a shorter branch.
    let mut inside_opened = HashSet::default();
    for commit in commits {
        if collapsed.hidden_in.contains_key(&commit.sha) {
            continue;
        }
        let mut last = None;
        let mut between = Vec::new();
        if let [parent] = commit.parents.as_slice()
            && !inside_opened.contains(&commit.sha)
        {
            let mut next = only_child_of(parent);
            while let Some(current) = next {
                let after = match current.parents.as_slice() {
                    [parent] if current.ref_names.is_empty() => only_child_of(parent),
                    _ => None,
                };
                if after.is_none() {
                    last = Some(current.sha);
                } else {
                    between.push(current.sha);
                }
                next = after;
            }
        }
        let Some(last) = last.filter(|_| !between.is_empty()) else {
            collapsed.commits.push(commit.clone());
            continue;
        };
        if opened.contains(&commit.sha) {
            inside_opened.extend(between);
            collapsed.commits.push(commit.clone());
            continue;
        }
        collapsed.hidden_below.insert(commit.sha, between.len());
        collapsed
            .hidden_in
            .extend(between.into_iter().map(|hidden| (hidden, commit.sha)));
        collapsed.commits.push(Arc::new(InitialGraphCommitData {
            sha: commit.sha,
            parents: smallvec![last],
            ref_names: commit.ref_names.clone(),
            commit_time: commit.commit_time,
        }));
    }
    collapsed
}

impl GitGraph {
    /// Adds the commits of a repository. The rows of a collapsed log are made of all commits so far, so
    /// there have to be none yet.
    pub(super) fn add_loaded_commits(
        &mut self,
        id: RepositoryId,
        commits: &[Arc<InitialGraphCommitData>],
    ) {
        if !self.feather.is_collapsed {
            self.logs.add_commits(id, commits);
            return;
        }
        let Some(log) = self.logs.get_mut(id) else {
            return;
        };
        let collapsed = collapse(commits, &log.linear.opened);
        log.linear.rows = collapsed
            .commits
            .iter()
            .enumerate()
            .map(|(row, commit)| (commit.sha, row))
            .collect();
        log.linear.hidden_below = collapsed.hidden_below;
        log.linear.hidden_in = collapsed.hidden_in;
        log.linear.commit_count = commits.len();
        self.logs.add_commits(id, &collapsed.commits);
    }

    #[cfg(test)]
    pub(crate) fn selected_commit_for_test(&self) -> Option<Oid> {
        Some(self.selected_commit?.sha)
    }

    #[cfg(test)]
    pub(crate) fn commits_to_act_on_for_test(&self) -> Vec<Oid> {
        self.selected_commits_for_test()
    }

    /// Shows a log whose first commits are loaded, and selects some of its rows.
    #[cfg(test)]
    pub(crate) fn show_first_commits_for_test(
        &mut self,
        count: usize,
        rows: impl IntoIterator<Item = usize>,
        cx: &mut Context<Self>,
    ) {
        let repository = self.only_repository(cx).unwrap();
        let id = repository.read(cx).id;
        let (log_source, log_order) = (self.log_source.clone(), self.log_order);
        let commits = repository.update(cx, |repository, cx| {
            repository
                .graph_data(log_source, log_order, 0..count, cx)
                .commits
                .to_vec()
        });
        self.clear_selection();
        self.logs.clear(id);
        self.add_loaded_commits(id, &commits);
        let rows: BTreeSet<usize> = rows.into_iter().collect();
        if let Some(first) = rows.first() {
            self.select_entry(*first, ScrollStrategy::Nearest, cx);
        }
        self.set_selected_rows(rows, cx);
    }

    #[cfg(test)]
    pub(crate) fn finish_loading_for_test(&mut self, cx: &mut Context<Self>) {
        let id = self.only_repository(cx).unwrap().read(cx).id;
        self.update_collapsed_rows(id, None, cx);
    }

    pub(crate) fn has_collapsed_linear_branches(&self) -> bool {
        self.feather.is_collapsed
    }

    pub(crate) fn set_linear_branches_collapsed(
        &mut self,
        is_collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        let has_opened = self.logs.iter().any(|log| !log.linear.opened.is_empty());
        if self.feather.is_collapsed == is_collapsed && !has_opened {
            return;
        }
        self.feather.is_collapsed = is_collapsed;
        for id in self.logs.repositories() {
            if let Some(log) = self.logs.get_mut(id) {
                log.linear.opened.clear();
            }
            self.rebuild_rows(id, false, cx);
        }
    }

    /// Whether the commit is in a branch that is collapsed.
    pub(super) fn is_hidden(&self, commit: LogCommit) -> bool {
        self.first_of_hidden(commit).is_some()
    }

    /// The commit that stands for this one while its branch is collapsed.
    pub(super) fn first_of_hidden(&self, commit: LogCommit) -> Option<LogCommit> {
        let log = self.logs.get(commit.repository)?;
        Some(LogCommit {
            sha: *log.linear.hidden_in.get(&commit.sha)?,
            ..commit
        })
    }

    /// Makes the rows of a repository anew from the commits that are loaded, and keeps the selected
    /// commit. Of a commit that is hidden now, the first one of its branch is selected, unless
    /// `keeps_selection`. That is for rows that change without the user: what they do next is about
    /// the commits that they have selected or opened the menu of, so all of these stay in the list.
    fn rebuild_rows(&mut self, id: RepositoryId, keeps_selection: bool, cx: &mut Context<Self>) {
        let selected = self.selected_commit;
        let wanted = self.pending_select;
        let selected_commits = self.commits_of(&self.rows_to_act_on());
        let commit_of_menu = self
            .context_menu
            .as_ref()
            .and_then(|menu| self.logs.commit_at(menu.target_entry_index?));
        // Rows of other repositories are between these, and the user can be anywhere in them.
        let top = if self.logs.has_several() {
            self.top_commits(cx)
        } else {
            Vec::new()
        };
        self.load_rows(id, cx);
        if keeps_selection {
            let hiding: Vec<Oid> = selected_commits
                .iter()
                .copied()
                .chain(selected)
                .chain(commit_of_menu)
                .filter(|commit| commit.repository == id)
                .filter_map(|commit| Some(self.first_of_hidden(commit)?.sha))
                .collect();
            if !hiding.is_empty()
                && let Some(log) = self.logs.get_mut(id)
            {
                log.linear.opened.extend(hiding);
                self.load_rows(id, cx);
            }
        }
        let commit = wanted
            .or_else(|| selected.map(|commit| self.first_of_hidden(commit).unwrap_or(commit)));
        match commit.and_then(|commit| self.row_of(commit)) {
            // Rows that change without the user leave the list where it is.
            Some(row) if !top.is_empty() && keeps_selection && commit == selected => {
                self.pending_select = None;
                self.selected_entry_idx = Some(row);
            }
            Some(row) => self.select_entry(row, ScrollStrategy::Nearest, cx),
            None => self.pending_select = wanted.or(selected),
        }
        if keeps_selection && wanted.is_none() && selected_commits.len() > 1 {
            let rows: Option<BTreeSet<usize>> = selected_commits
                .iter()
                .map(|commit| self.row_of(*commit))
                .collect();
            if let Some(rows) = rows {
                self.set_selected_rows(rows, cx);
            }
        }
        let row_of_menu = commit_of_menu.and_then(|commit| self.row_of(commit));
        if let Some(menu) = &mut self.context_menu {
            menu.target_entry_index = row_of_menu;
        }
        self.restore_top(top, cx);
        cx.notify();
    }

    fn load_rows(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        self.logs.clear(id);
        self.feather.clear_selection();
        self.selected_entry_idx = None;
        self.hovered_entry_idx = None;
        let (Some(repository), Some(log)) = (self.repository(id, cx), self.logs.get(id)) else {
            return;
        };
        let (log_source, log_order) = (log.source.clone(), self.log_order);
        let is_loading = repository.update(cx, |repository, cx| {
            let GraphDataResponse {
                commits,
                is_loading,
                error: _,
            } = repository.graph_data(log_source, log_order, 0..usize::MAX, cx);
            self.add_loaded_commits(id, commits);
            is_loading
        });
        if !is_loading && let Some(log) = self.logs.get_mut(id) {
            log.graph_data.max_commit_count = AllCommitCount::FullyLoaded;
        }
    }

    pub(super) fn row_of(&self, commit: LogCommit) -> Option<usize> {
        if !self.feather.is_collapsed {
            return self.logs.row_of(commit);
        }
        let log = self.logs.get(commit.repository)?;
        let row = log.linear.rows.get(&commit.sha)?;
        self.logs.row_in_view(commit.repository, *row)
    }

    /// Whether the log is collapsed, so that its rows are not the commits that Git lists. They are
    /// made anew then, but not for every few commits that a long log gets while it loads.
    pub(super) fn update_collapsed_rows(
        &mut self,
        id: RepositoryId,
        loaded_count: Option<usize>,
        cx: &mut Context<Self>,
    ) -> bool {
        const MINIMUM_GROWTH: usize = 1000;

        if !self.feather.is_collapsed {
            return false;
        }
        let known = self.logs.get(id).map_or(0, |log| log.linear.commit_count);
        let is_worth_it = match loaded_count {
            Some(count) if self.is_outdated(id) => self
                .logs
                .get(id)
                .is_some_and(|log| log.can_be_replaced(count)),
            Some(count) => count > known + (known / 2).max(MINIMUM_GROWTH) || known == 0,
            // The log is complete.
            None => true,
        };
        if is_worth_it {
            self.rebuild_rows(id, true, cx);
            if loaded_count.is_none()
                && let Some(commit) = self.pending_select
                && commit.repository == id
            {
                if self.is_hidden(commit) {
                    self.select_in_collapsed_rows(commit, cx);
                } else {
                    self.pending_selection_not_found();
                }
            }
        }
        true
    }

    /// Selects a commit of a collapsed log, and opens the branch that hides it. `false` for a log that
    /// is not collapsed.
    pub(super) fn select_in_collapsed_rows(
        &mut self,
        commit: LogCommit,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.feather.is_collapsed {
            return false;
        }
        if let Some(first) = self.first_of_hidden(commit) {
            self.open_linear_branch(first, cx);
        }
        match self.row_of(commit) {
            Some(row) => {
                self.pending_select = None;
                self.select_entry(row, ScrollStrategy::Center, cx);
            }
            None => self.pending_select = Some(commit),
        }
        true
    }

    fn open_linear_branch(&mut self, first: LogCommit, cx: &mut Context<Self>) {
        if let Some(log) = self.logs.get_mut(first.repository) {
            log.linear.opened.insert(first.sha);
            self.rebuild_rows(first.repository, true, cx);
        }
    }

    /// What the first commit of a collapsed branch says about the others. A click shows them.
    pub(super) fn render_hidden_commits(
        &self,
        row: usize,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let commit = self.logs.commit_at(row)?;
        let log = self.logs.get(commit.repository)?;
        let count = *log.linear.hidden_below.get(&commit.sha)?;
        let label = match count {
            1 => "+1 commit".to_string(),
            count => format!("+{count} commits"),
        };
        Some(
            div()
                .flex_none()
                .child(
                    Button::new(("expand-linear-branch", row), label)
                        .label_size(LabelSize::XSmall)
                        .color(Color::Muted)
                        .tooltip(Tooltip::text("Expand Linear Branch"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_linear_branch(commit, cx);
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn oid(number: u8) -> Oid {
        Oid::from_bytes(&[number; 20]).unwrap()
    }

    fn commit(number: u8, parents: &[u8], name: Option<&str>) -> Arc<InitialGraphCommitData> {
        Arc::new(InitialGraphCommitData {
            sha: oid(number),
            parents: parents.iter().map(|parent| oid(*parent)).collect(),
            ref_names: name
                .map(|name| name.to_string().into())
                .into_iter()
                .collect(),
            commit_time: 0,
        })
    }

    fn listed(log: &CollapsedLog) -> Vec<(Oid, Vec<Oid>)> {
        log.commits
            .iter()
            .map(|commit| (commit.sha, commit.parents.to_vec()))
            .collect()
    }

    #[test]
    fn only_the_ends_of_a_linear_branch_are_listed() {
        // 9 and 7 are two branches that meet at 2.
        let commits = [
            commit(9, &[8], Some("HEAD -> main")),
            commit(7, &[2], Some("topic")),
            commit(8, &[6], None),
            commit(6, &[5], None),
            commit(5, &[4], None),
            commit(4, &[2], None),
            commit(2, &[1], None),
            commit(1, &[], None),
        ];
        let log = collapse(&commits, &HashSet::default());
        assert_eq!(
            listed(&log),
            [
                (oid(9), vec![oid(4)]),
                (oid(7), vec![oid(2)]),
                (oid(4), vec![oid(2)]),
                (oid(2), vec![oid(1)]),
                (oid(1), vec![]),
            ]
        );
        assert_eq!(log.hidden_below.get(&oid(9)), Some(&3));
        assert_eq!(log.hidden_in.get(&oid(5)), Some(&oid(9)));

        // An opened branch shows all of its commits, and no shorter one is made of them.
        let opened = HashSet::from_iter([oid(9)]);
        let log = collapse(&commits, &opened);
        assert_eq!(log.commits.len(), commits.len());
        assert!(log.hidden_in.is_empty());
    }

    #[test]
    fn named_commits_merges_and_the_end_of_the_log_stay() {
        let commits = [
            commit(9, &[8], None),
            commit(8, &[7], None),
            commit(7, &[6], Some("tag: v1")),
            commit(6, &[5], None),
            commit(5, &[4, 3], None),
            commit(4, &[2], None),
            commit(3, &[2], None),
            // Its parent was filtered out.
            commit(2, &[1], None),
        ];
        let log = collapse(&commits, &HashSet::default());
        assert_eq!(
            listed(&log)
                .into_iter()
                .map(|(sha, _)| sha)
                .collect::<Vec<_>>(),
            [9, 7, 5, 4, 3, 2].map(oid)
        );
        assert_eq!(log.hidden_below.get(&oid(9)), Some(&1));
        assert_eq!(log.hidden_below.get(&oid(7)), Some(&1));
    }
}
