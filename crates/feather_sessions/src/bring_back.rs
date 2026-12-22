//! Brings the changes of a session into the checkout it came from. Everything that can go wrong is
//! looked for first, and after a failure the checkout is what it was before.

use std::{collections::BTreeSet, fmt, fs, path::Path};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use collections::HashSet;

use crate::{
    session_git::{SessionGit, TemporaryFile, arguments, branch_ref, message},
    worktree::write_patch,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// A merge commit keeps the commits of the session.
    Merge,
    /// One new commit holds all changes.
    Squash,
    /// The files change and nothing is committed.
    Apply,
}

/// What stands between a session and its checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Obstacle {
    NothingToBring,
    /// The session has work that is in no commit. It can be committed from the dialog.
    UncommittedWork(Vec<String>),
    /// The checkout is in the middle of a merge, a rebase or the like.
    Unfinished(&'static str),
    /// A commit is checked out and no branch, so a new commit would belong to none.
    NoBranch,
    /// The checkout has changes in files that the session changed too.
    ChangedInBoth(Vec<String>),
    /// Git makes no commit from a merge while other changes are staged.
    Staged(Vec<String>),
    Conflicts(Vec<String>),
}

impl fmt::Display for Obstacle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NothingToBring => {
                formatter.write_str("The session has no changes that are missing in the checkout.")
            }
            Self::UncommittedWork(_) => {
                formatter.write_str("The session has work that is not committed:")
            }
            Self::Unfinished(what) => write!(
                formatter,
                "The checkout is in the middle of {what}. Finish or abort it first."
            ),
            Self::NoBranch => formatter.write_str(
                "The checkout is on no branch, so a new commit would get lost. Check out a \
                 branch, or apply the changes without a commit.",
            ),
            Self::ChangedInBoth(_) => formatter.write_str(
                "The checkout has uncommitted changes in files that the session changed too. \
                 Commit or stash them first:",
            ),
            Self::Staged(_) => formatter.write_str(
                "The checkout has staged changes, which would end up in the new commit. Commit \
                 or unstage them, or apply the changes without a commit:",
            ),
            Self::Conflicts(_) => formatter.write_str(
                "The session and the checkout changed the same lines. Nothing was changed. \
                 Merge the branch of the checkout into the session and resolve the conflicts \
                 there:",
            ),
        }
    }
}

