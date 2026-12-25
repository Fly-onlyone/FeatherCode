//! The right-click menu of the Project tool window, in the order of the one in a JetBrains IDE.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use editor::feather_git_menu::{GitMenuTarget, add_git_entries};
use fs::Fs;
use gpui::{Action, App, Context, Entity, FocusHandle, Global, SharedString, WeakEntity, Window};
use project::{Project, ProjectEntryId, ProjectPath, WorktreeId};
use ui::{ContextMenu, ContextMenuEntry, prelude::*};
use workspace::{OpenInTerminal, Workspace, notifications::NotifyResultExt as _};

use crate::{
    CollapseAllEntries, CollapseSelectedEntryAndChildren, CompareMarkedFiles, CompareWith, Copy,
    CopyFileName, CopyFiles, CopyPathFromRepositoryRoot, Cut, Delete, DownloadFromRemote,
    ExpandAllEntries, ExpandSelectedEntryAndChildren, FindUsagesOfFile, FoldDirectory, MoveFiles,
    NewSearchInDirectory, OpenInBrowser, OpenMarkdownPreview, OpenSplitVertical, OpenSvgPreview,
    OptimizeImports, Paste, ProjectPanel, QuickLook, Redo, ReformatFiles, ReloadFromDisk,
    RemoveFromProject, Rename, ReplaceInDirectory, RevealInFileManager, SafeDelete,
    ToggleFileBookmark, Trash, Undo, UnfoldDirectory, entry_file_name, feather_code,
    feather_new::NewSubmenu, project_panel_settings::ProjectPanelSettings,
};
use markdown_preview::markdown_preview_view::MarkdownPreviewView;
use settings::Settings as _;
use svg_preview::svg_preview_view::SvgPreviewView;
use zed_actions::workspace::OpenWithSystem;

/// A place of the menu that other parts of the program add their entries to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuSlot {
    /// "Run 'name'" and "Debug 'name'".
    Run,
    /// The entries of the Git submenu, which come before the ones of the panel.
    Git,
}

/// What the menu was opened for.
#[derive(Clone)]
pub struct MenuTarget {
    pub workspace: WeakEntity<Workspace>,
    pub project: Entity<Project>,
    /// The entry that was clicked.
    pub project_path: ProjectPath,
    pub abs_path: PathBuf,
    pub name: String,
    pub is_directory: bool,
    /// Every entry that the menu acts on, the clicked one included.
    pub selected_paths: Vec<PathBuf>,
}

/// An entry that another part of the program adds to the menu.
pub struct SlotEntry {
    label: SharedString,
    shortcut_of: Option<Box<dyn Action>>,
    is_disabled: bool,
    handler: Rc<dyn Fn(&mut Window, &mut App)>,
}

impl SlotEntry {
    pub fn new(
        label: impl Into<SharedString>,
        handler: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            shortcut_of: None,
            is_disabled: false,
            handler: Rc::new(handler),
        }
    }

    /// Shows the shortcut of this action beside the label.
    pub fn shortcut_of(mut self, action: Box<dyn Action>) -> Self {
        self.shortcut_of = Some(action);
        self
    }

    pub fn disabled(mut self, is_disabled: bool) -> Self {
        self.is_disabled = is_disabled;
        self
    }

    fn add_to(&self, menu: ContextMenu) -> ContextMenu {
        let handler = self.handler.clone();
        let mut entry = ContextMenuEntry::new(self.label.clone())
            .disabled(self.is_disabled)
            .handler(move |window, cx| handler(window, cx));
        if let Some(action) = &self.shortcut_of {
            entry = entry.action(action.boxed_clone());
        }
        menu.item(entry)
    }
}

/// Builds the entries of one provider. It is called while the menu opens, when the panel is being
/// updated: it must not update the panel or the workspace then, only from the handlers.
type MenuProvider = Rc<dyn Fn(&MenuTarget, &mut Window, &mut App) -> Vec<SlotEntry>>;

#[derive(Default)]
struct MenuProviders(Vec<(MenuSlot, MenuProvider)>);

