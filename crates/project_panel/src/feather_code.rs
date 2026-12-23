//! What the right-click menu does with the content of files: reformat, optimize imports, reload,
//! compare, bookmark, override the file type, and the paths that it copies.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use collections::HashSet;
use fs::Fs;
use git_ui_core::file_diff_view::FileDiffView;
use gpui::{
    Action as _, App, AsyncWindowContext, ClipboardItem, Context, Entity, PathPromptOptions,
    PromptLevel, SharedString, Window, actions,
};
use language::Buffer;
use lsp::CodeActionKind;
use project::{
    DirectoryLister, Project, ProjectPath, Worktree,
    lsp_store::{FormatTrigger, LspFormatTarget, OpenLspBufferHandle},
};
use settings::update_settings_file;
use ui::prelude::*;
use util::{ResultExt as _, rel_path::RelPath};
use workspace::{OpenPathPromptMode, notifications::NotifyResultExt as _};

use crate::{ProjectPanel, SelectedEntry, feather_transfer::project_entry};

actions!(
    project_panel,
    [
        /// Reformats the selected files, and the files in the selected folders.
        ReformatFiles,
        /// Organizes the imports of the selected files, and of the files in the selected folders.
        OptimizeImports,
        /// Searches and replaces in the selected folder.
        ReplaceInDirectory,
        /// Reads the selected files and folders from disk again.
        ReloadFromDisk,
        /// Compares the selected file with another one.
        CompareWith,
        /// Sets or removes a bookmark for the selected file.
        ToggleFileBookmark,
        /// Copies the name of the selected files.
        CopyFileName,
        /// Copies the path of the selected files from the root of their repository.
        CopyPathFromRepositoryRoot,
        /// Opens the selected file in the web browser.
        OpenInBrowser,
    ]
);

/// The most files that one run reformats.
const FILE_LIMIT: usize = 500;
const SERVER_WAIT: Duration = Duration::from_millis(100);
const SERVER_WAIT_TRIES: usize = 100;

/// The pattern of `file_types` that names one file, with the letters of a glob taken literally.
pub(crate) fn file_type_pattern(worktree: &Worktree, path: &RelPath) -> String {
    let full_path = worktree
        .full_path(path)
        .to_string_lossy()
        .replace('\\', "/");
    let mut pattern = String::with_capacity(full_path.len());
    for character in full_path.chars() {
        if matches!(character, '*' | '?' | '[' | ']' | '{' | '}') {
            pattern.push('[');
            pattern.push(character);
            pattern.push(']');
        } else {
            pattern.push(character);
        }
    }
    pattern
}

/// The language that the settings give this very file.
pub(crate) fn overridden_file_type(pattern: &str, cx: &App) -> Option<SharedString> {
    language::language_settings::all_language_settings(None, cx)
        .file_types
        .iter()
        .find(|(_, (_, patterns))| patterns.iter().any(|existing| existing == pattern))
        .map(|(language, _)| language.to_string().into())
}

