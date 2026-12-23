//! Edits commits that no remote branch has yet: other messages, another order, fewer commits.
//! The new commits are made in Git's object store. Only when all of them are there do the files
//! and the branch move, and the branch only from the commit where it was expected. What needs the
//! working tree, a conflict or a stop for an edit, is done by Git's own rebase.

use super::{
    FeatherGit, INDEX_LOCK_ATTEMPTS, INDEX_LOCK_DELAY, MAXIMUM_PATH_ARGUMENTS, TemporaryFiles,
    UnfinishedOperation, head, push_entry, raw_changes, records, refresh_index, run,
};
use crate::{
    feather_operations::{STOPPED_TO_EDIT, short_reference},
    repository::{
        GitBinary, GitBinaryCommandError, RepoPath,
        feather_remote::{ChangesAreAside, half_stashed},
    },
};
use anyhow::{Context as _, Result, bail, ensure};
use collections::{HashMap, HashSet};
use std::{collections::BTreeSet, io::ErrorKind};
use util::command::Stdio;
use uuid::Uuid;

/// The commits below these are not offered for editing.
const MOST_EDITABLE_COMMITS: usize = 500;
const FIELD_SEPARATOR: char = '\u{1f}';
/// What a commit keeps in a rebase, so that it can be known again.
const MARK_FORMAT: &str = "%ae %at %s";
const NOT_TRUSTED: &str =
    "This project is not trusted, so Feather does not change its commits. Trust it first.";
/// Without this Git would mark what Feather writes with the encoding of the user's settings.
const WRITES_UTF_8: &str = "i18n.commitEncoding=UTF-8";
const BRANCH_MOVED: &str = "The branch has changed in the meantime. Look at the log again.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryCommit {
    pub sha: String,
    /// `None` for the first commit of the repository.
    pub parent: Option<String>,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub message: String,
}

impl HistoryCommit {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }

    pub fn short_sha(&self) -> &str {
        self.sha.get(..8).unwrap_or(&self.sha)
    }
}

/// The commits of the current branch that can be made again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EditableHistory {
    /// `None` when no branch is checked out.
    pub branch: Option<String>,
    pub head: Option<String>,
    /// The newest first. They end at a commit that a remote branch has, or at a merge.
    pub commits: Vec<HistoryCommit>,
    pub merge: Option<String>,
    /// Commits that no remote branch has either, but that are older than the merge or part of it.
    pub below_merge: HashSet<String>,
    pub unfinished: Option<UnfinishedOperation>,
    pub is_trusted: bool,
}

/// What becomes of a commit in a rebase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    Pick,
    /// The rebase stops after this commit.
    Edit,
    /// Becomes a part of the commit before it, and the messages are joined.
    Squash,
    /// Becomes a part of the commit before it, and its message is left out.
    Fixup,
    Drop,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryStep {
    pub sha: String,
    pub kind: StepKind,
    /// The new message of the commit that this step starts, with all that is squashed into it.
    pub message: Option<String>,
}

impl HistoryStep {
    fn pick(commit: &HistoryCommit) -> Self {
        Self {
            sha: commit.sha.clone(),
            kind: StepKind::Pick,
            message: None,
        }
    }

