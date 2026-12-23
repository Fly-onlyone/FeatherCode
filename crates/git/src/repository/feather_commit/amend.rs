//! Amends a commit that is not the last one. Everything happens in Git's object store: the commit
//! and those after it are made again, and only when all of them are there does the branch move. The
//! working tree is not touched, because the last commit holds the same files afterwards.

use super::{
    ChosenCommit, ChosenFile, CommitOutcome, FeatherGit, TemporaryFiles, ensure_revision, head,
    records, run,
};
use crate::repository::{CommitOptions, GitBinary, GitBinaryCommandError};
use anyhow::{Context as _, Result, bail, ensure};
use collections::HashMap;
use std::io::ErrorKind;
use uuid::Uuid;

const MAXIMUM_COMMITS: &str = "--max-count=50";
const FIELD_SEPARATOR: char = '\u{1f}';

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpushedCommit {
    pub sha: String,
    pub message: String,
}

impl UnpushedCommit {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }
}

/// What a commit is made of, apart from its files.
struct CommitParts {
    parents: Vec<String>,
    author_name: String,
    author_email: String,
    /// Seconds and the time zone, as Git writes them.
    author_date: String,
    encoding: Option<String>,
    message: Vec<u8>,
}

impl FeatherGit {
    /// The commits of the current branch that no remote branch has, the newest first. They end at
    /// a merge, because the commits below it cannot be made again one by one.
    pub async fn unpushed_commits(
        &self,
        environment: &HashMap<String, String>,
    ) -> Result<Vec<UnpushedCommit>> {
        let git = self.git(environment, None);
        if head(&git).await?.is_none() {
            return Ok(Vec::new());
        }
        let output = run(
            &git,
            &[
                "log",
                "-z",
                MAXIMUM_COMMITS,
                "--format=%H%x1f%P%x1f%B",
                "HEAD",
                "--not",
                "--remotes",
            ],
            None,
        )
        .await?;
        let mut commits = Vec::new();
        for record in records(&output) {
            let record = String::from_utf8_lossy(record);
            let mut fields = record.splitn(3, FIELD_SEPARATOR);
            let (Some(sha), Some(parents), Some(message)) =
                (fields.next(), fields.next(), fields.next())
            else {
                bail!("Git listed a commit in an unknown form");
            };
            if parents.split_whitespace().count() > 1 {
                break;
            }
            commits.push(UnpushedCommit {
                sha: sha.trim().to_string(),
                message: message.trim_end().to_string(),
            });
        }
        Ok(commits)
    }

