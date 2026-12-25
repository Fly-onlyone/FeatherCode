//! Feather: what the dialogs for Push, Update Project and Compare need from a repository on this
//! computer.

use super::{AskPassDelegate, FeatherGit, GitBinary};
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use util::command::Stdio;

#[cfg(test)]
mod tests;

/// The commits of a longer list are left out of the dialogs. They are pushed and pulled anyway.
pub const MOST_LISTED_COMMITS: usize = 1000;

const MOST_SHOWN_DIFF_BYTES: usize = 200_000;
const STASHED_FOR_UPDATE: &str = "Uncommitted changes before Update Project";

/// Whether one of `patterns` names the branch. `*` in a pattern stands for any text.
pub fn is_protected_branch(name: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pattern| {
        let Some((start, rest)) = pattern.split_once('*') else {
            return pattern == name;
        };
        let Some(mut left) = name.strip_prefix(start) else {
            return false;
        };
        let mut parts = rest.split('*').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                return left.ends_with(part);
            }
            match left.split_once(part) {
                Some((_, after)) => left = after,
                None => return false,
            }
        }
        true
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedCommit {
    pub sha: String,
    pub author: String,
    pub timestamp: i64,
    pub subject: String,
    pub files: Vec<ListedFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedFile {
    /// Git's letter, such as `A`, `M` or `D`.
    pub status: char,
    pub path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushTarget {
    pub remote: String,
    pub branch: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushPlan {
    /// The local branch that is pushed.
    pub branch: String,
    pub remotes: Vec<String>,
    pub target: PushTarget,
    pub has_upstream: bool,
    pub is_new_branch: bool,
    /// Where the remote branch was at the last fetch. A forced push must still find it there.
    pub remote_commit: Option<String>,
    pub commits: Vec<ListedCommit>,
    /// The commits of the remote branch that only a forced push would remove.
    pub overwritten: Vec<ListedCommit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushTags {
    All,
    /// The annotated tags of the commits that are pushed.
    CurrentBranch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushRequest {
    pub remote: String,
    /// What is pushed: the full name of a branch or a tag, or a commit.
    pub source: String,
    /// The full name of the reference on the remote.
    pub destination: String,
    pub set_upstream: bool,
    /// Overwrites the destination, but only while it still is at this commit.
    pub force_from: Option<String>,
    /// The branches that are never overwritten, as `is_protected_branch` reads them.
    pub protected_branches: Vec<String>,
    pub tags: Option<PushTags>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed,
    UpToDate,
    /// The remote has commits that would be lost, so nothing was pushed.
    Rejected {
        /// The remote branch changed after it was looked at.
        is_stale: bool,
        message: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpdateMethod {
    #[default]
    Merge,
    Rebase,
}

/// The uncommitted changes that wait in a stash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedChanges {
    pub sha: String,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoredChanges {
    /// There was nothing to save.
    NothingSaved,
    Restored,
    /// They are back with conflicts, and the stash still has them too.
    Conflicts(SavedChanges),
    /// They are back and not staged any more. What was staged of these files is nowhere but in the
    /// stash.
    NotStaged {
        saved: SavedChanges,
        files: Vec<String>,
    },
    /// They are still only in the stash.
    Kept {
        saved: SavedChanges,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateOutcome {
    Skipped {
        reason: String,
    },
    UpToDate {
        upstream: String,
    },
    Updated {
        upstream: String,
        commits: Vec<ListedCommit>,
        changes: RestoredChanges,
    },
    /// The merge or rebase waits, mostly because of conflicts.
    Stopped {
        upstream: String,
        saved: Option<SavedChanges>,
        message: String,
    },
}

/// What an update has to bring into the current branch. Nothing but the remote branches has changed
/// so far.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingChanges {
    /// The name that the user knows the tracked branch by.
    pub upstream: String,
    pub commits: Vec<ListedCommit>,
    reference: String,
    /// Where the tracked branch was when the files in the way were looked up.
    commit: String,
    branch: String,
    head: String,
}

/// An error that says where uncommitted changes are now, so the user has to see all of its text.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ChangesAreAside(pub String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreparedUpdate {
    /// There is nothing to do, or it cannot be done.
    Done(UpdateOutcome),
    Incoming(IncomingChanges),
}

struct Ran {
    succeeded: bool,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn message(&self) -> String {
        let lines = self
            .stdout
            .lines()
            .chain(self.stderr.lines())
            .map(str::trim_end)
            .filter(|line| !line.is_empty() && !line.starts_with("hint:"))
            .collect::<Vec<_>>();
        if lines.is_empty() {
            "Git gave no reason".into()
        } else {
            lines.join("\n")
        }
    }
}

impl FeatherGit {
    fn remote_git(&self, environment: &HashMap<String, String>) -> GitBinary {
        GitBinary::new(
            self.git_binary_path.clone(),
            self.working_directory.clone(),
            self.git_directory.clone(),
            self.executor.clone(),
            self.is_trusted,
        )
        .envs(environment.clone())
    }

    async fn try_run(
        &self,
        environment: &HashMap<String, String>,
        arguments: &[&str],
    ) -> Result<Ran> {
        let output = self
            .remote_git(environment)
            .build_command(arguments)
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":")
            .env("GIT_TERMINAL_PROMPT", "0")
            // Some messages are read below, so they must not be translated.
            .env("LANGUAGE", "en")
            .stdin(Stdio::null())
            .output()
            .await
            .context("starting Git")?;
        Ok(Ran {
            succeeded: output.status.success(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    async fn output_of(
        &self,
        environment: &HashMap<String, String>,
        arguments: &[&str],
    ) -> Result<String> {
        let ran = self.try_run(environment, arguments).await?;
        ensure!(ran.succeeded, "{}", ran.message());
        Ok(ran.stdout)
    }

    /// The names that a command prints with `-z`.
    async fn names_of(
        &self,
        environment: &HashMap<String, String>,
        arguments: &[&str],
    ) -> Result<BTreeSet<String>> {
        Ok(self
            .output_of(environment, arguments)
            .await?
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// `None` when Git has no answer, such as for a setting that is not there.
    async fn optional(
        &self,
        environment: &HashMap<String, String>,
        arguments: &[&str],
    ) -> Result<Option<String>> {
        let ran = self.try_run(environment, arguments).await?;
        let text = ran.stdout.trim();
        Ok((ran.succeeded && !text.is_empty()).then(|| text.to_string()))
    }

    async fn setting(
        &self,
        environment: &HashMap<String, String>,
        key: &str,
    ) -> Result<Option<String>> {
        self.optional(environment, &["config", "--get", key]).await
    }

    async fn resolve(
        &self,
        environment: &HashMap<String, String>,
        reference: &str,
    ) -> Result<Option<String>> {
        let commit = format!("{reference}^{{commit}}");
        self.optional(environment, &["rev-parse", "--verify", "--quiet", &commit])
            .await
    }

    async fn is_contained(
        &self,
        environment: &HashMap<String, String>,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool> {
        Ok(self
            .try_run(
                environment,
                &["merge-base", "--is-ancestor", ancestor, descendant],
            )
            .await?
            .succeeded)
    }

    pub async fn current_branch(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<Option<String>> {
        Ok(self
            .optional(environment, &["symbolic-ref", "--quiet", "HEAD"])
            .await?
            .and_then(|head| head.strip_prefix("refs/heads/").map(String::from)))
    }

    /// The commits that `git log` lists for `revisions`, the newest first.
    async fn listed_commits(
        &self,
        environment: &HashMap<String, String>,
        revisions: &[&str],
    ) -> Result<Vec<ListedCommit>> {
        let most = format!("--max-count={MOST_LISTED_COMMITS}");
        let mut arguments = vec![
            "log",
            "--no-renames",
            "--name-status",
            "-z",
            "--diff-merges=first-parent",
            "--encoding=UTF-8",
            "--format=%x01%H%x1f%an%x1f%at%x1f%s",
            &most,
        ];
        arguments.extend_from_slice(revisions);
        arguments.push("--");
        let output = self.output_of(environment, &arguments).await?;
        Ok(parse_listed_commits(&output))
    }

    /// The commits that `to` has and `from` has not.
    pub async fn commits_between(
        &self,
        from: &str,
        to: &str,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<ListedCommit>> {
        ensure_is_no_option(from)?;
        ensure_is_no_option(to)?;
        self.listed_commits(environment, &[&format!("{from}..{to}")])
            .await
    }

    /// What one commit changed in one file, as a unified difference.
    pub async fn commit_difference(
        &self,
        sha: &str,
        path: &str,
        environment: &HashMap<String, String>,
    ) -> Result<String> {
        ensure_is_no_option(sha)?;
        let path = format!(":(top,literal){path}");
        let mut text = self
            .output_of(
                environment,
                &[
                    "show",
                    "--format=",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--diff-merges=first-parent",
                    sha,
                    "--",
                    &path,
                ],
            )
            .await?;
        if text.len() > MOST_SHOWN_DIFF_BYTES {
            let mut end = MOST_SHOWN_DIFF_BYTES;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push_str("\n… the rest of the difference is not shown");
        }
        Ok(text)
    }

    /// What a push of `branch`, or of the current branch, would do. It only reads.
    pub async fn push_plan(
        &self,
        branch: Option<&str>,
        target: Option<PushTarget>,
        environment: &HashMap<String, String>,
    ) -> Result<PushPlan> {
        let branch = match branch {
            Some(branch) => branch.to_string(),
            None => self
                .current_branch(environment)
                .await?
                .context("No branch is checked out, so there is nothing to push.")?,
        };
        ensure_is_no_option(&branch)?;
        let local = format!("refs/heads/{branch}");
        ensure!(
            self.resolve(environment, &local).await?.is_some(),
            "{branch} has no commit yet."
        );

        let remotes = self
            .output_of(environment, &["remote"])
            .await?
            .lines()
            .map(String::from)
            .collect::<Vec<_>>();
        ensure!(
            !remotes.is_empty(),
            "The repository has no remote to push to."
        );

        let upstream_remote = self
            .setting(environment, &format!("branch.{branch}.remote"))
            .await?
            // "." is the upstream of a branch that follows another local branch.
            .filter(|remote| remotes.contains(remote));
        let upstream_branch = self
            .setting(environment, &format!("branch.{branch}.merge"))
            .await?
            .and_then(|merge| merge.strip_prefix("refs/heads/").map(String::from));
        let upstream = upstream_remote
            .clone()
            .zip(upstream_branch)
            .map(|(remote, branch)| PushTarget { remote, branch });
        let has_upstream = upstream.is_some();

        let target = match target.or(upstream) {
            Some(target) => target,
            None => {
                let mut remote = None;
                for key in [
                    format!("branch.{branch}.pushRemote"),
                    "remote.pushDefault".to_string(),
                ] {
                    if remote.is_none() {
                        remote = self
                            .setting(environment, &key)
                            .await?
                            .filter(|remote| remotes.contains(remote));
                    }
                }
                let remote = remote
                    .or(upstream_remote)
                    .or_else(|| remotes.iter().find(|remote| *remote == "origin").cloned())
                    .or_else(|| remotes.first().cloned())
                    .context("The repository has no remote to push to.")?;
                PushTarget {
                    remote,
                    branch: branch.clone(),
                }
            }
        };
        ensure!(
            remotes.contains(&target.remote),
            "There is no remote {}.",
            target.remote
        );
        self.check_branch_name(&target.branch, environment).await?;

        let tracking = format!("refs/remotes/{}/{}", target.remote, target.branch);
        let remote_commit = self.resolve(environment, &tracking).await?;
        let commits = match &remote_commit {
            Some(remote_commit) => {
                self.listed_commits(environment, &[&format!("{remote_commit}..{local}")])
                    .await?
            }
            None => {
                // Only what this remote has on none of its branches is new to it.
                let remote_branches = format!("--remotes={}", target.remote);
                self.listed_commits(environment, &[&local, "--not", &remote_branches])
                    .await?
            }
        };
        let overwritten = match &remote_commit {
            Some(remote_commit)
                if !self
                    .is_contained(environment, remote_commit, &local)
                    .await? =>
            {
                self.listed_commits(environment, &[&format!("{local}..{remote_commit}")])
                    .await?
            }
            _ => Vec::new(),
        };

        Ok(PushPlan {
            branch,
            remotes,
            target,
            has_upstream,
            is_new_branch: remote_commit.is_none(),
            remote_commit,
            commits,
            overwritten,
        })
    }

    async fn check_branch_name(
        &self,
        name: &str,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        let reference = format!("refs/heads/{name}");
        ensure!(
            !name.starts_with('-')
                && self
                    .try_run(environment, &["check-ref-format", &reference])
                    .await?
                    .succeeded,
            "{name:?} is not a valid name for a branch"
        );
        Ok(())
    }

    pub async fn push(
        &self,
        request: PushRequest,
        askpass: AskPassDelegate,
        environment: &HashMap<String, String>,
    ) -> Result<PushOutcome> {
        ensure_is_no_option(&request.remote)?;
        ensure_is_no_option(&request.source)?;
        ensure_is_no_option(&request.destination)?;
        let mut options = Vec::new();
        if let Some(expected) = &request.force_from {
            if let Some(branch) = request.destination.strip_prefix("refs/heads/") {
                ensure!(
                    !is_protected_branch(branch, &request.protected_branches),
                    "{branch} is protected: a force push to it is not allowed."
                );
            }
            // The expected commit is named, so that a fetch in the background cannot move it.
            options.push(format!(
                "--force-with-lease={}:{expected}",
                request.destination
            ));
        }
        if request.set_upstream {
            options.push("--set-upstream".to_string());
        }
        match request.tags {
            Some(PushTags::All) => options.push("--tags".to_string()),
            Some(PushTags::CurrentBranch) => options.push("--follow-tags".to_string()),
            None => {}
        }
        let refspec = format!("{}:{}", request.source, request.destination);

        let mut environment = environment.clone();
        environment.insert("LANGUAGE".into(), "en".into());
        let result = self
            .remote_git(&environment)
            .run_remote_command(Some(askpass), &environment, &["push"], |command| {
                command
                    .args(&options)
                    .arg(&request.remote)
                    .arg(&refspec)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
            })
            .await;
        match result {
            Ok(output) if output.stderr.contains("Everything up-to-date") => {
                Ok(PushOutcome::UpToDate)
            }
            Ok(_) => Ok(PushOutcome::Pushed),
            Err(error) => {
                let message = error.to_string();
                // A server that refuses by a rule of its own says "[remote rejected]".
                if message.contains("! [rejected]") {
                    Ok(PushOutcome::Rejected {
                        is_stale: message.contains("stale info"),
                        message,
                    })
                } else {
                    Err(error)
                }
            }
        }
    }

    async fn has_unmerged_files(&self, environment: &HashMap<String, String>) -> Result<bool> {
        Ok(!self
            .output_of(environment, &["ls-files", "--unmerged"])
            .await?
            .is_empty())
    }

    async fn has_tracked_changes(&self, environment: &HashMap<String, String>) -> Result<bool> {
        Ok(!self
            .output_of(
                environment,
                &[
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=no",
                    "--ignore-submodules=all",
                ],
            )
            .await?
            .is_empty())
    }

    /// Puts the changes of tracked files into a stash, when there are any.
    async fn save_changes(
        &self,
        message: String,
        environment: &HashMap<String, String>,
    ) -> Result<Option<SavedChanges>> {
        if !self.has_tracked_changes(environment).await? {
            return Ok(None);
        }
        let before = self.resolve(environment, "refs/stash").await?;
        let pushed = self
            .output_of(environment, &["stash", "push", "--message", &message])
            .await;
        let after = self.resolve(environment, "refs/stash").await?;
        let saved = after
            .filter(|sha| Some(sha) != before.as_ref())
            .map(|sha| SavedChanges { sha, message });
        match (pushed, saved) {
            (Ok(_), Some(saved)) => Ok(Some(saved)),
            (Ok(_), None) => {
                bail!("Git saved nothing, so your uncommitted changes are in the way.")
            }
            (Err(error), Some(saved)) => Err(error.context(half_stashed(&saved.message))),
            (Err(error), None) => {
                Err(error.context("Your uncommitted changes could not be put into a stash"))
            }
        }
    }

    /// What was staged of these files is neither in the last commit nor in the files, so it is lost
    /// when a stash comes back without its index.
    async fn partly_staged_in_stash(
        &self,
        stash: &str,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<String>> {
        let index = format!("{stash}^2");
        let changed = async |from: &str, to: &str| {
            self.names_of(
                environment,
                &["diff", "--name-only", "--no-renames", "-z", from, to, "--"],
            )
            .await
        };
        let staged = changed(&format!("{stash}^1"), &index).await?;
        let unstaged = changed(&index, stash).await?;
        Ok(staged.intersection(&unstaged).cloned().collect())
    }

    /// The stash of an update that did not end: the one with this commit, or else the newest one.
    pub async fn stash_of_update(
        &self,
        sha: Option<&str>,
        environment: &HashMap<String, String>,
    ) -> Result<Option<SavedChanges>> {
        let entries = self
            .output_of(environment, &["stash", "list", "--format=%H%x1f%gs"])
            .await?;
        Ok(entries.lines().find_map(|entry| {
            let (entry_sha, title) = entry.split_once('\u{1f}')?;
            // Git writes "On main: " before the message.
            let (_, message) = title.split_once(": ")?;
            let is_wanted = match sha {
                Some(sha) => sha == entry_sha,
                None => message.starts_with(STASHED_FOR_UPDATE),
            };
            is_wanted.then(|| SavedChanges {
                sha: entry_sha.to_string(),
                message: message.to_string(),
            })
        }))
    }

    pub async fn restore_saved_changes(
        &self,
        saved: &SavedChanges,
        environment: &HashMap<String, String>,
    ) -> Result<RestoredChanges> {
        // Another stash may have come on top of it in the meantime.
        let entries = self
            .output_of(environment, &["stash", "list", "--format=%H"])
            .await?;
        let Some(index) = entries.lines().position(|entry| entry == saved.sha) else {
            return Ok(RestoredChanges::Kept {
                saved: saved.clone(),
                reason: "The stash entry is not there any more.".into(),
            });
        };
        let entry = format!("stash@{{{index}}}");
        let with_index = self
            .try_run(environment, &["stash", "pop", "--index", &entry])
            .await?;
        if with_index.succeeded {
            return Ok(RestoredChanges::Restored);
        }
        if self.has_unmerged_files(environment).await? {
            return Ok(RestoredChanges::Conflicts(saved.clone()));
        }
        // Git changes nothing when only the index cannot be brought back as it was.
        if !self.has_tracked_changes(environment).await? {
            let files = self.partly_staged_in_stash(&saved.sha, environment).await?;
            let command = if files.is_empty() { "pop" } else { "apply" };
            let without_index = self
                .try_run(environment, &["stash", command, &entry])
                .await?;
            if without_index.succeeded {
                return Ok(if files.is_empty() {
                    RestoredChanges::Restored
                } else {
                    RestoredChanges::NotStaged {
                        saved: saved.clone(),
                        files,
                    }
                });
            }
            if self.has_unmerged_files(environment).await? {
                return Ok(RestoredChanges::Conflicts(saved.clone()));
            }
            return Ok(RestoredChanges::Kept {
                saved: saved.clone(),
                reason: without_index.message(),
            });
        }
        Ok(RestoredChanges::Kept {
            saved: saved.clone(),
            reason: with_index.message(),
        })
    }

    /// Fetches the tracked branch and merges or rebases onto it. Uncommitted changes wait in a
    /// stash and come back afterwards.
    pub async fn update(
        &self,
        method: UpdateMethod,
        askpass: AskPassDelegate,
        environment: &HashMap<String, String>,
    ) -> Result<UpdateOutcome> {
        let incoming = match self.prepare_update(method, askpass, environment).await? {
            PreparedUpdate::Done(outcome) => return Ok(outcome),
            PreparedUpdate::Incoming(incoming) => incoming,
        };
        let saved = self
            .save_changes(
                format!("{STASHED_FOR_UPDATE} ({})", incoming.branch),
                environment,
            )
            .await?;
        // From here on every way out has to bring the changes back or say where they are.
        let integrated = self.integrate(method, &incoming, environment).await;
        let Some(saved) = saved else {
            return integrated;
        };
        match integrated {
            Ok(UpdateOutcome::Stopped {
                upstream, message, ..
            }) => Ok(UpdateOutcome::Stopped {
                upstream,
                saved: Some(saved),
                message,
            }),
            Ok(UpdateOutcome::Updated {
                upstream, commits, ..
            }) => Ok(UpdateOutcome::Updated {
                upstream,
                commits,
                changes: match self.restore_saved_changes(&saved, environment).await {
                    Ok(changes) => changes,
                    Err(error) => RestoredChanges::Kept {
                        saved,
                        reason: format!("{error:#}"),
                    },
                },
            }),
            other => {
                let restored = self.restore_saved_changes(&saved, environment).await;
                if matches!(restored, Ok(RestoredChanges::Restored)) {
                    return other;
                }
                let reason = match other {
                    Ok(_) => "The update was not made".to_string(),
                    Err(error) => format!("{error:#}"),
                };
                Err(anyhow::Error::new(ChangesAreAside(format!(
                    "{reason}\n\nYour uncommitted changes are in the stash \"{}\".",
                    saved.message
                ))))
            }
        }
    }

    /// Fetches, and looks at what an update would do.
    pub async fn prepare_update(
        &self,
        method: UpdateMethod,
        askpass: AskPassDelegate,
        environment: &HashMap<String, String>,
    ) -> Result<PreparedUpdate> {
        let skipped = |reason: String| -> Result<PreparedUpdate> {
            Ok(PreparedUpdate::Done(UpdateOutcome::Skipped { reason }))
        };
        if let Some(operation) = self.unfinished_operation() {
            return skipped(format!(
                "A {} is not finished yet. Continue or abort it first.",
                operation.name()
            ));
        }
        let Some(branch) = self.current_branch(environment).await? else {
            return skipped("No branch is checked out.".into());
        };
        let remote = self
            .setting(environment, &format!("branch.{branch}.remote"))
            .await?;
        let merge = self
            .setting(environment, &format!("branch.{branch}.merge"))
            .await?;
        let (Some(remote), Some(_)) = (remote, merge) else {
            return skipped(format!("{branch} has no tracked branch."));
        };
        if remote != "." {
            ensure_is_no_option(&remote)?;
            self.remote_git(environment)
                .run_remote_command(Some(askpass), environment, &["fetch"], |command| {
                    command
                        .arg(&remote)
                        .stdin(Stdio::null())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped());
                })
                .await?;
        }
        let Some(upstream) = self
            .optional(
                environment,
                &["rev-parse", "--symbolic-full-name", "@{upstream}"],
            )
            .await?
        else {
            return skipped(format!(
                "The tracked branch of {branch} is not on {remote} any more."
            ));
        };
        let upstream_name = ["refs/remotes/", "refs/heads/"]
            .iter()
            .find_map(|prefix| upstream.strip_prefix(prefix))
            .unwrap_or(&upstream)
            .to_string();
        if self.is_contained(environment, &upstream, "HEAD").await? {
            return Ok(PreparedUpdate::Done(UpdateOutcome::UpToDate {
                upstream: upstream_name,
            }));
        }
        let commits = self
            .listed_commits(environment, &[&format!("HEAD..{upstream}")])
            .await?;
        ensure!(
            !self.has_unmerged_files(environment).await?,
            "Resolve the conflicts first."
        );

        // Git overwrites a file that it ignores without a word, for example one that was taken out of
        // Git here and changed on the other side.
        let missing_here = self
            .names_of(
                environment,
                &[
                    "diff",
                    "--name-only",
                    "--no-renames",
                    "--diff-filter=A",
                    "-z",
                    &format!("HEAD..{upstream}"),
                    "--",
                ],
            )
            .await?;
        let written_files: BTreeSet<String> = match method {
            UpdateMethod::Merge => {
                let changed_there = self
                    .names_of(
                        environment,
                        &[
                            "diff",
                            "--name-only",
                            "--no-renames",
                            "-z",
                            &format!("HEAD...{upstream}"),
                            "--",
                        ],
                    )
                    .await?;
                missing_here.intersection(&changed_there).cloned().collect()
            }
            // It starts with all files of the other side, and then makes every commit again, also
            // the files that come and go on the way.
            UpdateMethod::Rebase => {
                let own_files = self
                    .names_of(
                        environment,
                        &[
                            "log",
                            "--format=",
                            "--name-only",
                            "--no-renames",
                            "-z",
                            &format!("{upstream}..HEAD"),
                            "--",
                        ],
                    )
                    .await?;
                missing_here.union(&own_files).cloned().collect()
            }
        };
        self.ensure_no_file_in_the_way(&self.remote_git(environment), &written_files)
            .await?;
        let head = self
            .resolve(environment, "HEAD")
            .await?
            .context("There is no commit yet.")?;
        let commit = self
            .resolve(environment, &upstream)
            .await?
            .with_context(|| format!("{upstream_name} is not there any more."))?;
        Ok(PreparedUpdate::Incoming(IncomingChanges {
            upstream: upstream_name,
            commits,
            reference: upstream,
            commit,
            branch,
            head,
        }))
    }

    /// Merges or rebases without looking after uncommitted changes, which have to wait somewhere
    /// already. Git refuses when one of them is in the way. After an error everything is as it was.
    pub async fn integrate(
        &self,
        method: UpdateMethod,
        incoming: &IncomingChanges,
        environment: &HashMap<String, String>,
    ) -> Result<UpdateOutcome> {
        ensure!(
            self.unfinished_operation().is_none()
                && self.resolve(environment, "HEAD").await?.as_ref() == Some(&incoming.head)
                && self.current_branch(environment).await?.as_ref() == Some(&incoming.branch),
            "The branch has changed in the meantime. Update again."
        );
        ensure!(
            self.resolve(environment, &incoming.reference)
                .await?
                .as_ref()
                == Some(&incoming.commit),
            "{} has got other commits in the meantime. Update again.",
            incoming.upstream
        );
        // The short name makes the better message, but a tag or a local branch can have it too.
        let named = self.resolve(environment, &incoming.upstream).await?;
        let merged = if named.as_ref() == Some(&incoming.commit) {
            &incoming.upstream
        } else {
            &incoming.reference
        };
        let arguments: [&str; 5] = match method {
            UpdateMethod::Merge => ["-c", "merge.autoStash=false", "merge", "--no-edit", merged],
            UpdateMethod::Rebase => [
                "-c",
                "rebase.autoStash=false",
                "rebase",
                "--rebase-merges",
                &incoming.reference,
            ],
        };
        let failure = match self.try_run(environment, &arguments).await {
            Ok(ran) if ran.succeeded => None,
            Ok(ran) => Some(ran.message()),
            Err(error) => Some(format!("{error:#}")),
        };
        match failure {
            Some(message) if self.unfinished_operation().is_some() => Ok(UpdateOutcome::Stopped {
                upstream: incoming.upstream.clone(),
                saved: None,
                message,
            }),
            Some(message) => bail!(message),
            None => Ok(UpdateOutcome::Updated {
                upstream: incoming.upstream.clone(),
                commits: incoming.commits.clone(),
                changes: RestoredChanges::NothingSaved,
            }),
        }
    }
}

/// Git makes a stash first and takes the changes out of the files then, which fails for a file that
/// another program holds open. By then other files are without their changes.
pub(super) fn half_stashed(message: &str) -> ChangesAreAside {
    ChangesAreAside(format!(
        "All of your uncommitted changes are in the stash \"{message}\", but Git could not take them \
         out of every file. Some files are without them now. Close the program that holds the file \
         open, roll back what is still changed, and then get the changes from the stash"
    ))
}

/// A name that starts with a dash would be read as an option.
fn ensure_is_no_option(argument: &str) -> Result<()> {
    ensure!(
        !argument.starts_with('-'),
        "{argument:?} is not a valid name"
    );
    Ok(())
}

fn parse_listed_commits(output: &str) -> Vec<ListedCommit> {
    output
        .split('\u{1}')
        .filter_map(|record| {
            let mut fields = record.split('\0');
            let mut header = fields.next()?.trim_end_matches('\n').splitn(4, '\u{1f}');
            let sha = header.next()?.to_string();
            let author = header.next()?.to_string();
            let timestamp = header.next()?.parse().unwrap_or_default();
            let subject = header.next()?.to_string();
            let mut files = Vec::new();
            while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
                // The first letter follows the line break after the header.
                let Some(status) = status.trim_start_matches('\n').chars().next() else {
                    break;
                };
                files.push(ListedFile {
                    status,
                    path: path.to_string(),
                });
            }
            Some(ListedCommit {
                sha,
                author,
                timestamp,
                subject,
                files,
            })
        })
        .collect()
}
