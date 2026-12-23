//! What a session changed: where it began, how many lines are different since then, and the review
//! that shows the same lines.

use std::{
    fs,
    path::{Path, PathBuf},
};

use agent_ui::{AgentPanel, AgentSessionTab, LineCounts, SessionConversation, SessionStore};
use anyhow::{Context as _, Result};
use db::kvp::KeyValueStore;
use git_ui::{
    feather_review::{ShownReview, UNCOMMITTED, open_session_review, shown_review},
    project_diff::ProjectDiff,
};
use git_ui_core::feather_session_records::session_at;
use gpui::{App, AppContext as _, Context, Entity, Task, TaskExt as _, Window};
use project::{Project, git_store::Repository};
use util::ResultExt as _;
use workspace::{MultiWorkspace, Workspace};

use crate::{
    session::{conversation_of, folder_name, open_session, show_message, with_git},
    session_git::SessionGit,
};

/// A larger file that Git does not know is not counted.
const LARGEST_NEW_FILE: u64 = 1024 * 1024;
/// How much of a file Git looks at to find out whether it is text.
const TEXT_CHECK_LENGTH: usize = 8000;
/// Which session a review was opened for, so that the comments find their agent after a restart.
const REVIEWS_NAMESPACE: &str = "feather_session_reviews";

/// A repository of the project of a session.
#[derive(Clone)]
pub struct ChangedRepository {
    pub repository: Entity<Repository>,
    pub folder: PathBuf,
    /// The commit the session began at. `None` while the repository has no commit.
    pub base: Option<String>,
    /// The parts of the repository that belong to the project. Empty when it is all of it.
    parts: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewKind {
    SinceStart,
    Uncommitted,
}

/// The repositories of a session's project, first the one the user works in. The commit that is
/// checked out counts as the beginning where nothing else is known, and is remembered as such.
pub fn changed_repositories(
    session: Option<SessionConversation>,
    project: &Entity<Project>,
    cx: &mut App,
) -> Vec<ChangedRepository> {
    let project = project.read(cx);
    let active = project
        .active_repository(cx)
        .map(|repository| repository.entity_id());
    let roots = project
        .visible_worktrees(cx)
        .map(|worktree| worktree.read(cx).abs_path())
        .collect::<Vec<_>>();
    let mut repositories = project
        .repositories(cx)
        .values()
        .map(|repository| {
            let folder = repository.read(cx).work_directory_abs_path.to_path_buf();
            let worktree_base = session_at(&folder, cx)
                .and_then(|record| Some(record.repository_at(&folder)?.base_sha.clone()));
            ChangedRepository {
                repository: repository.clone(),
                parts: parts_in_project(&folder, roots.iter().map(AsRef::as_ref)),
                folder,
                base: worktree_base,
            }
        })
        .collect::<Vec<_>>();
    repositories.sort_by(|left, right| {
        let is_other = |changed: &ChangedRepository| Some(changed.repository.entity_id()) != active;
        (is_other(left), &left.folder).cmp(&(is_other(right), &right.folder))
    });

    let heads = repositories
        .iter()
        .filter(|changed| changed.base.is_none())
        .filter_map(|changed| {
            let head = head_commit(changed.repository.read(cx))?;
            Some((changed.folder.clone(), head))
        })
        .collect::<Vec<_>>();
    if heads.is_empty() {
        return repositories;
    }
    let mut starts = heads.clone();
    if let Some(session) = session
        && let Some(store) = SessionStore::try_global(cx)
    {
        store.update(cx, |store, cx| {
            store.update_extras(
                session,
                |extras| {
                    for (folder, head) in heads {
                        if !extras
                            .start_commits
                            .iter()
                            .any(|(known, _)| *known == folder)
                        {
                            extras.start_commits.push((folder, head));
                        }
                    }
                    starts = extras.start_commits.clone();
                },
                cx,
            );
        });
    }
    for changed in &mut repositories {
        if changed.base.is_none() {
            changed.base = starts
                .iter()
                .find(|(folder, _)| *folder == changed.folder)
                .map(|(_, commit)| commit.clone());
        }
    }
    repositories
}

/// Remembers what is checked out as the beginning of a session.
pub fn remember_start(session: SessionConversation, project: &Entity<Project>, cx: &mut App) {
    let Some(store) = SessionStore::try_global(cx) else {
        return;
    };
    let commits = project
        .read(cx)
        .repositories(cx)
        .values()
        .filter_map(|repository| {
            let repository = repository.read(cx);
            let head = head_commit(repository)?;
            Some((repository.work_directory_abs_path.to_path_buf(), head))
        })
        .collect::<Vec<_>>();
    store.update(cx, |store, cx| {
        store.update_extras(
            session,
            |extras| {
                extras.start_commits = commits;
                extras.lines = None;
            },
            cx,
        );
    });
}

fn head_commit(repository: &Repository) -> Option<String> {
    Some(repository.head_commit.as_ref()?.sha.to_string())
}

/// The review shows only files of the project, which can be a folder in a repository.
fn parts_in_project<'a>(folder: &Path, roots: impl Iterator<Item = &'a Path>) -> Vec<String> {
    let mut parts = Vec::new();
    for root in roots {
        if folder.starts_with(root) {
            return Vec::new();
        }
        if let Ok(part) = root.strip_prefix(folder) {
            parts.push(part.to_string_lossy().replace('\\', "/"));
        }
    }
    parts
}