/// Makes the file a file of `language` from now on, or of what its name says.
pub(crate) fn override_file_type(
    fs: Arc<dyn Fs>,
    pattern: String,
    language: Option<SharedString>,
    cx: &App,
) {
    update_settings_file(fs, cx, move |settings, _| {
        let file_types = settings
            .project
            .all_languages
            .file_types
            .get_or_insert_default();
        for patterns in file_types.0.values_mut() {
            patterns.0.shift_remove(&pattern);
        }
        file_types.0.retain(|_, patterns| !patterns.0.is_empty());
        if let Some(language) = language {
            file_types
                .0
                .entry(Arc::<str>::from(&*language))
                .or_default()
                .0
                .insert(pattern);
        }
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CodeChange {
    Reformat,
    OptimizeImports,
}

/// Waits for a language server of the buffer, where one looks after its language.
async fn wait_for_language_server(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    cx: &mut AsyncWindowContext,
) {
    let mut language = None;
    for _ in 0..SERVER_WAIT_TRIES / 5 {
        language = buffer.read_with(cx, |buffer, _| buffer.language().cloned());
        if language.is_some() {
            break;
        }
        cx.background_executor().timer(SERVER_WAIT).await;
    }
    let has_server = language.is_some_and(|language| {
        project.read_with(cx, |project, _| {
            !project
                .languages()
                .lsp_adapters(&language.name())
                .is_empty()
        })
    });
    if !has_server {
        return;
    }
    let lsp_store = project.read_with(cx, |project, _| project.lsp_store());
    for _ in 0..SERVER_WAIT_TRIES {
        let is_running = buffer.update(cx, |buffer, cx| {
            lsp_store.update(cx, |lsp_store, cx| {
                lsp_store
                    .running_language_servers_for_local_buffer(buffer, cx)
                    .next()
                    .is_some()
            })
        });
        if is_running {
            return;
        }
        cx.background_executor().timer(SERVER_WAIT).await;
    }
}

/// Applies the change to the files and saves those that had no unsaved changes, so that nothing
/// stays in a buffer that no tab shows.
async fn change_files(
    project: Entity<Project>,
    files: Vec<ProjectPath>,
    change: CodeChange,
    cx: &mut AsyncWindowContext,
) -> anyhow::Result<usize> {
    let mut buffers: HashSet<Entity<Buffer>> = HashSet::default();
    let mut registrations: Vec<OpenLspBufferHandle> = Vec::new();
    for file in files {
        let open = project.update(cx, |project, cx| project.open_buffer(file, cx));
        // Files that are not text cannot be opened, and are not reformatted.
        let Some(buffer) = open.await.log_err() else {
            continue;
        };
        registrations.push(project.update(cx, |project, cx| {
            project.register_buffer_with_language_servers(&buffer, cx)
        }));
        wait_for_language_server(&project, &buffer, cx).await;
        buffers.insert(buffer);
    }
    let clean: Vec<Entity<Buffer>> = buffers
        .iter()
        .filter(|buffer| !buffer.read_with(cx, |buffer, _| buffer.is_dirty()))
        .cloned()
        .collect();
    let task = project.update(cx, |project, cx| match change {
        CodeChange::Reformat => project.format(
            buffers,
            LspFormatTarget::Buffers,
            true,
            FormatTrigger::Manual,
            cx,
        ),
        CodeChange::OptimizeImports => project.apply_code_action_kind(
            buffers,
            CodeActionKind::SOURCE_ORGANIZE_IMPORTS,
            true,
            cx,
        ),
    });
    task.await?;
    let changed: HashSet<Entity<Buffer>> = clean
        .into_iter()
        .filter(|buffer| buffer.read_with(cx, |buffer, _| buffer.is_dirty()))
        .collect();
    let count = changed.len();
    project
        .update(cx, |project, cx| project.save_buffers(changed, cx))
        .await?;
    Ok(count)
}

impl ProjectPanel {
    fn change_selected_files(
        &mut self,
        change: CodeChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries: BTreeSet<SelectedEntry> = self.effective_entries();
        let has_directory = entries.iter().any(|selected| {
            project_entry(self.project.read(cx), selected.entry_id, cx)
                .is_some_and(|entry| entry.is_dir())
        });
        let (files, is_cut_off) = self.files_of_entries(&entries, FILE_LIMIT, cx);
        if files.is_empty() {
            return;
        }
        let verb = match change {
            CodeChange::Reformat => "Reformat Code",
            CodeChange::OptimizeImports => "Optimize Imports",
        };
        // A folder can hold much more than what is on the screen.
        let answer = has_directory.then(|| {
            let mut detail = format!("This changes up to {} files.", files.len());
            if is_cut_off {
                detail.push_str(" Only the first ones are taken.");
            }
            window.prompt(
                PromptLevel::Info,
                &format!("{verb}?"),
                Some(&detail),
                &["Run", "Cancel"],
                cx,
            )
        });
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(answer) = answer
                && answer.await.ok() != Some(0)
            {
                return;
            }
            let Some(count) = change_files(project, files, change, cx)
                .await
                .notify_workspace_async_err(workspace, cx)
            else {
                return;
            };
            let message = match (change, count) {
                (_, 0) => format!("{verb}: nothing to change."),
                (CodeChange::Reformat, 1) => "Reformatted 1 file.".to_string(),
                (CodeChange::Reformat, _) => format!("Reformatted {count} files."),
                (CodeChange::OptimizeImports, 1) => "Optimized the imports of 1 file.".to_string(),
                (CodeChange::OptimizeImports, _) => {
                    format!("Optimized the imports of {count} files.")
                }
            };
            this.update(cx, |this, cx| {
                this.feather_toast(message, IconName::Check, cx)
            })
            .log_err();
        })
        .detach();
    }

    pub(crate) fn reformat_files(
        &mut self,
        _: &ReformatFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_selected_files(CodeChange::Reformat, window, cx);
    }

    pub(crate) fn optimize_imports(
        &mut self,
        _: &OptimizeImports,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_selected_files(CodeChange::OptimizeImports, window, cx);
    }

    pub(crate) fn replace_in_directory(
        &mut self,
        _: &ReplaceInDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((worktree, entry)) = self.selected_sub_entry(cx) else {
            return;
        };
        let directory = if entry.is_dir() {
            entry.path.clone()
        } else {
            entry
                .path
                .parent()
                .map_or_else(RelPath::empty_arc, Into::into)
        };
        let project = self.project.read(cx);
        let directory = if project.visible_worktrees(cx).count() > 1 {
            worktree.read(cx).root_name().join(&directory)
        } else {
            directory.to_rel_path_buf()
        };
        let included_files = directory.display(project.path_style(cx)).into_owned();
        window.dispatch_action(
            workspace::DeploySearch {
                replace_enabled: true,
                included_files: Some(included_files),
                ..Default::default()
            }
            .boxed_clone(),
            cx,
        );
    }

    pub(crate) fn reload_from_disk(
        &mut self,
        _: &ReloadFromDisk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.read(cx);
        let mut reloaded = Vec::new();
        for selected in self.effective_entries() {
            let Some(path) = project.path_for_entry(selected.entry_id, cx) else {
                continue;
            };
            if let Some(worktree) = project.worktree_for_id(path.worktree_id, cx)
                && let Some(local) = worktree.read(cx).as_local()
            {
                drop(local.refresh_entries_for_paths(vec![path.path.clone()]));
            }
            reloaded.push(path);
        }
        // Buffers without unsaved changes follow the disk by themselves.
        let dirty: Vec<ProjectPath> = project
            .dirty_buffers(cx)
            .filter(|dirty| {
                reloaded.iter().any(|path| {
                    path.worktree_id == dirty.worktree_id && dirty.path.starts_with(&path.path)
                })
            })
            .collect();
        self.reload_nodes(cx);
        if dirty.is_empty() {
            return;
        }
        let names = dirty
            .iter()
            .map(|path| path.path.as_unix_str())
            .collect::<Vec<_>>()
            .join("\n");
        let answer = window.prompt(
            PromptLevel::Warning,
            "Reload from Disk?",
            Some(&format!(
                "The unsaved changes of these files will be lost:\n{names}"
            )),
            &["Reload", "Cancel"],
            cx,
        );
        let project = self.project.clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            let mut buffers: HashSet<Entity<Buffer>> = HashSet::default();
            for path in dirty {
                let open = project.update(cx, |project, cx| project.open_buffer(path, cx));
                if let Some(buffer) = open.await.log_err() {
                    buffers.insert(buffer);
                }
            }
            project
                .update(cx, |project, cx| project.reload_buffers(buffers, true, cx))
                .await
                .notify_workspace_async_err(workspace, cx);
        })
        .detach();
    }

    pub(crate) fn compare_with(
        &mut self,
        _: &CompareWith,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Two marked files are compared with each other.
        if self.file_abs_paths_to_diff(cx).is_some() {
            self.compare_marked_files(&crate::CompareMarkedFiles, window, cx);
            return;
        }
        let Some(first) = self.selected_entry(cx).and_then(|(worktree, entry)| {
            entry.is_file().then(|| worktree.absolutize(&entry.path))
        }) else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    let lister = DirectoryLister::Local(
                        workspace.project().clone(),
                        workspace.app_state().fs.clone(),
                    );
                    let chosen = workspace.prompt_for_open_path(
                        PathPromptOptions {
                            files: true,
                            directories: false,
                            multiple: false,
                            prompt: Some("Compare".into()),
                        },
                        lister,
                        OpenPathPromptMode::SelectPath,
                        window,
                        cx,
                    );
                    cx.spawn_in(window, async move |workspace, cx| {
                        let Some(second) = chosen
                            .await
                            .log_err()
                            .flatten()
                            .and_then(|result| result.paths.into_iter().next())
                        else {
                            return anyhow::Ok(());
                        };
                        workspace
                            .update_in(cx, |workspace, window, cx| {
                                FileDiffView::open(
                                    first,
                                    second,
                                    None,
                                    workspace.weak_handle(),
                                    window,
                                    cx,
                                )
                            })?
                            .await?;
                        anyhow::Ok(())
                    })
                    .detach_and_log_err(cx);
                })
                .log_err();
        });
    }

    pub(crate) fn toggle_file_bookmark(
        &mut self,
        _: &ToggleFileBookmark,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self.selected_entry(cx).and_then(|(worktree, entry)| {
            entry.is_file().then(|| ProjectPath {
                worktree_id: worktree.id(),
                path: entry.path.clone(),
            })
        }) else {
            return;
        };
        let open = self
            .project
            .update(cx, |project, cx| project.open_buffer(path, cx));
        let project = self.project.clone();
        cx.spawn_in(window, async move |this, cx| {
            let buffer = open.await;
            this.update(cx, |this, cx| {
                let Some(buffer) = this.feather_report(buffer, cx) else {
                    return;
                };
                // A bookmark is at a line, and the one of a file is at its first.
                let anchor = buffer.read(cx).anchor_before(0);
                let bookmarks = project.read(cx).bookmark_store();
                bookmarks.update(cx, |bookmarks, cx| {
                    bookmarks.toggle_bookmark(buffer, anchor, String::new(), cx)
                });
            })
        })
        .detach_and_log_err(cx);
    }

    fn copy_for_each_entry(
        &self,
        text: impl Fn(&Project, &ProjectPath, &App) -> Option<String>,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.read(cx);
        let lines: Vec<String> = self
            .effective_entries()
            .into_iter()
            .filter_map(|selected| {
                let path = project.path_for_entry(selected.entry_id, cx)?;
                text(project, &path, cx)
            })
            .collect();
        if !lines.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(lines.join("\n")));
        }
    }

    pub(crate) fn copy_file_name(
        &mut self,
        _: &CopyFileName,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_for_each_entry(
            |project, path, cx| match path.path.file_name() {
                Some(name) => Some(name.to_string()),
                None => Some(
                    project
                        .worktree_for_id(path.worktree_id, cx)?
                        .read(cx)
                        .root_name()
                        .as_unix_str()
                        .to_string(),
                ),
            },
            cx,
        );
    }

    pub(crate) fn copy_path_from_repository_root(
        &mut self,
        _: &CopyPathFromRepositoryRoot,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.copy_for_each_entry(
            |project, path, cx| {
                let (_, repository_path) = project
                    .git_store()
                    .read(cx)
                    .repository_and_path_for_project_path(path, cx)?;
                Some(repository_path.as_unix_str().to_string())
            },
            cx,
        );
    }

    pub(crate) fn open_in_browser(
        &mut self,
        _: &OpenInBrowser,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = self
            .selected_entry(cx)
            .map(|(worktree, entry)| worktree.absolutize(&entry.path))
        else {
            return;
        };
        if let Ok(url) = lsp::Uri::from_file_path(&path) {
            cx.open_url(&url.to_string());
        }
    }
}
