//! Feather: commits chosen files and hunks through an index of its own. Git's index keeps what was
//! staged elsewhere, hooks see exactly what is committed, and a commit that fails leaves nothing
//! behind.

use super::{AskPassDelegate, CommitOptions, GitBinary, GitBinaryCommandError, RepoPath};
use anyhow::{Context as _, Result, bail, ensure};
use collections::{BTreeMap, HashMap, HashSet};
use futures::{AsyncWriteExt as _, future::join};
use gpui::BackgroundExecutor;
use std::{
    collections::BTreeSet,
    io::ErrorKind,
    ops::Range,
    path::{Path, PathBuf},
    time::Duration,
};
use util::{ResultExt as _, command::Stdio};
use uuid::Uuid;

mod amend;
mod branches;
mod conflicts;
mod history;
mod remotes;
mod revisions;
mod stashes;
#[cfg(test)]
mod tests;

pub use amend::UnpushedCommit;
pub use conflicts::*;
pub use history::*;
pub use remotes::ConfiguredRemote;
pub use revisions::FileRevision;
pub use stashes::*;

const SUBMODULE_MODE: &str = "160000";
const REGULAR_FILE_MODE: &str = "100644";
/// Hunks of longer files are not offered one by one.
const MAXIMUM_LENGTH_FOR_HUNKS: u64 = 4 * 1024 * 1024;
const MAXIMUM_PATH_ARGUMENTS: usize = 50;
const INDEX_LOCK_ATTEMPTS: usize = 10;
const INDEX_LOCK_DELAY: Duration = Duration::from_millis(200);

/// The Git commands behind the commit window and the shelf, for a repository on this computer.
#[derive(Clone)]
pub struct FeatherGit {
    pub(super) git_binary_path: PathBuf,
    pub(super) working_directory: PathBuf,
    pub(super) git_directory: PathBuf,
    pub(super) executor: BackgroundExecutor,
    pub(super) is_trusted: bool,
}

pub struct ChosenCommit {
    pub message: String,
    pub author: Option<(String, String)>,
    pub options: CommitOptions,
    pub files: Vec<ChosenFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenFile {
    pub path: RepoPath,
    /// `None` takes the file as it is in the working tree, which can also be a deletion, a new mode
    /// or another commit of a submodule. `Some` is what Git stores, after its own conversions.
    pub content: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub struct CommitOutcome {
    pub sha: String,
    /// What the hooks and Git wrote.
    pub output: String,
    /// Why Git's index still shows committed files as changed. The commit itself is there.
    pub index_problem: Option<String>,
}

/// While one of these is not finished, a commit always holds every change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnfinishedOperation {
    Merge,
    Rebase,
    CherryPick,
    Revert,
}

impl UnfinishedOperation {
    pub fn name(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::CherryPick => "cherry-pick",
            Self::Revert => "revert",
        }
    }
}

/// What Git would store for a changed file, compared with the last commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FileHunks {
    pub old: Vec<u8>,
    pub hunks: Vec<ChangedLines>,
}

/// Lines counted from zero, without lines of context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangedLines {
    pub old: Range<usize>,
    pub new: Range<usize>,
    pub new_text: Vec<u8>,
}

/// What is taken of a hunk. Positions count from the first line of each side of the hunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HunkPart {
    Whole,
    Lines {
        /// The old lines whose removal is taken.
        old: BTreeSet<usize>,
        /// The new lines that are taken.
        new: BTreeSet<usize>,
    },
}

