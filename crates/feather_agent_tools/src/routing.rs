//! Finds the project that answers for a file. The file decides, not the window in front.
//!
//! A worktree of an agent often lies inside the folder of the main checkout, in `.claude/worktrees`.
//! So the folder that contains a file says little: the nearest `.git` says which working copy it
//! belongs to.

#[cfg(test)]
mod tests;

use crate::{
    ToolSession,
    hosted_projects::{self, InUse},
};
use anyhow::{Context as _, Result, anyhow, bail, ensure};
use fs::Fs;
use gpui::{App, AsyncApp, Entity, EntityId};
use project::{
    Project, ProjectPath, WorktreeId, WorktreeSettings, is_submodule_git_dir,
    trusted_worktrees::TrustedWorktrees,
};
use settings::{Settings as _, SettingsLocation};
use std::{
    path::{Component, Path, PathBuf, Prefix},
    rc::Rc,
};
use util::{
    paths::{PathStyle, SanitizedPath},
    rel_path::RelPath,
};
use workspace::AppState;

pub(crate) const NOT_TRUSTED: &str =
    "The user has not trusted this project in Feather, so its tools are off.";

/// A path in a project that is open or loaded for the tools.
#[derive(Clone)]
pub(crate) struct Place {
    pub project: Entity<Project>,
    pub path: ProjectPath,
    /// As it is on the disk, without links.
    pub abs_path: PathBuf,
    /// The project of the session that asks.
    pub session_project: EntityId,
    /// A project that no window shows stays as long as this lives.
    in_use: Option<Rc<InUse>>,
}

impl Place {
    /// For the tools that an agent may call without a question to its user.
    pub fn ensure_not_private(&self, cx: &App) -> Result<()> {
        let location = SettingsLocation {
            worktree_id: self.path.worktree_id,
            path: &self.path.path,
        };
        let is_private = [None, Some(location)]
            .into_iter()
            .any(|location| WorktreeSettings::get(location, cx).is_path_private(&self.path.path));
        ensure!(
            !is_private,
            "{} matches the setting `private_files` of the user, so this tool does not read it.",
            self.abs_path.display()
        );
        Ok(())
    }

    /// Whether Feather has loaded the project only for the tools, so that no window shows it.
    pub fn is_loaded_for_tools(&self) -> bool {
        self.in_use.is_some()
    }
}

/// A folder that a project shows, as it is on the disk.
struct Root {
    worktree_id: WorktreeId,
    abs_path: PathBuf,
}

/// The files that one `.git` stands for.
struct WorkingCopy {
    root: PathBuf,
    git: GitFolder,
}

enum GitFolder {
    /// The folder of a whole repository.
    Repository(PathBuf),
    /// `.git/worktrees/<name>` of the repository that the working copy names.
    LinkedWorktree(PathBuf),
    /// A `.git` file that leads nowhere.
    Missing,
}

/// The project of a session, when the tools may use it.
pub(crate) fn project_of_session(session: &ToolSession, cx: &mut App) -> Result<Entity<Project>> {
    let project = session
        .project
        .upgrade()
        .context("The project of this session is no longer open in Feather.")?;
    ensure_usable(&project, cx)?;
    Ok(project)
}