    fn joins_previous(&self) -> bool {
        matches!(self.kind, StepKind::Squash | StepKind::Fixup)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEdit {
    /// Where the branch was when the user decided.
    pub head: String,
    /// The oldest commit first, and every commit after it exactly once.
    pub steps: Vec<HistoryStep>,
    /// What the log of the branch says about it.
    pub reason: String,
}

/// An edit that is done. It holds what is needed to take it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryChange {
    pub branch: Option<String>,
    pub previous: String,
    pub current: String,
    pub reason: String,
    /// Whether the files of the working tree changed with the branch.
    pub moves_files: bool,
    /// The first lines of the commits that brought nothing new any more.
    pub left_out: Vec<String>,
    /// What the user has to look after, although the edit is done.
    pub warning: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryOutcome {
    Changed(HistoryChange),
    /// The result is what was there already.
    Unchanged,
    /// Git's rebase waits, for the solution of a conflict or for the edit that was asked for.
    Stopped {
        previous: String,
        message: String,
    },
}

impl EditableHistory {
    pub fn commit(&self, sha: &str) -> Option<&HistoryCommit> {
        self.commits.iter().find(|commit| commit.sha == sha)
    }

    /// Why a commit cannot be edited, as a sentence for the user.
    pub fn refusal(&self, sha: &str) -> Option<String> {
        if !self.is_trusted {
            return Some(NOT_TRUSTED.into());
        }
        if let Some(operation) = self.unfinished {
            return Some(format!("Finish the {} first.", operation.name()));
        }
        if self.commit(sha).is_some() {
            return None;
        }
        Some(if self.merge.as_deref() == Some(sha) {
            "A merge cannot be edited.".into()
        } else if self.below_merge.contains(sha) {
            "There is a merge after this commit, so it cannot be edited.".into()
        } else {
            "Only commits of the current branch that no remote branch has can be edited.".into()
        })
    }

    /// Picks for every commit from `oldest` on, the oldest first.
    pub fn steps_from(&self, oldest: &str) -> Result<Vec<HistoryStep>> {
        if let Some(refusal) = self.refusal(oldest) {
            bail!(refusal);
        }
        let position = self
            .commits
            .iter()
            .position(|commit| commit.sha == oldest)
            .context(BRANCH_MOVED)?;
        Ok(self
            .commits
            .iter()
            .take(position + 1)
            .rev()
            .map(HistoryStep::pick)
            .collect())
    }

    /// The oldest of these commits.
    fn oldest_of(&self, shas: &[String]) -> Result<&HistoryCommit> {
        for sha in shas {
            if let Some(refusal) = self.refusal(sha) {
                bail!(refusal);
            }
        }
        self.commits
            .iter()
            .rfind(|commit| shas.contains(&commit.sha))
            .context("Select a commit first.")
    }

    fn edit(&self, steps: Vec<HistoryStep>, reason: String) -> Result<HistoryEdit> {
        Ok(HistoryEdit {
            head: self.head.clone().context("There is no commit yet.")?,
            steps,
            reason,
        })
    }

    pub fn reword(&self, sha: &str, message: String) -> Result<HistoryEdit> {
        let mut steps = self.steps_from(sha)?;
        if let Some(step) = steps.first_mut() {
            step.message = Some(message);
        }
        self.edit(steps, format!("reword {}", self.names(&[sha.to_string()])))
    }

    pub fn drop_commits(&self, shas: &[String]) -> Result<HistoryEdit> {
        let mut steps = self.steps_from(&self.oldest_of(shas)?.sha)?;
        for step in &mut steps {
            if shas.contains(&step.sha) {
                step.kind = StepKind::Drop;
            }
        }
        self.edit(steps, format!("drop {}", self.names(shas)))
    }

    /// Puts all of these commits into the oldest one.
    pub fn squash(&self, shas: &[String], message: String) -> Result<HistoryEdit> {
        ensure!(shas.len() > 1, "Select at least two commits.");
        let target = self.oldest_of(shas)?.sha.clone();
        let (mut squashed, others): (Vec<_>, Vec<_>) = self
            .steps_from(&target)?
            .into_iter()
            .partition(|step| shas.contains(&step.sha));
        for step in &mut squashed {
            if step.sha == target {
                step.message = Some(message.clone());
            } else {
                step.kind = StepKind::Fixup;
            }
        }
        squashed.extend(others);
        self.edit(squashed, format!("squash {}", self.names(shas)))
    }

    /// Puts the last commit, a fixup or a squash that was just made, into the one it is about.
    pub fn put_into(&self, target: &str, commit: &str) -> Result<HistoryEdit> {
        ensure!(self.head.as_deref() == Some(commit), BRANCH_MOVED);
        let mut steps = self.steps_from(target)?;
        ensure!(steps.len() > 1, "A commit cannot be put into itself.");
        let mut added = steps.pop().context(BRANCH_MOVED)?;
        ensure!(added.sha == commit, BRANCH_MOVED);
        let is_squash = self
            .commit(commit)
            .is_some_and(|commit| commit.message.starts_with("squash! "));
        added.kind = if is_squash {
            StepKind::Squash
        } else {
            StepKind::Fixup
        };
        steps.insert(1, added);
        let reason = format!(
            "put {} into {}",
            commit.get(..8).unwrap_or(commit),
            self.names(&[target.to_string()])
        );
        self.edit(steps, reason)
    }

    /// The result of the dialog for an interactive rebase.
    pub fn rebase(&self, steps: Vec<HistoryStep>) -> Result<HistoryEdit> {
        let oldest = self
            .commits
            .iter()
            .rfind(|commit| steps.iter().any(|step| step.sha == commit.sha));
        let reason = match oldest {
            Some(oldest) => format!(
                "rebase from {}",
                self.names(std::slice::from_ref(&oldest.sha))
            ),
            None => "rebase".to_string(),
        };
        self.edit(steps, reason)
    }

    /// Commits by hash, with the first line of a single one.
    fn names(&self, shas: &[String]) -> String {
        const MOST_NAMED_COMMITS: usize = 10;

        let mut names = shas
            .iter()
            .take(MOST_NAMED_COMMITS)
            .map(|sha| sha.get(..8).unwrap_or(sha))
            .collect::<Vec<_>>()
            .join(" ");
        if let [sha] = shas
            && let Some(commit) = self.commit(sha)
        {
            names.push_str(&format!(" {}", commit.subject()));
        } else if shas.len() > MOST_NAMED_COMMITS {
            names.push_str(" …");
        }
        names
    }
}

/// The message for several commits that become one, the oldest first. The first line that marks a
/// commit for a squash is left out.
pub fn joined_message<'a>(messages: impl IntoIterator<Item = &'a str>) -> String {
    let mut parts = Vec::new();
    for message in messages {
        let message = message.trim();
        let is_mark = ["squash! ", "fixup! ", "amend! "]
            .iter()
            .any(|mark| message.starts_with(mark));
        let message = if is_mark {
            message
                .split_once('\n')
                .map_or("", |(_, body)| body)
                .trim_start()
        } else {
            message
        };
        if !message.is_empty() {
            parts.push(message);
        }
    }
    parts.join("\n\n")
}

/// Says why these steps make no history, so that the dialog can say it before anything starts.
pub fn problem_of_steps(steps: &[HistoryStep]) -> Option<&'static str> {
    let mut kept = steps.iter().filter(|step| step.kind != StepKind::Drop);
    match kept.next() {
        Some(step) if step.joins_previous() => Some(
            "The first commit cannot be squashed, because there is no commit before it. Move it down, or pick it.",
        ),
        _ => None,
    }
}

/// What a commit is made of, apart from its files.
struct RawCommit {
    author_name: String,
    author_email: String,
    /// Seconds and the time zone, as Git writes them.
    author_date: String,
    message: Vec<u8>,
}

struct CommitRange {
    /// `None` when the range starts with the first commit of the repository.
    base: Option<String>,
    commits: HashMap<String, RangeCommit>,
}

struct RangeCommit {
    tree: String,
    parent: Option<String>,
}

/// Where the new commits have got to.
#[derive(Clone, PartialEq, Eq)]
struct Place {
    commit: String,
    tree: String,
}

enum Merged {
    Tree(String),
    /// A conflict, or a Git that cannot merge without a working tree.
    NeedsWorkingTree,
}

struct Writer<'a> {
    git: &'a GitBinary,
    environment: &'a HashMap<String, String>,
    feather_git: &'a FeatherGit,
    is_signed: bool,
    /// A commit without files, for what is before the first commit.
    nothing: Option<Place>,
}

impl FeatherGit {
    /// Without a language some messages, which are read below, would be translated.
    fn history_git(
        &self,
        environment: &HashMap<String, String>,
    ) -> (GitBinary, HashMap<String, String>) {
        let mut environment = environment.clone();
        environment.remove("GIT_INDEX_FILE");
        environment.insert("LANGUAGE".into(), "en".into());
        (self.git(&environment, None), environment)
    }

