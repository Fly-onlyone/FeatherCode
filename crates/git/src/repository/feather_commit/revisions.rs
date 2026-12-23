//! Single files of other commits, for comparisons and for taking a file over.

use super::{FeatherGit, FileHunks, ensure_revision, records, run, split_at_tab};
use crate::repository::RepoPath;
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;
use std::ops::Range;

const MAXIMUM_REVISIONS: &str = "--max-count=300";
const FIELD_SEPARATOR: char = '\u{1f}';

/// A commit that changed a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRevision {
    pub sha: String,
    pub author: String,
    pub date: String,
    pub subject: String,
}

impl FileHunks {
    /// The line of the last commit that stands where this line of the working tree does.
    pub fn old_line(&self, line: usize) -> usize {
        let mut difference = 0isize;
        for hunk in &self.hunks {
            if line < hunk.new.start {
                break;
            }
            if line < hunk.new.end {
                let offset = line - hunk.new.start;
                let last = hunk.old.len().saturating_sub(1);
                return hunk.old.start + offset.min(last);
            }
            difference = hunk.old.end as isize - hunk.new.end as isize;
        }
        line.saturating_add_signed(difference)
    }
}

impl FeatherGit {
    /// The file as a checkout of `revision` would write it. `None` when the commit does not have it,
    /// or when there is no such commit, like the one before the first.
    pub async fn file_at(
        &self,
        revision: &str,
        path: &RepoPath,
        environment: &HashMap<String, String>,
    ) -> Result<Option<Vec<u8>>> {
        ensure_revision(revision)?;
        let git = self.git(environment, None);
        let commit = format!("{revision}^{{commit}}");
        let commit = git
            .build_command(&["rev-parse", "--verify", "--quiet", commit.as_str()])
            .output()
            .await?;
        let sha = String::from_utf8(commit.stdout)?.trim().to_string();
        if sha.is_empty() {
            return Ok(None);
        }
        let output = run(
            &git,
            &[
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                &sha,
                "--",
                path.as_unix_str(),
            ],
            None,
        )
        .await?;
        let Some((details, _)) = records(&output).next().and_then(split_at_tab) else {
            return Ok(None);
        };
        ensure!(
            details.starts_with(b"100"),
            "{} is not a regular file in this commit.",
            path.as_unix_str()
        );
        let name = format!("{sha}:{}", path.as_unix_str());
        run(&git, &["cat-file", "--filters", &name], None)
            .await
            .map(Some)
    }

    /// The commits that changed the file, or only these lines of the last commit, the newest first.
    pub async fn revisions_of(
        &self,
        path: &RepoPath,
        lines: Option<Range<usize>>,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<FileRevision>> {
        let git = self.git(environment, None);
        let format = "--format=%x00%H%x1f%an%x1f%ad%x1f%s";
        let date = "--date=format:%Y-%m-%d %H:%M";
        let output = match lines {
            None => {
                run(
                    &git,
                    &[
                        "--literal-pathspecs",
                        "log",
                        MAXIMUM_REVISIONS,
                        format,
                        date,
                        "HEAD",
                        "--",
                        path.as_unix_str(),
                    ],
                    None,
                )
                .await?
            }
            Some(lines) => {
                let lines = format!(
                    "-L{},{}:{}",
                    lines.start + 1,
                    lines.end.max(lines.start + 1),
                    path.as_unix_str()
                );
                run(
                    &git,
                    &[
                        "log",
                        "--no-patch",
                        MAXIMUM_REVISIONS,
                        format,
                        date,
                        &lines,
                        "HEAD",
                    ],
                    None,
                )
                .await?
            }
        };
        records(&output)
            .map(|record| {
                let record = String::from_utf8_lossy(record);
                let mut fields = record.trim_end().splitn(4, FIELD_SEPARATOR);
                let mut field = || fields.next().map(str::to_string);
                let (Some(sha), Some(author), Some(date), Some(subject)) =
                    (field(), field(), field(), field())
                else {
                    bail!("Git listed a commit in an unknown form");
                };
                Ok(FileRevision {
                    sha,
                    author,
                    date,
                    subject,
                })
            })
            .collect::<Result<Vec<_>>>()
            .context("The history of this file cannot be read")
    }

    /// The branches and tags, the ones with the newest commits first.
    pub async fn branches_and_tags(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<String>> {
        let git = self.git(environment, None);
        let output = run(
            &git,
            &[
                "for-each-ref",
                "--format=%(refname:short)",
                "--sort=-creatordate",
                "refs/heads",
                "refs/remotes",
                "refs/tags",
            ],
            None,
        )
        .await?;
        Ok(String::from_utf8_lossy(&output)
            .lines()
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .collect())
    }
}