impl FileHunks {
    /// Like [`Self::compose`], also with single lines of a hunk.
    pub fn compose_parts(&self, parts: &BTreeMap<usize, HunkPart>) -> Vec<u8> {
        let lines = split_lines(&self.old);
        let mut content = Vec::with_capacity(self.old.len());
        let mut position = 0;
        for (index, hunk) in self.hunks.iter().enumerate() {
            let Some(part) = parts.get(&index) else {
                continue;
            };
            extend_with_lines(&mut content, &lines, position..hunk.old.start);
            position = hunk.old.end;
            match part {
                HunkPart::Whole => content.extend_from_slice(&hunk.new_text),
                HunkPart::Lines { old, new } => {
                    let old_lines = lines.get(hunk.old.clone()).unwrap_or_default();
                    let new_lines = split_lines(&hunk.new_text);
                    // An old line that stays and the new line that would replace it are next to each
                    // other, so that one of two changed lines can be taken.
                    let lines = (0..old_lines.len().max(new_lines.len())).flat_map(|position| {
                        let staying = old_lines.get(position).filter(|_| !old.contains(&position));
                        let taken = new_lines.get(position).filter(|_| new.contains(&position));
                        staying.into_iter().chain(taken)
                    });
                    for line in lines {
                        // The last line of a file can lack its line break, and here it may no
                        // longer be the last one.
                        if content.last().is_some_and(|byte| *byte != b'\n') {
                            if line.ends_with(b"\r\n") {
                                content.push(b'\r');
                            }
                            content.push(b'\n');
                        }
                        content.extend_from_slice(line);
                    }
                }
            }
        }
        extend_with_lines(&mut content, &lines, position..lines.len());
        content
    }

    /// The last commit's text with only the chosen hunks changed.
    pub fn compose(&self, is_chosen: impl Fn(usize) -> bool) -> Vec<u8> {
        let lines = split_lines(&self.old);
        let mut content = Vec::with_capacity(self.old.len());
        let mut position = 0;
        for (index, hunk) in self.hunks.iter().enumerate() {
            if !is_chosen(index) {
                continue;
            }
            extend_with_lines(&mut content, &lines, position..hunk.old.start);
            content.extend_from_slice(&hunk.new_text);
            position = hunk.old.end;
        }
        extend_with_lines(&mut content, &lines, position..lines.len());
        content
    }

    pub fn old_text(&self, hunk: &ChangedLines) -> Vec<u8> {
        let mut text = Vec::new();
        extend_with_lines(&mut text, &split_lines(&self.old), hunk.old.clone());
        text
    }
}

fn extend_with_lines(content: &mut Vec<u8>, lines: &[&[u8]], range: Range<usize>) {
    for line in lines.get(range).unwrap_or_default() {
        content.extend_from_slice(line);
    }
}

/// Lines with their line feeds.
fn split_lines(text: &[u8]) -> Vec<&[u8]> {
    text.split_inclusive(|&byte| byte == b'\n').collect()
}

/// A file of the last commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadFile {
    pub is_executable: bool,
    /// Whether the working tree, or on Windows Git's index, has another mode.
    pub is_mode_changed: bool,
    /// What a checkout would write.
    pub content: Vec<u8>,
    /// Whether a checkout writes something else than what Git stores, for example other line breaks.
    pub is_converted: bool,
}

struct TreeEntry {
    mode: String,
    sha: String,
}

struct TemporaryFiles(Vec<PathBuf>);

impl Drop for TemporaryFiles {
    fn drop(&mut self) {
        for path in &self.0 {
            if let Err(error) = std::fs::remove_file(path)
                && error.kind() != ErrorKind::NotFound
            {
                log::error!("failed to remove {}: {error}", path.display());
            }
        }
    }
}

impl FeatherGit {
    fn git(&self, environment: &HashMap<String, String>, index: Option<&Path>) -> GitBinary {
        let mut git = GitBinary::new(
            self.git_binary_path.clone(),
            self.working_directory.clone(),
            self.git_directory.clone(),
            self.executor.clone(),
            self.is_trusted,
        )
        .envs(environment.clone());
        git.envs.remove("GIT_INDEX_FILE");
        git.index_file_path = index.map(Path::to_path_buf);
        git
    }

    pub fn working_directory(&self) -> &Path {
        &self.working_directory
    }

    pub fn unfinished_operation(&self) -> Option<UnfinishedOperation> {
        // A stopped rebase leaves CHERRY_PICK_HEAD behind as well.
        [
            ("rebase-merge", UnfinishedOperation::Rebase),
            ("rebase-apply", UnfinishedOperation::Rebase),
            ("MERGE_HEAD", UnfinishedOperation::Merge),
            ("CHERRY_PICK_HEAD", UnfinishedOperation::CherryPick),
            ("REVERT_HEAD", UnfinishedOperation::Revert),
        ]
        .into_iter()
        .find_map(|(name, operation)| self.git_directory.join(name).exists().then_some(operation))
    }