    pub async fn editable_history(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<EditableHistory> {
        let (git, _) = self.history_git(environment);
        let mut history = EditableHistory {
            branch: checked_out_branch(&git).await?,
            head: head(&git).await?,
            unfinished: self.unfinished_operation(),
            is_trusted: self.is_trusted,
            ..EditableHistory::default()
        };
        if history.head.is_none() {
            return Ok(history);
        }
        let most = format!("--max-count={MOST_EDITABLE_COMMITS}");
        let output = run(
            &git,
            &[
                "log",
                "-z",
                "--topo-order",
                "--encoding=UTF-8",
                "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%ct%x1f%B",
                &most,
                "HEAD",
                "--not",
                "--remotes",
            ],
            None,
        )
        .await?;
        for record in records(&output) {
            let fields: Vec<String> = record
                .splitn(6, |byte| *byte == FIELD_SEPARATOR as u8)
                .map(decoded)
                .collect();
            let [sha, parents, author_name, author_email, timestamp, message] = fields.as_slice()
            else {
                bail!("Git listed a commit in an unknown form");
            };
            let sha = sha.trim().to_string();
            if history.merge.is_some() {
                history.below_merge.insert(sha);
                continue;
            }
            let mut parents = parents.split_whitespace();
            let parent = parents.next().map(str::to_string);
            if parents.next().is_some() {
                history.merge = Some(sha);
                continue;
            }
            history.commits.push(HistoryCommit {
                sha,
                parent,
                author_name: author_name.to_string(),
                author_email: author_email.to_string(),
                timestamp: timestamp.parse().context("a commit has no date")?,
                message: message.trim_end().to_string(),
            });
        }
        Ok(history)
    }

    /// Makes the commits again as `edit` says, and moves the branch to them.
    pub async fn edit_history(
        &self,
        edit: HistoryEdit,
        environment: &HashMap<String, String>,
    ) -> Result<HistoryOutcome> {
        let (git, environment) = self.history_git(environment);
        let history = self.checked_history(&edit.head, &environment).await?;
        ensure_no_unmerged_files(&git).await?;
        let mut steps = edit.steps;
        ensure_whole_range(&history, &steps)?;
        if let Some(problem) = problem_of_steps(&steps) {
            bail!(problem);
        }
        for step in &mut steps {
            if let Some(message) = &mut step.message {
                *message = cleaned(&git, message).await?;
            }
        }
        add_joined_messages(&history, &mut steps);

        let range = read_range(&git, steps.len()).await?;
        ensure!(
            range.base.is_some() || steps.iter().any(|step| step.kind != StepKind::Drop),
            "These are all commits of the repository. At least one has to stay."
        );
        let mut writer = Writer {
            git: &git,
            environment: &environment,
            feather_git: self,
            is_signed: signs_commits(&git).await?,
            nothing: None,
        };
        let has_stops = steps.iter().any(|step| step.kind == StepKind::Edit);
        let made = if has_stops {
            None
        } else {
            writer.make_commits(&range, &steps).await?
        };
        let Some((new_head, left_out)) = made else {
            return self
                .rebase_with_git(&git, &history, &range, &steps, &edit.head, edit.reason)
                .await;
        };
        if new_head == edit.head {
            return Ok(HistoryOutcome::Unchanged);
        }

        let mut change = HistoryChange {
            branch: history.branch,
            moves_files: tree_of(&git, &new_head).await? != tree_of(&git, &edit.head).await?,
            previous: edit.head,
            current: new_head,
            reason: edit.reason,
            left_out,
            warning: None,
        };
        change.warning = self
            .move_branch(
                &git,
                &change.previous,
                &change.current,
                &change.reason,
                change.moves_files,
            )
            .await?;
        Ok(HistoryOutcome::Changed(change))
    }

    /// Takes the last commit back. Its changes stay in the files and in Git's index.
    pub async fn undo_last_commit(
        &self,
        sha: &str,
        environment: &HashMap<String, String>,
    ) -> Result<(HistoryChange, Vec<RepoPath>)> {
        let (git, environment) = self.history_git(environment);
        let current_head = head(&git).await?;
        ensure!(
            current_head.as_deref() == Some(sha),
            "Only the last commit of the current branch can be undone."
        );
        let history = self.checked_history(sha, &environment).await?;
        let commit = editable_commit(&history, sha)?;
        let parent = commit
            .parent
            .clone()
            .context("The first commit of a repository cannot be undone.")?;
        let paths = self
            .files_of_last_commit(&environment)
            .await?
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        let change = HistoryChange {
            branch: history.branch.clone(),
            previous: sha.to_string(),
            current: parent,
            reason: format!("undo commit {} {}", commit.short_sha(), commit.subject()),
            moves_files: false,
            left_out: Vec::new(),
            warning: None,
        };
        self.move_branch(
            &git,
            &change.previous,
            &change.current,
            &change.reason,
            false,
        )
        .await?;
        Ok((change, paths))
    }

    /// The files that a commit changed.
    pub async fn changed_paths(
        &self,
        sha: &str,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<RepoPath>> {
        let (git, _) = self.history_git(environment);
        let output = run(
            &git,
            &[
                "diff-tree",
                "--root",
                "--no-commit-id",
                "--name-only",
                "--no-renames",
                "-r",
                "-z",
                &format!("{sha}^{{commit}}"),
            ],
            None,
        )
        .await?;
        records(&output)
            .map(|path| RepoPath::new(&String::from_utf8_lossy(path)))
            .collect()
    }

    /// Takes the changes of these files out of a commit and puts them into a new one after it.
    pub async fn extract_from_commit(
        &self,
        sha: &str,
        paths: &[RepoPath],
        message: &str,
        expected_head: &str,
        environment: &HashMap<String, String>,
    ) -> Result<HistoryChange> {
        let (git, environment) = self.history_git(environment);
        let history = self.checked_history(expected_head, &environment).await?;
        let commit = editable_commit(&history, sha)?;
        let message = cleaned(&git, message).await?;
        let mut writer = Writer {
            git: &git,
            environment: &environment,
            feather_git: self,
            is_signed: signs_commits(&git).await?,
            nothing: None,
        };
        let parent = match &commit.parent {
            Some(parent) => parent.clone(),
            None => writer.nothing().await?.tree,
        };

        // From the commit to its parent, so that the files are listed as they were before it.
        let differences = run(
            &git,
            &[
                "diff-tree",
                "-r",
                "--raw",
                "--no-renames",
                "--no-abbrev",
                "-z",
                &format!("{sha}^{{tree}}"),
                &format!("{parent}^{{tree}}"),
            ],
            None,
        )
        .await?;
        let chosen: HashSet<&[u8]> = paths
            .iter()
            .map(|path| path.as_unix_str().as_bytes())
            .collect();
        let mut entries = Vec::new();
        let mut chosen_count = 0;
        let mut stays_count = 0;
        for change in raw_changes(&differences)? {
            if chosen.contains(change.path) {
                chosen_count += 1;
                push_entry(&mut entries, change.new_mode, change.new_sha, change.path);
            } else {
                stays_count += 1;
            }
        }
        ensure!(
            chosen_count > 0,
            "Choose the files for the new commit first."
        );
        ensure!(
            stays_count > 0,
            "Leave at least one file in the commit. It would be empty otherwise."
        );

        let index_path = self
            .git_directory
            .join(format!("feather-history-{}.index", Uuid::new_v4()));
        let _temporary_files = TemporaryFiles(vec![
            index_path.clone(),
            index_path.with_extension("index.lock"),
        ]);
        let index_git = self.git(&environment, Some(&index_path));
        run(&index_git, &["read-tree", sha], None).await?;
        run(
            &index_git,
            &["update-index", "-z", "--index-info"],
            Some(&entries),
        )
        .await?;
        let remaining_tree = text(&index_git, &["write-tree"], None).await?;

        let old = read_raw_commit(&git, sha).await?;
        let remaining = writer
            .write(&remaining_tree, commit.parent.as_deref(), &old)
            .await?;
        let extracted = RawCommit {
            message: message.into_bytes(),
            ..old
        };
        let mut new_head = writer
            .write(&tree_of(&git, sha).await?, Some(&remaining), &extracted)
            .await?;
        for follower in history
            .commits
            .iter()
            .rev()
            .skip_while(|commit| commit.sha != sha)
            .skip(1)
        {
            let raw = read_raw_commit(&git, &follower.sha).await?;
            let tree = tree_of(&git, &follower.sha).await?;
            new_head = writer.write(&tree, Some(&new_head), &raw).await?;
        }

        let change = HistoryChange {
            branch: history.branch.clone(),
            previous: expected_head.to_string(),
            current: new_head,
            reason: format!("extract from {} {}", commit.short_sha(), commit.subject()),
            moves_files: false,
            left_out: Vec::new(),
            warning: None,
        };
        self.move_branch(
            &git,
            &change.previous,
            &change.current,
            &change.reason,
            false,
        )
        .await?;
        Ok(change)
    }

    /// Moves the branch back to where it was. The answer is what the user has to look after.
    pub async fn undo_history_change(
        &self,
        change: &HistoryChange,
        environment: &HashMap<String, String>,
    ) -> Result<Option<String>> {
        let (git, _) = self.history_git(environment);
        ensure!(self.is_trusted, NOT_TRUSTED);
        if let Some(operation) = self.unfinished_operation() {
            bail!("Finish the {} first.", operation.name());
        }
        ensure!(
            head(&git).await?.as_ref() == Some(&change.current)
                && checked_out_branch(&git).await? == change.branch,
            "The branch has changed since then, so this cannot be undone. The commits from before are still there, at {}.",
            change.previous.get(..8).unwrap_or(change.previous.as_str())
        );
        ensure_no_unmerged_files(&git).await?;
        self.move_branch(
            &git,
            &change.current,
            &change.previous,
            &format!("take back: {}", change.reason),
            change.moves_files,
        )
        .await
    }

    /// The commit that a hash, a branch or a tag stands for. An error when the log cannot show it.
    pub async fn commit_in_log(
        &self,
        name: &str,
        environment: &HashMap<String, String>,
    ) -> Result<String> {
        let name = name.trim();
        ensure!(!name.is_empty(), "Enter a hash, a branch or a tag.");
        let (git, _) = self.history_git(environment);
        let missing = || format!("{name} is no commit, branch or tag of this repository.");
        ensure!(!name.starts_with('-'), missing());
        let sha = text(
            &git,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{name}^{{commit}}"),
            ],
            None,
        )
        .await
        .map_err(|_| anyhow::anyhow!(missing()))?;
        let reference = text(
            &git,
            &[
                "for-each-ref",
                "--count=1",
                "--format=%(refname)",
                "--contains",
                &sha,
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ],
            None,
        )
        .await?;
        let is_listed = !reference.is_empty()
            || git
                .build_command(&["merge-base", "--is-ancestor", sha.as_str(), "HEAD"])
                .output()
                .await?
                .status
                .success();
        ensure!(
            is_listed,
            "{name} is in no branch or tag, so the log does not show it."
        );
        Ok(sha)
    }

    /// The address that Git writes into the commits of this repository.
    pub async fn own_email(&self, environment: &HashMap<String, String>) -> Result<Option<String>> {
        let (git, _) = self.history_git(environment);
        let email = text(&git, &["config", "--default=", "--get", "user.email"], None).await?;
        Ok((!email.is_empty()).then_some(email))
    }

    async fn checked_history(
        &self,
        expected_head: &str,
        environment: &HashMap<String, String>,
    ) -> Result<EditableHistory> {
        let history = self.editable_history(environment).await?;
        ensure!(history.is_trusted, NOT_TRUSTED);
        if let Some(operation) = history.unfinished {
            bail!("Finish the {} first.", operation.name());
        }
        ensure!(history.head.as_deref() == Some(expected_head), BRANCH_MOVED);
        Ok(history)
    }

    /// Moves the files, Git's index and the branch from one commit to another. Uncommitted changes
    /// stay where they are. When they are in the way, they wait in a stash meanwhile.
    async fn move_branch(
        &self,
        git: &GitBinary,
        from: &str,
        to: &str,
        reason: &str,
        moves_files: bool,
    ) -> Result<Option<String>> {
        if !moves_files {
            move_reference(git, from, to, reason).await?;
            return Ok(None);
        }
        refresh_index(git).await;
        let Err(error) = self.move_files(git, from, to).await else {
            return self.finish_move(git, from, to, reason).await.map(|()| None);
        };
        if !is_about_uncommitted_changes(&error) {
            return Err(error);
        }

        let Some(stash) = self.set_aside(git, reason).await? else {
            bail!(
                "These files are not in Git and would be overwritten. Move them away first:\n{}",
                quoted_names(&error).join("\n")
            );
        };
        let moved = match self.move_files(git, from, to).await {
            Ok(()) => self.finish_move(git, from, to, reason).await,
            Err(error) => Err(error),
        };
        let restored = self.bring_back(git, &stash).await;
        match (moved, restored) {
            (Ok(()), Ok(warning)) => Ok(warning),
            (Ok(()), Err(error)) => Ok(Some(format!(
                "Your uncommitted changes are still in the stash \"{}\": {error:#}",
                stash_title(reason)
            ))),
            (Err(error), Ok(None)) => Err(error),
            (Err(error), Ok(Some(warning))) => Err(error.context(ChangesAreAside(warning))),
            (Err(error), Err(restore_error)) => Err(error.context(ChangesAreAside(format!(
                "Your uncommitted changes are in the stash \"{}\": {restore_error:#}",
                stash_title(reason)
            )))),
        }
    }

    async fn finish_move(&self, git: &GitBinary, from: &str, to: &str, reason: &str) -> Result<()> {
        let Err(error) = move_reference(git, from, to, reason).await else {
            return Ok(());
        };
        self.move_files(git, to, from)
            .await
            .context("The files could not be put back")?;
        Err(error)
    }

    /// Like a checkout: Git refuses when it would overwrite something that is not committed.
    async fn move_files(&self, git: &GitBinary, from: &str, to: &str) -> Result<()> {
        let new_files = changed_files(git, &["--diff-filter=A", from, to]).await?;
        self.ensure_no_file_in_the_way(git, &new_files).await?;
        self.run_with_index_lock(git, &["read-tree", "-m", "-u", from, to])
            .await?;
        Ok(())
    }

    /// Git overwrites a file that it ignores without a word. So the files that it does not track are
    /// looked up at the places of `paths`, before anything changes.
    pub(in crate::repository) async fn ensure_no_file_in_the_way(
        &self,
        git: &GitBinary,
        paths: &BTreeSet<String>,
    ) -> Result<()> {
        let mut occupied = BTreeSet::new();
        for path in paths {
            occupied.extend(self.occupied_place(path).await);
        }
        let occupied: Vec<&str> = occupied.into_iter().collect();
        let mut files = BTreeSet::new();
        for places in occupied.chunks(MAXIMUM_PATH_ARGUMENTS) {
            let mut arguments = vec!["--literal-pathspecs", "ls-files", "--others", "-z", "--"];
            arguments.extend(places.iter().copied());
            let output = run(git, &arguments, None).await?;
            files.extend(records(&output).map(decoded));
        }
        ensure!(
            files.is_empty(),
            "These files are not in Git and would be overwritten. Move them away first:\n{}",
            files.into_iter().collect::<Vec<_>>().join("\n")
        );
        Ok(())
    }

    /// What is on the disk where a file would be written: something with the same name, or a file
    /// where one of its folders has to be.
    async fn occupied_place<'a>(&self, path: &'a str) -> Option<&'a str> {
        let folders = path.match_indices('/').map(|(end, _)| end);
        for end in folders.chain([path.len()]) {
            let place = path.get(..end)?;
            let metadata = smol::fs::symlink_metadata(self.working_directory.join(place))
                .await
                .ok()?;
            if !metadata.is_dir() || end == path.len() {
                return Some(place);
            }
        }
        None
    }

    /// Another program can hold the lock of the index for a moment.
    async fn run_with_index_lock(&self, git: &GitBinary, arguments: &[&str]) -> Result<()> {
        let lock = self.git_directory.join("index.lock");
        for _ in 1..INDEX_LOCK_ATTEMPTS {
            if !lock.exists() {
                break;
            }
            self.executor.timer(INDEX_LOCK_DELAY).await;
        }
        run(git, arguments, None).await?;
        Ok(())
    }

    /// Puts the uncommitted changes into a stash. `None` when there are none that Git knows of.
    async fn set_aside(&self, git: &GitBinary, reason: &str) -> Result<Option<String>> {
        let before = last_stash(git).await?;
        let title = stash_title(reason);
        let pushed = self
            .run_with_index_lock(git, &["stash", "push", "--quiet", "--message", &title])
            .await;
        let stash = last_stash(git)
            .await?
            .filter(|after| before.as_ref() != Some(after));
        match pushed {
            Ok(()) => Ok(stash),
            Err(error) if stash.is_some() => Err(error.context(half_stashed(&title))),
            Err(error) => Err(error),
        }
    }

    /// The answer is what the user has to look after.
    async fn bring_back(&self, git: &GitBinary, stash: &str) -> Result<Option<String>> {
        ensure!(
            last_stash(git).await?.as_deref() == Some(stash),
            "another stash was made meanwhile"
        );
        let with_index = git
            .build_command(&["stash", "pop", "--index", "--quiet"])
            .output()
            .await?;
        if with_index.status.success() {
            return Ok(None);
        }
        let fits_only_unstaged =
            String::from_utf8_lossy(&with_index.stderr).contains("Try without --index");
        // What is staged of such a file is nowhere but in the stash.
        let partly_staged = if fits_only_unstaged {
            let index = format!("{stash}^2");
            let staged = changed_files(git, &[&format!("{stash}^1"), &index]).await?;
            let unstaged = changed_files(git, &[&index, stash]).await?;
            staged.intersection(&unstaged).cloned().collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let output = if fits_only_unstaged {
            let command = if partly_staged.is_empty() {
                "pop"
            } else {
                "apply"
            };
            git.build_command(&["stash", command, "--quiet"])
                .output()
                .await?
        } else {
            with_index
        };
        if output.status.success() {
            return Ok((!partly_staged.is_empty()).then(|| {
                format!(
                    "Your uncommitted changes are back, but what was staged of these files does not fit the new commits, so nothing is staged any more:\n{}\n\nThe staged version is still in the stash.",
                    partly_staged.join("\n")
                )
            }));
        }
        let conflicts = unmerged_files(git).await?;
        ensure!(
            !conflicts.is_empty(),
            GitBinaryCommandError {
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
                status: output.status,
            }
        );
        Ok(Some(format!(
            "Your uncommitted changes are back, but they conflict with the new commits in:\n{}\n\nA copy of them is still in the stash.",
            conflicts.into_iter().collect::<Vec<_>>().join("\n")
        )))
    }

    /// Git's own rebase with a list of Feather's. The list and the messages are objects in Git's
    /// store, so that they are there as long as the rebase waits, and nobody has to delete them.
    async fn rebase_with_git(
        &self,
        git: &GitBinary,
        history: &EditableHistory,
        range: &CommitRange,
        steps: &[HistoryStep],
        previous: &str,
        reason: String,
    ) -> Result<HistoryOutcome> {
        // Git writes the files of every commit on the way, also of those that come and go.
        let revisions = match &range.base {
            Some(base) => format!("{base}..{previous}"),
            None => previous.to_string(),
        };
        let written = run(
            git,
            &[
                "-c",
                "log.showRoot=true",
                "log",
                "--format=",
                "--name-only",
                "--no-renames",
                "-z",
                &revisions,
                "--",
            ],
            None,
        )
        .await?;
        self.ensure_no_file_in_the_way(git, &records(&written).map(decoded).collect())
            .await?;

        // The stash of a rebase comes back without what was staged.
        let staged = changed_files(git, &["--cached"]).await?;
        let unstaged = changed_files(git, &[]).await?;
        let partly_staged: Vec<&str> = staged.intersection(&unstaged).map(String::as_str).collect();
        ensure!(
            partly_staged.is_empty(),
            "This needs Git's rebase, and that would forget which part of the changes in these files is staged. Commit, stash or unstage them first:\n{}",
            partly_staged.join("\n")
        );

        let mut todo = String::new();
        for group in groups_of(steps) {
            let Some((first, followers)) = group.split_first() else {
                continue;
            };
            let command = match first.kind {
                StepKind::Drop => "drop",
                // A stop after the new message is written, because an amended commit would get the
                // old one.
                StepKind::Edit if first.message.is_none() => "edit",
                _ => "pick",
            };
            todo.push_str(&format!("{command} {}\n", first.sha));
            for follower in followers {
                todo.push_str(&format!("fixup {}\n", follower.sha));
            }
            if let Some(message) = &first.message {
                let message = store_blob(git, message.as_bytes()).await?;
                let mark = mark_of(git, &first.sha).await?;
                todo.push_str(&format!(
                    // The user can skip the commit, and then the message is for no other one.
                    "exec test \"$(git log --max-count=1 --format='{MARK_FORMAT}' | git hash-object --stdin)\" != {mark} || git cat-file blob {message} | git -c {WRITES_UTF_8} commit --amend --quiet --allow-empty --no-verify --cleanup=whitespace -F -\n"
                ));
                if first.kind == StepKind::Edit {
                    todo.push_str("break\n");
                }
            }
        }
        let todo = store_blob(git, todo.as_bytes()).await?;

        let mut arguments = vec![
            "-c",
            // A message that could not be written must not be forgotten.
            "rebase.rescheduleFailedExec=true",
            "-c",
            // The list names every commit. One that it does not have was made in the last moment.
            "rebase.missingCommitsCheck=error",
            "rebase",
            "--interactive",
            "--autostash",
            "--no-autosquash",
            "--empty=drop",
        ];
        arguments.push(range.base.as_deref().unwrap_or("--root"));
        ensure!(head(git).await?.as_deref() == Some(previous), BRANCH_MOVED);
        let output = git
            .build_command(&arguments)
            // Git gives this command to a shell, with the name of its own list at the end.
            .env("GIT_SEQUENCE_EDITOR", format!("git cat-file blob {todo} >"))
            .env("GIT_EDITOR", ":")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .output()
            .await
            .context("starting Git")?;
        let printed = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success()
            && let Some(warning) = self.bring_back_autostash(git).await?
        {
            bail!("{}\n\n{warning}", readable(&printed));
        }
        // Git also ends without an error when it stops for an edit.
        if self.unfinished_operation() == Some(UnfinishedOperation::Rebase) {
            return Ok(HistoryOutcome::Stopped {
                previous: previous.to_string(),
                message: if output.status.success() {
                    STOPPED_TO_EDIT.into()
                } else {
                    readable(&printed)
                },
            });
        }
        ensure!(
            output.status.success(),
            GitBinaryCommandError {
                stdout: String::new(),
                stderr: readable(&printed),
                status: output.status,
            }
        );
        let current = head(git).await?.context(BRANCH_MOVED)?;
        let warning = printed.contains("resulted in conflicts").then(|| {
            "Your uncommitted changes conflict with the new commits. They are in a stash with the name \"autostash\"."
                .to_string()
        });
        if current == previous && warning.is_none() {
            return Ok(HistoryOutcome::Unchanged);
        }
        Ok(HistoryOutcome::Changed(HistoryChange {
            branch: history.branch.clone(),
            moves_files: tree_of(git, &current).await? != tree_of(git, previous).await?,
            previous: previous.to_string(),
            current,
            reason,
            left_out: Vec::new(),
            warning,
        }))
    }

    /// Before version 2.47 Git leaves the uncommitted changes in a file of its own when a hook
    /// refuses the rebase, and that also looks like a rebase that waits.
    async fn bring_back_autostash(&self, git: &GitBinary) -> Result<Option<String>> {
        let folder = self.git_directory.join("rebase-merge");
        if folder.join("head-name").exists() {
            return Ok(None);
        }
        let stash = match smol::fs::read_to_string(folder.join("autostash")).await {
            Ok(stash) => stash,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("The uncommitted changes cannot be found"),
        };
        // This puts them into the list of the stashes.
        run(git, &["rebase", "--quit"], None).await?;
        self.bring_back(git, stash.trim())
            .await
            .context("Your uncommitted changes are in the stash \"autostash\"")
    }

    /// What a rebase that had stopped has done by now, so that it can still be taken back. `None`
    /// also when the branch got something else afterwards, because that would be lost.
    pub async fn finished_rebase(
        &self,
        previous: &str,
        environment: &HashMap<String, String>,
    ) -> Result<Option<HistoryChange>> {
        let (git, _) = self.history_git(environment);
        if self.unfinished_operation().is_some() {
            return Ok(None);
        }
        let Some(current) = head(&git).await? else {
            return Ok(None);
        };
        let Some(branch) = checked_out_branch(&git).await? else {
            return Ok(None);
        };
        // A rebase moves the branch once, at its end.
        let moves = text(
            &git,
            &[
                "reflog",
                "show",
                "--max-count=2",
                "--format=%H%x1f%gs",
                &format!("refs/heads/{branch}"),
                "--",
            ],
            None,
        )
        .await?;
        let moves: Vec<(&str, &str)> = moves
            .lines()
            .filter_map(|line| line.split_once(FIELD_SEPARATOR))
            .collect();
        let is_finished_rebase = matches!(
            moves.as_slice(),
            [(after, reason), (before, _)]
                if *after == current
                    && *before == previous
                    && reason
                        .split_once(':')
                        .is_some_and(|(action, _)| action.ends_with("(finish)"))
        );
        if !is_finished_rebase || current == previous {
            return Ok(None);
        }
        Ok(Some(HistoryChange {
            branch: Some(branch),
            moves_files: tree_of(&git, &current).await? != tree_of(&git, previous).await?,
            previous: previous.to_string(),
            current,
            reason: "rebase".into(),
            left_out: Vec::new(),
            warning: None,
        }))
    }
}