    /// Puts the chosen files and the message into the commit `target` of the current branch.
    pub async fn amend_commit(
        &self,
        target: &str,
        commit: ChosenCommit,
        environment: &HashMap<String, String>,
    ) -> Result<CommitOutcome> {
        ensure_revision(target)?;
        ensure!(
            !commit.message.trim().is_empty(),
            "Write a commit message first."
        );
        if let Some(operation) = self.unfinished_operation() {
            bail!("Finish the {} first.", operation.name());
        }
        let mut environment = environment.clone();
        environment.remove("GIT_INDEX_FILE");
        let git = self.git(&environment, None);
        self.ensure_no_conflicts(&git, &commit, None).await?;
        let previous_head = head(&git).await?.context("There is no commit to amend.")?;
        let followers = commits_after(&git, target).await?;
        ensure!(
            run(&git, &["branch", "--remotes", "--contains", target], None)
                .await?
                .trim_ascii()
                .is_empty(),
            "This commit is on a remote branch already, so it cannot be amended."
        );

        let options = commit.options;
        let files = self
            .tree_with(&git, &environment, commit.files)
            .await
            .context("The chosen files cannot be read")?;
        let addition = text_of(
            &git,
            &[
                "commit-tree",
                &files,
                "-p",
                &previous_head,
                "-m",
                "changes for an amended commit",
            ],
            None,
        )
        .await?;

        let old = read_commit(&git, target).await?;
        let tree = merge_trees(&git, &previous_head, target, &addition)
            .await
            .context("The changes do not fit into this commit, because a later one changed the same lines. Nothing was amended")?;
        let mut parts = CommitParts {
            message: self.cleaned_message(&git, &commit.message, options).await?,
            // It was written now, whatever the old one was in.
            encoding: None,
            ..old
        };
        if let Some((name, email)) = commit.author {
            parts.author_name = name;
            parts.author_email = email;
        }
        let is_signed = run(
            &git,
            &[
                "config",
                "--type=bool",
                "--default=false",
                "--get",
                "commit.gpgSign",
            ],
            None,
        )
        .await?
        .trim_ascii()
            == b"true";

        let mut new_commit = self
            .write_commit(&environment, &tree, &parts, is_signed)
            .await?;
        for follower in followers {
            let parts = read_commit(&git, &follower).await?;
            let [parent] = parts.parents.as_slice() else {
                bail!("There is a merge after this commit, so it cannot be amended.");
            };
            let tree = merge_trees(&git, parent, &new_commit, &follower)
                .await
                .context("A later commit changed the same lines. Nothing was amended")?;
            let parts = CommitParts {
                parents: vec![new_commit],
                ..parts
            };
            new_commit = self
                .write_commit(&environment, &tree, &parts, is_signed)
                .await?;
        }
        let new_files = text_of(
            &git,
            &["rev-parse", &format!("{new_commit}^{{tree}}")],
            None,
        )
        .await?;
        ensure!(
            new_files == files,
            "The changes do not fit into this commit. Nothing was amended."
        );

        // Fails when the branch has moved in the meantime.
        run(
            &git,
            &[
                "update-ref",
                "-m",
                "commit (amend): an earlier commit",
                "HEAD",
                &new_commit,
                &previous_head,
            ],
            None,
        )
        .await?;
        let index_problem = self
            .adopt_commit(&git, Some(&previous_head), false)
            .await
            .err()
            .map(|error| format!("{error:#}"));
        Ok(CommitOutcome {
            sha: new_commit,
            output: "Git runs no hooks for a commit that is not the last one.".to_string(),
            index_problem,
        })
    }

    /// The tree of the last commit with the chosen files.
    async fn tree_with(
        &self,
        git: &GitBinary,
        environment: &HashMap<String, String>,
        files: Vec<ChosenFile>,
    ) -> Result<String> {
        let index_path = self
            .git_directory
            .join(format!("feather-commit-{}.index", Uuid::new_v4()));
        let _temporary_files = TemporaryFiles(vec![
            index_path.clone(),
            index_path.with_extension("index.lock"),
        ]);
        // Git reads every file again that has no times in the index, so the copy saves time.
        if let Err(error) = smol::fs::copy(self.git_directory.join("index"), &index_path).await {
            ensure!(
                error.kind() == ErrorKind::NotFound,
                "Git's index cannot be read: {error}"
            );
        }
        let commit_git = self.git(environment, Some(&index_path));
        run(&commit_git, &["read-tree", "--reset", "HEAD"], None).await?;
        self.stage(git, &commit_git, files, true).await?;
        text_of(&commit_git, &["write-tree"], None).await
    }

    async fn cleaned_message(
        &self,
        git: &GitBinary,
        message: &str,
        options: CommitOptions,
    ) -> Result<Vec<u8>> {
        let mut message = run(
            git,
            &["stripspace", "--strip-comments"],
            Some(message.as_bytes()),
        )
        .await?;
        ensure!(!message.is_empty(), "Write a commit message first.");
        if options.signoff {
            let committer = text_of(git, &["var", "GIT_COMMITTER_IDENT"], None).await?;
            let person = committer
                .rfind('>')
                .and_then(|end| committer.get(..=end))
                .context("Git does not know who you are")?;
            message = run(
                git,
                &[
                    "interpret-trailers",
                    "--trailer",
                    &format!("Signed-off-by: {person}"),
                ],
                Some(&message),
            )
            .await?;
        }
        Ok(message)
    }