    pub async fn commit(
        &self,
        commit: ChosenCommit,
        askpass: AskPassDelegate,
        environment: &HashMap<String, String>,
    ) -> Result<CommitOutcome> {
        ensure!(
            !commit.message.trim().is_empty(),
            "Write a commit message first."
        );
        let mut environment = environment.clone();
        environment.remove("GIT_INDEX_FILE");
        let git = self.git(&environment, None);
        let operation = self.unfinished_operation();
        self.ensure_no_conflicts(&git, &commit, operation).await?;
        let previous_head = head(&git).await?;

        let identifier = Uuid::new_v4();
        let index_path = self
            .git_directory
            .join(format!("feather-commit-{identifier}.index"));
        let message_path = self
            .git_directory
            .join(format!("feather-commit-{identifier}.txt"));
        let _temporary_files = TemporaryFiles(vec![
            index_path.clone(),
            index_path.with_extension("index.lock"),
            message_path.clone(),
        ]);
        // Git reads every file again that has no times in the index, so the copy saves time.
        if let Err(error) = smol::fs::copy(self.git_directory.join("index"), &index_path).await {
            ensure!(
                error.kind() == ErrorKind::NotFound,
                "Git's index cannot be read: {error}"
            );
        }
        smol::fs::write(&message_path, commit.message.as_bytes()).await?;

        let commit_git = self.git(&environment, Some(&index_path));
        let files = if operation.is_some() {
            run(&commit_git, &["add", "--update"], None).await?;
            commit
                .files
                .into_iter()
                .map(|file| ChosenFile {
                    content: None,
                    ..file
                })
                .collect()
        } else {
            let tree: &[&str] = if previous_head.is_some() {
                &["read-tree", "--reset", "HEAD"]
            } else {
                &["read-tree", "--empty"]
            };
            run(&commit_git, tree, None).await?;
            commit.files
        };
        self.stage(&git, &commit_git, files, previous_head.is_some())
            .await?;

        let options = commit.options;
        if operation.is_none() && !options.amend && !options.allow_empty {
            ensure!(
                has_changes(&commit_git, previous_head.is_some()).await?,
                "The chosen files have no changes that can be committed."
            );
        }

        let output = commit_git
            .run_remote_command(Some(askpass), &environment, &["commit"], |command| {
                command
                    .arg("-F")
                    .arg(&message_path)
                    .arg("--cleanup=strip")
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                if options.amend {
                    command.arg("--amend");
                }
                if options.signoff {
                    command.arg("--signoff");
                }
                if options.allow_empty {
                    command.arg("--allow-empty");
                }
                if options.no_verify {
                    command.arg("--no-verify");
                }
                if let Some((name, email)) = &commit.author {
                    command.arg("--author").arg(format!("{name} <{email}>"));
                }
            })
            .await?;

        let sha = head(&git).await?.context("Git made no commit.")?;
        let index_problem = self
            .adopt_commit(&git, previous_head.as_deref(), operation.is_some())
            .await
            .err()
            .map(|error| format!("{error:#}"));
        Ok(CommitOutcome {
            sha,
            output: [output.stderr.trim(), output.stdout.trim()]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
            index_problem,
        })
    }

    async fn ensure_no_conflicts(
        &self,
        git: &GitBinary,
        commit: &ChosenCommit,
        operation: Option<UnfinishedOperation>,
    ) -> Result<()> {
        let output = run(git, &["ls-files", "--unmerged", "-z"], None).await?;
        let chosen: HashSet<&str> = commit
            .files
            .iter()
            .map(|file| file.path.as_unix_str())
            .collect();
        let mut conflicts: Vec<String> = Vec::new();
        for record in records(&output) {
            let Some((_, path)) = split_at_tab(record) else {
                continue;
            };
            let path = String::from_utf8_lossy(path).into_owned();
            if (operation.is_some() || chosen.contains(path.as_str()))
                && conflicts.last() != Some(&path)
            {
                conflicts.push(path);
            }
        }
        ensure!(
            conflicts.is_empty(),
            "Resolve the conflicts first, then mark the files as resolved:\n{}",
            conflicts.join("\n")
        );
        Ok(())
    }