impl Global for MenuProviders {}

/// Adds entries to the right-click menu of the Project tool window.
pub fn add_menu_provider(
    slot: MenuSlot,
    provider: impl Fn(&MenuTarget, &mut Window, &mut App) -> Vec<SlotEntry> + 'static,
    cx: &mut App,
) {
    cx.default_global::<MenuProviders>()
        .0
        .push((slot, Rc::new(provider)));
}

fn slot_entries(
    slot: MenuSlot,
    target: &MenuTarget,
    window: &mut Window,
    cx: &mut App,
) -> Vec<SlotEntry> {
    let providers: Vec<MenuProvider> = cx
        .try_global::<MenuProviders>()
        .map(|providers| {
            providers
                .0
                .iter()
                .filter(|(provided_slot, _)| *provided_slot == slot)
                .map(|(_, provider)| provider.clone())
                .collect()
        })
        .unwrap_or_default();
    providers
        .into_iter()
        .flat_map(|provider| provider(target, window, cx))
        .collect()
}

/// Files that a browser shows.
pub(crate) fn is_web_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["html", "htm", "xhtml", "svg"]
                .iter()
                .any(|web| extension.eq_ignore_ascii_case(web))
        })
}

struct OverrideFileType {
    fs: Arc<dyn Fs>,
    languages: Vec<SharedString>,
    overridden_as: Option<SharedString>,
    pattern: String,
}

impl OverrideFileType {
    fn add_to(self, menu: ContextMenu) -> ContextMenu {
        let this = Rc::new(self);
        menu.submenu("Override File Type", move |mut menu, _, _| {
            if this.overridden_as.is_some() {
                let fs = this.fs.clone();
                let pattern = this.pattern.clone();
                menu = menu
                    .entry("Restore Default", None, move |_, cx| {
                        feather_code::override_file_type(fs.clone(), pattern.clone(), None, cx)
                    })
                    .separator();
            }
            for language in &this.languages {
                let fs = this.fs.clone();
                let pattern = this.pattern.clone();
                let chosen = language.clone();
                menu = menu.toggleable_entry(
                    language.clone(),
                    this.overridden_as.as_ref() == Some(language),
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        feather_code::override_file_type(
                            fs.clone(),
                            pattern.clone(),
                            Some(chosen.clone()),
                            cx,
                        )
                    },
                );
            }
            menu
        })
    }
}

fn submenu_in(
    menu: ContextMenu,
    label: &'static str,
    focus_handle: FocusHandle,
    build: impl Fn(ContextMenu) -> ContextMenu + 'static,
) -> ContextMenu {
    menu.submenu(label, move |menu, _, _| {
        build(menu.context(focus_handle.clone()))
    })
}