impl Obstacle {
    pub fn files(&self) -> &[String] {
        match self {
            Self::UncommittedWork(files)
            | Self::ChangedInBoth(files)
            | Self::Staged(files)
            | Self::Conflicts(files) => files,
            Self::NothingToBring | Self::Unfinished(_) | Self::NoBranch => &[],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// The branch of the checkout.
    pub branch: Option<String>,
    /// The files the session changed, relative to the checkout.
    pub files: Vec<String>,
    pub obstacles: Vec<Obstacle>,
}

/// Looks for everything that would stop the changes, and changes nothing. `unsaved` names files of
/// the checkout with changes in an editor.
pub async fn check(
    checkout: &SessionGit,
    session: &SessionGit,
    method: Method,
    unsaved: &[String],
) -> Result<Check> {
    let mut obstacles = Vec::new();
    let head = checkout
        .commit("HEAD")
        .await?
        .context("The checkout has no commit.")?;
    let session_head = session
        .commit("HEAD")
        .await?
        .context("The session has no commit.")?;
    let branch = checkout.current_branch().await?;

    let uncommitted = session.status(false).await?.uncommitted();
    if !uncommitted.is_empty() {
        obstacles.push(Obstacle::UncommittedWork(uncommitted.clone()));
    }
    if let Some(what) = unfinished_operation(checkout).await? {
        obstacles.push(Obstacle::Unfinished(what));
    }
    if branch.is_none() && method != Method::Apply {
        obstacles.push(Obstacle::NoBranch);
    }

    let common = checkout
        .run(&["merge-base", &head, &session_head])
        .await
        .context("The session and the checkout have no commit in common.")?;
    let committed = checkout
        .list(&[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            &common,
            &session_head,
        ])
        .await?;
    if committed.is_empty() && uncommitted.is_empty() {
        obstacles.push(Obstacle::NothingToBring);
    }
    let dry_run = dry_run(checkout, &head, &session_head).await?;
    let mut files = committed
        .into_iter()
        .chain(uncommitted)
        .collect::<BTreeSet<_>>();
    // A file that the checkout has renamed is changed under its new name.
    if let DryRun::Clean(tree) = &dry_run {
        files.extend(changed_files(checkout, &head, tree).await?);
    }

    let status = checkout.status(false).await?;
    let changed_here = status
        .uncommitted()
        .into_iter()
        .chain(unsaved.iter().cloned())
        .collect::<BTreeSet<_>>();
    let known_files = checkout
        .list(&["ls-tree", "-r", "-z", "--name-only", &head])
        .await?
        .into_iter()
        .collect::<HashSet<_>>();
    let in_both = files
        .iter()
        .filter(|file| {
            // Git overwrites an ignored file without a word, so every file that Git does not know
            // counts as the user's.
            changed_here.contains(*file)
                || (!known_files.contains(*file)
                    && fs::symlink_metadata(checkout.folder().join(file)).is_ok())
        })
        .cloned()
        .collect::<Vec<_>>();
    if !in_both.is_empty() {
        obstacles.push(Obstacle::ChangedInBoth(in_both));
    }
    if method != Method::Apply && !status.staged.is_empty() {
        obstacles.push(Obstacle::Staged(status.staged));
    }
    if let DryRun::Conflicts(files) = dry_run {
        obstacles.push(Obstacle::Conflicts(files));
    }
    Ok(Check {
        branch,
        files: files.into_iter().collect(),
        obstacles,
    })
}

async fn unfinished_operation(checkout: &SessionGit) -> Result<Option<&'static str>> {
    let folder = checkout.git_folder().await?;
    Ok([
        ("MERGE_HEAD", "a merge"),
        ("rebase-merge", "a rebase"),
        ("rebase-apply", "a rebase"),
        ("CHERRY_PICK_HEAD", "a cherry-pick"),
        ("REVERT_HEAD", "a revert"),
    ]
    .into_iter()
    .find(|(file, _)| folder.join(file).exists())
    .map(|(_, what)| what))
}

enum DryRun {
    /// The merged files, as a tree.
    Clean(String),
    Conflicts(Vec<String>),
    /// The installed Git is older than 2.38 and cannot merge without a checkout.
    NotPossible,
}

async fn dry_run(checkout: &SessionGit, head: &str, session_head: &str) -> Result<DryRun> {
    let output = checkout
        .output(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            head,
            session_head,
        ])
        .await?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut entries = text.split('\0').filter(|entry| !entry.is_empty());
    let Some(tree) = entries.next() else {
        return Ok(DryRun::NotPossible);
    };
    match output.status.code() {
        Some(0) => Ok(DryRun::Clean(tree.to_string())),
        Some(1) => {
            let files = entries.map(str::to_string).collect::<BTreeSet<_>>();
            Ok(DryRun::Conflicts(files.into_iter().collect()))
        }
        _ => Ok(DryRun::NotPossible),
    }
}

async fn changed_files(git: &SessionGit, from: &str, to: &str) -> Result<Vec<String>> {
    git.list(&[
        "diff-tree",
        "-r",
        "-z",
        "--name-only",
        "--no-renames",
        from,
        to,
    ])
    .await
}

/// Commits the work of the session under the name the user has in Git.
pub async fn commit_session_work(session: &SessionGit, commit_message: &str) -> Result<()> {
    ensure!(
        !commit_message.trim().is_empty(),
        "Enter a message for the commit."
    );
    let index = session.git_folder().await?.join("index");
    let previous_index = TemporaryFile::new(&session.git_folder().await?, "index");
    fs::copy(&index, previous_index.path())?;
    session.run(&["add", "--all"]).await?;
    if let Err(error) = commit(session, commit_message).await {
        // What the user had staged is staged again, and nothing else.
        fs::copy(previous_index.path(), &index)?;
        return Err(error);
    }
    Ok(())
}

async fn commit(git: &SessionGit, commit_message: &str) -> Result<()> {
    git.run(&[
        "commit",
        "--quiet",
        "--cleanup=whitespace",
        "-m",
        commit_message,
    ])
    .await
    .map_err(|error| {
        let text = error.to_string();
        if text.contains("user.email") || text.contains("user.name") {
            anyhow!(
                "Git does not know your name yet. Set user.name and user.email with “git \
                     config --global”, then try again."
            )
        } else {
            anyhow!("Git did not make the commit.\n{text}")
        }
    })?;
    Ok(())
}

/// What a checkout looks like, to prove that a failure has changed nothing.
#[derive(PartialEq, Eq)]
struct Snapshot {
    head: Option<String>,
    branch: Option<String>,
    status: String,
}

impl Snapshot {
    async fn take(git: &SessionGit) -> Result<Self> {
        Ok(Self {
            head: git.commit("HEAD").await?,
            branch: git.current_branch().await?,
            status: git
                .run(&[
                    "status",
                    "--porcelain=v2",
                    "-z",
                    "--no-renames",
                    "--untracked-files=all",
                ])
                .await?,
        })
    }
}

