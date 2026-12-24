//! The actions of the submenu "Git" of a file, and of the files of a commit in the log.

use crate::{
    changes::{ChangedFile, key_of},
    commit_diff::{DiffSource, open_diff, show_error_of, text_of_version},
    commit_panel::CommitPanel,
};
use anyhow::{Context as _, Result, anyhow, ensure};
use editor::Editor;
use git::{
    feather_log::LogFilter,
    repository::{FeatherGit, FileRevision, LogSource, RepoPath},
};
use git_ui::{
    commit_view::{CommitView, CommitViewOptions},
    git_graph::{open_or_reuse_graph, open_or_reuse_graph_in_editor},
    picker_prompt,
};
use gpui::{App, AsyncWindowContext, Context, Entity, PromptLevel, SharedString, Task, Window};
use language::{Buffer, Capability, Point};
use project::{
    ProjectEntryId, ProjectPath,
    git_store::{Repository, RepositoryId},
};
use std::{ops::Range, path::PathBuf, sync::Arc};
use ui::prelude::*;
use util::ResultExt as _;
use workspace::Workspace;
use zed_actions::feather_vcs::{
    AddFile, AnnotateFile, CommitFile, CommittedFileCommand, CompareWithBranch,
    CompareWithLastCommit, CompareWithRevision, OnCommittedFile, RollbackFile, ShowFileHistory,
    ShowHistoryForSelection,
};

/// A file or a folder in a repository on this computer.
#[derive(Clone)]
struct Target {
    repository: Entity<Repository>,
    repository_id: RepositoryId,
    repo_path: RepoPath,
    project_path: ProjectPath,
    /// The path by which the changes know it.
    key: String,
}

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, action: &CommitFile, window, cx| {
        if let Some((target, panel)) = target_and_panel(workspace, action.entry_id, window, cx) {
            workspace.show_tool_window::<CommitPanel>(window, cx, move |workspace, window, cx| {
                workspace.focus_panel::<CommitPanel>(window, cx);
                let panel = workspace.panel::<CommitPanel>(cx).unwrap_or(panel);
                panel.update(cx, |panel, cx| {
                    let paths = changed_paths(panel, &target, cx);
                    panel.commit_files(&paths, window, cx);
                });
            });
        }
    });
    workspace.register_action(|workspace, action: &AddFile, window, cx| {
        if let Some((target, panel)) = target_and_panel(workspace, action.entry_id, window, cx) {
            panel.update(cx, |panel, cx| {
                let paths = changed_paths(panel, &target, cx);
                let files: Vec<ChangedFile> = {
                    let changes = panel.changes.read(cx);
                    paths
                        .iter()
                        .filter_map(|path| changes.file(path))
                        .cloned()
                        .collect()
                };
                panel.add_files(files, cx);
            });
        }
    });
    workspace.register_action(|workspace, action: &RollbackFile, window, cx| {
        if let Some((target, panel)) = target_and_panel(workspace, action.entry_id, window, cx) {
            workspace.show_tool_window::<CommitPanel>(window, cx, move |workspace, window, cx| {
                let panel = workspace.panel::<CommitPanel>(cx).unwrap_or(panel);
                panel.update(cx, |panel, cx| {
                    let paths = changed_paths(panel, &target, cx);
                    panel.ask_to_roll_back(paths, window, cx);
                });
            });
        }
    });
    workspace.register_action(|workspace, action: &CompareWithLastCommit, window, cx| {
        let Some((target, panel)) = target_and_panel(workspace, action.entry_id, window, cx) else {
            return;
        };
        let is_changed = panel.read(cx).changes.read(cx).file(&target.key).is_some();
        if is_changed {
            // The panel looks at the tabs of the workspace, which is being updated right now.
            workspace.show_in_main_window(window, cx, move |_, window, cx| {
                window.defer(cx, move |window, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.show_file(&target.key, true, window, cx)
                    });
                });
            });
        } else {
            let error = anyhow!(
                "{} has no changes since the last commit.",
                target.repo_path.as_unix_str()
            );
            show_error_of(Task::ready(Err(error)), workspace.weak_handle(), window, cx);
        }
    });
    workspace.register_action(|workspace, action: &AnnotateFile, window, cx| {
        if let Some(target) = target_of(workspace, action.entry_id, window, cx) {
            let opened = workspace.open_path(target.project_path, None, true, window, cx);
            let annotated = window.spawn(cx, async move |cx| {
                let editor = opened
                    .await?
                    .downcast::<Editor>()
                    .context("This file has no lines to annotate.")?;
                editor.update_in(cx, |editor, window, cx| {
                    if !editor.show_git_blame_gutter() {
                        editor.toggle_git_blame(&git::Blame, window, cx);
                    }
                })
            });
            show_error_of(annotated, workspace.weak_handle(), window, cx);
        }
    });
    workspace.register_action(|workspace, action: &ShowFileHistory, window, cx| {
        if let Some(target) = target_of(workspace, action.entry_id, window, cx) {
            let git_store = workspace.project().read(cx).git_store().clone();
            open_or_reuse_graph(
                workspace,
                target.repository_id,
                git_store,
                LogSource::Path(target.repo_path),
                None,
                window,
                cx,
            );
        }
    });
    workspace.register_action(|workspace, action: &CompareWithRevision, window, cx| {
        if let Some(target) = target_of(workspace, action.entry_id, window, cx) {
            let compared = compare_with_revision(workspace, target, window, cx);
            show_error_of(compared, workspace.weak_handle(), window, cx);
        }
    });
    workspace.register_action(|workspace, action: &CompareWithBranch, window, cx| {
        if let Some(target) = target_of(workspace, action.entry_id, window, cx) {
            let compared = compare_with_branch(workspace, target, window, cx);
            show_error_of(compared, workspace.weak_handle(), window, cx);
        }
    });
    workspace.register_action(|workspace, _: &ShowHistoryForSelection, window, cx| {
        let lines = workspace
            .active_item_as::<Editor>(cx)
            .and_then(|editor| selected_lines(&editor, cx));
        if let Some(lines) = lines
            && let Some(target) = target_of(workspace, None, window, cx)
        {
            let shown = show_history_of_lines(workspace, target, lines, window, cx);
            show_error_of(shown, workspace.weak_handle(), window, cx);
        }
    });
    workspace.register_action(|workspace, action: &OnCommittedFile, window, cx| {
        let done = on_committed_file(workspace, action, window, cx);
        show_error_of(done, workspace.weak_handle(), window, cx);
    });
}