impl Writer<'_> {
    /// The new last commit and the first lines of the commits that brought nothing. `None` when a
    /// working tree is needed.
    async fn make_commits(
        &mut self,
        range: &CommitRange,
        steps: &[HistoryStep],
    ) -> Result<Option<(String, Vec<String>)>> {
        let mut tip = match &range.base {
            Some(base) => Some(Place {
                commit: base.clone(),
                tree: tree_of(self.git, base).await?,
            }),
            None => None,
        };
        let mut left_out = Vec::new();
        for group in groups_of(steps) {
            let Some((first, followers)) = group.split_first() else {
                continue;
            };
            if first.kind == StepKind::Drop {
                continue;
            }
            let is_plain = followers.is_empty() && first.message.is_none();
            let own = range.commits.get(&first.sha).context(BRANCH_MOVED)?;
            if is_plain && own.parent.as_ref() == tip.as_ref().map(|tip| &tip.commit) {
                tip = Some(Place {
                    commit: first.sha.clone(),
                    tree: own.tree.clone(),
                });
                continue;
            }

            let mut place = match &tip {
                Some(tip) => tip.clone(),
                None => self.nothing().await?,
            };
            let tree_before = place.tree.clone();
            let mut brings_nothing = false;
            for (index, step) in group.iter().enumerate() {
                if index > 0 {
                    // Git merges commits, not trees. This one is never part of a branch.
                    place.commit = self.passing_commit(&place).await?;
                }
                let own = range.commits.get(&step.sha).context(BRANCH_MOVED)?;
                let before = match &own.parent {
                    Some(parent) => Place {
                        commit: parent.clone(),
                        tree: match range.commits.get(parent) {
                            Some(parent) => parent.tree.clone(),
                            None => tree_of(self.git, parent).await?,
                        },
                    },
                    None => self.nothing().await?,
                };
                if before.tree == place.tree {
                    place.tree = own.tree.clone();
                } else {
                    let merged =
                        merge_without_files(self.git, &before.commit, &place.commit, &step.sha)
                            .await?;
                    match merged {
                        Merged::Tree(tree) => place.tree = tree,
                        Merged::NeedsWorkingTree => return Ok(None),
                    }
                }
                brings_nothing = place.tree == tree_before && own.tree != before.tree;
            }
            if is_plain && brings_nothing {
                left_out.push(subject_of(self.git, &first.sha).await?);
                continue;
            }

            let mut commit = read_raw_commit(self.git, &first.sha).await?;
            if let Some(message) = &first.message {
                commit.message = message.clone().into_bytes();
            }
            let parent = tip.as_ref().map(|tip| tip.commit.as_str());
            place.commit = self.write(&place.tree, parent, &commit).await?;
            tip = Some(place);
        }
        let tip = tip.context("At least one commit has to stay.")?;
        Ok(Some((tip.commit, left_out)))
    }

    async fn passing_commit(&self, place: &Place) -> Result<String> {
        text(
            self.git,
            &[
                "commit-tree",
                &place.tree,
                "-p",
                &place.commit,
                "-m",
                "a step of a rebase",
            ],
            None,
        )
        .await
    }

    async fn nothing(&mut self) -> Result<Place> {
        if let Some(nothing) = &self.nothing {
            return Ok(nothing.clone());
        }
        let tree = text(
            self.git,
            &["hash-object", "-t", "tree", "-w", "--stdin"],
            Some(b""),
        )
        .await?;
        let commit = text(self.git, &["commit-tree", &tree, "-m", "nothing"], None).await?;
        let nothing = Place { commit, tree };
        self.nothing = Some(nothing.clone());
        Ok(nothing)
    }

    async fn write(&self, tree: &str, parent: Option<&str>, commit: &RawCommit) -> Result<String> {
        let mut environment = self.environment.clone();
        for (name, value) in [
            ("GIT_AUTHOR_NAME", commit.author_name.clone()),
            ("GIT_AUTHOR_EMAIL", commit.author_email.clone()),
            // The sign says that these are seconds and not, for example, a year.
            ("GIT_AUTHOR_DATE", format!("@{}", commit.author_date)),
        ] {
            environment.insert(name.to_string(), value);
        }
        let git = self.feather_git.git(&environment, None);
        let mut arguments = vec!["-c", WRITES_UTF_8, "commit-tree", tree];
        if let Some(parent) = parent {
            arguments.extend(["-p", parent]);
        }
        if self.is_signed {
            arguments.push("-S");
        }
        arguments.extend(["-F", "-"]);
        text(&git, &arguments, Some(&commit.message)).await
    }
}

