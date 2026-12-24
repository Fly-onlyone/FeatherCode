//! The files that wait for a merge, read from the three stages of Git's index and never from the
//! conflict markers in the working tree.

use super::{
    FeatherGit, GitBinary, REGULAR_FILE_MODE, SUBMODULE_MODE, UnfinishedOperation, head,
    push_entry, records, refresh_index, run, split_at_tab, staged_entries,
};
use crate::repository::RepoPath;
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::HashMap;
use std::io::ErrorKind;
use util::ResultExt as _;

/// A longer version of a file is not loaded. One side can still be taken as a whole.
pub const MAXIMUM_MERGED_LENGTH: u64 = 8 * 1024 * 1024;
/// How far back in the history of a file the version is searched that a shelved change was made on.
const MOST_SEARCHED_VERSIONS: &str = "--max-count=50";
/// Names the blobs of an unshelved change, because Git has no state of its own for it.
const UNSHELVED_FILE: &str = "feather-unshelved";

/// A version of a file in Git's index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedVersion {
    pub mode: String,
    pub sha: String,
}

impl StagedVersion {
    pub fn is_regular_file(&self) -> bool {
        self.mode.starts_with("100")
    }

    pub fn is_submodule(&self) -> bool {
        self.mode == SUBMODULE_MODE
    }
}

/// A file with a conflict. "Yours" is the work of the user, also where Git calls it "theirs".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConflictedFile {
    pub path: RepoPath,
    pub base: Option<StagedVersion>,
    pub yours: Option<StagedVersion>,
    pub theirs: Option<StagedVersion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ConflictSide {
    Yours,
    Theirs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideChange {
    Modified,
    Added,
    Deleted,
    /// Neither the common ancestor nor this side has the file, as after two different renames.
    Missing,
}

impl ConflictedFile {
    pub fn version(&self, side: ConflictSide) -> Option<&StagedVersion> {
        match side {
            ConflictSide::Yours => self.yours.as_ref(),
            ConflictSide::Theirs => self.theirs.as_ref(),
        }
    }

    pub fn change(&self, side: ConflictSide) -> SideChange {
        match (&self.base, self.version(side)) {
            (Some(_), Some(_)) => SideChange::Modified,
            (None, Some(_)) => SideChange::Added,
            (Some(_), None) => SideChange::Deleted,
            (None, None) => SideChange::Missing,
        }
    }
}

/// Every conflict of a repository, and what the two sides are.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conflicts {
    pub files: Vec<ConflictedFile>,
    pub operation: Option<UnfinishedOperation>,
    /// Whether Git's "ours" is the other side, as during a rebase.
    pub is_reversed: bool,
    /// The branch or the commit of a side, when it has a name.
    pub yours: Option<String>,
    pub theirs: Option<String>,
    /// What is being done, in one sentence without its full stop.
    pub description: String,
}

/// The versions as a checkout would write them, with the line breaks and the encoding of the
/// working tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConflictContents {
    pub base: Option<Vec<u8>>,
    pub yours: Option<Vec<u8>>,
    pub theirs: Option<Vec<u8>>,
    pub working_file: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictVersions {
    Loaded(ConflictContents),
    TooLong,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictResolution {
    Take(ConflictSide),
    /// The whole file, as it is written into the working tree.
    Merged(Vec<u8>),
}

/// What the file in the working tree has to be, so that a resolution may replace it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExpectedFile {
    Anything,
    Content(Option<Vec<u8>>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveOutcome {
    Resolved,
    /// Something else changed the file in the working tree. Nothing was done.
    WorkingFileChanged,
}

/// A conflict that was resolved with a merged text, and what is needed to bring it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedConflict {
    pub file: ConflictedFile,
    content: Vec<u8>,
    /// The file as it was, mostly with conflict markers.
    previous: Option<Vec<u8>>,
    operation: Option<UnfinishedOperation>,
    head: Option<String>,
    unshelved: Option<String>,
}

/// A shelved change that has no place in the file as it is now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnshelvedConflict {
    pub path: RepoPath,
    pub base: Vec<u8>,
    pub yours: Vec<u8>,
    pub theirs: Vec<u8>,
}