    async fn stage(
        &self,
        git: &GitBinary,
        commit_git: &GitBinary,
        files: Vec<ChosenFile>,
        has_head: bool,
    ) -> Result<()> {
        let mut deleted = Vec::new();
        let mut present = Vec::new();
        let mut composed = Vec::new();
        for file in files {
            match file.content {
                Some(content) => composed.push((file.path, content)),
                None => {
                    let path = self.working_directory.join(file.path.as_std_path());
                    let is_deleted = matches!(
                        smol::fs::symlink_metadata(&path).await,
                        Err(error)
                            if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
                    );
                    if is_deleted {
                        deleted.push(file.path);
                    } else {
                        present.push(file.path);
                    }
                }
            }
        }
        if !deleted.is_empty() || !present.is_empty() {
            // A folder can take the place of a deleted file, so that file has to go first.
            let input = joined_paths(deleted.iter().chain(&present));
            run(
                commit_git,
                &["update-index", "--add", "--remove", "-z", "--stdin"],
                Some(&input),
            )
            .await?;
        }
        self.keep_staged_modes(git, commit_git, &present, has_head)
            .await?;

        if !composed.is_empty() {
            let paths: Vec<RepoPath> = composed.iter().map(|(path, _)| path.clone()).collect();
            let entries = if has_head {
                head_entries(git, &paths).await?
            } else {
                HashMap::default()
            };
            let mut input = Vec::new();
            for (path, content) in &composed {
                let sha = run(
                    git,
                    &["hash-object", "-w", "--no-filters", "--stdin"],
                    Some(content),
                )
                .await?;
                let mode = entries
                    .get(path.as_unix_str())
                    .map_or(REGULAR_FILE_MODE, |entry| entry.mode.as_str());
                push_entry(
                    &mut input,
                    mode,
                    String::from_utf8(sha)?.trim(),
                    path.as_unix_str().as_bytes(),
                );
            }
            run(
                commit_git,
                &["update-index", "-z", "--index-info"],
                Some(&input),
            )
            .await?;
        }
        Ok(())
    }

    /// On Windows the file system knows no executable bit and often no symbolic links, so only
    /// Git's index holds a changed mode.
    async fn keep_staged_modes(
        &self,
        git: &GitBinary,
        commit_git: &GitBinary,
        paths: &[RepoPath],
        has_head: bool,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let has_modes = run(
            git,
            &[
                "config",
                "--type=bool",
                "--default=true",
                "--get",
                "core.fileMode",
            ],
            None,
        )
        .await?;
        if has_modes.trim_ascii() != b"false" {
            return Ok(());
        }
        let chosen: HashSet<&[u8]> = paths
            .iter()
            .map(|path| path.as_unix_str().as_bytes())
            .collect();
        let mut modes: HashMap<Vec<u8>, String> = HashMap::default();
        if has_head {
            let output = run(
                git,
                &[
                    "diff-index",
                    "--cached",
                    "--raw",
                    "--no-renames",
                    "-z",
                    "HEAD",
                ],
                None,
            )
            .await?;
            for change in raw_changes(&output)? {
                if change.old_mode != change.new_mode && chosen.contains(change.path) {
                    modes.insert(change.path.to_vec(), change.new_mode.to_string());
                }
            }
        } else {
            let output = run(git, &["ls-files", "--stage", "-z"], None).await?;
            for (path, entry) in staged_entries(&output)? {
                if chosen.contains(path) {
                    modes.insert(path.to_vec(), entry.mode);
                }
            }
        }
        modes.retain(|_, mode| mode.as_str() != "000000" && mode.as_str() != SUBMODULE_MODE);
        if modes.is_empty() {
            return Ok(());
        }

        let output = run(commit_git, &["ls-files", "--stage", "-z"], None).await?;
        let mut input = Vec::new();
        for (path, entry) in staged_entries(&output)? {
            if let Some(mode) = modes.get(path)
                && *mode != entry.mode
                && entry.mode != SUBMODULE_MODE
            {
                push_entry(&mut input, mode, &entry.sha, path);
            }
        }
        if !input.is_empty() {
            run(
                commit_git,
                &["update-index", "-z", "--index-info"],
                Some(&input),
            )
            .await?;
        }
        Ok(())
    }

