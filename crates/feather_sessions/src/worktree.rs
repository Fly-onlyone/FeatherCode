//! Creates the worktree of a session: on a branch of its own, with the uncommitted changes and the
//! ignored files the user wants in it. A creation that fails or is cancelled leaves nothing behind.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, ensure};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use util::ResultExt as _;

use crate::session_git::{SessionGit, TemporaryFile, arguments, branch_ref};

/// How often and how long to try to delete a folder that another program still uses.
const DELETE_ATTEMPTS: u32 = 20;
const DELETE_INTERVAL: Duration = Duration::from_millis(250);

/// What a new session needs to know about a repository.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepositoryInfo {
    /// `None` in a repository without a commit.
    pub head: Option<String>,
    /// `None` when a commit is checked out and not a branch.
    pub branch: Option<String>,
    pub branches: Vec<String>,
    /// All checkouts of the repository that are on a branch, and that branch.
    pub checkouts: Vec<(PathBuf, String)>,
    pub uncommitted: Vec<String>,
    pub conflicted: Vec<String>,
    /// Ignored files that match `agent.session_copy_files`.
    pub files_to_copy: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct WorktreeRequest {
    pub path: PathBuf,
    pub branch: String,
    /// The branch or commit to begin at. `None` means the checked out one.
    pub base: Option<String>,
    pub take_changes: bool,
    pub files_to_copy: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreatedWorktree {
    pub path: PathBuf,
    pub branch: String,
    pub base_sha: String,
    pub copied_files: Vec<String>,
    /// The topmost folder that did not exist before.
    first_new_folder: PathBuf,
}

/// Set by the user, and looked at between the steps of a creation.
#[derive(Clone, Debug, Default)]
pub struct Cancellation {
    is_cancelled: Arc<AtomicBool>,
    /// Lets a test cancel after a number of steps.
    #[cfg(test)]
    steps_left: Option<Arc<std::sync::atomic::AtomicUsize>>,
}

impl Cancellation {
    #[cfg(test)]
    pub fn after_steps(steps: usize) -> Self {
        Self {
            is_cancelled: Arc::default(),
            steps_left: Some(Arc::new(steps.into())),
        }
    }

    pub fn cancel(&self) {
        self.is_cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.is_cancelled.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        #[cfg(test)]
        if let Some(steps_left) = &self.steps_left
            && steps_left.fetch_sub(1, Ordering::SeqCst) == 1
        {
            self.cancel();
        }
        if self.is_cancelled() {
            return Err(Cancelled.into());
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl fmt::Display for Cancelled {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("The session was cancelled.")
    }
}

impl std::error::Error for Cancelled {}

pub async fn inspect(git: &SessionGit, copy_patterns: &[String]) -> Result<RepositoryInfo> {
    let head = git.commit("HEAD").await?;
    let branches = git
        .run(&["for-each-ref", "--format=%(refname)", "refs/heads"])
        .await?
        .lines()
        .filter_map(|reference| reference.strip_prefix("refs/heads/"))
        .map(str::to_string)
        .collect();

    let mut checkouts = Vec::new();
    let mut path = None;
    for line in git.run(&["worktree", "list", "--porcelain"]).await?.lines() {
        if let Some(folder) = line.strip_prefix("worktree ") {
            path = Some(PathBuf::from(folder));
        } else if let Some(branch) = line.strip_prefix("branch refs/heads/")
            && let Some(path) = path.take()
        {
            checkouts.push((path, branch.to_string()));
        }
    }

    let status = git.status(false).await?;
    Ok(RepositoryInfo {
        head,
        branch: git.current_branch().await?,
        branches,
        checkouts,
        uncommitted: status.uncommitted(),
        conflicted: status.conflicted,
        files_to_copy: files_to_copy(git, copy_patterns).await?,
    })
}

/// The ignored files that the patterns name. Links are left out, because they may lead out of the
/// project.
async fn files_to_copy(git: &SessionGit, patterns: &[String]) -> Result<Vec<String>> {
    let patterns = patterns
        .iter()
        .map(|pattern| pattern.trim().replace('\\', "/"))
        .filter(|pattern| !pattern.is_empty())
        .collect::<Vec<_>>();
    let (path_patterns, name_patterns): (Vec<_>, Vec<_>) = patterns
        .into_iter()
        .partition(|pattern| pattern.contains('/'));

    let mut files = Vec::new();
    if !name_patterns.is_empty() {
        let names = glob_set(&name_patterns)?;
        // A folder that is ignored as a whole is one entry, so a large one costs nothing.
        let ignored = git
            .list(&[
                "ls-files",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
                "-z",
            ])
            .await?;
        files.extend(ignored.into_iter().filter(|file| {
            !file.ends_with('/')
                && file
                    .rsplit('/')
                    .next()
                    .is_some_and(|name| names.is_match(name))
        }));
    }
    if !path_patterns.is_empty() {
        let paths = glob_set(&path_patterns)?;
        let mut command = [
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--",
        ]
        .map(str::to_string)
        .to_vec();
        command.extend(
            path_patterns
                .iter()
                .map(|pattern| format!(":(top,glob){}", pattern.trim_start_matches('/'))),
        );
        // Git also lists the content of a folder that a pattern names.
        files.extend(
            git.list(&command)
                .await?
                .into_iter()
                .filter(|file| paths.is_match(file)),
        );
    }
    files.sort();
    files.dedup();
    files.retain(|file| is_plain_file_inside(git.folder(), file));
    Ok(files)
}

fn glob_set(patterns: &[String]) -> Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        set.add(
            GlobBuilder::new(pattern.trim_start_matches('/'))
                .literal_separator(true)
                .build()
                .with_context(|| {
                    format!("“{pattern}” in agent.session_copy_files is not a valid pattern.")
                })?,
        );
    }
    Ok(set.build()?)
}

/// Whether the file is a file and no part of its path is a link that leads out of `root`.
fn is_plain_file_inside(root: &Path, file: &str) -> bool {
    let path = root.join(file);
    let is_file = fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.file_type().is_file());
    is_file && is_inside(root, &path)
}