fn target_and_panel(
    workspace: &mut Workspace,
    entry_id: Option<u64>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<(Target, Entity<CommitPanel>)> {
    let target = target_of(workspace, entry_id, window, cx)?;
    Some((target, workspace.panel_of_project::<CommitPanel>(cx)?))
}

/// Shows why there is no target.
fn target_of(
    workspace: &mut Workspace,
    entry_id: Option<u64>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Target> {
    let target = find_target(workspace, entry_id, cx);
    if target.is_none() {
        let error = anyhow!("This file is in no Git repository on this computer.");
        show_error_of(Task::ready(Err(error)), workspace.weak_handle(), window, cx);
    }
    target
}

fn find_target(workspace: &Workspace, entry_id: Option<u64>, cx: &App) -> Option<Target> {
    let project = workspace.project().read(cx);
    if !project.is_local() {
        return None;
    }
    let project_path = match entry_id {
        Some(entry_id) => project.path_for_entry(ProjectEntryId::from_proto(entry_id), cx)?,
        None => workspace.active_item(cx)?.project_path(cx)?,
    };
    let (repository, repo_path) = project
        .git_store()
        .read(cx)
        .repository_and_path_for_project_path(&project_path, cx)?;
    let snapshot = repository.read(cx);
    Some(Target {
        repository_id: snapshot.id,
        key: key_of(&snapshot.repo_path_to_abs_path(&repo_path)),
        repo_path,
        project_path,
        repository,
    })
}

/// The changed files of a target, which are several for a folder.
fn changed_paths(panel: &CommitPanel, target: &Target, cx: &App) -> Vec<String> {
    let folder = format!("{}/", target.key.trim_end_matches('/'));
    panel
        .files_in_order(cx)
        .into_iter()
        .filter(|path| *path == target.key || path.starts_with(&folder))
        .collect()
}

/// The rows of the selection in the file of the active tab.
fn selected_lines(editor: &Entity<Editor>, cx: &mut App) -> Option<Range<usize>> {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        let range = editor.selections.newest::<Point>(&snapshot).range();
        let is_open = range.end.column == 0 && range.end.row > range.start.row;
        let end = range.end.row + u32::from(!is_open);
        editor
            .buffer()
            .read(cx)
            .as_singleton()
            .is_some()
            .then_some(range.start.row as usize..end as usize)
    })
}