    /// Puts the committed files into Git's index as they are in the commit, and nothing else.
    async fn adopt_commit(
        &self,
        git: &GitBinary,
        previous_head: Option<&str>,
        holds_everything: bool,
    ) -> Result<()> {
        if holds_everything {
            self.write_index(git, &["read-tree", "--reset", "HEAD"], None)
                .await?;
        } else {
            let input = match previous_head {
                Some(previous_head) => {
                    let output = run(
                        git,
                        &[
                            "diff-tree",
                            "-r",
                            "--raw",
                            "--no-renames",
                            "--no-abbrev",
                            "-z",
                            previous_head,
                            "HEAD",
                        ],
                        None,
                    )
                    .await?;
                    let mut input = Vec::new();
                    for change in raw_changes(&output)? {
                        push_entry(&mut input, change.new_mode, change.new_sha, change.path);
                    }
                    input
                }
                None => run(git, &["ls-tree", "-r", "-z", "HEAD"], None).await?,
            };
            if input.is_empty() {
                return Ok(());
            }
            self.write_index(git, &["update-index", "-z", "--index-info"], Some(&input))
                .await?;
        }
        refresh_index(git).await;
        Ok(())
    }

    /// Another program can hold the lock of the index for a moment.
    async fn write_index(
        &self,
        git: &GitBinary,
        arguments: &[&str],
        input: Option<&[u8]>,
    ) -> Result<()> {
        let lock = self.git_directory.join("index.lock");
        let mut attempt = 0;
        loop {
            attempt += 1;
            match run(git, arguments, input).await {
                Ok(_) => return Ok(()),
                Err(_) if attempt < INDEX_LOCK_ATTEMPTS && lock.exists() => {
                    self.executor.timer(INDEX_LOCK_DELAY).await;
                }
                Err(error) => return Err(error.context("Git's index could not be updated")),
            }
        }
    }