fn is_inside(root: &Path, path: &Path) -> bool {
    match (fs::canonicalize(root), fs::canonicalize(path)) {
        (Ok(root), Ok(path)) => path.starts_with(root),
        _ => false,
    }
}

pub async fn create_worktree(
    git: &SessionGit,
    request: &WorktreeRequest,
    cancellation: &Cancellation,
) -> Result<CreatedWorktree> {
    let base = request.base.as_deref().unwrap_or("HEAD");
    let base_sha = git
        .commit(base)
        .await?
        .with_context(|| format!("“{base}” is not a commit in this repository."))?;
    // Everything that is found after this point is the session's own, so it may be deleted again.
    ensure!(
        !git.branch_exists(&request.branch).await?,
        "The branch “{}” exists already.",
        request.branch
    );
    ensure!(
        fs::symlink_metadata(&request.path).is_err(),
        "The folder {} exists already.",
        request.path.display()
    );
    let changes = if request.take_changes {
        uncommitted_changes(git).await?
    } else {
        None
    };
    cancellation.check()?;

    let mut created = CreatedWorktree {
        path: request.path.clone(),
        branch: request.branch.clone(),
        base_sha,
        copied_files: Vec::new(),
        first_new_folder: first_missing_folder(&request.path),
    };
    let result = fill_worktree(git, request, &created, changes.as_ref(), cancellation).await;
    match result {
        Ok(copied_files) => {
            created.copied_files = copied_files;
            Ok(created)
        }
        Err(error) => match discard_worktree(git, &created).await {
            Ok(()) => Err(error),
            Err(leftover) => Err(anyhow!("{error:#}\n{leftover:#}")),
        },
    }
}

async fn fill_worktree(
    git: &SessionGit,
    request: &WorktreeRequest,
    created: &CreatedWorktree,
    changes: Option<&TemporaryFile>,
    cancellation: &Cancellation,
) -> Result<Vec<String>> {
    if let Some(parent) = created.path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("The folder {} cannot be created.", parent.display()))?;
    }
    git.run(&arguments([
        "worktree".as_ref(),
        "add".as_ref(),
        "-b".as_ref(),
        created.branch.as_ref(),
        "--".as_ref(),
        created.path.as_os_str(),
        created.base_sha.as_ref(),
    ]))
    .await
    .context("Git could not create the worktree.")?;
    cancellation.check()?;

    if let Some(changes) = changes {
        git.in_folder(&created.path)
            .run(&arguments([
                "apply".as_ref(),
                "--whitespace=nowarn".as_ref(),
                "--".as_ref(),
                changes.path().as_os_str(),
            ]))
            .await
            .context(
                "The uncommitted changes do not fit on this branch. Start from the current \
                 branch, or leave the changes out.",
            )?;
        cancellation.check()?;
    }

    let mut copied_files = Vec::new();
    for file in &request.files_to_copy {
        if copy_file(git.folder(), &created.path, file)
            .with_context(|| format!("{file} could not be copied."))?
        {
            copied_files.push(file.clone());
        }
        cancellation.check()?;
    }
    Ok(copied_files)
}