/// Asks Git in turn with the other jobs of the repository.
async fn ask<R: Send + 'static, Fut: Future<Output = Result<R>> + 'static>(
    repository: &Entity<Repository>,
    question: impl FnOnce(FeatherGit, Arc<collections::HashMap<String, String>>) -> Fut + 'static,
    cx: &mut AsyncWindowContext,
) -> Result<R> {
    repository
        .update(cx, |repository, _| {
            repository.feather_job("read versions of a file", None, question)
        })
        .await?
}

async fn content_at(
    repository: &Entity<Repository>,
    revision: String,
    path: RepoPath,
    cx: &mut AsyncWindowContext,
) -> Result<Option<Vec<u8>>> {
    ask(
        repository,
        move |git, environment| async move { git.file_at(&revision, &path, &environment).await },
        cx,
    )
    .await
}

fn revision_labels(revisions: &[FileRevision]) -> Vec<SharedString> {
    revisions
        .iter()
        .map(|revision| {
            format!(
                "{}  {}  {}  {}",
                short(&revision.sha),
                revision.date,
                revision.author,
                revision.subject
            )
            .into()
        })
        .collect()
}

fn short(sha: &str) -> &str {
    sha.get(..8).unwrap_or(sha)
}

fn compare_with_revision(
    workspace: &Workspace,
    target: Target,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let workspace = workspace.weak_handle();
    window.spawn(cx, async move |cx| {
        let path = target.repo_path.clone();
        let revisions = ask(
            &target.repository,
            move |git, environment| async move {
                git.revisions_of(&path, None, &environment).await
            },
            cx,
        )
        .await?;
        ensure!(!revisions.is_empty(), "No commit has this file.");
        let chosen = cx.update(|window, cx| {
            picker_prompt::prompt(
                "Compare with Revision",
                revision_labels(&revisions),
                workspace.clone(),
                window,
                cx,
            )
        })?;
        let Some(revision) = chosen.await.and_then(|index| revisions.get(index)) else {
            return Ok(());
        };
        compare_with(
            target,
            revision.sha.clone(),
            short(&revision.sha),
            workspace,
            cx,
        )
        .await
    })
}

fn compare_with_branch(
    workspace: &Workspace,
    target: Target,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let workspace = workspace.weak_handle();
    window.spawn(cx, async move |cx| {
        let names = ask(
            &target.repository,
            |git, environment| async move { git.branches_and_tags(&environment).await },
            cx,
        )
        .await?;
        ensure!(
            !names.is_empty(),
            "The repository has no branch and no tag."
        );
        let chosen = cx.update(|window, cx| {
            picker_prompt::prompt(
                "Compare with Branch or Tag",
                names.iter().map(|name| name.clone().into()).collect(),
                workspace.clone(),
                window,
                cx,
            )
        })?;
        let Some(name) = chosen.await.and_then(|index| names.get(index)) else {
            return Ok(());
        };
        compare_with(target, name.clone(), name, workspace, cx).await
    })
}

