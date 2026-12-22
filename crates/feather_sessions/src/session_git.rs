//! Runs Git for a session in a named folder. Sessions need commands in two checkouts of a repository
//! at once, which the repository of an open project does not offer.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Output,
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow};
use collections::HashMap;
use project::git_store::RepositoryState;
use util::ResultExt as _;

#[derive(Clone)]
pub struct SessionGit {
    binary: PathBuf,
    folder: PathBuf,
    environment: Arc<HashMap<String, String>>,
    is_trusted: bool,
}

/// The files `git status` reports, relative to the checkout, with forward slashes. A folder whose
/// whole content is ignored is one entry that ends with a slash.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub staged: Vec<String>,
    /// Changed files that Git knows, staged or not.
    pub changed: Vec<String>,
    pub untracked: Vec<String>,
    pub conflicted: Vec<String>,
    pub ignored: Vec<String>,
}

impl Status {
    /// Everything that is in no commit, without ignored files.
    pub fn uncommitted(&self) -> Vec<String> {
        let mut files = [&self.changed, &self.untracked, &self.conflicted]
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>();
        files.sort();
        files.dedup();
        files
    }

    fn parse(output: &str) -> Self {
        let mut status = Self::default();
        let mut entries = output.split('\0').filter(|entry| !entry.is_empty());
        while let Some(entry) = entries.next() {
            let Some((kind, rest)) = entry.split_once(' ') else {
                continue;
            };
            // The path is the last field, and the only one that can contain a space.
            let field = |count: usize| rest.splitn(count, ' ').last().map(str::to_string);
            match kind {
                "1" | "2" => {
                    let path = field(if kind == "1" { 8 } else { 9 });
                    if kind == "2" {
                        // The old name of a renamed file follows as an entry of its own.
                        status.changed.extend(entries.next().map(str::to_string));
                    }
                    let Some(path) = path else {
                        continue;
                    };
                    if !rest.starts_with('.') {
                        status.staged.push(path.clone());
                    }
                    status.changed.push(path);
                }
                "u" => status.conflicted.extend(field(10)),
                "?" => status.untracked.push(rest.to_string()),
                "!" => status.ignored.push(rest.to_string()),
                _ => {}
            }
        }
        status
    }
}

impl SessionGit {
    pub fn new(
        binary: PathBuf,
        folder: PathBuf,
        environment: Arc<HashMap<String, String>>,
        is_trusted: bool,
    ) -> Self {
        Self {
            binary,
            folder,
            environment,
            is_trusted,
        }
    }

    pub fn for_repository(state: &RepositoryState, folder: PathBuf) -> Result<Self> {
        let RepositoryState::Local(state) = state else {
            return Err(anyhow!(
                "Sessions with a worktree work only for projects on this computer."
            ));
        };
        let binary = state
            .backend
            .git_binary_path()
            .context("No Git was found on this computer.")?;
        Ok(Self::new(
            binary,
            folder,
            state.environment.clone(),
            state.backend.is_trusted(),
        ))
    }