/// Each commit of the result with the steps that become a part of it. A dropped commit is alone.
fn groups_of(steps: &[HistoryStep]) -> Vec<Vec<&HistoryStep>> {
    let mut groups: Vec<Vec<&HistoryStep>> = Vec::new();
    let mut open = None;
    for step in steps {
        if step.joins_previous()
            && let Some(group) = open.and_then(|index: usize| groups.get_mut(index))
        {
            group.push(step);
            continue;
        }
        if step.kind != StepKind::Drop {
            open = Some(groups.len());
        }
        groups.push(vec![step]);
    }
    groups
}

/// A squash without a message of the user gets the messages of its commits.
fn add_joined_messages(history: &EditableHistory, steps: &mut [HistoryStep]) {
    let mut new_messages = Vec::new();
    for group in groups_of(steps) {
        let Some((first, followers)) = group.split_first() else {
            continue;
        };
        if first.message.is_some() || !followers.iter().any(|step| step.kind == StepKind::Squash) {
            continue;
        }
        let message = joined_message(
            group
                .iter()
                .filter(|step| step.kind != StepKind::Fixup)
                .filter_map(|step| Some(history.commit(&step.sha)?.message.as_str())),
        );
        new_messages.push((first.sha.clone(), message));
    }
    for (sha, message) in new_messages {
        if let Some(step) = steps.iter_mut().find(|step| step.sha == sha) {
            step.message = Some(message);
        }
    }
}