/// The difference between the last commit and the files, untracked ones included. The checkout and
/// its index are only read.
async fn uncommitted_changes(git: &SessionGit) -> Result<Option<TemporaryFile>> {
    ensure!(
        git.run(&["ls-files", "--unmerged"]).await?.is_empty(),
        "The checkout has unresolved conflicts, so its changes cannot come along. Resolve them, \
         or leave the changes out."
    );
    let git_folder = git.git_folder().await?;
    let index = TemporaryFile::new(&git_folder, "index");
    // Without the copy Git would read every file again.
    match fs::copy(git_folder.join("index"), index.path()) {
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("The index of the checkout cannot be read."),
    }
    git.run_with_index(index.path(), &["add", "--all"])
        .await
        .context("The uncommitted changes cannot be read.")?;
    let files = git.run_with_index(index.path(), &["write-tree"]).await?;
    let head = git.run(&["rev-parse", "HEAD^{tree}"]).await?;
    if files == head {
        return Ok(None);
    }
    let changes = TemporaryFile::new(&git_folder, "changes.patch");
    write_patch(git, &head, &files, changes.path()).await?;
    Ok(Some(changes))
}

/// Writes the difference between two trees in a form that `git apply` takes back byte by byte.
pub async fn write_patch(git: &SessionGit, from: &str, to: &str, path: &Path) -> Result<()> {
    let mut output = std::ffi::OsString::from("--output=");
    output.push(path);
    git.run(&arguments([
        "diff-tree".as_ref(),
        "-r".as_ref(),
        "-p".as_ref(),
        "--binary".as_ref(),
        "--full-index".as_ref(),
        "--no-renames".as_ref(),
        "--no-ext-diff".as_ref(),
        "--no-textconv".as_ref(),
        "--no-color".as_ref(),
        "--ignore-submodules=all".as_ref(),
        "--src-prefix=a/".as_ref(),
        "--dst-prefix=b/".as_ref(),
        &output,
        from.as_ref(),
        to.as_ref(),
    ]))
    .await?;
    Ok(())
}

/// Copies one file and returns whether it did. A file that is there already stays as it is.
fn copy_file(from_root: &Path, to_root: &Path, file: &str) -> Result<bool> {
    // The file may have been replaced since the dialog named it.
    if !is_plain_file_inside(from_root, file) {
        return Ok(false);
    }
    let target = to_root.join(file);
    if let Some(folder) = target.parent() {
        let existing_folder = folder.ancestors().find(|folder| folder.exists());
        ensure!(
            existing_folder.is_some_and(|folder| is_inside(to_root, folder)),
            "Its folder is a link that leads out of the worktree."
        );
        fs::create_dir_all(folder)?;
    }
    let mut source = fs::File::open(from_root.join(file))?;
    let mut target = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
    {
        Ok(target) => target,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    io::copy(&mut source, &mut target)?;
    Ok(true)
}

/// Deletes a worktree and its branch right after their creation, when the session does not start.
pub async fn discard_worktree(git: &SessionGit, created: &CreatedWorktree) -> Result<()> {
    let remove = arguments([
        "worktree".as_ref(),
        "remove".as_ref(),
        "--force".as_ref(),
        "--".as_ref(),
        created.path.as_os_str(),
    ]);
    // Git knows nothing of the worktree when the creation stopped early.
    git.output(&remove).await?;
    if created.path.exists() {
        delete_folder(&created.path).await?;
        // Git also removes its own files about a worktree whose folder is gone.
        git.output(&remove).await?;
    }
    if git.branch_exists(&created.branch).await? {
        git.run(&[
            "update-ref",
            "-d",
            &branch_ref(&created.branch),
            &created.base_sha,
        ])
        .await
        .with_context(|| format!("The branch “{}” is still there.", created.branch))?;
    }
    delete_empty_folders(&created.path, &created.first_new_folder);
    Ok(())
}

pub async fn delete_folder(path: &Path) -> Result<()> {
    let mut attempt = 0;
    loop {
        match fs::remove_dir_all(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if attempt >= DELETE_ATTEMPTS => {
                return Err(error).with_context(|| {
                    format!(
                        "The folder {} is still there, because another program uses it.",
                        path.display()
                    )
                });
            }
            // An agent or a language server that has just ended may hold the folder for a moment.
            Err(_) => smol::unblock(|| std::thread::sleep(DELETE_INTERVAL)).await,
        }
        attempt += 1;
    }
}

fn first_missing_folder(path: &Path) -> PathBuf {
    path.ancestors()
        .take_while(|folder| !folder.exists())
        .last()
        .unwrap_or(path)
        .to_path_buf()
}

/// Deletes the folders above `path` that were created for it, as long as they are empty.
fn delete_empty_folders(path: &Path, first_new_folder: &Path) {
    for folder in path.ancestors().skip(1) {
        if !folder.starts_with(first_new_folder) || !folder.exists() {
            break;
        }
        // Another session may have moved in.
        if fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some()) {
            break;
        }
        fs::remove_dir(folder).log_err();
    }
}