impl FeatherGit {
    pub async fn conflicts(&self, environment: &HashMap<String, String>) -> Result<Conflicts> {
        let git = self.git(environment, None);
        let is_reversed = self.has_reversed_sides();
        let files = unmerged_files(&git, None, is_reversed).await?;
        if files.is_empty() {
            return Ok(Conflicts {
                operation: self.unfinished_operation(),
                is_reversed,
                ..Conflicts::default()
            });
        }
        let mut conflicts = self.name_sides(&git, &files).await?;
        conflicts.is_reversed = is_reversed;
        conflicts.files = files;
        Ok(conflicts)
    }

    /// A rebase applies the commits of the user to the other branch, so Git calls that one "ours".
    fn has_reversed_sides(&self) -> bool {
        self.rebased_branch().is_some()
    }

    /// The full name of the branch, or "detached HEAD". `None` without a rebase, and also for
    /// `git am`, which uses the same folder but applies patches to the branch of the user.
    fn rebased_branch(&self) -> Option<String> {
        ["rebase-merge/head-name", "rebase-apply/head-name"]
            .into_iter()
            .find_map(|name| self.state(name))
    }

    fn state(&self, name: &str) -> Option<String> {
        match std::fs::read_to_string(self.git_directory.join(name)) {
            Ok(text) => Some(text.trim().to_string()).filter(|text| !text.is_empty()),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                None
            }
            Err(error) => {
                log::error!("failed to read {name} of a Git repository: {error}");
                None
            }
        }
    }

    async fn name_sides(&self, git: &GitBinary, files: &[ConflictedFile]) -> Result<Conflicts> {
        let operation = self.unfinished_operation();
        let current = current_branch(git).await?;
        let mut conflicts = Conflicts {
            operation,
            ..Conflicts::default()
        };
        if let Some(branch) = self.rebased_branch() {
            let yours = branch
                .strip_prefix("refs/heads/")
                .map(str::to_string)
                .unwrap_or_else(|| "HEAD".to_string());
            let onto = ["rebase-merge/onto", "rebase-apply/onto"]
                .into_iter()
                .find_map(|name| self.state(name));
            let theirs = match onto {
                Some(onto) => Some(name_of_commit(git, &onto, &yours).await?),
                None => None,
            };
            let mut description = match &theirs {
                Some(theirs) => format!("Rebasing branch {yours} onto {theirs}"),
                None => format!("Rebasing branch {yours}"),
            };
            if let Some(commit) = described_commit(git, "REBASE_HEAD").await {
                description.push_str(&format!(". Current commit {commit}"));
            }
            conflicts.description = description;
            conflicts.yours = Some(yours);
            conflicts.theirs = theirs;
            return Ok(conflicts);
        }

        conflicts.yours = current;
        match operation {
            Some(UnfinishedOperation::Merge) => {
                let theirs = self.merged_name(git).await?;
                conflicts.description = match &conflicts.yours {
                    Some(yours) => format!("Merging {theirs} into branch {yours}"),
                    None => format!("Merging {theirs}"),
                };
                conflicts.theirs = Some(theirs);
            }
            Some(UnfinishedOperation::CherryPick) => {
                conflicts.theirs = short_sha(git, "CHERRY_PICK_HEAD").await;
                conflicts.description = match described_commit(git, "CHERRY_PICK_HEAD").await {
                    Some(commit) => format!("Conflicts during cherry-picking commit {commit}"),
                    None => "Conflicts during cherry-picking".to_string(),
                };
            }
            Some(UnfinishedOperation::Revert) => {
                conflicts.theirs = short_sha(git, "REVERT_HEAD")
                    .await
                    .map(|sha| format!("without {sha}"));
                conflicts.description = match described_commit(git, "REVERT_HEAD").await {
                    Some(commit) => format!("Conflicts during reverting commit {commit}"),
                    None => "Conflicts during reverting".to_string(),
                };
            }
            Some(UnfinishedOperation::Rebase) => {
                conflicts.description = "Conflicts during applying patches".to_string();
            }
            None if self.are_unshelved(files) => {
                conflicts.theirs = Some("shelf".to_string());
                conflicts.description = "Conflicts during unshelving".to_string();
            }
            None => {
                conflicts.theirs = Some("stash".to_string());
                conflicts.description = "Conflicts during unstashing".to_string();
            }
        }
        Ok(conflicts)
    }

    /// Several branches can point to the merged commit, and only the prepared message says which
    /// one the user named.
    async fn merged_name(&self, git: &GitBinary) -> Result<String> {
        if let Some(name) = self
            .state("MERGE_MSG")
            .as_deref()
            .and_then(name_in_merge_message)
        {
            return Ok(name);
        }
        name_of_commit(git, "MERGE_HEAD", "").await
    }

    fn are_unshelved(&self, files: &[ConflictedFile]) -> bool {
        let Some(unshelved) = self.state(UNSHELVED_FILE) else {
            return false;
        };
        files.iter().all(|file| {
            file.theirs
                .as_ref()
                .is_some_and(|theirs| unshelved.lines().any(|sha| sha == theirs.sha))
        })
    }

    pub async fn conflict_versions(
        &self,
        file: &ConflictedFile,
        environment: &HashMap<String, String>,
    ) -> Result<ConflictVersions> {
        let git = self.git(environment, None);
        for version in [&file.base, &file.yours, &file.theirs]
            .into_iter()
            .flatten()
            .filter(|version| !version.is_submodule())
        {
            let length = run(&git, &["cat-file", "-s", &version.sha], None).await?;
            let length: u64 = str::from_utf8(&length)?.trim().parse()?;
            if length > MAXIMUM_MERGED_LENGTH {
                return Ok(ConflictVersions::TooLong);
            }
        }
        let path = self.working_directory.join(file.path.as_std_path());
        let metadata = smol::fs::symlink_metadata(&path).await;
        if metadata.is_ok_and(|metadata| metadata.len() > 2 * MAXIMUM_MERGED_LENGTH) {
            return Ok(ConflictVersions::TooLong);
        }
        Ok(ConflictVersions::Loaded(ConflictContents {
            base: checked_out(&git, &file.path, file.base.as_ref()).await?,
            yours: checked_out(&git, &file.path, file.yours.as_ref()).await?,
            theirs: checked_out(&git, &file.path, file.theirs.as_ref()).await?,
            working_file: self.working_file(&file.path).await?,
        }))
    }

    /// `None` when there is no regular file at this path.
    async fn working_file(&self, path: &RepoPath) -> Result<Option<Vec<u8>>> {
        let file = self.working_directory.join(path.as_std_path());
        match smol::fs::symlink_metadata(&file).await {
            Ok(metadata) if metadata.is_file() => smol::fs::read(&file)
                .await
                .map(Some)
                .with_context(|| format!("{} cannot be read", path.as_unix_str())),
            Ok(_) => Ok(None),
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) =>
            {
                Ok(None)
            }
            Err(error) => {
                Err(error).with_context(|| format!("{} cannot be read", path.as_unix_str()))
            }
        }
    }

    /// Writes the file and tells Git that its conflict is resolved. `file` is what the user decided
    /// about, so nothing happens when the index holds something else by now.
    pub async fn resolve_conflict(
        &self,
        file: &ConflictedFile,
        resolution: ConflictResolution,
        expected: ExpectedFile,
        environment: &HashMap<String, String>,
    ) -> Result<ResolveOutcome> {
        let git = self.git(environment, None);
        let name = file.path.as_unix_str();
        let is_reversed = self.has_reversed_sides();
        let current = unmerged_files(&git, Some(&file.path), is_reversed).await?;
        ensure!(
            current.first() == Some(file),
            "The conflict in {name} is not the same any more. Nothing was changed."
        );
        if let ExpectedFile::Content(expected) = expected
            && self.working_file(&file.path).await? != expected
        {
            return Ok(ResolveOutcome::WorkingFileChanged);
        }

        let mode = match resolution {
            ConflictResolution::Take(side) => match file.version(side) {
                Some(version) if version.is_submodule() => {
                    self.stage_version(&git, &file.path, version).await?;
                    self.forget_unshelved(&git).await;
                    return Ok(ResolveOutcome::Resolved);
                }
                Some(version) => {
                    let is_first_side = (side == ConflictSide::Yours) != is_reversed;
                    let stage = if is_first_side { "--ours" } else { "--theirs" };
                    self.write_index(
                        &git,
                        &[
                            "--literal-pathspecs",
                            "checkout",
                            "--quiet",
                            stage,
                            "--",
                            name,
                        ],
                        None,
                    )
                    .await
                    .with_context(|| format!("{name} could not be written"))?;
                    Some(version.mode.clone())
                }
                None => {
                    self.write_index(
                        &git,
                        &[
                            "--literal-pathspecs",
                            "rm",
                            "--force",
                            "--quiet",
                            "--",
                            name,
                        ],
                        None,
                    )
                    .await
                    .with_context(|| format!("{name} could not be deleted"))?;
                    self.forget_unshelved(&git).await;
                    return Ok(ResolveOutcome::Resolved);
                }
            },
            ConflictResolution::Merged(content) => {
                self.write_merged(file, &content).await?;
                merged_mode(file)
            }
        };

        self.write_index(
            &git,
            &["--literal-pathspecs", "add", "--force", "--", name],
            None,
        )
        .await
        .with_context(|| {
            format!("{name} was written, but Git could not mark its conflict as resolved")
        })?;
        if let Some(mode) = mode {
            self.keep_mode(&git, &file.path, &mode).await.log_err();
        }
        self.forget_unshelved(&git).await;
        Ok(ResolveOutcome::Resolved)
    }

    /// Resolves a conflict with a merged text, so that it can be brought back. `None` when something
    /// else changed the file, and then nothing was done.
    pub async fn resolve_conflict_for_now(
        &self,
        file: &ConflictedFile,
        content: Vec<u8>,
        previous: Option<Vec<u8>>,
        environment: &HashMap<String, String>,
    ) -> Result<Option<ResolvedConflict>> {
        let git = self.git(environment, None);
        let resolved = ResolvedConflict {
            file: file.clone(),
            content: content.clone(),
            previous: previous.clone(),
            operation: self.unfinished_operation(),
            head: head(&git).await?,
            unshelved: self.state(UNSHELVED_FILE),
        };
        let outcome = self
            .resolve_conflict(
                file,
                ConflictResolution::Merged(content),
                ExpectedFile::Content(previous),
                environment,
            )
            .await;
        match outcome {
            Ok(ResolveOutcome::Resolved) => Ok(Some(resolved)),
            Ok(ResolveOutcome::WorkingFileChanged) => Ok(None),
            Err(error) => {
                // The file can be written already while Git still waits for its conflict. When it does
                // not, somebody else has resolved it, perhaps with the same text.
                let is_reversed = self.has_reversed_sides();
                let still_waits = unmerged_files(&git, Some(&file.path), is_reversed)
                    .await
                    .log_err()
                    .is_some_and(|files| files.first() == Some(file));
                if still_waits
                    && self
                        .working_file(&file.path)
                        .await
                        .log_err()
                        .flatten()
                        .as_ref()
                        == Some(&resolved.content)
                {
                    self.write_previous(&resolved)
                        .await
                        .context("The file could not be put back")?;
                }
                Err(error)
            }
        }
    }

    /// Puts the three versions back into Git's index and the file back to what it was. Refuses when
    /// anything has changed since then.
    pub async fn restore_conflict(
        &self,
        resolved: &ResolvedConflict,
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        let git = self.git(environment, None);
        let name = resolved.file.path.as_unix_str();
        ensure!(
            self.unfinished_operation() == resolved.operation && head(&git).await? == resolved.head,
            "{name} stays resolved, because Git has gone on since then."
        );
        let changed = || format!("{name} was changed since then, so it stays as it is.");
        ensure!(
            self.working_file(&resolved.file.path).await?.as_ref() == Some(&resolved.content),
            changed()
        );
        let is_reversed = self.has_reversed_sides();
        ensure!(
            unmerged_files(&git, Some(&resolved.file.path), is_reversed)
                .await?
                .is_empty(),
            changed()
        );
        // Whatever else was staged for this file would be lost.
        refresh_index(&git).await;
        let tracked = run(
            &git,
            &["--literal-pathspecs", "ls-files", "-z", "--", name],
            None,
        )
        .await?;
        let different = run(
            &git,
            &[
                "--literal-pathspecs",
                "diff-files",
                "--name-only",
                "-z",
                "--",
                name,
            ],
            None,
        )
        .await?;
        ensure!(!tracked.is_empty() && different.is_empty(), changed());

        let file = &resolved.file;
        let (second, third) = if is_reversed {
            (&file.theirs, &file.yours)
        } else {
            (&file.yours, &file.theirs)
        };
        let mut input = Vec::new();
        push_entry(&mut input, "0", &no_sha(), name.as_bytes());
        for (stage, version) in [(1, &file.base), (2, second), (3, third)] {
            if let Some(version) = version {
                let staged = format!("{} {stage}", version.sha);
                push_entry(&mut input, &version.mode, &staged, name.as_bytes());
            }
        }
        self.write_index(&git, &["update-index", "-z", "--index-info"], Some(&input))
            .await?;
        self.write_previous(resolved)
            .await
            .with_context(|| format!("The conflict in {name} is back, but not its markers"))?;
        if let Some(unshelved) = &resolved.unshelved
            && self.state(UNSHELVED_FILE).is_none()
        {
            smol::fs::write(self.git_directory.join(UNSHELVED_FILE), unshelved)
                .await
                .log_err();
        }
        Ok(())
    }

    async fn write_previous(&self, resolved: &ResolvedConflict) -> Result<()> {
        let path = self
            .working_directory
            .join(resolved.file.path.as_std_path());
        match &resolved.previous {
            Some(previous) => smol::fs::write(&path, previous).await?,
            None => smol::fs::remove_file(&path).await?,
        }
        Ok(())
    }

    async fn write_merged(&self, file: &ConflictedFile, content: &[u8]) -> Result<()> {
        let name = file.path.as_unix_str();
        ensure!(
            [&file.yours, &file.theirs]
                .into_iter()
                .all(|version| version.as_ref().is_some_and(StagedVersion::is_regular_file)),
            "{name} cannot be merged, because it is not a file on both sides."
        );
        let path = self.working_directory.join(file.path.as_std_path());
        match smol::fs::symlink_metadata(&path).await {
            Ok(metadata) => ensure!(metadata.is_file(), "{name} is not a file any more."),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if let Some(folder) = path.parent() {
                    smol::fs::create_dir_all(folder).await?;
                }
            }
            Err(error) => {
                return Err(error).with_context(|| format!("{name} could not be written"));
            }
        }
        smol::fs::write(&path, content)
            .await
            .with_context(|| format!("{name} could not be written"))
    }

    async fn stage_version(
        &self,
        git: &GitBinary,
        path: &RepoPath,
        version: &StagedVersion,
    ) -> Result<()> {
        let path = path.as_unix_str().as_bytes();
        let mut input = Vec::new();
        push_entry(&mut input, "0", &no_sha(), path);
        push_entry(&mut input, &version.mode, &version.sha, path);
        self.write_index(git, &["update-index", "-z", "--index-info"], Some(&input))
            .await
    }

    /// `git add` takes the mode from the first side when the file system knows no executable bit.
    async fn keep_mode(&self, git: &GitBinary, path: &RepoPath, mode: &str) -> Result<()> {
        if !cfg!(windows) {
            return Ok(());
        }
        let output = run(
            git,
            &[
                "--literal-pathspecs",
                "ls-files",
                "--stage",
                "-z",
                "--",
                path.as_unix_str(),
            ],
            None,
        )
        .await?;
        for (_, entry) in staged_entries(&output)? {
            if entry.mode != mode {
                let version = StagedVersion {
                    mode: mode.to_string(),
                    sha: entry.sha,
                };
                self.stage_version(git, path, &version).await?;
            }
        }
        Ok(())
    }

    /// The newest committed version of a file that `is_wanted` accepts, as a checkout would write it.
    pub async fn find_version(
        &self,
        path: &RepoPath,
        is_wanted: impl Fn(&[u8]) -> bool,
        environment: &HashMap<String, String>,
    ) -> Result<Option<Vec<u8>>> {
        let git = self.git(environment, None);
        if head(&git).await?.is_none() {
            return Ok(None);
        }
        let commits = run(
            &git,
            &[
                "--literal-pathspecs",
                "log",
                MOST_SEARCHED_VERSIONS,
                "--format=%H",
                "HEAD",
                "--",
                path.as_unix_str(),
            ],
            None,
        )
        .await?;
        for commit in str::from_utf8(&commits)?.lines() {
            let revision = format!("{commit}:{}", path.as_unix_str());
            // The commit that deleted the file has no version of it.
            let Ok(content) = run(&git, &["cat-file", "--filters", &revision], None).await else {
                continue;
            };
            if is_wanted(&content) {
                return Ok(Some(content));
            }
        }
        Ok(None)
    }

    /// Puts shelved changes that do not fit into the index, the way `git stash pop` leaves them.
    /// The files themselves stay as they are.
    pub async fn record_unshelved_conflicts(
        &self,
        conflicts: &[UnshelvedConflict],
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        let git = self.git(environment, None);
        ensure!(
            self.unfinished_operation().is_none()
                && unmerged_files(&git, None, false).await?.is_empty(),
            "Finish the merge that waits first. Then unshelve again."
        );
        let mut input = Vec::new();
        let mut unshelved = String::new();
        refresh_index(&git).await;
        for conflict in conflicts {
            let path = conflict.path.as_unix_str();
            let changed = async |arguments: &[&str]| -> Result<bool> {
                let mut arguments = arguments.to_vec();
                arguments.extend(["--name-only", "-z", "--", path]);
                Ok(!run(&git, &arguments, None).await?.is_empty())
            };
            ensure!(
                !(changed(&["--literal-pathspecs", "diff-index", "--cached", "HEAD"]).await?
                    && changed(&["--literal-pathspecs", "diff-files"]).await?),
                "Only a part of the changes in {path} is staged, and the conflict would replace what \
                 is staged. Commit or unstage it first."
            );
            ensure!(
                self.working_file(&conflict.path).await?.as_ref() == Some(&conflict.yours),
                "{path} was changed at the same time. Try again."
            );
            let output = run(
                &git,
                &[
                    "--literal-pathspecs",
                    "ls-files",
                    "--stage",
                    "-z",
                    "--",
                    path,
                ],
                None,
            )
            .await?;
            let mode = staged_entries(&output)?
                .into_iter()
                .next()
                .map(|(_, entry)| entry.mode)
                .with_context(|| format!("Git does not know {path}"))?;
            let path_argument = format!("--path={path}");
            push_entry(&mut input, "0", &no_sha(), path.as_bytes());
            for (stage, content) in [&conflict.base, &conflict.yours, &conflict.theirs]
                .into_iter()
                .enumerate()
            {
                let sha = run(
                    &git,
                    &["hash-object", "-w", &path_argument, "--stdin"],
                    Some(content),
                )
                .await?;
                let sha = String::from_utf8(sha)?.trim().to_string();
                push_entry(
                    &mut input,
                    &mode,
                    &format!("{sha} {}", stage + 1),
                    path.as_bytes(),
                );
                if stage == 2 {
                    unshelved.push_str(&sha);
                    unshelved.push('\n');
                }
            }
        }
        smol::fs::write(self.git_directory.join(UNSHELVED_FILE), unshelved).await?;
        self.write_index(&git, &["update-index", "-z", "--index-info"], Some(&input))
            .await
    }

    async fn forget_unshelved(&self, git: &GitBinary) {
        let file = self.git_directory.join(UNSHELVED_FILE);
        if !file.exists() {
            return;
        }
        let has_conflicts = unmerged_files(git, None, false)
            .await
            .log_err()
            .is_none_or(|files| !files.is_empty());
        if !has_conflicts {
            smol::fs::remove_file(&file).await.log_err();
        }
    }
}