fn editable_commit<'a>(history: &'a EditableHistory, sha: &str) -> Result<&'a HistoryCommit> {
    if let Some(refusal) = history.refusal(sha) {
        bail!(refusal);
    }
    history.commit(sha).context(BRANCH_MOVED)
}

/// Every commit from the oldest on has to be there once. A missing one would be lost silently.
fn ensure_whole_range(history: &EditableHistory, steps: &[HistoryStep]) -> Result<()> {
    ensure!(!steps.is_empty(), "There is nothing to do.");
    for step in steps {
        editable_commit(history, &step.sha)?;
    }
    let given: BTreeSet<&str> = steps.iter().map(|step| step.sha.as_str()).collect();
    let expected: BTreeSet<&str> = history
        .commits
        .iter()
        .take(steps.len())
        .map(|commit| commit.sha.as_str())
        .collect();
    ensure!(
        given.len() == steps.len() && given == expected,
        BRANCH_MOVED
    );
    Ok(())
}

async fn read_range(git: &GitBinary, count: usize) -> Result<CommitRange> {
    let output = text(
        git,
        &[
            "log",
            "--topo-order",
            "--format=%H%x1f%T%x1f%P",
            &format!("--max-count={count}"),
            "HEAD",
        ],
        None,
    )
    .await?;
    let mut commits = HashMap::default();
    let mut base = None;
    for line in output.lines() {
        let mut fields = line.split(FIELD_SEPARATOR);
        let (Some(sha), Some(tree), Some(parents)) = (fields.next(), fields.next(), fields.next())
        else {
            bail!("Git listed a commit in an unknown form");
        };
        let parent = parents.split_whitespace().next().map(str::to_string);
        // The last one is the oldest.
        base = parent.clone();
        commits.insert(
            sha.to_string(),
            RangeCommit {
                tree: tree.to_string(),
                parent,
            },
        );
    }
    Ok(CommitRange { base, commits })
}

