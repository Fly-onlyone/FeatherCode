//! What the menu of the changes does with files.

use super::{CommitPanel, PanelTab, Row, names_of};
use crate::{
    AddToGit, CommitSelected, DeleteFiles, OpenSelectedFile, RefreshChanges, ShowHistory,
    changes::ChangedFile,
    commit_diff::{DiffSource, commit_diff_tab, open_diff, show_error_of},
};
use anyhow::{Context as _, Result};
use collections::HashSet;
use git::repository::{LogSource, RepoPath};
use git_ui::git_graph::open_or_reuse_graph;
use gpui::{
    AnyWindowHandle, App, ClipboardItem, Context, Entity, Focusable as _, PromptLevel, Task, Window,
};
use project::git_store::Repository;
use ui::ContextMenu;
use util::ResultExt as _;
use workspace::{
    feather_side_windows::with_editors,
    feather_user_files::{UserFileChange, user_changed_files},
};
use zed_actions::feather_merge::MergeConflictedFile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IgnoreFile {
    Gitignore,
    /// Only for this copy of the repository.
    Exclude,
}

impl CommitPanel {
    /// The changed files that the selected rows stand for, each of them once.
    pub(super) fn selected_paths(&self, cx: &App) -> Vec<String> {
        let mut known = HashSet::default();
        self.selected_rows()
            .into_iter()
            .flat_map(|row| match row {
                Row::File { path, .. } | Row::Hunk { path, .. } => vec![path.clone()],
                _ => self
                    .files_of_group(row, cx)
                    .into_iter()
                    .map(|file| file.path.clone())
                    .collect(),
            })
            .filter(|path| known.insert(path.clone()))
            .collect()
    }

    pub(super) fn selected_files(&self, cx: &App) -> Vec<ChangedFile> {
        let changes = self.changes.read(cx);
        self.selected_paths(cx)
            .iter()
            .filter_map(|path| changes.file(path))
            .cloned()
            .collect()
    }

    pub(super) fn refresh_changes(
        &mut self,
        _: &RefreshChanges,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.changes
            .update(cx, |changes, cx| changes.refresh_everything(cx));
    }

    /// Selects a changed file, opens the groups around it and shows its differences.
    pub(crate) fn show_file(
        &mut self,
        path: &str,
        is_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.changes.read(cx).file(path).cloned() else {
            return;
        };
        let is_row = |row: &Row| matches!(row, Row::File { path: other, .. } if other == path);
        if self.tab == PanelTab::Commit {
            if !self.rows.iter().any(is_row) {
                self.collapsed.clear();
                self.rebuild_rows(cx);
            }
            if !matches!(self.selected_row(), Some(Row::Hunk { path: other, .. }) if other == path)
                && let Some(index) = self.rows.iter().position(is_row)
            {
                self.select(index, cx);
            }
        }
        self.open_differences(file, is_focused, window, cx);
    }

    pub(super) fn open_differences(
        &mut self,
        file: ChangedFile,
        is_focused: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        // Its differences are those of three versions, which the merge window shows.
        if file.status.is_conflicted() {
            let merge = MergeConflictedFile {
                repository_id: file.repository_id.to_proto(),
                path: file.repo_path.as_unix_str().to_string(),
            };
            // The workspace handles it, and it can be in the middle of an update right now.
            window.defer(cx, move |window, cx| {
                window.dispatch_action(Box::new(merge), cx);
            });
            return;
        }
        let project_path = file
            .repository
            .read(cx)
            .repo_path_to_project_path(&file.repo_path, cx);
        let Some(project_path) = project_path else {
            self.show_error(
                format!(
                    "{} is outside the open project, so its differences cannot be shown.",
                    file.repo_path.as_unix_str()
                ),
                cx,
            );
            return;
        };
        let source = DiffSource::LastCommit {
            path: file.path,
            changes: self.changes.clone(),
            panel: cx.weak_entity(),
        };
        // Only one at a time, because each takes the place of the tab before it.
        self.opening_differences = cx.spawn_in(window, async move |this, cx| {
            let opened = cx.update(|window, cx| {
                with_editors(
                    workspace.clone(),
                    is_focused,
                    window,
                    cx,
                    |workspace, window, cx| {
                        open_diff(project_path, source, is_focused, workspace, window, cx)
                    },
                )
            });
            let result = match opened.flatten() {
                Ok(opened) => opened.await,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                this.update(cx, |this, cx| {
                    this.show_error(format!("The differences cannot be shown: {error:#}"), cx)
                })
                .log_err();
            }
        });
    }