    pub fn in_folder(&self, folder: impl Into<PathBuf>) -> Self {
        Self {
            folder: folder.into(),
            ..self.clone()
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Runs Git and returns what it printed, whether it succeeded or not.
    pub async fn output<S: AsRef<OsStr> + Sync>(&self, arguments: &[S]) -> Result<Output> {
        self.output_with(arguments, &[]).await
    }

    async fn output_with<S: AsRef<OsStr> + Sync>(
        &self,
        arguments: &[S],
        variables: &[(&str, &Path)],
    ) -> Result<Output> {
        let mut command = util::command::new_command(&self.binary);
        command
            .current_dir(&self.folder)
            .envs(self.environment.iter())
            .args(["-c", "core.fsmonitor=false"])
            // A worktree lies deeper than the checkout it comes from.
            .args(["-c", "core.longpaths=true"])
            .arg("--no-pager");
        if !self.is_trusted {
            command
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(["-c", "diff.external="]);
        }
        command
            .args(arguments)
            // Nothing here may wait for an answer that nobody can give.
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .env("GIT_MERGE_AUTOEDIT", "no");
        for (name, value) in variables {
            command.env(name, value);
        }
        command
            .output()
            .await
            .with_context(|| format!("Git could not be started in {}.", self.folder.display()))
    }

    /// Runs Git and returns its output without the last line break. The error is what Git says.
    pub async fn run<S: AsRef<OsStr> + Sync>(&self, arguments: &[S]) -> Result<String> {
        success(self.output(arguments).await?)
    }

    pub async fn run_with_index<S: AsRef<OsStr> + Sync>(
        &self,
        index: &Path,
        arguments: &[S],
    ) -> Result<String> {
        success(
            self.output_with(arguments, &[("GIT_INDEX_FILE", index)])
                .await?,
        )
    }

    pub async fn succeeds<S: AsRef<OsStr> + Sync>(&self, arguments: &[S]) -> Result<bool> {
        Ok(self.output(arguments).await?.status.success())
    }

    /// Runs Git and splits its output at the null characters that `-z` asks for.
    pub async fn list<S: AsRef<OsStr> + Sync>(&self, arguments: &[S]) -> Result<Vec<String>> {
        Ok(self
            .run(arguments)
            .await?
            .split('\0')
            .filter(|entry| !entry.is_empty())
            .map(str::to_string)
            .collect())
    }

    /// The commit a name stands for, or `None` when there is no such commit.
    pub async fn commit(&self, name: &str) -> Result<Option<String>> {
        let output = self
            .output(&[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{name}^{{commit}}"),
            ])
            .await?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
    }

    /// The checked out branch, or `None` when a commit is checked out.
    pub async fn current_branch(&self) -> Result<Option<String>> {
        let output = self
            .output(&["symbolic-ref", "--quiet", "--short", "HEAD"])
            .await?;
        Ok(output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string()))
    }

    pub async fn branch_exists(&self, branch: &str) -> Result<bool> {
        self.succeeds(&["show-ref", "--verify", "--quiet", &branch_ref(branch)])
            .await
    }

    pub async fn status(&self, with_ignored: bool) -> Result<Status> {
        let mut arguments = vec![
            "--no-optional-locks",
            "status",
            "--porcelain=v2",
            "-z",
            "--no-renames",
            "--untracked-files=all",
        ];
        if with_ignored {
            arguments.push("--ignored=matching");
        }
        Ok(Status::parse(&self.run(&arguments).await?))
    }

    /// The folder in which Git keeps the state of this checkout.
    pub async fn git_folder(&self) -> Result<PathBuf> {
        Ok(PathBuf::from(
            self.run(&["rev-parse", "--absolute-git-dir"]).await?,
        ))
    }
}

pub fn branch_ref(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

pub fn arguments<const COUNT: usize>(arguments: [&OsStr; COUNT]) -> Vec<OsString> {
    arguments.into_iter().map(OsStr::to_os_string).collect()
}

fn success(output: Output) -> Result<String> {
    if output.status.success() {
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        if text.ends_with('\n') {
            text.pop();
        }
        return Ok(text);
    }
    Err(anyhow!(message(&output)))
}

/// What Git says about a failure.
pub fn message(output: &Output) -> String {
    let errors = String::from_utf8_lossy(&output.stderr);
    let text = String::from_utf8_lossy(&output.stdout);
    let message = [errors.trim(), text.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .unwrap_or("Git failed and gave no reason.");
    // Git warns about line endings in many commands, which has nothing to do with the failure.
    let lines = message
        .lines()
        .filter(|line| !line.starts_with("warning: in the working copy of"))
        .collect::<Vec<_>>();
    if lines.is_empty() {
        message.to_string()
    } else {
        lines.join("\n")
    }
}

/// A file that is deleted when it is no longer needed.
pub struct TemporaryFile(PathBuf);

impl TemporaryFile {
    /// The file itself is not created.
    pub fn new(folder: &Path, name: &str) -> Self {
        Self(folder.join(format!("feather-{}-{name}", uuid::Uuid::new_v4())))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if self.0.exists() {
            std::fs::remove_file(&self.0).log_err();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_reads_each_kind_of_status() {
        let output = [
            "1 .M N... 100644 100644 100644 aaa bbb with space.txt",
            "1 A. N... 000000 100644 100644 000 bbb staged.txt",
            "2 R. N... 100644 100644 100644 aaa bbb R100 new.txt",
            "old.txt",
            "u UU N... 100644 100644 100644 100644 aaa bbb ccc fight.txt",
            "? note.md",
            "! target/",
            "",
        ]
        .join("\0");
        let status = Status::parse(&output);
        assert_eq!(
            status,
            Status {
                staged: vec!["staged.txt".into(), "new.txt".into()],
                changed: vec![
                    "with space.txt".into(),
                    "staged.txt".into(),
                    "old.txt".into(),
                    "new.txt".into()
                ],
                untracked: vec!["note.md".into()],
                conflicted: vec!["fight.txt".into()],
                ignored: vec!["target/".into()],
            }
        );
        assert_eq!(
            status.uncommitted(),
            [
                "fight.txt",
                "new.txt",
                "note.md",
                "old.txt",
                "staged.txt",
                "with space.txt"
            ]
        );
    }
}
