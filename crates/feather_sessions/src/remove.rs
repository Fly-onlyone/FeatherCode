//! Removes the worktree and the branch of a session. Everything that would be lost is named first,
//! and only what was named is deleted.

use std::{ffi::OsString, fs, path::Path};

use anyhow::{Context as _, Result, ensure};

use crate::{
    session_git::{SessionGit, TemporaryFile, arguments, branch_ref},
    worktree::delete_folder,
};

/// What would be lost with a worktree and its branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Losses {
    /// Changes in files that Git knows.
    pub changed: Vec<String>,
    /// New files that are in no commit.
    pub untracked: Vec<String>,
    /// Ignored files. A folder that is ignored as a whole ends with a slash.
    pub ignored: Vec<String>,
    /// Commits that no other branch has, newest first.
    pub commits: Vec<String>,
    branch_head: Option<String>,
}

impl Losses {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.untracked.is_empty()
            && self.ignored.is_empty()
            && self.commits.is_empty()
    }
}

pub async fn find_losses(session: &SessionGit, branch: &str) -> Result<Losses> {
    ensure!(
        is_linked_worktree(session).await?,
        "{} is not a worktree that can be removed.",
        session.folder().display()
    );
    let status = session.status(true).await?;
    let mut changed = status.changed;
    changed.extend(status.conflicted);
    changed.sort();
    changed.dedup();

    let branch_head = session.commit(&branch_ref(branch)).await?;
    let mut commits = Vec::new();
    // The agent may have left the branch, and commits without any branch are lost as well.
    let head = session.commit("HEAD").await?;
    let mut heads = [&branch_head, &head]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>();
    heads.dedup();
    if !heads.is_empty() {
        let exclude = format!("--exclude={branch}");
        let mut command = vec!["log", "--format=%h %s"];
        command.extend(heads);
        command.extend([
            "--not",
            exclude.as_str(),
            "--branches",
            "--remotes",
            "--tags",
            "--",
        ]);
        commits.extend(session.run(&command).await?.lines().map(str::to_string));
    }
    Ok(Losses {
        changed,
        untracked: status.untracked,
        ignored: status.ignored,
        commits,
        branch_head,
    })
}

async fn is_linked_worktree(git: &SessionGit) -> Result<bool> {
    let own = git.git_folder().await?;
    let common = git
        .run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
        .await?;
    Ok(fs::canonicalize(own)? != fs::canonicalize(common)?)
}

/// Removes the worktree, and the branch when `with_branch` is set. `confirmed` is what the user has
/// seen. Nothing is deleted when there is more by now.
pub async fn remove_worktree(
    checkout: &SessionGit,
    session: &SessionGit,
    branch: &str,
    confirmed: &Losses,
    with_branch: bool,
) -> Result<()> {
    let losses = find_losses(session, branch).await?;
    ensure!(
        losses == *confirmed,
        "The session has changed since the list was made. Look at the list again."
    );

    if !losses.changed.is_empty() {
        // A command line has no room for many files.
        let list = TemporaryFile::new(&session.git_folder().await?, "files");
        fs::write(list.path(), losses.changed.join("\0"))?;
        let mut from_list = OsString::from("--pathspec-from-file=");
        from_list.push(list.path());
        // A new file that is staged is not in the last commit, and is deleted with the others.
        session
            .run(&arguments([
                "--literal-pathspecs".as_ref(),
                "restore".as_ref(),
                "--source=HEAD".as_ref(),
                "--staged".as_ref(),
                "--worktree".as_ref(),
                &from_list,
                "--pathspec-file-nul".as_ref(),
            ]))
            .await
            .context("The changes of the session could not be discarded.")?;
    }
    for file in &losses.untracked {
        delete_file(session.folder(), file)?;
    }

    // Without `--force` Git refuses when a file is left that was not named.
    let result = checkout
        .run(&arguments([
            "worktree".as_ref(),
            "remove".as_ref(),
            "--".as_ref(),
            session.folder().as_os_str(),
        ]))
        .await;
    if session.folder().exists() {
        let is_registered = checkout
            .run(&["worktree", "list", "--porcelain"])
            .await?
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .any(|folder| is_same_folder(Path::new(folder), session.folder()));
        if is_registered {
            result.context("Git did not remove the worktree.")?;
        }
        // Git has let go of the worktree, and another program still held some of its files.
        delete_folder(session.folder()).await?;
    } else {
        result.context("Git did not remove the worktree.")?;
    }

    if with_branch && let Some(head) = &losses.branch_head {
        // Git deletes the branch only when it is still where the user has seen it.
        checkout
            .run(&["update-ref", "-d", &branch_ref(branch), head])
            .await
            .with_context(|| format!("The branch “{branch}” could not be deleted."))?;
    }
    Ok(())
}

/// Git writes a path in its own way, for example without the short names of Windows.
fn is_same_folder(first: &Path, second: &Path) -> bool {
    match (fs::canonicalize(first), fs::canonicalize(second)) {
        (Ok(first), Ok(second)) => first == second,
        _ => first == second,
    }
}

fn delete_file(root: &Path, file: &str) -> Result<()> {
    match fs::remove_file(root.join(file)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => {
            Err(error).with_context(|| format!("{file} is still in use and could not be deleted."))
        }
    }
}