/// Fails with a sentence for the agent: the path is relative, lies outside the session's project,
/// or the user has not trusted the project.
pub(crate) async fn place_of(
    session: &ToolSession,
    path: &str,
    cx: &mut AsyncApp,
) -> Result<Place> {
    let project = cx.update(|cx| project_of_session(session, cx))?;
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let fs = fs.as_ref();
    ensure!(
        Path::new(path).is_absolute(),
        "{path} is not an absolute path. After a move to a Git worktree, a relative path could mean \
         a file of the main checkout. Give the whole path."
    );
    let is_in_project = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .any(|worktree| reads_as_below(Path::new(path), &worktree.read(cx).abs_path()))
    });
    ensure!(
        is_in_project || is_on_a_drive(Path::new(path)),
        "{path} is on the network or on a device, and outside this session's project."
    );
    let abs_path = canonical(fs, Path::new(path))
        .await
        .map_err(|_| anyhow!("{path} does not exist."))?;

    let roots = roots_of(&project, fs, cx).await;
    let working_copy = working_copy_of(fs, &abs_path).await;
    if let Some(root) = nearest_root(&roots, &abs_path) {
        let is_another_working_copy = match &working_copy {
            Some(working_copy) => is_worktree_inside(fs, working_copy, &root.abs_path).await,
            None => false,
        };
        if !is_another_working_copy {
            return place_in(session, project, root, abs_path, None);
        }
    }

    let outside = || {
        let folders = roots
            .iter()
            .map(|root| root.abs_path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        anyhow!("{path} is outside this session's project ({folders}).")
    };
    let working_copy = working_copy.ok_or_else(outside)?;
    let repository = repository_of(fs, &working_copy).await.ok_or_else(outside)?;
    if !belongs_to(fs, &repository, &roots).await {
        return Err(outside());
    }
    for other in cx.update(|cx| open_projects(cx)) {
        let roots = roots_of(&other, fs, cx).await;
        let root = nearest_root(&roots, &abs_path)
            .filter(|root| root.abs_path.starts_with(&working_copy.root));
        if let Some(root) = root {
            cx.update(|cx| ensure_usable(&other, cx))?;
            return place_in(session, other, root, abs_path, None);
        }
    }
    if !matches!(working_copy.git, GitFolder::LinkedWorktree(_)) {
        return Err(outside());
    }
    let (loaded, in_use) = hosted_projects::project_of_working_copy(&working_copy.root, cx).await?;
    cx.update(|cx| ensure_usable(&loaded, cx))?;
    let roots = roots_of(&loaded, fs, cx).await;
    let root = nearest_root(&roots, &abs_path).ok_or_else(outside)?;
    place_in(session, loaded, root, abs_path, Some(Rc::new(in_use)))
}

/// Fails when a change of these files would leave the project. They need not exist. Another working
/// copy inside of the project is not a part of it.
pub(crate) async fn ensure_in_project(
    project: &Entity<Project>,
    paths: &[PathBuf],
    cx: &mut AsyncApp,
) -> Result<()> {
    let fs = project.read_with(cx, |project, _| project.fs().clone());
    let fs = fs.as_ref();
    let shown = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).abs_path())
            .collect::<Vec<_>>()
    });
    let roots = roots_of(project, fs, cx).await;
    for path in paths {
        let is_known = is_on_a_drive(path) || shown.iter().any(|root| reads_as_below(path, root));
        if !is_known || !is_in_roots(&roots, path, fs).await {
            bail!(
                "The language server would also change {}, which is outside of this project.",
                path.display()
            );
        }
    }
    Ok(())
}

async fn is_in_roots(roots: &[Root], path: &Path, fs: &dyn Fs) -> bool {
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return false;
    }
    let mut real_path = None;
    for ancestor in path.ancestors() {
        if let Ok(real) = canonical(fs, ancestor).await
            && let Ok(rest) = path.strip_prefix(ancestor)
        {
            // Joined with nothing, a file would get a separator at its end.
            real_path = Some(if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            });
            break;
        }
    }
    let Some(real_path) = real_path else {
        return false;
    };
    let Some(root) = nearest_root(roots, &real_path) else {
        return false;
    };
    match working_copy_of(fs, &real_path).await {
        Some(working_copy) => !is_worktree_inside(fs, &working_copy, &root.abs_path).await,
        None => true,
    }
}

/// Windows sends the name and a proof of the password of the user to any computer that a network
/// path names, already when a program only looks whether the file is there.
fn is_on_a_drive(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        }
        _ => true,
    }
}