/// Brings the committed work of the session into the checkout.
pub async fn bring_back(
    checkout: &SessionGit,
    session: &SessionGit,
    branch: &str,
    method: Method,
    commit_message: &str,
    unsaved: &[String],
) -> Result<()> {
    // The dialog may have been open for a while.
    let check = check(checkout, session, method, unsaved).await?;
    if let Some(obstacle) = check.obstacles.first() {
        let files = obstacle.files().join("\n");
        bail!("{}", format!("{obstacle}\n{files}").trim_end());
    }
    ensure!(
        method == Method::Apply || !commit_message.trim().is_empty(),
        "Enter a message for the commit."
    );
    let session_head = session.run(&["rev-parse", "HEAD"]).await?;
    ensure!(
        checkout.commit(&branch_ref(branch)).await?.as_ref() == Some(&session_head),
        "The session is no longer on its branch “{branch}”. Check it out in the session first."
    );

    let before = Snapshot::take(checkout).await?;
    let result = match method {
        Method::Merge => merge(checkout, branch, commit_message).await,
        Method::Squash => squash(checkout, branch, commit_message).await,
        Method::Apply => apply(checkout, &session_head).await,
    };
    let Err(error) = result else {
        return Ok(());
    };
    if Snapshot::take(checkout).await? == before {
        Err(error)
    } else {
        Err(anyhow!(
            "{error:#}\nThe checkout could not be put back completely. Look at its changes in \
             the Git panel before you go on."
        ))
    }
}

pub(crate) async fn merge(checkout: &SessionGit, branch: &str, commit_message: &str) -> Result<()> {
    let output = checkout
        .output(&[
            "-c",
            "merge.autoStash=false",
            "merge",
            "--no-ff",
            "--no-edit",
            "--quiet",
            "-m",
            commit_message,
            &branch_ref(branch),
        ])
        .await?;
    if output.status.success() {
        return Ok(());
    }
    let error = merge_error(checkout, &message(&output)).await;
    // Without this file Git has refused before it changed anything.
    if checkout.git_folder().await?.join("MERGE_HEAD").exists() {
        checkout.run(&["merge", "--abort"]).await?;
    }
    Err(error)
}

pub(crate) async fn squash(
    checkout: &SessionGit,
    branch: &str,
    commit_message: &str,
) -> Result<()> {
    let output = checkout
        .output(&[
            "-c",
            "merge.autoStash=false",
            "merge",
            "--squash",
            // Git refuses `--squash` when the settings say `merge.ff = false`.
            "--ff",
            "--quiet",
            &branch_ref(branch),
        ])
        .await?;
    let error = if output.status.success() {
        match commit(checkout, commit_message).await {
            Ok(()) => return Ok(()),
            Err(error) => error,
        }
    } else {
        merge_error(checkout, &message(&output)).await
    };
    // The index was clean, so this takes back exactly what the merge has put into it.
    checkout
        .run(&["reset", "--quiet", "--merge", "HEAD"])
        .await?;
    Err(error)
}

async fn merge_error(checkout: &SessionGit, text: &str) -> anyhow::Error {
    match checkout.status(false).await {
        Ok(status) if !status.conflicted.is_empty() => {
            let obstacle = Obstacle::Conflicts(status.conflicted);
            anyhow!("{obstacle}\n{}", obstacle.files().join("\n"))
        }
        _ => anyhow!("Git did not merge the session.\n{text}"),
    }
}

/// `git apply` changes all files or none.
async fn apply(checkout: &SessionGit, session_head: &str) -> Result<()> {
    let head = checkout.run(&["rev-parse", "HEAD"]).await?;
    let (from, to) = match dry_run(checkout, &head, session_head).await? {
        DryRun::Clean(tree) => (head, tree),
        DryRun::Conflicts(files) => {
            let obstacle = Obstacle::Conflicts(files);
            bail!("{obstacle}\n{}", obstacle.files().join("\n"));
        }
        DryRun::NotPossible => (
            checkout.run(&["merge-base", &head, session_head]).await?,
            session_head.to_string(),
        ),
    };
    let patch = TemporaryFile::new(&checkout.git_folder().await?, "changes.patch");
    write_patch(checkout, &from, &to, patch.path()).await?;
    ensure!(
        fs::metadata(patch.path()).is_ok_and(|metadata| metadata.len() > 0),
        "{}",
        Obstacle::NothingToBring
    );
    apply_patch(checkout, patch.path())
        .await
        .context("The changes do not fit on the checkout. Nothing was changed.")
}

async fn apply_patch(checkout: &SessionGit, patch: &Path) -> Result<()> {
    checkout
        .run(&arguments([
            "apply".as_ref(),
            "--whitespace=nowarn".as_ref(),
            "--".as_ref(),
            patch.as_os_str(),
        ]))
        .await?;
    Ok(())
}