    /// The tab with the differences shows the file that is selected, as long as it is visible.
    pub(super) fn follow_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Row::File { path, .. } | Row::Hunk { path, .. }) = self.selected_row().cloned()
        else {
            return;
        };
        let editors = self.workspace.upgrade().map(|workspace| {
            let main = workspace
                .read(cx)
                .own_tool_window()
                .and_then(|_| workspace.read(cx).main_workspace());
            main.unwrap_or(workspace)
        });
        let is_visible = editors.is_some_and(|workspace| {
            let workspace = workspace.read(cx);
            commit_diff_tab(workspace, cx).is_some_and(|tab| {
                workspace.pane_for(&tab).is_some_and(|pane| {
                    pane.read(cx)
                        .active_item()
                        .is_some_and(|item| item.item_id() == tab.entity_id())
                })
            })
        });
        if is_visible
            && let Some(file) = self.changes.read(cx).file(&path).cloned()
            && !file.status.is_conflicted()
        {
            self.open_differences(file, false, window, cx);
        }
    }

    pub(super) fn open_selected_file(
        &mut self,
        _: &OpenSelectedFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project_path = self.selected_files(cx).first().and_then(|file| {
            file.repository
                .read(cx)
                .repo_path_to_project_path(&file.repo_path, cx)
        });
        if let Some(project_path) = project_path {
            let opened = self.workspace.update(cx, |workspace, cx| {
                workspace.open_path(project_path, None, true, window, cx)
            });
            if let Some(opened) = opened.log_err() {
                let opened = cx.spawn(async move |_, _| opened.await.map(|_| ()));
                show_error_of(opened, self.workspace.clone(), window, cx);
            }
        }
    }

    /// Ticks only the selected files and moves to the message.
    pub(super) fn commit_selected(
        &mut self,
        _: &CommitSelected,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let paths = self.selected_paths(cx);
        self.commit_files(&paths, window, cx);
    }

    pub(crate) fn commit_files(
        &mut self,
        paths: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.set_tab(PanelTab::Commit, cx);
        self.changes.update(cx, |changes, cx| {
            changes.clear_ticks(cx);
            for path in paths {
                changes.set_ticked(path, None, true, cx);
            }
        });
        self.editor.focus_handle(cx).focus(window, cx);
    }

    pub(super) fn add_selected(&mut self, _: &AddToGit, _: &mut Window, cx: &mut Context<Self>) {
        let files = self.selected_files(cx);
        self.add_files(files, cx);
    }

    pub(crate) fn add_files(&mut self, files: Vec<ChangedFile>, cx: &mut Context<Self>) {
        let tasks: Vec<Task<Result<()>>> = by_repository(files, ChangedFile::is_unversioned)
            .into_iter()
            .map(|(repository, paths)| {
                repository.update(cx, |repository, cx| repository.stage_entries(paths, cx))
            })
            .collect();
        if tasks.is_empty() {
            return;
        }
        let task = cx.spawn(async move |_, _| {
            for task in tasks {
                task.await.context("The files cannot be added")?;
            }
            Ok(())
        });
        self.run("Adding…", task, cx);
    }

    /// Tells Git that the conflicts in these files are resolved.
    pub(super) fn mark_resolved(&mut self, files: Vec<ChangedFile>, cx: &mut Context<Self>) {
        let tasks = by_repository(files, |file| file.status.is_conflicted())
            .into_iter()
            .map(|(repository, paths)| {
                repository.update(cx, |repository, cx| repository.stage_entries(paths, cx))
            })
            .collect();
        self.run_all("Marking as resolved…", tasks, cx);
    }

    pub(super) fn ask_to_ignore(
        &mut self,
        ignore_file: IgnoreFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files: Vec<ChangedFile> = self
            .selected_files(cx)
            .into_iter()
            .filter(ChangedFile::is_unversioned)
            .collect();
        if files.is_empty() {
            return;
        }
        let name = match ignore_file {
            IgnoreFile::Gitignore => ".gitignore",
            IgnoreFile::Exclude => ".git/info/exclude",
        };
        let answer = window.prompt(
            PromptLevel::Info,
            &format!("Add these files to {name}?"),
            Some(&format!(
                "Git does not show them any more. The files themselves stay:\n{}",
                names_of(files.iter().map(|file| file.repo_path.as_unix_str()))
            )),
            &["Add", "Cancel"],
            cx,
        );
        self.run_after(
            answer,
            move |this, cx| this.ignore_files(files, ignore_file, cx),
            cx,
        );
    }

    pub(super) fn ignore_files(
        &mut self,
        files: Vec<ChangedFile>,
        ignore_file: IgnoreFile,
        cx: &mut Context<Self>,
    ) {
        let mut jobs = Vec::new();
        for (repository, paths) in by_repository(files, ChangedFile::is_unversioned) {
            repository.update(cx, |repository, _| {
                jobs.extend(paths.iter().map(|path| match ignore_file {
                    IgnoreFile::Gitignore => repository.add_path_to_gitignore(path, false),
                    IgnoreFile::Exclude => repository.add_path_to_git_info_exclude(path, false),
                }));
            });
        }
        let changes = self.changes.clone();
        let task = cx.spawn(async move |_, cx| {
            for job in jobs {
                job.await??;
            }
            changes.update(cx, |changes, cx| changes.refresh_everything(cx));
            Ok(())
        });
        self.run("Ignoring…", task, cx);
    }

    pub(super) fn ask_to_delete(
        &mut self,
        _: &DeleteFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let files: Vec<ChangedFile> = self
            .selected_files(cx)
            .into_iter()
            .filter(|file| !file.status.is_deleted())
            .collect();
        if files.is_empty() {
            return;
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Delete these files?",
            Some(&format!(
                "They go to the recycle bin:\n{}",
                names_of(files.iter().map(|file| file.repo_path.as_unix_str()))
            )),
            &["Delete", "Cancel"],
            cx,
        );
        let window = window.window_handle();
        self.run_after(
            answer,
            move |this, cx| this.delete_files(files, window, cx),
            cx,
        );
    }

    pub(super) fn delete_files(
        &mut self,
        files: Vec<ChangedFile>,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let changes = self.changes.clone();
        let task = cx.spawn(async move |_, cx| {
            let mut deleted_paths = Vec::new();
            for file in files {
                let name = file.repo_path.as_unix_str().to_string();
                let deleted = project.update(cx, |project, cx| {
                    let path = file
                        .repository
                        .read(cx)
                        .repo_path_to_project_path(&file.repo_path, cx)?;
                    let entry_id = project.entry_for_path(&path, cx)?.id;
                    // Local History keeps the content before the file goes to the recycle bin.
                    Some((path, project.trash_entry(entry_id, cx)?))
                });
                let (path, deleted) =
                    deleted.with_context(|| format!("{name} is not in the open project"))?;
                deleted
                    .await
                    .with_context(|| format!("{name} cannot be deleted"))?;
                deleted_paths.push(path);
            }
            cx.update(|cx| {
                user_changed_files(&project, UserFileChange::Deleted, deleted_paths, window, cx)
            });
            changes.update(cx, |changes, cx| changes.refresh_everything(cx));
            Ok(())
        });
        self.run("Deleting…", task, cx);
    }

    pub(super) fn show_history(
        &mut self,
        _: &ShowHistory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.selected_files(cx).into_iter().next() else {
            return;
        };
        self.workspace
            .update(cx, |workspace, cx| {
                let git_store = workspace.project().read(cx).git_store().clone();
                open_or_reuse_graph(
                    workspace,
                    file.repository_id,
                    git_store,
                    LogSource::Path(file.repo_path),
                    None,
                    window,
                    cx,
                );
            })
            .log_err();
    }
}