fn no_sha() -> String {
    "0".repeat(40)
}

/// A changed mode wins over the old one, like a changed line does.
fn merged_mode(file: &ConflictedFile) -> Option<String> {
    let yours = file.yours.as_ref()?;
    let theirs = file.theirs.as_ref()?;
    let base_mode = file
        .base
        .as_ref()
        .map_or(REGULAR_FILE_MODE, |base| base.mode.as_str());
    Some(if yours.mode == base_mode {
        theirs.mode.clone()
    } else {
        yours.mode.clone()
    })
}

async fn unmerged_files(
    git: &GitBinary,
    path: Option<&RepoPath>,
    is_reversed: bool,
) -> Result<Vec<ConflictedFile>> {
    let mut arguments = vec!["--literal-pathspecs", "ls-files", "--unmerged", "-z"];
    if let Some(path) = path {
        arguments.extend(["--", path.as_unix_str()]);
    }
    parse_unmerged(&run(git, &arguments, None).await?, is_reversed)
}

fn parse_unmerged(output: &[u8], is_reversed: bool) -> Result<Vec<ConflictedFile>> {
    let mut files: Vec<ConflictedFile> = Vec::new();
    for record in records(output) {
        let (details, path) = split_at_tab(record).context("Git listed a file without a name")?;
        let mut details = str::from_utf8(details)?.split(' ');
        let (Some(mode), Some(sha), Some(stage)) = (details.next(), details.next(), details.next())
        else {
            bail!("Git listed a conflict in an unknown form");
        };
        let path = str::from_utf8(path).map_err(|_| {
            anyhow!(
                "The name of {} is not Unicode text. Resolve this conflict in a terminal.",
                String::from_utf8_lossy(path)
            )
        })?;
        let path = RepoPath::new(path)?;
        if files.last().is_none_or(|file| file.path != path) {
            files.push(ConflictedFile {
                path,
                base: None,
                yours: None,
                theirs: None,
            });
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        let version = Some(StagedVersion {
            mode: mode.to_string(),
            sha: sha.to_string(),
        });
        match (stage, is_reversed) {
            ("1", _) => file.base = version,
            ("2", false) | ("3", true) => file.yours = version,
            ("3", false) | ("2", true) => file.theirs = version,
            _ => bail!("Git listed a conflict in an unknown form"),
        }
    }
    Ok(files)
}

async fn checked_out(
    git: &GitBinary,
    path: &RepoPath,
    version: Option<&StagedVersion>,
) -> Result<Option<Vec<u8>>> {
    let Some(version) = version.filter(|version| !version.is_submodule()) else {
        return Ok(None);
    };
    if !version.is_regular_file() {
        return run(git, &["cat-file", "blob", &version.sha], None)
            .await
            .map(Some);
    }
    let path = format!("--path={}", path.as_unix_str());
    run(git, &["cat-file", "--filters", &path, &version.sha], None)
        .await
        .map(Some)
}

async fn text(git: &GitBinary, arguments: &[&str]) -> Option<String> {
    let output = run(git, arguments, None).await.ok()?;
    let text = String::from_utf8_lossy(&output).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// The branch, or the short hash of a commit that is checked out without one.
async fn current_branch(git: &GitBinary) -> Result<Option<String>> {
    if let Some(branch) = text(git, &["symbolic-ref", "--quiet", "--short", "HEAD"]).await {
        return Ok(Some(branch));
    }
    Ok(short_sha(git, "HEAD").await)
}

async fn short_sha(git: &GitBinary, revision: &str) -> Option<String> {
    text(
        git,
        &["rev-parse", "--short", "--verify", "--quiet", revision],
    )
    .await
}

/// The short hash and the first line of the message.
async fn described_commit(git: &GitBinary, revision: &str) -> Option<String> {
    text(
        git,
        &["log", "--max-count=1", "--format=%h: %s", revision, "--"],
    )
    .await
}

/// A branch or a tag at the commit, else its short hash.
async fn name_of_commit(git: &GitBinary, commit: &str, other_than: &str) -> Result<String> {
    let points_at = format!("--points-at={commit}");
    let names = text(
        git,
        &[
            "for-each-ref",
            &points_at,
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
            "refs/tags",
        ],
    )
    .await
    .unwrap_or_default();
    let name = names
        .lines()
        .filter(|name| !name.ends_with("/HEAD"))
        .filter_map(|name| {
            ["refs/heads/", "refs/remotes/", "refs/tags/"]
                .into_iter()
                .find_map(|prefix| name.strip_prefix(prefix))
        })
        .find(|name| *name != other_than);
    match name {
        Some(name) => Ok(name.to_string()),
        None => short_sha(git, commit)
            .await
            .with_context(|| format!("Git does not know the commit {commit}")),
    }
}

/// Reads "Merge branch 'topic' into main" and its relatives, which Git never translates.
pub(super) fn name_in_merge_message(message: &str) -> Option<String> {
    let line = message.lines().next()?;
    let (is_branch, rest) = [
        ("Merge branch '", true),
        ("Merge remote-tracking branch '", false),
        ("Merge tag '", false),
    ]
    .into_iter()
    .find_map(|(start, is_branch)| Some((is_branch, line.strip_prefix(start)?)))?;
    let (name, rest) = rest.split_once('\'')?;
    if name.is_empty() {
        return None;
    }
    // A pull names the branch of the other repository, which often has the name of the current one.
    if is_branch && rest.starts_with(" of ") {
        return Some(format!("{name} of the remote"));
    }
    Some(name.to_string())
}