/// Counts the lines that are different since the session began, in all repositories together.
pub fn count_changes(repositories: &[ChangedRepository], cx: &mut App) -> Task<Result<LineCounts>> {
    let tasks = repositories
        .iter()
        .map(|changed| {
            let base = changed.base.clone();
            let parts = changed.parts.clone();
            with_git(
                &changed.repository,
                "count_session_changes",
                move |git| async move { count_lines(&git, base.as_deref(), &parts).await },
                cx,
            )
        })
        .collect::<Vec<_>>();
    cx.spawn(async move |_| {
        let mut total = LineCounts::default();
        for task in tasks {
            let counts = task.await?;
            total.added = total.added.saturating_add(counts.added);
            total.removed = total.removed.saturating_add(counts.removed);
        }
        Ok(total)
    })
}

/// Compares the files with the commit where the checked out branch left `base`, as the review does.
pub async fn count_lines(
    git: &SessionGit,
    base: Option<&str>,
    parts: &[String],
) -> Result<LineCounts> {
    let mut comparison = vec![
        "--no-optional-locks".to_string(),
        "-c".to_string(),
        // Git would write the index, and that change would ask for the next count.
        "diff.autoRefreshIndex=false".to_string(),
        "diff".to_string(),
        "--numstat".to_string(),
        "-z".to_string(),
        "--no-renames".to_string(),
        "--no-ext-diff".to_string(),
        "--no-textconv".to_string(),
        "--ignore-submodules".to_string(),
        // An editor shows no difference between the line endings.
        "--ignore-cr-at-eol".to_string(),
    ];
    match base {
        Some(base) => comparison.extend(["--merge-base".to_string(), base.to_string()]),
        // Without a commit everything is new. This is the id of an empty folder.
        None => comparison.push(git.run(&["hash-object", "-t", "tree", "--stdin"]).await?),
    }
    comparison.push("--".to_string());
    let parts = parts
        .iter()
        .map(|part| format!(":(top,literal){part}"))
        .collect::<Vec<_>>();
    comparison.extend(parts.iter().cloned());

    let mut counts = LineCounts::default();
    for line in git.list(&comparison).await? {
        let mut fields = line.splitn(3, '\t');
        // A binary file has a hyphen in place of each number.
        let mut number = || fields.next().and_then(|field| field.parse::<u32>().ok());
        counts.added = counts.added.saturating_add(number().unwrap_or_default());
        counts.removed = counts.removed.saturating_add(number().unwrap_or_default());
    }

    let mut new_files = [
        "--no-optional-locks",
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
        "--",
    ]
    .map(str::to_string)
    .to_vec();
    new_files.extend(parts);
    for file in git.list(&new_files).await? {
        let lines = lines_of_new_file(&git.folder().join(file));
        counts.added = counts.added.saturating_add(lines);
    }
    Ok(counts)
}

/// Counts like Git, for which a last line without a line break is a line as well.
fn lines_of_new_file(path: &Path) -> u32 {
    // A file can be gone by now, and an agent can hold one open.
    let is_small_file = fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= LARGEST_NEW_FILE);
    if !is_small_file {
        return 0;
    }
    let Ok(content) = fs::read(path) else {
        return 0;
    };
    if content
        .iter()
        .take(TEXT_CHECK_LENGTH)
        .any(|byte| *byte == 0)
    {
        return 0;
    }
    let breaks = content.iter().filter(|byte| **byte == b'\n').count();
    let has_open_line = content.last().is_some_and(|byte| *byte != b'\n');
    u32::try_from(breaks + usize::from(has_open_line)).unwrap_or(u32::MAX)
}

/// The workspace on the screen, which shows the reviews and dialogs of all projects.
pub fn shown_workspace(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    let multi_workspace = window.root::<MultiWorkspace>().flatten()?;
    Some(multi_workspace.read(cx).workspace().clone())
}