impl ProjectPanel {
    /// The menu of the entry that was selected for it.
    pub(crate) fn feather_context_menu(
        &mut self,
        worktree_id: WorktreeId,
        entry_id: ProjectEntryId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ContextMenu>> {
        let project = self.project.read(cx);
        let (worktree, entry) = self.selected_sub_entry(cx)?;
        let worktree = worktree.read(cx);
        let settings = ProjectPanelSettings::get_global(cx);

        let auto_fold_dirs = settings.auto_fold_dirs;
        let is_root = Some(entry) == worktree.root_entry();
        let is_dir = entry.is_dir();
        let is_foldable = auto_fold_dirs && self.is_foldable(entry, worktree);
        let is_unfoldable = auto_fold_dirs && self.is_unfoldable(entry, worktree);
        let is_read_only = project.is_read_only(cx);
        let is_remote = project.is_remote();
        let is_collab = project.is_via_collab();
        let is_local = project.is_local() || project.is_via_wsl_with_host_interop(cx);
        let name = entry_file_name(entry, worktree.root_name()).to_string();
        let file_name = Path::new(&name);
        let is_markdown =
            !is_dir && MarkdownPreviewView::is_markdown_path(file_name, project.languages());
        let is_svg = !is_dir && SvgPreviewView::is_svg_path(file_name);
        let is_web = !is_dir && is_web_file(file_name);
        let can_rename = !(is_root
            && (cfg!(target_os = "windows")
                || (settings.hide_root && project.visible_worktrees(cx).count() == 1)));
        let has_two_files = !is_dir && self.file_abs_paths_to_diff(cx).is_some();
        let abs_path = worktree.absolutize(&entry.path);
        let project_path = ProjectPath {
            worktree_id,
            path: entry.path.clone(),
        };

        let (has_git_repo, has_history) = {
            let git_store = project.git_store().read(cx);
            let has_git_repo = git_store
                .repository_and_path_for_project_path(&project_path, cx)
                .is_some();
            let has_history = has_git_repo
                && !git_store
                    .project_path_git_status(&project_path, cx)
                    .is_some_and(|status| status.is_created());
            (has_git_repo, has_history)
        };
        let has_local_history = project::feather_local_history::is_available(project, cx);
        let language_names: Vec<SharedString> = project
            .languages()
            .language_names()
            .into_iter()
            .map(|language| language.as_ref().to_string().into())
            .collect();

        let git_menu_target =
            GitMenuTarget::for_path(project, &project_path, cx).map(|target| GitMenuTarget {
                entry_id: Some(entry_id.to_proto()),
                ..target
            });
        let runnable_path = (!is_dir && project.is_local())
            .then(|| project_path.clone())
            .filter(feather_run::can_run_file);
        let workspace = self.workspace.clone();
        let target = MenuTarget {
            workspace: self.workspace.clone(),
            project: self.project.clone(),
            project_path,
            abs_path,
            name: name.clone(),
            is_directory: is_dir,
            selected_paths: self
                .effective_entries()
                .into_iter()
                .filter_map(|selected| {
                    project.absolute_path(&project.path_for_entry(selected.entry_id, cx)?, cx)
                })
                .collect(),
        };
        let picture = (!is_dir
            && project.is_local()
            && zed_actions::feather_backdrop::is_picture(&target.abs_path))
        .then(|| target.abs_path.clone());
        let override_pattern = feather_code::file_type_pattern(worktree, &entry.path);
        let override_file_type = (!is_dir && project.is_local()).then(|| OverrideFileType {
            fs: self.fs.clone(),
            languages: language_names,
            overridden_as: feather_code::overridden_file_type(&override_pattern, cx),
            pattern: override_pattern,
        });

        let has_pasteable_content = self.has_pasteable_content(cx);
        let can_undo = self.undo_manager.can_undo();
        let can_redo = self.undo_manager.can_redo();
        let has_quick_look = self.quick_look_entry(window, cx).is_some();
        let has_git_changes = !is_dir && self.has_git_changes(entry_id);
        let new_submenu = NewSubmenu::new(self, worktree_id, entry, cx);
        let run_entries = slot_entries(MenuSlot::Run, &target, window, cx);
        let git_entries = Rc::new(slot_entries(MenuSlot::Git, &target, window, cx));
        let focus_handle = self.focus_handle.clone();

        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let menu = menu.context(focus_handle.clone());
            if is_read_only {
                return menu
                    .when(is_markdown, |menu| {
                        menu.action("Open Markdown Preview", Box::new(OpenMarkdownPreview))
                    })
                    .when(is_svg, |menu| {
                        menu.action("Open SVG Preview", Box::new(OpenSvgPreview))
                    })
                    .when(is_dir, |menu| {
                        menu.action("Find in Files…", Box::new(NewSearchInDirectory))
                    });
            }

            let menu = new_submenu
                .add_to(menu)
                .separator()
                .action("Cut", Box::new(Cut))
                .action("Copy", Box::new(Copy));
            let menu = submenu_in(menu, "Copy Path/Reference…", focus_handle.clone(), {
                move |menu| {
                    menu.action("Absolute Path", Box::new(zed_actions::workspace::CopyPath))
                        .action("File Name", Box::new(CopyFileName))
                        .action(
                            "Path from Content Root",
                            Box::new(zed_actions::workspace::CopyRelativePath),
                        )
                        .when(has_git_repo, |menu| {
                            menu.action(
                                "Path from Repository Root",
                                Box::new(CopyPathFromRepositoryRoot),
                            )
                        })
                }
            });
            let menu = menu
                .action_disabled_when(!has_pasteable_content, "Paste", Box::new(Paste))
                // Takes back what the Project window did: move, copy, rename, delete.
                .when(!is_collab, |menu| {
                    menu.action_disabled_when(!can_undo, "Undo", Box::new(Undo))
                        .action_disabled_when(!can_redo, "Redo", Box::new(Redo))
                })
                .when(is_remote, |menu| {
                    menu.action("Download…", Box::new(DownloadFromRemote))
                })
                .separator()
                .when(is_local, |menu| {
                    menu.action("Find Usages", Box::new(FindUsagesOfFile))
                })
                .action("Find in Files…", Box::new(NewSearchInDirectory))
                .action("Replace in Files…", Box::new(ReplaceInDirectory))
                .separator();

            let has_refactorings = can_rename || !is_root;
            let menu = menu.when(has_refactorings, |menu| {
                submenu_in(menu, "Refactor", focus_handle.clone(), move |menu| {
                    menu.when(can_rename, |menu| menu.action("Rename…", Box::new(Rename)))
                        .when(!is_root, |menu| {
                            menu.action("Move…", Box::new(MoveFiles))
                                .action("Copy…", Box::new(CopyFiles))
                        })
                        .when(!is_root && is_local, |menu| {
                            menu.action("Safe Delete…", Box::new(SafeDelete))
                        })
                })
            });
            let menu = menu.when(is_local, |menu| {
                submenu_in(menu, "Bookmarks", focus_handle.clone(), |menu| {
                    menu.action("Toggle Bookmark", Box::new(ToggleFileBookmark))
                })
            });
            let menu = menu
                .separator()
                .when(is_local, |menu| {
                    menu.action("Reformat Code", Box::new(ReformatFiles))
                        .action("Optimize Imports", Box::new(OptimizeImports))
                })
                .when(!is_root, |menu| {
                    // The recycle bin, so that it can be undone. A guest has none.
                    let delete: Box<dyn Action> = if is_collab {
                        Box::new(Delete { skip_prompt: false })
                    } else {
                        Box::new(Trash { skip_prompt: false })
                    };
                    menu.action("Delete…", delete)
                });
            let menu = match override_file_type {
                Some(override_file_type) => override_file_type.add_to(menu.separator()),
                None => menu,
            };
            let menu = match &runnable_path {
                Some(path) => feather_run::file_entries(menu.separator(), &workspace, path),
                None => menu,
            };
            let menu = if run_entries.is_empty() {
                menu
            } else {
                run_entries
                    .iter()
                    .fold(menu.separator(), |menu, entry| entry.add_to(menu))
            };

            let menu = submenu_in(menu.separator(), "Open In", focus_handle.clone(), {
                move |menu| {
                    menu.when(!is_dir, |menu| {
                        menu.action("Right Split", Box::new(OpenSplitVertical))
                    })
                    .when(is_local, |menu| {
                        let explorer = if cfg!(target_os = "windows") {
                            "Explorer"
                        } else {
                            "File Manager"
                        };
                        menu.action(explorer, Box::new(RevealInFileManager))
                    })
                    .action("Terminal", Box::new(OpenInTerminal))
                    .when(is_local && is_web, |menu| {
                        menu.action("Browser", Box::new(OpenInBrowser))
                    })
                    .when(is_local, |menu| {
                        menu.action("Associated Application", Box::new(OpenWithSystem))
                    })
                    .when(has_quick_look, |menu| {
                        menu.action("Quick Look", Box::new(QuickLook))
                    })
                    .when(is_markdown, |menu| {
                        menu.action("Markdown Preview", Box::new(OpenMarkdownPreview))
                    })
                    .when(is_svg, |menu| {
                        menu.action("SVG Preview", Box::new(OpenSvgPreview))
                    })
                }
            })
            .separator();

            let menu = menu.when(has_local_history, |menu| {
                submenu_in(menu, "Local History", focus_handle.clone(), move |menu| {
                    menu.action(
                        "Show History",
                        Box::new(zed_actions::local_history::ShowHistory {
                            entry_id: Some(entry_id.to_proto()),
                        }),
                    )
                    .action(
                        "Show Project History",
                        Box::new(zed_actions::local_history::ShowProjectHistory),
                    )
                    .separator()
                    .action(
                        "Recently Deleted…",
                        Box::new(zed_actions::local_history::RecentlyDeleted),
                    )
                    .action("Put Label…", Box::new(zed_actions::local_history::PutLabel))
                })
            });
            let menu = menu.when(has_git_repo || !git_entries.is_empty(), |menu| {
                let git_entries = git_entries.clone();
                submenu_in(menu, "Git", focus_handle.clone(), move |menu| {
                    let menu = match git_menu_target {
                        Some(target) => add_git_entries(menu, target),
                        None => menu,
                    };
                    let has_target = git_menu_target.is_some();
                    let menu = git_entries
                        .iter()
                        .fold(menu, |menu, entry| entry.add_to(menu));
                    menu.when(has_git_repo, |menu| {
                        menu.when(has_target || !git_entries.is_empty(), |menu| {
                            menu.separator()
                        })
                        .when(has_git_changes && !has_target, |menu| {
                            menu.action(
                                "Restore File",
                                Box::new(git::RestoreFile { skip_prompt: false }),
                            )
                        })
                        .action("Add to .gitignore", Box::new(git::AddToGitignore))
                        .action(
                            "Add to .git/info/exclude",
                            Box::new(git::AddToGitInfoExclude),
                        )
                        .when(has_history && !has_target, |menu| {
                            menu.action("Show History", Box::new(git::FileHistory))
                        })
                        .when(!is_dir, |menu| {
                            menu.action("Open File Permalink", git::OpenFilePermalink.boxed_clone())
                                .action("Copy File Permalink", git::CopyFilePermalink.boxed_clone())
                        })
                    })
                })
            });

            menu.when(is_local, |menu| {
                menu.action("Reload from Disk", Box::new(ReloadFromDisk))
            })
            .when_some(picture, |menu, path| {
                menu.separator().action(
                    "Set Background Image",
                    Box::new(zed_actions::feather_backdrop::SetBackgroundImageTo { path }),
                )
            })
            .when(!is_dir && is_local, |menu| {
                let menu = menu.separator();
                if has_two_files {
                    menu.action("Compare Files", Box::new(CompareMarkedFiles))
                } else {
                    menu.action("Compare With…", Box::new(CompareWith))
                }
            })
            .when(is_unfoldable || is_foldable, |menu| {
                menu.separator()
                    .when(is_unfoldable, |menu| {
                        menu.action("Unfold Directory", Box::new(UnfoldDirectory))
                    })
                    .when(is_foldable, |menu| {
                        menu.action("Fold Directory", Box::new(FoldDirectory))
                    })
            })
            .when(is_dir, |menu| {
                let (expand, collapse): (Box<dyn Action>, Box<dyn Action>) = if is_root {
                    (Box::new(ExpandAllEntries), Box::new(CollapseAllEntries))
                } else {
                    (
                        Box::new(ExpandSelectedEntryAndChildren),
                        Box::new(CollapseSelectedEntryAndChildren),
                    )
                };
                menu.separator()
                    .action("Expand All", expand)
                    .action("Collapse All", collapse)
            })
            .when(!is_collab && is_root, |menu| {
                menu.separator()
                    .action(
                        "Add Folders to Project…",
                        Box::new(workspace::AddFolderToProject),
                    )
                    .action("Remove from Project", Box::new(RemoveFromProject))
            })
        }))
    }

    /// Runs an operation and says why when it cannot start.
    pub(crate) fn feather_report<T>(
        &self,
        result: anyhow::Result<T>,
        cx: &mut Context<Self>,
    ) -> Option<T> {
        let workspace = self.workspace.upgrade()?;
        workspace.update(cx, |workspace, cx| result.notify_err(workspace, cx))
    }
}