    /// `None` for a file that can only be taken as a whole: new, deleted, binary, very long, not a
    /// regular file, or replaced by a pointer of a filter such as Git LFS.
    pub async fn hunks(
        &self,
        path: &RepoPath,
        environment: &HashMap<String, String>,
    ) -> Result<Option<FileHunks>> {
        let git = self.git(environment, None);
        if head(&git).await?.is_none() {
            return Ok(None);
        }
        let entries = head_entries(&git, std::slice::from_ref(path)).await?;
        let Some(entry) = entries.get(path.as_unix_str()) else {
            return Ok(None);
        };
        let file = self.working_directory.join(path.as_std_path());
        let is_regular = smol::fs::symlink_metadata(&file)
            .await
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAXIMUM_LENGTH_FOR_HUNKS);
        if !entry.mode.starts_with("100") || !is_regular {
            return Ok(None);
        }
        let old = run(&git, &["cat-file", "blob", &entry.sha], None).await?;
        if old.starts_with(b"version https://git-lfs") {
            return Ok(None);
        }
        let diff = run(
            &git,
            &[
                "--literal-pathspecs",
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
                "--no-renames",
                "--unified=0",
                "--inter-hunk-context=0",
                "HEAD",
                "--",
                path.as_unix_str(),
            ],
            None,
        )
        .await?;
        Ok(parse_hunks(&diff)?.map(|hunks| FileHunks { old, hunks }))
    }

    pub async fn head_file(
        &self,
        path: &RepoPath,
        environment: &HashMap<String, String>,
    ) -> Result<Option<HeadFile>> {
        let git = self.git(environment, None);
        if head(&git).await?.is_none() {
            return Ok(None);
        }
        let mut entries = head_entries(&git, std::slice::from_ref(path)).await?;
        let Some(entry) = entries.remove(path.as_unix_str()) else {
            return Ok(None);
        };
        ensure!(
            entry.mode.starts_with("100"),
            "{} is not a regular file.",
            path.as_unix_str()
        );
        let stored = run(&git, &["cat-file", "blob", &entry.sha], None).await?;
        let revision = format!("HEAD:{}", path.as_unix_str());
        let content = run(&git, &["cat-file", "--filters", &revision], None).await?;
        let changes = run(
            &git,
            &[
                "--literal-pathspecs",
                "diff-index",
                "--raw",
                "--no-renames",
                "-z",
                "HEAD",
                "--",
                path.as_unix_str(),
            ],
            None,
        )
        .await?;
        let is_mode_changed = raw_changes(&changes)?.iter().any(|change| {
            change.new_mode != "000000"
                && change.old_mode != "000000"
                && change.old_mode != change.new_mode
        });
        Ok(Some(HeadFile {
            is_converted: content != stored,
            is_executable: entry.mode == "100755",
            is_mode_changed,
            content,
        }))
    }

    /// Writes files of the last commit into the working tree and into Git's index.
    pub async fn check_out_from_head(
        &self,
        paths: &[RepoPath],
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let git = self.git(environment, None);
        let checked_out = self
            .write_index(
                &git,
                &[
                    "--literal-pathspecs",
                    "checkout",
                    "--quiet",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                    "HEAD",
                ],
                Some(&joined_paths(paths)),
            )
            .await;
        let Err(error) = checked_out else {
            return Ok(());
        };
        // The files are there already when the hook "post-checkout" fails.
        let are_known = head_entries(&git, paths)
            .await
            .log_err()
            .is_some_and(|entries| {
                paths
                    .iter()
                    .all(|path| entries.contains_key(path.as_unix_str()))
            });
        let have_changes = self
            .tracked_changes(environment)
            .await
            .log_err()
            .is_none_or(|changes| paths.iter().any(|path| changes.paths.contains(path)));
        if !are_known || have_changes {
            return Err(error);
        }
        log::warn!("Git checked the files out, but reported an error: {error:#}");
        Ok(())
    }

    /// Makes Git's index equal to the last commit for these files.
    pub async fn reset_index(
        &self,
        paths: &[RepoPath],
        environment: &HashMap<String, String>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let git = self.git(environment, None);
        let entries = if head(&git).await?.is_some() {
            head_entries(&git, paths).await?
        } else {
            HashMap::default()
        };
        let any_sha = "0".repeat(40);
        let mut input = Vec::new();
        for path in paths {
            let (mode, sha) = entries
                .get(path.as_unix_str())
                .map_or(("0", any_sha.as_str()), |entry| {
                    (entry.mode.as_str(), entry.sha.as_str())
                });
            push_entry(&mut input, mode, sha, path.as_unix_str().as_bytes());
        }
        self.write_index(&git, &["update-index", "-z", "--index-info"], Some(&input))
            .await?;
        refresh_index(&git).await;
        Ok(())
    }

    /// The files of the last commit with Git's status letters, for a commit that is amended.
    /// The files at or below `paths` that Git does not have and does not ignore.
    pub async fn files_not_added(
        &self,
        paths: &[RepoPath],
        environment: &HashMap<String, String>,
    ) -> Result<Vec<RepoPath>> {
        self.listed_files(&["--others", "--exclude-standard"], paths, environment)
            .await
    }

    /// The files at or below `paths` that Git's index has and the disk has not.
    pub async fn files_deleted(
        &self,
        paths: &[RepoPath],
        environment: &HashMap<String, String>,
    ) -> Result<Vec<RepoPath>> {
        self.listed_files(&["--deleted"], paths, environment).await
    }

    async fn listed_files(
        &self,
        kind: &[&str],
        paths: &[RepoPath],
        environment: &HashMap<String, String>,
    ) -> Result<Vec<RepoPath>> {
        let git = self.git(environment, None);
        let mut files = BTreeSet::new();
        for paths in paths.chunks(MAXIMUM_PATH_ARGUMENTS) {
            let mut arguments = vec!["--literal-pathspecs", "ls-files", "-z"];
            arguments.extend_from_slice(kind);
            arguments.push("--");
            // The root of the repository has an empty path.
            arguments.extend(paths.iter().map(|path| match path.as_unix_str() {
                "" => ".",
                path => path,
            }));
            let output = run(&git, &arguments, None).await?;
            files.extend(
                records(&output)
                    // A repository inside the repository is listed as a folder.
                    .filter(|file| !file.ends_with(b"/"))
                    .map(|file| String::from_utf8_lossy(file).into_owned()),
            );
        }
        files.iter().map(|file| RepoPath::new(file)).collect()
    }

    pub async fn files_of_last_commit(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<(char, RepoPath)>> {
        self.files_of_commit("HEAD", environment).await
    }

    pub async fn files_of_commit(
        &self,
        commit: &str,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<(char, RepoPath)>> {
        ensure_revision(commit)?;
        let git = self.git(environment, None);
        let output = run(
            &git,
            &[
                "diff-tree",
                "--root",
                "--no-commit-id",
                "--name-status",
                "--no-renames",
                "--diff-merges=first-parent",
                "-r",
                "-z",
                commit,
            ],
            None,
        )
        .await?;
        let mut files = Vec::new();
        let mut fields = records(&output);
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            let status = status.first().map_or('M', |&byte| char::from(byte));
            if let Some(path) = RepoPath::new(&String::from_utf8_lossy(path)).log_err() {
                files.push((status, path));
            }
        }
        Ok(files)
    }
}