async fn compare_with(
    target: Target,
    revision: String,
    label: &str,
    workspace: gpui::WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<()> {
    let path = target.repo_path.clone();
    let content = content_at(&target.repository, revision, path.clone(), cx).await?;
    let source = DiffSource::Version {
        label: label.to_string().into(),
        text: text_of_version(content, path.as_std_path())?,
    };
    cx.update(|window, cx| open_diff(target.project_path, source, true, workspace, window, cx))?
        .await
}

fn show_history_of_lines(
    workspace: &Workspace,
    target: Target,
    lines: Range<usize>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let workspace = workspace.weak_handle();
    window.spawn(cx, async move |cx| {
        let path = target.repo_path.clone();
        let revisions = ask(
            &target.repository,
            move |git, environment| async move {
                // Git counts the lines of the last commit, and the file can have edits.
                let lines = match git.hunks(&path, &environment).await? {
                    Some(hunks) => {
                        hunks.old_line(lines.start)..hunks.old_line(lines.end.saturating_sub(1)) + 1
                    }
                    None => lines,
                };
                git.revisions_of(&path, Some(lines), &environment).await
            },
            cx,
        )
        .await?;
        ensure!(!revisions.is_empty(), "No commit has changed these lines.");
        let chosen = cx.update(|window, cx| {
            picker_prompt::prompt(
                "History for Selection",
                revision_labels(&revisions),
                workspace.clone(),
                window,
                cx,
            )
        })?;
        let Some(revision) = chosen.await.and_then(|index| revisions.get(index)) else {
            return Ok(());
        };
        cx.update(|window, cx| {
            CommitView::open(
                revision.sha.clone(),
                target.repository.downgrade(),
                workspace,
                CommitViewOptions {
                    file_filter: Some(target.repo_path),
                    ..CommitViewOptions::default()
                },
                window,
                cx,
            )
        })
    })
}

/// The repository of a file of a commit, and where the file is on disk.
fn find_committed(
    workspace: &Workspace,
    action: &OnCommittedFile,
    cx: &App,
) -> Result<(Entity<Repository>, RepoPath, Option<ProjectPath>, PathBuf)> {
    let project = workspace.project().read(cx);
    ensure!(
        project.is_local(),
        "This works only in a repository on this computer."
    );
    let repository = project
        .repositories(cx)
        .get(&RepositoryId::from_proto(action.repository_id))
        .context("The repository is not open any more.")?
        .clone();
    let repo_path = RepoPath::new(&action.path)?;
    let snapshot = repository.read(cx);
    let project_path = snapshot.repo_path_to_project_path(&repo_path, cx);
    let abs_path = snapshot.repo_path_to_abs_path(&repo_path);
    Ok((repository, repo_path, project_path, abs_path))
}

fn on_committed_file(
    workspace: &mut Workspace,
    action: &OnCommittedFile,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let command = action.command;
    let commit = action.commit.clone();
    let (repository, repo_path, project_path, abs_path) =
        match find_committed(workspace, action, cx) {
            Ok(found) => found,
            Err(error) => return Task::ready(Err(error)),
        };
    let outside = || anyhow!("{} is outside the open project.", repo_path.as_unix_str());

    match command {
        CommittedFileCommand::HistoryUpToHere => {
            let git_store = workspace.project().read(cx).git_store().clone();
            let filter = LogFilter {
                references: vec![commit],
                path: Some(repo_path.as_unix_str().to_string()),
                ..LogFilter::default()
            };
            let repository_id = repository.read(cx).id;
            open_or_reuse_graph_in_editor(
                workspace,
                repository_id,
                git_store,
                LogSource::Filtered(Arc::new(filter)),
                None,
                window,
                cx,
            );
            Task::ready(Ok(()))
        }
        CommittedFileCommand::EditSource => {
            let Some(project_path) = project_path else {
                return Task::ready(Err(outside()));
            };
            let opened = workspace.open_path(project_path, None, true, window, cx);
            cx.spawn(async move |_, _| opened.await.map(|_| ()))
        }
        CommittedFileCommand::CompareWithLocal | CommittedFileCommand::CompareBeforeWithLocal => {
            let Some(project_path) = project_path else {
                return Task::ready(Err(outside()));
            };
            let is_before = command == CommittedFileCommand::CompareBeforeWithLocal;
            let (revision, label) = if is_before {
                (format!("{commit}^"), format!("before {}", short(&commit)))
            } else {
                (commit.clone(), short(&commit).to_string())
            };
            let target = Target {
                repository_id: repository.read(cx).id,
                key: key_of(&abs_path),
                repository,
                repo_path,
                project_path,
            };
            let workspace = workspace.weak_handle();
            window.spawn(cx, async move |cx| {
                compare_with(target, revision, &label, workspace, cx).await
            })
        }
        CommittedFileCommand::OpenRepositoryVersion => {
            open_version(workspace, repository, repo_path, commit, window, cx)
        }
        CommittedFileCommand::Get => get_version(
            workspace, repository, repo_path, abs_path, commit, window, cx,
        ),
        CommittedFileCommand::RevertChanges
        | CommittedFileCommand::CherryPickChanges
        | CommittedFileCommand::CreatePatch
        | CommittedFileCommand::CopyAsPatch => use_changes(
            workspace, command, repository, repo_path, abs_path, commit, window, cx,
        ),
    }
}

/// Shows a file of a commit in a tab that cannot be edited.
fn open_version(
    workspace: &Workspace,
    repository: Entity<Repository>,
    path: RepoPath,
    commit: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let languages = workspace.project().read(cx).languages().clone();
    let workspace = workspace.weak_handle();
    window.spawn(cx, async move |cx| {
        let content = content_at(&repository, commit.clone(), path.clone(), cx).await?;
        let text = text_of_version(content, path.as_std_path())?
            .with_context(|| format!("{} does not have this file.", short(&commit)))?;
        // A language that is not known only leaves the text without colors.
        let language = languages
            .load_language_for_file_path(path.as_std_path())
            .await
            .log_err();
        workspace.update_in(cx, |workspace, window, cx| {
            let title = format!(
                "{} ({})",
                path.file_name().unwrap_or_default(),
                short(&commit)
            );
            let buffer = cx.new(|cx| {
                let mut buffer = Buffer::local(text.to_string(), cx);
                buffer.set_language(language, cx);
                buffer.set_capability(Capability::ReadOnly, cx);
                buffer
            });
            let editor = cx.new(|cx| {
                let mut editor = Editor::for_buffer(buffer, None, window, cx);
                editor
                    .buffer()
                    .update(cx, |buffer, cx| buffer.set_title(title, cx));
                editor.set_read_only(true);
                editor
            });
            workspace.add_item_to_center(Box::new(editor), window, cx);
        })
    })
}

/// Replaces the file on disk with the one of a commit, after a question.
fn get_version(
    workspace: &Workspace,
    repository: Entity<Repository>,
    path: RepoPath,
    abs_path: PathBuf,
    commit: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let Some(panel) = workspace.panel_of_project::<CommitPanel>(cx) else {
        return Task::ready(Ok(()));
    };
    let changes = panel.read(cx).changes.clone();
    window.spawn(cx, async move |cx| {
        let content = content_at(&repository, commit.clone(), path.clone(), cx)
            .await?
            .with_context(|| format!("{} does not have this file.", short(&commit)))?;
        let answer = cx.update(|window, cx| {
            window.prompt(
                PromptLevel::Warning,
                "Replace this file?",
                Some(&format!(
                    "{} becomes what it was in {}. Local History keeps what is in it now.",
                    path.as_unix_str(),
                    short(&commit)
                )),
                &["Replace", "Cancel"],
                cx,
            )
        })?;
        if answer.await != Ok(0) {
            return Ok(());
        }
        changes
            .update(cx, |changes, cx| {
                changes.write_file(abs_path, Some(content), cx)
            })
            .await
    })
}

/// Does something with what a commit changed in one file.
#[allow(clippy::too_many_arguments)]
fn use_changes(
    workspace: &Workspace,
    command: CommittedFileCommand,
    repository: Entity<Repository>,
    path: RepoPath,
    abs_path: PathBuf,
    commit: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<()>> {
    let Some(panel) = workspace.panel_of_project::<CommitPanel>(cx) else {
        return Task::ready(Ok(()));
    };
    let changes = panel.read(cx).changes.clone();
    window.spawn(cx, async move |cx| {
        let before = content_at(&repository, format!("{commit}^"), path.clone(), cx).await?;
        let after = content_at(&repository, commit.clone(), path.clone(), cx).await?;
        let is_reverted = command == CommittedFileCommand::RevertChanges;
        let (before, after) = if is_reverted {
            (after, before)
        } else {
            (before, after)
        };
        let patch = changes
            .update(cx, |changes, cx| {
                changes.patch_between(abs_path, before, after, cx)
            })
            .await?;
        match command {
            CommittedFileCommand::CreatePatch => {
                panel.update(cx, |panel, cx| {
                    panel.save_patch(Task::ready(Ok(vec![patch])), cx)
                });
                Ok(())
            }
            CommittedFileCommand::CopyAsPatch => {
                panel.update(cx, |panel, cx| {
                    panel.copy_patch(Task::ready(Ok(vec![patch])), cx)
                });
                Ok(())
            }
            _ => {
                let answer = cx.update(|window, cx| {
                    window.prompt(
                        PromptLevel::Info,
                        if is_reverted {
                            "Revert the changes of this file?"
                        } else {
                            "Cherry-pick the changes of this file?"
                        },
                        Some(&format!(
                            "{} changes on disk, and nothing is committed. When one part has no \
                             place, nothing is changed.",
                            path.as_unix_str()
                        )),
                        &[if is_reverted { "Revert" } else { "Cherry-Pick" }, "Cancel"],
                        cx,
                    )
                })?;
                if answer.await != Ok(0) {
                    return Ok(());
                }
                changes
                    .update(cx, |changes, cx| changes.apply(vec![patch], None, cx))
                    .await
            }
        }
    })
}
