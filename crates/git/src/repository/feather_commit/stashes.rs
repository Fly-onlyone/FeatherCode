//! The stashes of a repository. Each one is named by its commit and not by its number, because the
//! numbers change with every stash that is added or removed.

use super::{
    FeatherGit,
    history::{ensure_no_unmerged_files, unmerged_files},
    joined_paths, records, run,
};
use crate::repository::{GitBinary, RepoPath, feather_remote::half_stashed};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::HashMap;
use util::ResultExt as _;

const NO_SUCH_STASH: &str = "This stash is not there any more.";
const NOT_TRUSTED: &str =
    "This project is not trusted, so Feather does not change its files. Trust it first.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StashedFile {
    /// Git's letter, such as `A`, `M` or `D`, or `?` for a file that Git did not know.
    pub status: char,
    pub path: RepoPath,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnstashOutcome {
    Restored,
    /// The changes are in the files with conflict markers, and the stash still has them too.
    Conflicts(Vec<String>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewStash {
    pub message: String,
    /// What is in Git's index stays there and in the files.
    pub keep_index: bool,
    pub include_untracked: bool,
}

/// The changed files that Git tracks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrackedChanges {
    pub paths: Vec<RepoPath>,
    pub staged: Vec<RepoPath>,
    /// Files whose staged version is neither the last commit nor the file.
    pub partly_staged: Vec<RepoPath>,
}

impl FeatherGit {
    pub async fn tracked_changes(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<TrackedChanges> {
        let output = run(
            &self.git(environment, None),
            &[
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "--untracked-files=no",
                "--ignore-submodules=all",
            ],
            None,
        )
        .await?;
        let mut changes = TrackedChanges::default();
        for record in records(&output) {
            let (Some([index, file]), Some(path)) = (record.first_chunk::<2>(), record.get(3..))
            else {
                bail!("Git listed a change in an unknown form");
            };
            let path = str::from_utf8(path).map_err(|_| {
                anyhow!(
                    "The name of {} is not Unicode text.",
                    String::from_utf8_lossy(path)
                )
            })?;
            let path = RepoPath::new(path)?;
            if *index != b' ' {
                changes.staged.push(path.clone());
                // `git rm --cached` leaves the file, and Git does not list it when it is ignored.
                let is_kept = *index == b'D'
                    && smol::fs::symlink_metadata(self.working_directory.join(path.as_std_path()))
                        .await
                        .is_ok_and(|metadata| !metadata.is_dir());
                if *file != b' ' || is_kept {
                    changes.partly_staged.push(path.clone());
                }
            }
            changes.paths.push(path);
        }
        Ok(changes)
    }

    /// Stages files as they are now, also when they are deleted.
    pub async fn stage_files(
        &self,
        paths: &[RepoPath],
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        self.write_index(
            &self.git(environment, None),
            &["update-index", "--add", "--remove", "-z", "--stdin"],
            Some(&joined_paths(paths)),
        )
        .await
    }

    fn stash_git(&self, environment: &HashMap<String, String>) -> GitBinary {
        let mut environment = environment.clone();
        // Some messages are read below, so they must not be translated.
        environment.insert("LANGUAGE".into(), "en".into());
        self.git(&environment, None)
    }

    fn ensure_stash_can_be_used(&self) -> Result<()> {
        ensure!(self.is_trusted, NOT_TRUSTED);
        if let Some(operation) = self.unfinished_operation() {
            bail!("Finish the {} first.", operation.name());
        }
        Ok(())
    }

    /// The files that a stash holds, with those that Git did not know at the end.
    pub async fn stashed_files(
        &self,
        sha: &str,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<StashedFile>> {
        ensure!(!sha.starts_with('-'), NO_SUCH_STASH);
        let git = self.stash_git(environment);
        let changed = run(
            &git,
            &[
                "diff-tree",
                "-r",
                "--no-renames",
                "--name-status",
                "-z",
                &format!("{sha}^1"),
                sha,
            ],
            None,
        )
        .await?;
        let mut files = Vec::new();
        let mut fields = records(&changed);
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            if let Some(path) = RepoPath::new(&String::from_utf8_lossy(path)).log_err() {
                files.push(StashedFile {
                    status: status.first().map_or('M', |byte| char::from(*byte)),
                    path,
                });
            }
        }

        // A third parent holds the files that Git did not know.
        let untracked = format!("{sha}^3");
        let has_untracked = git
            .build_command(&["rev-parse", "--verify", "--quiet", untracked.as_str()])
            .output()
            .await?
            .status
            .success();
        if has_untracked {
            let listed = run(
                &git,
                &["ls-tree", "-r", "-z", "--name-only", &untracked],
                None,
            )
            .await?;
            for path in records(&listed) {
                if let Some(path) = RepoPath::new(&String::from_utf8_lossy(path)).log_err() {
                    files.push(StashedFile { status: '?', path });
                }
            }
        }
        Ok(files)
    }

    /// Puts the changes of a stash into the files. It refuses when others would be overwritten.
    pub async fn take_stash(
        &self,
        sha: &str,
        removes_it: bool,
        environment: &HashMap<String, String>,
    ) -> Result<UnstashOutcome> {
        self.ensure_stash_can_be_used()?;
        let git = self.stash_git(environment);
        // Conflicts from before would look as if this stash had made them, and the user would drop it.
        ensure_no_unmerged_files(&git).await?;
        let new_files = self
            .stashed_files(sha, environment)
            .await?
            .into_iter()
            .filter(|file| matches!(file.status, 'A' | '?'))
            .map(|file| file.path.as_unix_str().to_string())
            .collect();
        self.ensure_no_file_in_the_way(&git, &new_files).await?;
        let stash = name_of_stash(&git, sha).await?;
        let command = if removes_it { "pop" } else { "apply" };
        match run(&git, &["stash", command, "--quiet", &stash], None).await {
            Ok(_) => Ok(UnstashOutcome::Restored),
            Err(error) => {
                let conflicts = unmerged_files(&git).await?;
                if conflicts.is_empty() {
                    return Err(error);
                }
                Ok(UnstashOutcome::Conflicts(conflicts.into_iter().collect()))
            }
        }
    }

    /// Creates a branch where the stash was made, checks it out and puts the changes there.
    pub async fn branch_from_stash(
        &self,
        sha: &str,
        branch: &str,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        self.ensure_stash_can_be_used()?;
        let git = self.stash_git(environment);
        let is_valid = git
            .build_command(&["check-ref-format", "--branch", branch])
            .output()
            .await?
            .status
            .success();
        ensure!(
            is_valid && !branch.starts_with(['@', '-']),
            "{branch:?} is not a valid name for a branch"
        );
        let stash = name_of_stash(&git, sha).await?;
        run(&git, &["stash", "branch", branch, &stash], None).await?;
        Ok(())
    }

    pub async fn drop_stash(&self, sha: &str, environment: &HashMap<String, String>) -> Result<()> {
        let git = self.stash_git(environment);
        let stash = name_of_stash(&git, sha).await?;
        run(&git, &["stash", "drop", "--quiet", &stash], None).await?;
        Ok(())
    }

    /// Deletes all stashes, but only when they still are the ones that the user was asked about.
    pub async fn clear_stashes(
        &self,
        expected: &[String],
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        let git = self.stash_git(environment);
        ensure!(
            stashes(&git).await? == expected,
            "The stashes have changed in the meantime, so none was deleted. Look at the list again."
        );
        run(&git, &["stash", "clear"], None).await?;
        Ok(())
    }

    pub async fn stash_changes(
        &self,
        stash: &NewStash,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        self.ensure_stash_can_be_used()?;
        let git = self.stash_git(environment);
        ensure_no_unmerged_files(&git).await?;
        let before = stashes(&git).await?;
        let mut arguments = vec!["stash", "push"];
        if stash.keep_index {
            arguments.push("--keep-index");
        }
        if stash.include_untracked {
            arguments.push("--include-untracked");
        }
        let message = stash.message.trim();
        if !message.is_empty() {
            arguments.extend(["--message", message]);
        }
        let pushed = run(&git, &arguments, None).await;
        let is_there = stashes(&git).await?.len() > before.len();
        match pushed {
            Err(error) if is_there => {
                let name = if message.is_empty() {
                    "stash@{0}"
                } else {
                    message
                };
                Err(error.context(half_stashed(name)))
            }
            Err(error) => Err(error),
            Ok(_) => {
                ensure!(is_there, "There are no changes to stash.");
                Ok(())
            }
        }
    }
}

/// The commits of the stashes, the newest first.
async fn stashes(git: &GitBinary) -> Result<Vec<String>> {
    let output = run(git, &["stash", "list", "--format=%H"], None).await?;
    Ok(String::from_utf8(output)?
        .lines()
        .map(str::to_string)
        .collect())
}

async fn name_of_stash(git: &GitBinary, sha: &str) -> Result<String> {
    let position = stashes(git)
        .await?
        .iter()
        .position(|stash| stash == sha)
        .context(NO_SUCH_STASH)?;
    Ok(format!("stash@{{{position}}}"))
}