/// Git would read a name that starts with a dash as an option.
fn ensure_revision(revision: &str) -> Result<()> {
    ensure!(
        !revision.is_empty() && !revision.starts_with('-'),
        "{revision:?} is not the name of a commit"
    );
    Ok(())
}

async fn run(git: &GitBinary, arguments: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut command = git.build_command(arguments);
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    let write = async move {
        if let (Some(mut stdin), Some(input)) = (stdin, input) {
            stdin.write_all(input).await?;
            stdin.flush().await?;
        }
        std::io::Result::Ok(())
    };
    let (written, output) = join(write, child.output()).await;
    let output = output?;
    ensure!(
        output.status.success(),
        GitBinaryCommandError {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            status: output.status,
        }
    );
    written?;
    Ok(output.stdout)
}

/// `None` in a repository without commits.
async fn head(git: &GitBinary) -> Result<Option<String>> {
    let output = git
        .build_command(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
        .output()
        .await?;
    let sha = String::from_utf8(output.stdout)?.trim().to_string();
    Ok((output.status.success() && !sha.is_empty()).then_some(sha))
}

async fn has_changes(git: &GitBinary, has_head: bool) -> Result<bool> {
    if !has_head {
        return Ok(!run(git, &["ls-files", "-z"], None).await?.is_empty());
    }
    let output = git
        .build_command(&["diff-index", "--cached", "--quiet", "HEAD"])
        .output()
        .await?;
    match output.status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => bail!("{}", String::from_utf8_lossy(&output.stderr)),
    }
}

/// Without this, every later status has to compare the content of the files again. Git also ends
/// with an error when a file has changes, which is normal here.
async fn refresh_index(git: &GitBinary) {
    git.build_command(&["update-index", "-q", "--refresh"])
        .output()
        .await
        .log_err();
}

async fn head_entries(git: &GitBinary, paths: &[RepoPath]) -> Result<HashMap<String, TreeEntry>> {
    let mut arguments = vec!["--literal-pathspecs", "ls-tree", "-z", "HEAD"];
    // The command line has a limited length, and paths of a tree cannot be sent another way.
    if paths.len() <= MAXIMUM_PATH_ARGUMENTS {
        arguments.push("--");
        arguments.extend(paths.iter().map(|path| path.as_unix_str()));
    } else {
        arguments.push("-r");
    }
    let output = run(git, &arguments, None).await?;
    let mut entries = HashMap::default();
    for record in records(&output) {
        let (details, path) = split_at_tab(record).context("Git listed a file without a name")?;
        let mut details = str::from_utf8(details)?.split(' ');
        let (Some(mode), Some(_kind), Some(sha)) = (details.next(), details.next(), details.next())
        else {
            bail!("Git listed a file in an unknown form");
        };
        entries.insert(
            String::from_utf8_lossy(path).into_owned(),
            TreeEntry {
                mode: mode.to_string(),
                sha: sha.to_string(),
            },
        );
    }
    Ok(entries)
}

struct RawChange<'a> {
    old_mode: &'a str,
    new_mode: &'a str,
    new_sha: &'a str,
    path: &'a [u8],
}

fn raw_changes(output: &[u8]) -> Result<Vec<RawChange<'_>>> {
    let mut changes = Vec::new();
    let mut fields = records(output);
    while let Some(details) = fields.next() {
        let path = fields
            .next()
            .context("Git listed a change without a name")?;
        let mut details = str::from_utf8(details)?.trim_start_matches(':').split(' ');
        let (Some(old_mode), Some(new_mode), Some(_old_sha), Some(new_sha)) = (
            details.next(),
            details.next(),
            details.next(),
            details.next(),
        ) else {
            bail!("Git listed a change in an unknown form");
        };
        changes.push(RawChange {
            old_mode,
            new_mode,
            new_sha,
            path,
        });
    }
    Ok(changes)
}