/// The files that fit, for each repository.
fn by_repository(
    files: Vec<ChangedFile>,
    is_taken: impl Fn(&ChangedFile) -> bool,
) -> Vec<(Entity<Repository>, Vec<RepoPath>)> {
    let mut repositories: Vec<(Entity<Repository>, Vec<RepoPath>)> = Vec::new();
    for file in files.into_iter().filter(is_taken) {
        match repositories
            .iter_mut()
            .find(|(repository, _)| *repository == file.repository)
        {
            Some((_, paths)) => paths.push(file.repo_path),
            None => repositories.push((file.repository, vec![file.repo_path])),
        }
    }
    repositories
}

/// The submenu "Copy Path/Reference…". Several files give one line each.
pub(super) fn add_copy_path(menu: ContextMenu, files: &[ChangedFile]) -> ContextMenu {
    let lines_of =
        |part: fn(&ChangedFile) -> String| files.iter().map(part).collect::<Vec<_>>().join("\n");
    let absolute = lines_of(|file| {
        if cfg!(windows) {
            file.path.replace('/', "\\")
        } else {
            file.path.clone()
        }
    });
    let from_root = lines_of(|file| file.repo_path.as_unix_str().to_string());
    let name = lines_of(|file| {
        let path = file.repo_path.as_unix_str();
        path.rsplit('/').next().unwrap_or(path).to_string()
    });
    menu.submenu("Copy Path/Reference…", move |menu, _, _| {
        [
            ("Absolute Path", absolute.clone()),
            ("File Name", name.clone()),
            ("Path From Repository Root", from_root.clone()),
        ]
        .into_iter()
        .fold(menu, |menu, (label, text)| {
            menu.entry(label, None, move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
            })
        })
    })
}