async fn text(git: &GitBinary, arguments: &[&str], input: Option<&[u8]>) -> Result<String> {
    let output = run(git, arguments, input).await?;
    Ok(String::from_utf8(output)?.trim().to_string())
}

async fn tree_of(git: &GitBinary, commit: &str) -> Result<String> {
    text(git, &["rev-parse", &format!("{commit}^{{tree}}")], None).await
}

async fn subject_of(git: &GitBinary, commit: &str) -> Result<String> {
    let subject = run(
        git,
        &[
            "log",
            "--max-count=1",
            "--encoding=UTF-8",
            "--format=%s",
            commit,
            "--",
        ],
        None,
    )
    .await?;
    Ok(decoded(subject.trim_ascii()))
}

/// Git stores any bytes. Those that are no UTF-8 it takes for Latin-1, too.
fn decoded(bytes: &[u8]) -> String {
    match str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

/// The names of the files that `git diff` finds with these arguments.
async fn changed_files(git: &GitBinary, compared: &[&str]) -> Result<BTreeSet<String>> {
    let mut arguments = vec!["diff", "--name-only", "--no-renames", "-z"];
    arguments.extend(compared);
    arguments.push("--");
    let output = run(git, &arguments, None).await?;
    Ok(records(&output).map(decoded).collect())
}

async fn mark_of(git: &GitBinary, commit: &str) -> Result<String> {
    let format = format!("--format={MARK_FORMAT}");
    let mark = run(git, &["log", "--max-count=1", &format, commit, "--"], None).await?;
    text(git, &["hash-object", "--stdin"], Some(&mark)).await
}

async fn store_blob(git: &GitBinary, content: &[u8]) -> Result<String> {
    text(
        git,
        &["hash-object", "-w", "--no-filters", "--stdin"],
        Some(content),
    )
    .await
}

async fn cleaned(git: &GitBinary, message: &str) -> Result<String> {
    let message = run(git, &["stripspace"], Some(message.as_bytes())).await?;
    ensure!(!message.is_empty(), "Write a commit message first.");
    Ok(String::from_utf8(message)?)
}

async fn signs_commits(git: &GitBinary) -> Result<bool> {
    let answer = text(
        git,
        &[
            "config",
            "--type=bool",
            "--default=false",
            "--get",
            "commit.gpgSign",
        ],
        None,
    )
    .await?;
    Ok(answer == "true")
}

async fn checked_out_branch(git: &GitBinary) -> Result<Option<String>> {
    let output = git
        .build_command(&["symbolic-ref", "--quiet", "HEAD"])
        .output()
        .await?;
    let reference = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((output.status.success() && !reference.is_empty())
        .then(|| short_reference(&reference).to_string()))
}

/// Fails when the branch is not at `from` any more.
async fn move_reference(git: &GitBinary, from: &str, to: &str, reason: &str) -> Result<()> {
    let moved = run(git, &["update-ref", "-m", reason, "HEAD", to, from], None).await;
    if moved.is_err() && head(git).await?.as_deref() != Some(from) {
        bail!(BRANCH_MOVED);
    }
    moved?;
    Ok(())
}

async fn last_stash(git: &GitBinary) -> Result<Option<String>> {
    let output = git
        .build_command(&["rev-parse", "--verify", "--quiet", "refs/stash"])
        .output()
        .await?;
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok((output.status.success() && !sha.is_empty()).then_some(sha))
}

fn stash_title(reason: &str) -> String {
    format!("Uncommitted changes before: {reason}")
}

pub(super) async fn unmerged_files(git: &GitBinary) -> Result<BTreeSet<String>> {
    let output = run(git, &["diff", "--name-only", "--diff-filter=U", "-z"], None).await?;
    Ok(records(&output)
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

pub(super) async fn ensure_no_unmerged_files(git: &GitBinary) -> Result<()> {
    let files = unmerged_files(git).await?;
    ensure!(
        files.is_empty(),
        "Resolve the conflicts in these files first:\n{}",
        files.into_iter().collect::<Vec<_>>().join("\n")
    );
    Ok(())
}

fn is_about_uncommitted_changes(error: &anyhow::Error) -> bool {
    let error = format!("{error:#}");
    error.contains("would be overwritten by") || error.contains("not uptodate. Cannot merge")
}

/// The names that Git puts between single quotes, one in a line.
fn quoted_names(error: &anyhow::Error) -> Vec<String> {
    format!("{error:#}")
        .lines()
        .filter_map(|line| {
            let (_, rest) = line.split_once('\'')?;
            let (name, _) = rest.rsplit_once('\'')?;
            Some(name.to_string())
        })
        .collect()
}

/// Git's words without its progress and the hints for a terminal.
fn readable(printed: &str) -> String {
    let lines = printed
        .split(['\n', '\r'])
        .map(|line| line.trim_start_matches("\u{1b}[K").trim_end())
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("hint:")
                && !line.starts_with("Rebasing (")
                && !line.starts_with("Executing: ")
                && !line.starts_with("Created autostash")
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        "Git gave no reason".into()
    } else {
        lines.join("\n")
    }
}

/// Puts what changed from `base` to `theirs` into `ours`.
async fn merge_without_files(
    git: &GitBinary,
    base: &str,
    ours: &str,
    theirs: &str,
) -> Result<Merged> {
    const WRONG_USAGE: i32 = 129;

    let base = format!("--merge-base={base}");
    let output = git
        .build_command(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            base.as_str(),
            ours,
            theirs,
        ])
        .stdin(Stdio::null())
        .output()
        .await?;
    match output.status.code() {
        Some(0) => Ok(Merged::Tree(
            String::from_utf8(output.stdout)?.trim().to_string(),
        )),
        // An older Git does not know the options.
        Some(1 | WRONG_USAGE) => Ok(Merged::NeedsWorkingTree),
        _ => Err(GitBinaryCommandError {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            status: output.status,
        }
        .into()),
    }
}

async fn read_raw_commit(git: &GitBinary, commit: &str) -> Result<RawCommit> {
    let raw = run(git, &["cat-file", "commit", commit], None).await?;
    let end = raw
        .windows(2)
        .position(|bytes| bytes == b"\n\n")
        .context("Git's commit has no message")?;
    let headers = raw.get(..end).unwrap_or_default();
    let field = |name: &str| {
        headers
            .split(|byte| *byte == b'\n')
            .find_map(|line| line.strip_prefix(name.as_bytes())?.strip_prefix(b" "))
    };
    let author = decoded(field("author").context("Git's commit has no author")?);
    let raw_name_is_utf_8 = field("author").is_some_and(|author| str::from_utf8(author).is_ok());
    let mut message = raw.get(end + 2..).unwrap_or_default().to_vec();
    let mut converted_name = None;
    if field("encoding").is_some() {
        let converted = run(
            git,
            &[
                "log",
                "--max-count=1",
                "--encoding=UTF-8",
                "--format=format:%an%x00%B",
                commit,
                "--",
            ],
            None,
        )
        .await?;
        let mut fields = converted.splitn(2, |byte| *byte == 0);
        converted_name = fields.next().map(decoded);
        message = fields.next().unwrap_or_default().to_vec();
    }
    let (name, rest) = author
        .split_once('<')
        .context("the author has no address")?;
    let (email, date) = rest
        .rsplit_once('>')
        .context("the address of the author has no end")?;
    Ok(RawCommit {
        // On Windows Git writes names in UTF-8, whatever the encoding of the commit is.
        author_name: converted_name
            .filter(|_| name.is_ascii() || !raw_name_is_utf_8)
            .unwrap_or_else(|| name.trim().to_string()),
        author_email: email.to_string(),
        author_date: date.trim().to_string(),
        message,
    })
}