/// Opens the changes of a session here, whatever project it belongs to. Every repository with
/// changes gets a review of its own, so that together they show the lines that are counted.
pub fn open_review(
    owner: &Entity<Workspace>,
    session: Option<SessionConversation>,
    kind: ReviewKind,
    window: &mut Window,
    cx: &mut App,
) {
    let project = owner.read(cx).project().clone();
    let repositories = changed_repositories(session, &project, cx);
    let Some(shown) = shown_workspace(window, cx) else {
        return;
    };
    let mut changed = repositories
        .iter()
        .filter(|changed| changed.has_changes(kind, cx))
        .cloned()
        .collect::<Vec<_>>();
    if changed.is_empty() {
        changed.extend(repositories.into_iter().next());
    }
    if changed.is_empty() {
        show_message(
            "This project does not use Git, so there is nothing to compare with.",
            true,
            window,
            cx,
        );
        return;
    }

    // The last one that opens is in front.
    for changed in changed.into_iter().rev() {
        let has_commit = head_commit(changed.repository.read(cx)).is_some();
        let base = match kind {
            ReviewKind::Uncommitted => has_commit.then(|| UNCOMMITTED.to_string()),
            ReviewKind::SinceStart => changed.base.clone(),
        };
        let Some(base) = base else {
            // All files are new, and the diff of the Git window shows them.
            if *owner == shown {
                shown.update(cx, |workspace, cx| {
                    ProjectDiff::deploy_at(workspace, None, window, cx);
                });
            } else {
                show_message(
                    format!(
                        "The repository {} has no commit yet. Open its project to see its files.",
                        folder_name(&changed.folder)
                    ),
                    true,
                    window,
                    cx,
                );
            }
            continue;
        };
        if let Some(session) = session {
            remember_reviewed(session, &changed.folder, &base, cx);
        }
        shown.update(cx, |workspace, cx| {
            open_session_review(
                workspace,
                project.clone(),
                changed.repository,
                base.into(),
                window,
                cx,
            );
        });
    }
}

impl ChangedRepository {
    fn has_changes(&self, kind: ReviewKind, cx: &App) -> bool {
        let repository = self.repository.read(cx);
        repository.cached_status().next().is_some()
            || kind == ReviewKind::SinceStart && head_commit(repository) != self.base
    }
}

fn review_key(folder: &Path, base: &str) -> String {
    format!("{}\n{base}", folder.display())
}

fn remember_reviewed(session: SessionConversation, folder: &Path, base: &str, cx: &App) {
    let store = KeyValueStore::global(cx);
    let key = review_key(folder, base);
    let value = serde_json::to_string(&session).context("naming the session of a review");
    cx.background_spawn(async move { store.scoped(REVIEWS_NAMESPACE).write(key, value?).await })
        .detach_and_log_err(cx);
}

fn reviewed_session(review: &ShownReview, cx: &App) -> Option<SessionConversation> {
    let value = KeyValueStore::global(cx)
        .scoped(REVIEWS_NAMESPACE)
        .read(&review_key(&review.folder, &review.base))
        .log_err()??;
    serde_json::from_str(&value).log_err()
}

/// What an action of a session is about.
pub struct Target {
    /// The workspace of the session's project, which can be behind the one on the screen.
    pub owner: Entity<Workspace>,
    /// `None` when the tab in front names no session.
    pub session: Option<SessionConversation>,
}

impl Target {
    /// The session of the tab in front, of the review in front, or else of the project. `None`
    /// while the project of the session is not loaded.
    pub fn in_front(workspace: &Workspace, cx: &Context<Workspace>) -> Option<Self> {
        if let Some(tab) = workspace.active_item_as::<AgentSessionTab>(cx) {
            let tab = tab.read(cx);
            return Some(Self {
                owner: tab.owner()?,
                session: Some(tab.session()),
            });
        }
        if let Some(review) = shown_review(workspace, cx) {
            return Some(Self {
                owner: workspace_of(&review.project, workspace, cx)?,
                session: reviewed_session(&review, cx),
            });
        }
        Some(Self {
            owner: cx.entity(),
            session: None,
        })
    }

    /// The session itself, or the one whose worktree the project is.
    pub fn conversation(&self, cx: &App) -> Option<SessionConversation> {
        self.session.or_else(|| {
            open_session(self.owner.read(cx), cx)
                .and_then(|session| conversation_of(&session.record))
        })
    }

    /// Like `conversation`, and else the one that the agent panel of the project holds.
    pub fn conversation_or_current(&self, cx: &App) -> Option<SessionConversation> {
        self.conversation(cx).or_else(|| {
            let panel = self.owner.read(cx).panel::<AgentPanel>(cx)?;
            let panel = panel.read(cx);
            panel
                .active_terminal_id()
                .map(SessionConversation::Terminal)
                .or_else(|| panel.active_thread_id(cx).map(SessionConversation::Thread))
        })
    }
}

fn workspace_of(
    project: &Entity<Project>,
    workspace: &Workspace,
    cx: &Context<Workspace>,
) -> Option<Entity<Workspace>> {
    let this = cx.entity();
    if workspace.project() == project {
        return Some(this);
    }
    let multi_workspace = workspace.multi_workspace()?.upgrade()?;
    // This one is being updated, so it cannot be read.
    multi_workspace
        .read(cx)
        .workspaces()
        .filter(|other| **other != this)
        .find(|other| other.read(cx).project() == project)
        .cloned()
}