    async fn write_commit(
        &self,
        environment: &HashMap<String, String>,
        tree: &str,
        parts: &CommitParts,
        is_signed: bool,
    ) -> Result<String> {
        let mut environment = environment.clone();
        for (name, value) in [
            ("GIT_AUTHOR_NAME", parts.author_name.clone()),
            ("GIT_AUTHOR_EMAIL", parts.author_email.clone()),
            // The sign says that these are seconds and not, for example, a year.
            ("GIT_AUTHOR_DATE", format!("@{}", parts.author_date)),
        ] {
            environment.insert(name.to_string(), value);
        }
        let git = self.git(&environment, None);
        let encoding = parts
            .encoding
            .as_ref()
            .map(|encoding| format!("i18n.commitEncoding={encoding}"));
        let mut arguments = Vec::new();
        if let Some(encoding) = &encoding {
            arguments.extend(["-c", encoding.as_str()]);
        }
        arguments.extend(["commit-tree", tree]);
        for parent in &parts.parents {
            arguments.extend(["-p", parent.as_str()]);
        }
        if is_signed {
            arguments.push("-S");
        }
        arguments.extend(["-F", "-"]);
        text_of(&git, &arguments, Some(&parts.message)).await
    }
}

async fn text_of(git: &GitBinary, arguments: &[&str], input: Option<&[u8]>) -> Result<String> {
    let output = run(git, arguments, input).await?;
    Ok(String::from_utf8(output)?.trim().to_string())
}

/// The commits of the current branch after `target`, the oldest first.
async fn commits_after(git: &GitBinary, target: &str) -> Result<Vec<String>> {
    let is_in_branch = git
        .build_command(&["merge-base", "--is-ancestor", target, "HEAD"])
        .output()
        .await?
        .status
        .success();
    ensure!(
        is_in_branch,
        "This commit is not in the current branch any more."
    );
    let range = format!("{target}..HEAD");
    let commits = text_of(
        git,
        &["rev-list", "--reverse", "--topo-order", &range],
        None,
    )
    .await?;
    Ok(commits.lines().map(str::to_string).collect())
}

/// Puts what changed from `base` to `theirs` into `ours`, without a working tree.
async fn merge_trees(git: &GitBinary, base: &str, ours: &str, theirs: &str) -> Result<String> {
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
        .output()
        .await?;
    let text = String::from_utf8_lossy(&output.stdout);
    match output.status.code() {
        Some(0) => Ok(text.trim().to_string()),
        Some(1) => {
            let mut files: Vec<&str> = text
                .lines()
                .skip(1)
                .filter(|line| !line.is_empty())
                .collect();
            files.dedup();
            bail!("{}", files.join("\n"))
        }
        _ => Err(GitBinaryCommandError {
            stdout: text.into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            status: output.status,
        }
        .into()),
    }
}

async fn read_commit(git: &GitBinary, commit: &str) -> Result<CommitParts> {
    let raw = run(git, &["cat-file", "commit", commit], None).await?;
    let end = raw
        .windows(2)
        .position(|bytes| bytes == b"\n\n")
        .context("Git's commit has no message")?;
    let headers = String::from_utf8_lossy(raw.get(..end).unwrap_or_default()).into_owned();
    let field = |name: &str| {
        headers
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(' '))
    };
    let author = field("author").context("Git's commit has no author")?;
    let (name, rest) = author
        .split_once('<')
        .context("the author has no address")?;
    let (email, date) = rest
        .rsplit_once('>')
        .context("the address of the author has no end")?;
    Ok(CommitParts {
        parents: headers
            .lines()
            .filter_map(|line| line.strip_prefix("parent "))
            .map(str::to_string)
            .collect(),
        author_name: name.trim().to_string(),
        author_email: email.to_string(),
        author_date: date.trim().to_string(),
        encoding: field("encoding").map(str::to_string),
        message: raw.get(end + 2..).unwrap_or_default().to_vec(),
    })
}