/// Compares only the texts, and touches no file.
fn reads_as_below(path: &Path, folder: &Path) -> bool {
    let words = |path: &Path| {
        SanitizedPath::new(path)
            .as_path()
            .components()
            .map(|component| {
                component
                    .as_os_str()
                    .to_string_lossy()
                    .replace('/', "\\")
                    .to_lowercase()
            })
            .collect::<Vec<_>>()
    };
    let path = words(path);
    !path.iter().any(|word| word == "..") && path.starts_with(&words(folder))
}

/// A path that a file of Git names. Anyone can write such a file, so it must not lead to another
/// computer.
fn path_in_git_file(folder: &Path, text: &str) -> Option<PathBuf> {
    let path = folder.join(text.trim());
    (is_on_a_drive(&path) || path.components().next() == folder.components().next()).then_some(path)
}

fn place_in(
    session: &ToolSession,
    project: Entity<Project>,
    root: &Root,
    abs_path: PathBuf,
    in_use: Option<Rc<InUse>>,
) -> Result<Place> {
    let below_root = abs_path.strip_prefix(&root.abs_path)?;
    let path = ProjectPath {
        worktree_id: root.worktree_id,
        path: RelPath::new(below_root, PathStyle::local())?.into_arc(),
    };
    Ok(Place {
        project,
        path,
        abs_path,
        session_project: session.project.entity_id(),
        in_use,
    })
}

fn ensure_usable(project: &Entity<Project>, cx: &mut App) -> Result<()> {
    ensure!(
        project.read(cx).is_local(),
        "This project is not on this computer. The code tools of Feather work only with files of \
         this computer."
    );
    let worktree_store = project.read(cx).worktree_store();
    if let Some(trusted) = TrustedWorktrees::try_get_global(cx) {
        let worktree_ids = project
            .read(cx)
            .visible_worktrees(cx)
            .map(|worktree| worktree.read(cx).id())
            .collect::<Vec<_>>();
        // Only a folder that was asked about before counts as restricted.
        let all_trusted = trusted.update(cx, |trusted, cx| {
            worktree_ids
                .into_iter()
                .all(|worktree_id| trusted.can_trust(&worktree_store, worktree_id, cx))
        });
        ensure!(all_trusted, NOT_TRUSTED);
    }
    ensure!(
        !TrustedWorktrees::has_restricted_worktrees(&worktree_store, cx),
        NOT_TRUSTED
    );
    Ok(())
}

fn open_projects(cx: &App) -> Vec<Entity<Project>> {
    let Some(app_state) = AppState::try_global(cx) else {
        return Vec::new();
    };
    app_state
        .workspace_store
        .read(cx)
        .workspaces()
        .filter_map(|workspace| Some(workspace.upgrade()?.read(cx).project().clone()))
        .filter(|project| project.read(cx).is_local())
        .collect()
}

async fn roots_of(project: &Entity<Project>, fs: &dyn Fs, cx: &mut AsyncApp) -> Vec<Root> {
    let worktrees = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .map(|worktree| {
                let worktree = worktree.read(cx);
                (worktree.id(), worktree.abs_path())
            })
            .collect::<Vec<_>>()
    });
    let mut roots = Vec::new();
    for (worktree_id, abs_path) in worktrees {
        roots.push(Root {
            worktree_id,
            abs_path: canonical(fs, &abs_path)
                .await
                .unwrap_or_else(|_| abs_path.to_path_buf()),
        });
    }
    roots
}

fn nearest_root<'a>(roots: &'a [Root], abs_path: &Path) -> Option<&'a Root> {
    roots
        .iter()
        .filter(|root| abs_path.starts_with(&root.abs_path))
        .max_by_key(|root| root.abs_path.components().count())
}

async fn canonical(fs: &dyn Fs, path: &Path) -> Result<PathBuf> {
    let path = fs.canonicalize(path).await?;
    Ok(SanitizedPath::new(&path).as_path().to_path_buf())
}

