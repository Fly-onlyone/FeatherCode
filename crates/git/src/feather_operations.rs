//! The Git commands behind the actions of the log window.
//!
//! A request and its response are plain data, so that a remote project sends them as they are.

use crate::{
    commit::{CommitDiffObject, CommitDiffObjectKind, parse_git_diff_raw},
    feather_log::is_ancestor,
    repository::{GitBinary, is_binary_content},
    status::StatusCode,
};
use anyhow::{Context as _, Result, anyhow, bail};
use collections::{HashMap, IndexMap};
use file_content::decode_text;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use util::command::Stdio;

/// More files than this are not compared: their whole text would have to be held in memory.
pub const MOST_COMPARED_FILES: usize = 2000;

/// What to do when a rebase stops at a commit that the user wants to edit.
pub const STOPPED_TO_EDIT: &str = "The rebase waits, so that you can edit this commit. Change the files, commit them with \"Amend\", and press Continue.";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitRequest {
    Run(GitOperation),
    StoppedOperation,
    ResetPreview {
        commit: String,
    },
    BranchDeletionPreview {
        name: String,
    },
    PushPreview {
        commit: String,
    },
    Tags,
    /// The files that any of the commits changed.
    ChangedFiles {
        commits: Vec<String>,
    },
    /// `to` is the files on disk when it is `None`.
    Compare {
        from: String,
        to: Option<String>,
    },
    /// The branches that were checked out last, the newest first.
    RecentBranches,
    /// The commit that a branch, a tag or a hash stands for.
    ResolveRevision {
        revision: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitResponse {
    Finished(OperationOutcome),
    StoppedOperation(Option<StoppedOperation>),
    ResetPreview(ResetPreview),
    BranchDeletionPreview(BranchDeletionPreview),
    PushPreview(PushPreview),
    Tags(Vec<String>),
    ChangedFiles(Vec<ChangedFile>),
    Comparison(Vec<ComparedFile>),
    RecentBranches(Vec<String>),
    Revision(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitOperation {
    /// `reference` is the full name of a local or a remote branch.
    CheckOutBranch {
        reference: String,
    },
    CheckOutCommit {
        commit: String,
    },
    CreateBranch {
        name: String,
        start: String,
        check_out: bool,
    },
    RenameBranch {
        name: String,
        new_name: String,
    },
    DeleteBranch {
        name: String,
        even_if_unmerged: bool,
    },
    /// Moves a branch that is not checked out to `reference`, when no commit is lost by it.
    FastForwardBranch {
        name: String,
        reference: String,
    },
    /// In this order.
    CherryPick {
        commits: Vec<String>,
    },
    /// In this order.
    Revert {
        commits: Vec<String>,
    },
    Reset {
        commit: String,
        mode: GitResetMode,
    },
    Merge {
        reference: String,
    },
    Rebase {
        onto: String,
    },
    MarkResolved {
        path: String,
    },
    Continue,
    Skip,
    Abort,
    /// A merge with the options of its dialog. `reference` is the name of a branch or a tag.
    MergeWith {
        reference: String,
        options: Vec<MergeOption>,
        message: Option<String>,
    },
    /// Rebases `branch`, or the current branch, from `upstream` onto `onto` or `upstream`.
    RebaseWith {
        upstream: String,
        onto: Option<String>,
        branch: Option<String>,
        options: Vec<RebaseOption>,
    },
    DeleteTag {
        name: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MergeOption {
    NoFastForward,
    FastForwardOnly,
    Squash,
    NoCommit,
    NoVerify,
    AllowUnrelatedHistories,
}

impl MergeOption {
    pub fn as_argument(self) -> &'static str {
        match self {
            Self::NoFastForward => "--no-ff",
            Self::FastForwardOnly => "--ff-only",
            Self::Squash => "--squash",
            Self::NoCommit => "--no-commit",
            Self::NoVerify => "--no-verify",
            Self::AllowUnrelatedHistories => "--allow-unrelated-histories",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RebaseOption {
    RebaseMerges,
    KeepEmpty,
    /// All commits of the branch, so there is no upstream.
    Root,
    UpdateRefs,
}

impl RebaseOption {
    pub fn as_argument(self) -> &'static str {
        match self {
            Self::RebaseMerges => "--rebase-merges",
            Self::KeepEmpty => "--keep-empty",
            Self::Root => "--root",
            Self::UpdateRefs => "--update-refs",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitResetMode {
    /// Only the branch moves.
    Soft,
    /// The branch and the index move, the files stay.
    Mixed,
    /// The files move too. Git refuses when one of them has uncommitted changes.
    Keep,
    /// The files move too, and uncommitted changes are lost.
    Hard,
}

impl GitResetMode {
    fn as_argument(self) -> &'static str {
        match self {
            Self::Soft => "--soft",
            Self::Mixed => "--mixed",
            Self::Keep => "--keep",
            Self::Hard => "--hard",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OperationOutcome {
    Done {
        /// What Git printed.
        message: String,
    },
    /// The operation waits in the middle, mostly because of conflicts.
    Stopped {
        operation: StoppedOperation,
        message: String,
    },
    /// Git changed nothing, because it would have overwritten these uncommitted files.
    WouldOverwrite { files: Vec<String>, message: String },
    /// "Continue" was asked for while these files still have conflicts.
    StillInConflict { files: Vec<String> },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoppedOperationKind {
    CherryPick,
    Revert,
    Merge,
    Rebase,
}

impl StoppedOperationKind {
    fn command(self) -> &'static str {
        match self {
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
            Self::Merge => "merge",
            Self::Rebase => "rebase",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoppedOperation {
    pub kind: StoppedOperationKind,
    /// The first line of the message of the commit it stopped at.
    pub commit: Option<String>,
    /// The commits after this one.
    pub remaining: usize,
    pub conflicted_files: Vec<String>,
    pub can_skip: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetPreview {
    /// The files whose uncommitted changes a hard reset throws away.
    pub lost_files: Vec<String>,
    /// How many commits leave the current branch.
    pub removed_commits: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchDeletionPreview {
    /// Merged into the current branch or into the branch it is pushed to.
    pub is_merged: bool,
    /// How many commits no other branch, no tag and no remote has.
    pub lost_commits: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PushPreview {
    Ready {
        branch: String,
        remote: String,
        remote_branch: String,
        commits: usize,
    },
    NoBranch,
    /// The branch has no remote branch yet.
    NoUpstream {
        branch: String,
    },
    NotInBranch {
        branch: String,
    },
    AlreadyPushed {
        upstream: String,
    },
    NotFastForward {
        upstream: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    /// What became of the file from before the oldest to after the newest of the commits.
    pub kind: ChangeKind,
    /// The commits that changed it, in the order they were asked for.
    pub commits: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparedFile {
    pub path: String,
    pub old_text: Option<String>,
    pub new_text: Option<String>,
    pub is_binary: bool,
}

struct CommandResult {
    succeeded: bool,
    stdout: String,
    stderr: String,
}

impl CommandResult {
    fn message(&self) -> String {
        plain_message(&self.stderr, &self.stdout)
    }

    fn success(self) -> Result<String> {
        if self.succeeded {
            Ok(self.stdout)
        } else {
            Err(anyhow!(self.message()))
        }
    }
}

/// Git's words without its progress and the hints for a terminal.
fn plain_message(stderr: &str, stdout: &str) -> String {
    let lines = stdout
        .split(['\n', '\r'])
        .chain(stderr.split(['\n', '\r']))
        .map(|line| line.trim_start_matches("\u{1b}[K").trim_end())
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("hint:")
                && !line.starts_with("Rebasing (")
                && !line.starts_with("warning: in the working copy of ")
        })
        .collect::<Vec<_>>();
    if lines.is_empty() {
        "Git gave no reason".into()
    } else {
        lines.join("\n")
    }
}

pub(crate) struct GitOperations {
    git: GitBinary,
    git_directory: PathBuf,
    working_directory: PathBuf,
    environment: Arc<HashMap<String, String>>,
}

impl GitOperations {
    pub(crate) fn new(
        git: GitBinary,
        git_directory: PathBuf,
        working_directory: PathBuf,
        environment: Arc<HashMap<String, String>>,
    ) -> Self {
        Self {
            git,
            git_directory,
            working_directory,
            environment,
        }
    }

    pub(crate) async fn answer(&self, request: GitRequest) -> Result<GitResponse> {
        Ok(match request {
            GitRequest::Run(operation) => GitResponse::Finished(self.run(operation).await?),
            GitRequest::StoppedOperation => {
                GitResponse::StoppedOperation(self.stopped_operation().await?)
            }
            GitRequest::ResetPreview { commit } => {
                GitResponse::ResetPreview(self.reset_preview(&commit).await?)
            }
            GitRequest::BranchDeletionPreview { name } => {
                GitResponse::BranchDeletionPreview(self.branch_deletion_preview(&name).await?)
            }
            GitRequest::PushPreview { commit } => {
                GitResponse::PushPreview(self.push_preview(&commit).await?)
            }
            GitRequest::Tags => GitResponse::Tags(self.tags().await?),
            GitRequest::ChangedFiles { commits } => {
                GitResponse::ChangedFiles(self.changed_files(&commits).await?)
            }
            GitRequest::Compare { from, to } => {
                GitResponse::Comparison(self.compare(&from, to.as_deref()).await?)
            }
            GitRequest::RecentBranches => {
                GitResponse::RecentBranches(self.recent_branches().await?)
            }
            GitRequest::ResolveRevision { revision } => {
                GitResponse::Revision(self.resolve_revision(&revision).await?)
            }
        })
    }

    async fn command(&self, arguments: &[&str]) -> Result<CommandResult> {
        let output = self
            .git
            .build_command(arguments)
            .envs(self.environment.iter())
            // Nobody can answer in a terminal. Git treats the editor ":" as one that keeps the text.
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":")
            .env("GIT_TERMINAL_PROMPT", "0")
            // Some messages are read below, so they must not be translated.
            .env("LANGUAGE", "en")
            .stdin(Stdio::null())
            .output()
            .await
            .context("starting Git")?;
        Ok(CommandResult {
            succeeded: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    async fn text(&self, arguments: &[&str]) -> Result<String> {
        let mut text = self.command(arguments).await?.success()?;
        text.truncate(text.trim_end().len());
        Ok(text)
    }

    async fn count(&self, arguments: &[&str]) -> Result<usize> {
        let text = self.text(arguments).await?;
        text.parse()
            .with_context(|| format!("Git answered {text:?} instead of a number"))
    }

    async fn nul_separated(&self, arguments: &[&str]) -> Result<Vec<String>> {
        Ok(self
            .command(arguments)
            .await?
            .success()?
            .split('\0')
            .filter(|field| !field.is_empty())
            .map(String::from)
            .collect())
    }

    async fn run(&self, operation: GitOperation) -> Result<OperationOutcome> {
        let result = match &operation {
            GitOperation::CheckOutBranch { reference } => {
                self.refuse_while_stopped().await?;
                self.check_out_branch(reference).await?
            }
            GitOperation::CheckOutCommit { commit } => {
                self.refuse_while_stopped().await?;
                refuse_option(commit)?;
                self.command(&["checkout", "--detach", commit, "--"])
                    .await?
            }
            GitOperation::CreateBranch {
                name,
                start,
                check_out,
            } => {
                self.check_branch_name(name).await?;
                if *check_out {
                    self.refuse_while_stopped().await?;
                    self.command(&["checkout", "--no-track", "-b", name, start, "--"])
                        .await?
                } else {
                    self.command(&["branch", "--no-track", name, start]).await?
                }
            }
            GitOperation::RenameBranch { name, new_name } => {
                self.check_branch_name(new_name).await?;
                self.command(&["branch", "-m", name, new_name]).await?
            }
            GitOperation::DeleteBranch {
                name,
                even_if_unmerged,
            } => {
                let flag = if *even_if_unmerged { "-D" } else { "-d" };
                self.command(&["branch", flag, "--", name]).await?
            }
            GitOperation::FastForwardBranch { name, reference } => {
                if !is_ancestor(&self.git, &format!("refs/heads/{name}"), reference).await {
                    bail!(
                        "{name} has commits of its own, so it cannot simply move to {}. Check it out and pull.",
                        short_reference(reference)
                    );
                }
                // Unlike `git branch --force` this keeps the configuration of the branch.
                let refspec = format!("{reference}:refs/heads/{name}");
                self.command(&["fetch", "--no-write-fetch-head", ".", &refspec])
                    .await?
            }
            GitOperation::CherryPick { commits } => {
                self.refuse_while_stopped().await?;
                self.replay(&["cherry-pick"], commits).await?
            }
            GitOperation::Revert { commits } => {
                self.refuse_while_stopped().await?;
                self.replay(&["revert", "--no-edit"], commits).await?
            }
            GitOperation::Reset { commit, mode } => {
                self.command(&["reset", mode.as_argument(), commit, "--"])
                    .await?
            }
            GitOperation::Merge { reference } => {
                self.refuse_while_stopped().await?;
                // The short name reads better in the message of the merge, unless it is also the
                // name of something else.
                let short_name = short_reference(reference);
                let full_name = self
                    .text(&["rev-parse", "--symbolic-full-name", short_name])
                    .await;
                let name = if full_name.is_ok_and(|full_name| full_name == *reference) {
                    short_name
                } else {
                    reference
                };
                self.command(&["merge", "--no-edit", name]).await?
            }
            GitOperation::Rebase { onto } => {
                self.refuse_while_stopped().await?;
                self.command(&["rebase", onto]).await?
            }
            GitOperation::MarkResolved { path } => {
                self.command(&["add", "--all", "--", &literal_path(path)])
                    .await?
            }
            GitOperation::Continue => {
                let stopped = self.expect_stopped_operation().await?;
                let files = self.stage_resolved_files(&stopped.conflicted_files).await?;
                if !files.is_empty() {
                    return Ok(OperationOutcome::StillInConflict { files });
                }
                self.command(&[stopped.kind.command(), "--continue"])
                    .await?
            }
            GitOperation::Skip => {
                let stopped = self.expect_stopped_operation().await?;
                anyhow::ensure!(stopped.can_skip, "A merge cannot be skipped, only aborted");
                self.command(&[stopped.kind.command(), "--skip"]).await?
            }
            GitOperation::Abort => {
                let stopped = self.expect_stopped_operation().await?;
                self.command(&[stopped.kind.command(), "--abort"]).await?
            }
            GitOperation::MergeWith {
                reference,
                options,
                message,
            } => {
                self.refuse_while_stopped().await?;
                refuse_option(reference)?;
                let mut arguments = vec!["merge", "--no-edit"];
                arguments.extend(options.iter().map(|option| option.as_argument()));
                if let Some(message) = message {
                    arguments.extend(["-m", message.as_str()]);
                }
                arguments.push(reference);
                self.command(&arguments).await?
            }
            GitOperation::RebaseWith {
                upstream,
                onto,
                branch,
                options,
            } => {
                self.refuse_while_stopped().await?;
                let is_from_the_root = options.contains(&RebaseOption::Root);
                let mut arguments = vec!["rebase"];
                arguments.extend(options.iter().map(|option| option.as_argument()));
                if let Some(onto) = onto {
                    refuse_option(onto)?;
                    arguments.extend(["--onto", onto.as_str()]);
                }
                if !is_from_the_root {
                    refuse_option(upstream)?;
                    arguments.push(upstream);
                }
                if let Some(branch) = branch {
                    refuse_option(branch)?;
                    arguments.push(branch);
                }
                self.command(&arguments).await?
            }
            GitOperation::DeleteTag { name } => {
                refuse_option(name)?;
                self.command(&["tag", "-d", name]).await?
            }
        };

        if result.succeeded {
            // A rebase ends without an error too when it stops at the next commit to edit.
            if matches!(operation, GitOperation::Continue | GitOperation::Skip)
                && let Some(operation) = self.stopped_operation().await?
            {
                return Ok(OperationOutcome::Stopped {
                    operation,
                    message: STOPPED_TO_EDIT.into(),
                });
            }
            return Ok(OperationOutcome::Done {
                message: result.message(),
            });
        }
        let message = result.message();
        if matches!(operation, GitOperation::Abort) {
            bail!(message);
        }
        if starts_or_moves_a_sequence(&operation)
            && let Some(operation) = self.stopped_operation().await?
        {
            return Ok(OperationOutcome::Stopped { operation, message });
        }
        if matches!(operation, GitOperation::Revert { .. })
            && result.stdout.contains("nothing to commit")
        {
            return Ok(OperationOutcome::Done { message });
        }
        if refuses_uncommitted_changes(&result.stderr) {
            let files = files_in_refusal(&result.stderr, &self.uncommitted_files().await?);
            return Ok(OperationOutcome::WouldOverwrite { files, message });
        }
        bail!(message)
    }

    async fn recent_branches(&self) -> Result<Vec<String>> {
        const MOST_RECENT_BRANCHES: usize = 5;

        let log = self
            .command(&["reflog", "show", "--format=%gs", "--max-count=500", "HEAD"])
            .await?;
        // A repository without a commit has no log of its HEAD.
        if !log.succeeded {
            return Ok(Vec::new());
        }
        let current = self.command(&["symbolic-ref", "--quiet", "HEAD"]).await?;
        let current = current.stdout.trim().strip_prefix("refs/heads/");
        let branches = self
            .text(&["for-each-ref", "--format=%(refname:strip=2)", "refs/heads"])
            .await?;
        let branches = branches.lines().collect::<collections::HashSet<_>>();
        let mut recent = Vec::new();
        for line in log.stdout.lines() {
            let Some((from, to)) = line
                .strip_prefix("checkout: moving from ")
                .and_then(|moved| moved.split_once(" to "))
            else {
                continue;
            };
            for name in [to, from] {
                if Some(name) != current
                    && branches.contains(name)
                    && !recent.iter().any(|known| known == name)
                {
                    recent.push(name.to_string());
                }
            }
            if recent.len() >= MOST_RECENT_BRANCHES {
                break;
            }
        }
        recent.truncate(MOST_RECENT_BRANCHES);
        Ok(recent)
    }

    async fn resolve_revision(&self, revision: &str) -> Result<String> {
        refuse_option(revision)?;
        let commit = format!("{revision}^{{commit}}");
        let found = self
            .command(&["rev-parse", "--verify", "--quiet", &commit])
            .await?;
        anyhow::ensure!(
            found.succeeded,
            "{revision} is not a branch, tag or commit of this repository"
        );
        Ok(found.stdout.trim().to_string())
    }

    async fn refuse_while_stopped(&self) -> Result<()> {
        if let Some(stopped) = self.stopped_operation().await? {
            bail!(
                "A {} is not finished yet. Continue or abort it first.",
                stopped.kind.command()
            );
        }
        Ok(())
    }

    async fn expect_stopped_operation(&self) -> Result<StoppedOperation> {
        self.stopped_operation()
            .await?
            .context("There is no merge, rebase, cherry-pick or revert to finish")
    }

    async fn check_branch_name(&self, name: &str) -> Result<()> {
        let is_valid = self
            .command(&["check-ref-format", "--branch", name])
            .await?
            .succeeded;
        // `@{-1}` passes the check above, because it stands for a branch.
        anyhow::ensure!(
            is_valid && !name.starts_with('@'),
            "{name:?} is not a valid name for a branch"
        );
        Ok(())
    }

    async fn check_out_branch(&self, reference: &str) -> Result<CommandResult> {
        if let Some(name) = reference.strip_prefix("refs/heads/") {
            return self.command(&["checkout", name, "--"]).await;
        }

        let remote_branch = reference
            .strip_prefix("refs/remotes/")
            .with_context(|| format!("{reference} is not a branch"))?;
        let remotes = self.text(&["remote"]).await?;
        // The name of a remote may contain a slash.
        let name = remotes
            .lines()
            .filter_map(|remote| remote_branch.strip_prefix(remote)?.strip_prefix('/'))
            .min_by_key(|name| name.len())
            .with_context(|| format!("{remote_branch} belongs to no remote"))?;
        let has_local_branch = self
            .command(&[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{name}"),
            ])
            .await?
            .succeeded;
        if has_local_branch {
            self.command(&["checkout", name, "--"]).await
        } else {
            self.command(&["checkout", "-b", name, "--track", remote_branch, "--"])
                .await
        }
    }

    async fn replay(&self, command: &[&str], commits: &[String]) -> Result<CommandResult> {
        anyhow::ensure!(!commits.is_empty(), "No commit is selected");
        let mut arguments = command.to_vec();
        for commit in commits {
            let parents = self
                .text(&["rev-list", "--parents", "--max-count=1", commit, "--"])
                .await?;
            if parents.split_whitespace().count() > 2 {
                // What a merge changed is measured from the branch it was merged into.
                arguments.extend(["--mainline", "1"]);
                break;
            }
        }
        arguments.extend(commits.iter().map(String::as_str));
        self.command(&arguments).await
    }

    /// Stages the conflicted files that are free of conflict markers and returns the others.
    async fn stage_resolved_files(&self, conflicted_files: &[String]) -> Result<Vec<String>> {
        if conflicted_files.is_empty() {
            return Ok(Vec::new());
        }
        let status = self
            .nul_separated(&["status", "--porcelain=v1", "--no-renames", "-z"])
            .await?;
        let mut unresolved = Vec::new();
        for path in conflicted_files {
            // Only a file that both sides changed gets markers. For the others, such as a file
            // that one side deleted, the user has to say what the result is.
            let has_both_sides = status.iter().any(|entry| {
                entry
                    .strip_prefix("UU ")
                    .or_else(|| entry.strip_prefix("AA "))
                    == Some(path.as_str())
            });
            let content = match smol::fs::read(self.working_directory.join(path)).await {
                Ok(content) => Some(content),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error).with_context(|| format!("reading {path}"));
                }
            };
            let is_resolved = has_both_sides
                && content.is_some_and(|content| {
                    !is_binary_content(&content) && !has_conflict_markers(&content)
                });
            if is_resolved {
                self.text(&["add", "--", &literal_path(path)]).await?;
            } else {
                unresolved.push(path.clone());
            }
        }
        Ok(unresolved)
    }

    async fn uncommitted_files(&self) -> Result<Vec<UncommittedFile>> {
        Ok(self
            .nul_separated(&[
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--no-renames",
                "-z",
            ])
            .await?
            .iter()
            .filter_map(|entry| {
                Some(UncommittedFile {
                    path: entry.get(3..)?.to_string(),
                    is_tracked: !entry.starts_with("??"),
                })
            })
            .collect())
    }

    /// A file with which Git remembers an operation that is not finished.
    async fn read_state(&self, name: &str) -> Result<Option<String>> {
        read_optional(&self.git_directory.join(name)).await
    }

    async fn stopped_operation(&self) -> Result<Option<StoppedOperation>> {
        let todo = self.read_state("sequencer/todo").await?;
        let todo_command = todo.as_deref().and_then(|todo| todo.split(' ').next());
        let todo_length = todo.as_deref().map_or(0, count_todo_lines);

        let (kind, commit, remaining) =
            if let Some(rebase_todo) = self.read_state("rebase-merge/git-rebase-todo").await? {
                (
                    StoppedOperationKind::Rebase,
                    self.read_state("rebase-merge/stopped-sha").await?,
                    count_todo_lines(&rebase_todo),
                )
            } else if let Some(next) = self.read_state("rebase-apply/next").await?
            // The same folder without this file belongs to `git am`.
            && self.read_state("rebase-apply/rebasing").await?.is_some()
            {
                let last = self
                    .read_state("rebase-apply/last")
                    .await?
                    .unwrap_or_default();
                let number = |text: &str| text.trim().parse::<usize>().unwrap_or_default();
                (
                    StoppedOperationKind::Rebase,
                    self.read_state("rebase-apply/original-commit").await?,
                    number(&last).saturating_sub(number(&next)),
                )
            } else if let Some(commit) = self.read_state("MERGE_HEAD").await? {
                (StoppedOperationKind::Merge, Some(commit), 0)
            } else if let Some(commit) = self.read_state("CHERRY_PICK_HEAD").await? {
                (
                    StoppedOperationKind::CherryPick,
                    Some(commit),
                    todo_length.saturating_sub(1),
                )
            } else if let Some(commit) = self.read_state("REVERT_HEAD").await? {
                (
                    StoppedOperationKind::Revert,
                    Some(commit),
                    todo_length.saturating_sub(1),
                )
            } else if todo_command == Some("pick") {
                (StoppedOperationKind::CherryPick, None, todo_length)
            } else if todo_command == Some("revert") {
                (StoppedOperationKind::Revert, None, todo_length)
            } else {
                return Ok(None);
            };

        let commit = match commit
            .as_deref()
            .and_then(|commits| commits.lines().next())
            .filter(|commit| !commit.is_empty())
        {
            Some(commit) => self
                .text(&["log", "--max-count=1", "--format=%s", commit, "--"])
                .await
                .ok(),
            None => None,
        };
        Ok(Some(StoppedOperation {
            kind,
            commit,
            remaining,
            conflicted_files: self
                .nul_separated(&["diff", "--name-only", "--diff-filter=U", "-z"])
                .await?,
            can_skip: kind != StoppedOperationKind::Merge,
        }))
    }

    async fn reset_preview(&self, commit: &str) -> Result<ResetPreview> {
        let uncommitted_files = self.uncommitted_files().await?;
        let has_untracked_files = uncommitted_files.iter().any(|file| !file.is_tracked);
        let files_in_commit = if has_untracked_files {
            self.nul_separated(&["ls-tree", "-r", "--full-tree", "--name-only", "-z", commit])
                .await?
                .into_iter()
                .collect::<collections::HashSet<_>>()
        } else {
            Default::default()
        };
        Ok(ResetPreview {
            lost_files: uncommitted_files
                .into_iter()
                // Git overwrites an untracked file when the commit has a file of that name.
                .filter(|file| file.is_tracked || files_in_commit.contains(&file.path))
                .map(|file| file.path)
                .collect(),
            removed_commits: self
                .count(&["rev-list", "--count", &format!("{commit}..HEAD"), "--"])
                .await?,
        })
    }

    async fn branch_deletion_preview(&self, name: &str) -> Result<BranchDeletionPreview> {
        let branch = format!("refs/heads/{name}");
        let is_merged = is_ancestor(&self.git, &branch, "HEAD").await
            || is_ancestor(&self.git, &branch, &format!("{branch}@{{upstream}}")).await;
        let exclude = format!("--exclude={name}");
        let lost_commits = self
            .count(&[
                "rev-list",
                "--count",
                &branch,
                "--not",
                &exclude,
                "--branches",
                "--remotes",
                "--tags",
                "HEAD",
                "--",
            ])
            .await?;
        Ok(BranchDeletionPreview {
            is_merged,
            lost_commits,
        })
    }

    async fn push_preview(&self, commit: &str) -> Result<PushPreview> {
        let head = self.command(&["symbolic-ref", "--quiet", "HEAD"]).await?;
        let Some(branch) = head.stdout.trim().strip_prefix("refs/heads/") else {
            return Ok(PushPreview::NoBranch);
        };
        let branch = branch.to_string();
        if !is_ancestor(&self.git, commit, "HEAD").await {
            return Ok(PushPreview::NotInBranch { branch });
        }

        let remote = self.branch_configuration(&branch, "remote").await?;
        let merge = self.branch_configuration(&branch, "merge").await?;
        let upstream = self
            .command(&["rev-parse", "--symbolic-full-name", "@{upstream}"])
            .await?;
        let (true, Some(remote), Some(remote_branch)) = (
            upstream.succeeded,
            // "." is the upstream of a branch that follows another local branch.
            remote.filter(|remote| remote != "."),
            merge
                .as_deref()
                .and_then(|merge| merge.strip_prefix("refs/heads/")),
        ) else {
            return Ok(PushPreview::NoUpstream { branch });
        };
        let upstream = upstream.stdout.trim();
        let upstream_name = short_reference(upstream).to_string();
        if is_ancestor(&self.git, commit, upstream).await {
            return Ok(PushPreview::AlreadyPushed {
                upstream: upstream_name,
            });
        }
        if !is_ancestor(&self.git, upstream, commit).await {
            return Ok(PushPreview::NotFastForward {
                upstream: upstream_name,
            });
        }
        Ok(PushPreview::Ready {
            commits: self
                .count(&[
                    "rev-list",
                    "--count",
                    &format!("{upstream}..{commit}"),
                    "--",
                ])
                .await?,
            remote_branch: remote_branch.to_string(),
            branch,
            remote,
        })
    }

    async fn branch_configuration(&self, branch: &str, key: &str) -> Result<Option<String>> {
        let result = self
            .command(&["config", "--get", &format!("branch.{branch}.{key}")])
            .await?;
        Ok(result
            .succeeded
            .then(|| result.stdout.trim().to_string())
            .filter(|value| !value.is_empty()))
    }

    async fn tags(&self) -> Result<Vec<String>> {
        Ok(self
            .text(&[
                "for-each-ref",
                "--sort=-version:refname",
                "--format=%(refname:strip=2)",
                "refs/tags",
            ])
            .await?
            .lines()
            .map(String::from)
            .collect())
    }

    async fn changed_files(&self, commits: &[String]) -> Result<Vec<ChangedFile>> {
        let mut files = IndexMap::<String, (ChangedFile, ChangeKind)>::default();
        for commit in commits {
            let changes = self
                .command(&[
                    "show",
                    "--format=",
                    "-z",
                    "--no-renames",
                    "--raw",
                    "--no-abbrev",
                    "--first-parent",
                    commit,
                    "--",
                ])
                .await?
                .success()?;
            for change in parse_git_diff_raw(&changes) {
                let change = change?;
                let kind = match (&change.old_object, &change.new_object) {
                    (None, _) => ChangeKind::Added,
                    (_, None) => ChangeKind::Deleted,
                    _ => ChangeKind::Modified,
                };
                let (file, oldest_kind) =
                    files.entry(change.path.to_string()).or_insert_with(|| {
                        (
                            ChangedFile {
                                path: change.path.to_string(),
                                kind,
                                commits: Vec::new(),
                            },
                            kind,
                        )
                    });
                file.commits.push(commit.clone());
                // The commits come newest first, so each one is older than those before it.
                *oldest_kind = kind;
            }
        }
        let mut files = files
            .into_values()
            .filter_map(|(mut file, oldest_kind)| {
                file.kind = match (oldest_kind, file.kind) {
                    // It came and went within the selected commits.
                    (ChangeKind::Added, ChangeKind::Deleted) => return None,
                    (ChangeKind::Added, _) => ChangeKind::Added,
                    (_, ChangeKind::Deleted) => ChangeKind::Deleted,
                    _ => ChangeKind::Modified,
                };
                Some(file)
            })
            .collect::<Vec<_>>();
        files.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(files)
    }

    async fn compare(&self, from: &str, to: Option<&str>) -> Result<Vec<ComparedFile>> {
        let mut arguments = vec![
            "diff",
            "--raw",
            "--no-abbrev",
            "--no-renames",
            // An unmerged file has no single version to compare.
            "--diff-filter=u",
            "-z",
            from,
        ];
        arguments.extend(to);
        arguments.push("--");
        let changes = self.command(&arguments).await?.success()?;
        let changes = parse_git_diff_raw(&changes).collect::<Result<Vec<_>>>()?;
        anyhow::ensure!(
            changes.len() <= MOST_COMPARED_FILES,
            "The two versions differ in {} files. Feather shows at most {MOST_COMPARED_FILES}.",
            changes.len()
        );

        let mut files = Vec::with_capacity(changes.len());
        for change in changes {
            let old_content = match &change.old_object {
                Some(object) => Some(self.object_content(object).await?),
                None => None,
            };
            let new_content = match &change.new_object {
                Some(object) if to.is_some() => Some(self.object_content(object).await?),
                // Git gives no object for a file that it compared on the disk.
                _ if to.is_none() && change.status != StatusCode::Deleted => {
                    match smol::fs::read(self.working_directory.join(change.path)).await {
                        Ok(content) => Some(content),
                        Err(error) => {
                            // A submodule is a folder, and has no text to compare.
                            log::warn!("cannot compare {}: {error}", change.path);
                            continue;
                        }
                    }
                }
                _ => None,
            };

            let (has_old, has_new) = (old_content.is_some(), new_content.is_some());
            let old_text = old_content.map(text_of).transpose();
            let new_text = new_content.map(text_of).transpose();
            files.push(match (old_text, new_text) {
                (Ok(old_text), Ok(new_text)) => ComparedFile {
                    path: change.path.to_string(),
                    old_text,
                    new_text,
                    is_binary: false,
                },
                _ => ComparedFile {
                    path: change.path.to_string(),
                    old_text: has_old.then(String::new),
                    new_text: has_new.then(String::new),
                    is_binary: true,
                },
            });
        }
        Ok(files)
    }

    async fn object_content(&self, object: &CommitDiffObject<'_>) -> Result<Vec<u8>> {
        if object.kind == CommitDiffObjectKind::Gitlink {
            return Ok(format!("Subproject commit {}\n", object.oid).into_bytes());
        }
        let output = self
            .git
            .build_command(&["cat-file", "blob", object.oid])
            .stdin(Stdio::null())
            .output()
            .await?;
        anyhow::ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(output.stdout)
    }
}

struct UncommittedFile {
    path: String,
    is_tracked: bool,
}

fn starts_or_moves_a_sequence(operation: &GitOperation) -> bool {
    matches!(
        operation,
        GitOperation::CherryPick { .. }
            | GitOperation::Revert { .. }
            | GitOperation::Merge { .. }
            | GitOperation::Rebase { .. }
            | GitOperation::Continue
            | GitOperation::Skip
            | GitOperation::MergeWith { .. }
            | GitOperation::RebaseWith { .. }
    )
}

/// A name that starts with a dash would be read as an option.
fn refuse_option(name: &str) -> Result<()> {
    anyhow::ensure!(!name.starts_with('-'), "{name:?} is not a valid name");
    Ok(())
}

fn literal_path(path: &str) -> String {
    format!(":(top,literal){path}")
}

/// `main` for `refs/heads/main`, `origin/main` for `refs/remotes/origin/main`.
pub fn short_reference(reference: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/"]
        .iter()
        .find_map(|prefix| reference.strip_prefix(prefix))
        .unwrap_or(reference)
}

fn text_of(content: Vec<u8>) -> Result<String> {
    anyhow::ensure!(!is_binary_content(&content), "binary content");
    Ok(decode_text(content)?.text)
}

async fn read_optional(path: &Path) -> Result<Option<String>> {
    match smol::fs::read_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn count_todo_lines(todo: &str) -> usize {
    todo.lines()
        .filter(|line| {
            let is_no_commit = line.trim().is_empty()
                || line.starts_with('#')
                // An interactive rebase also has lines that write a message or stop.
                || line.starts_with("exec ")
                || line.trim() == "break";
            !is_no_commit
        })
        .count()
}

fn has_conflict_markers(content: &[u8]) -> bool {
    content
        .split(|byte| *byte == b'\n')
        .any(|line| line.starts_with(b"<<<<<<< ") || line.starts_with(b">>>>>>> "))
}

fn refuses_uncommitted_changes(error: &str) -> bool {
    [
        "would be overwritten by",
        "not uptodate. Cannot merge",
        "You have unstaged changes",
        "Your index contains uncommitted changes",
    ]
    .iter()
    .any(|refusal| error.contains(refusal))
}

/// The files that Git refused to overwrite, when that is what `error` says. For the commands that
/// report only their text, such as a pull.
pub fn files_git_would_overwrite(error: &str) -> Option<Vec<String>> {
    refuses_uncommitted_changes(error).then(|| {
        error
            .lines()
            .filter_map(|line| line.strip_prefix('\t'))
            .map(String::from)
            .collect()
    })
}

/// Git names most of the files on indented lines. Where it names none, every tracked file with
/// uncommitted changes is in the way.
fn files_in_refusal(error: &str, uncommitted_files: &[UncommittedFile]) -> Vec<String> {
    let named = uncommitted_files
        .iter()
        .filter(|file| {
            error.lines().any(|line| {
                line.strip_prefix('\t') == Some(file.path.as_str())
                    || line.strip_prefix("  ") == Some(file.path.as_str())
                    || line.contains(&format!("'{}'", file.path))
            })
        })
        .map(|file| file.path.clone())
        .collect::<Vec<_>>();
    if !named.is_empty() {
        return named;
    }
    uncommitted_files
        .iter()
        .filter(|file| file.is_tracked)
        .map(|file| file.path.clone())
        .collect()
}