fn staged_entries(output: &[u8]) -> Result<Vec<(&[u8], TreeEntry)>> {
    records(output)
        .map(|record| {
            let (details, path) =
                split_at_tab(record).context("Git listed a file without a name")?;
            let mut details = str::from_utf8(details)?.split(' ');
            let (Some(mode), Some(sha)) = (details.next(), details.next()) else {
                bail!("Git listed a file in an unknown form");
            };
            Ok((
                path,
                TreeEntry {
                    mode: mode.to_string(),
                    sha: sha.to_string(),
                },
            ))
        })
        .collect()
}

fn records(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
}

fn split_at_tab(record: &[u8]) -> Option<(&[u8], &[u8])> {
    let position = record.iter().position(|&byte| byte == b'\t')?;
    Some((record.get(..position)?, record.get(position + 1..)?))
}

fn push_entry(input: &mut Vec<u8>, mode: &str, sha: &str, path: &[u8]) {
    input.extend_from_slice(format!("{mode} {sha}\t").as_bytes());
    input.extend_from_slice(path);
    input.push(0);
}

fn joined_paths<'a>(paths: impl IntoIterator<Item = &'a RepoPath>) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_unix_str().as_bytes());
        input.push(0);
    }
    input
}

/// Reads `git diff --unified=0` of one file. `None` when Git calls the file binary, or when it does
/// not compare two files.
fn parse_hunks(diff: &[u8]) -> Result<Option<Vec<ChangedLines>>> {
    let mut hunks: Vec<ChangedLines> = Vec::new();
    let mut remaining_old = 0;
    let mut remaining_new = 0;
    let mut last_line_is_new = false;
    for line in split_lines(diff) {
        if remaining_old > 0 && line.starts_with(b"-") {
            remaining_old -= 1;
            last_line_is_new = false;
        } else if remaining_new > 0
            && let Some(text) = line.strip_prefix(b"+")
        {
            remaining_new -= 1;
            last_line_is_new = true;
            let hunk = hunks.last_mut().context("a line is outside its hunk")?;
            hunk.new_text.extend_from_slice(text);
        } else if line.starts_with(b"\\") {
            if last_line_is_new
                && let Some(hunk) = hunks.last_mut()
                && hunk.new_text.last() == Some(&b'\n')
            {
                hunk.new_text.pop();
            }
        } else if line.starts_with(b"@@ -") {
            ensure!(
                remaining_old == 0 && remaining_new == 0,
                "Git wrote a hunk that is too short"
            );
            let (old, new) = parse_hunk_header(line)?;
            remaining_old = old.len();
            remaining_new = new.len();
            last_line_is_new = false;
            hunks.push(ChangedLines {
                old,
                new,
                new_text: Vec::new(),
            });
        } else if hunks.is_empty()
            && (line.starts_with(b"Binary files ")
                || line.starts_with(b"new file mode ")
                || line.starts_with(b"deleted file mode "))
        {
            return Ok(None);
        }
    }
    ensure!(
        remaining_old == 0 && remaining_new == 0,
        "Git wrote a hunk that is too short"
    );
    Ok(Some(hunks))
}

fn parse_hunk_header(line: &[u8]) -> Result<(Range<usize>, Range<usize>)> {
    let line = String::from_utf8_lossy(line);
    let mut parts = line.split(' ').skip(1);
    let mut range = |sign: char| {
        let part = parts.next()?.strip_prefix(sign)?;
        let (start, length) = part.split_once(',').unwrap_or((part, "1"));
        let start: usize = start.parse().ok()?;
        let length: usize = length.parse().ok()?;
        // An empty range names the line before it, any other its first line, counted from one.
        let start = if length == 0 {
            start
        } else {
            start.checked_sub(1)?
        };
        Some(start..start + length)
    };
    let old = range('-').context("Git wrote a hunk without a position")?;
    let new = range('+').context("Git wrote a hunk without a position")?;
    Ok((old, new))
}