/// The folder of the working copy that a file belongs to.
pub(crate) async fn root_of_working_copy(fs: &dyn Fs, abs_path: &Path) -> Option<PathBuf> {
    Some(working_copy_of(fs, abs_path).await?.root)
}

async fn working_copy_of(fs: &dyn Fs, abs_path: &Path) -> Option<WorkingCopy> {
    for folder in abs_path.ancestors() {
        let dot_git = folder.join(".git");
        let Ok(Some(metadata)) = fs.metadata(&dot_git).await else {
            continue;
        };
        let git = if metadata.is_dir {
            GitFolder::Repository(dot_git)
        } else {
            match git_folder_of_file(fs, folder, &dot_git).await {
                Some(git) => git,
                // A submodule is a part of the working copy around it.
                None => continue,
            }
        };
        return Some(WorkingCopy {
            root: folder.to_path_buf(),
            git,
        });
    }
    None
}

/// `None` for a submodule.
async fn git_folder_of_file(fs: &dyn Fs, folder: &Path, dot_git: &Path) -> Option<GitFolder> {
    let Ok(content) = fs.load(dot_git).await else {
        return Some(GitFolder::Missing);
    };
    let Some(git_folder) = content.trim().strip_prefix("gitdir:") else {
        return Some(GitFolder::Missing);
    };
    let Some(git_folder) = path_in_git_file(folder, git_folder) else {
        return Some(GitFolder::Missing);
    };
    if is_submodule_git_dir(&git_folder) {
        return None;
    }
    let Ok(git_folder) = canonical(fs, &git_folder).await else {
        return Some(GitFolder::Missing);
    };
    if is_submodule_git_dir(&git_folder) {
        return None;
    }
    let is_worktree = git_folder
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "worktrees");
    Some(if is_worktree {
        GitFolder::LinkedWorktree(git_folder)
    } else {
        GitFolder::Repository(git_folder)
    })
}

/// Whether the working copy is a worktree that lies below an opened folder and inside another
/// working copy. The project of the folder has other files with the same names, and must not
/// answer for it.
async fn is_worktree_inside(fs: &dyn Fs, working_copy: &WorkingCopy, opened: &Path) -> bool {
    if working_copy.root == opened
        || !working_copy.root.starts_with(opened)
        || matches!(working_copy.git, GitFolder::Repository(_))
    {
        return false;
    }
    match working_copy.root.parent() {
        Some(parent) => working_copy_of(fs, parent).await.is_some(),
        None => false,
    }
}

/// The folder of the repository. `None` when the working copy only claims to belong to one: a
/// repository and its worktree name each other.
async fn repository_of(fs: &dyn Fs, working_copy: &WorkingCopy) -> Option<PathBuf> {
    let git_folder = match &working_copy.git {
        GitFolder::Repository(git_folder) => return canonical(fs, git_folder).await.ok(),
        GitFolder::LinkedWorktree(git_folder) => git_folder,
        GitFolder::Missing => return None,
    };
    let repository = fs.load(&git_folder.join("commondir")).await.ok()?;
    let repository = canonical(fs, &path_in_git_file(git_folder, &repository)?)
        .await
        .ok()?;
    let working_copy_file = fs.load(&git_folder.join("gitdir")).await.ok()?;
    let working_copy_file = canonical(fs, &path_in_git_file(git_folder, &working_copy_file)?)
        .await
        .ok()?;
    let is_real = working_copy_file == working_copy.root.join(".git")
        && git_folder.parent() == Some(repository.join("worktrees").as_path());
    is_real.then_some(repository)
}

/// Whether the repository is one of the project, which can also be a folder that holds several.
async fn belongs_to(fs: &dyn Fs, repository: &Path, roots: &[Root]) -> bool {
    for root in roots {
        if repository.starts_with(&root.abs_path) {
            return true;
        }
        if let Some(working_copy) = working_copy_of(fs, &root.abs_path).await
            && repository_of(fs, &working_copy).await.as_deref() == Some(repository)
        {
            return true;
        }
    }
    false
}
