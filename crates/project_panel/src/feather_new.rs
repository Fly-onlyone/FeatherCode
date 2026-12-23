//! "New" in the project panel: a file, a scratch file, a directory, or a file from a template.

use std::sync::Arc;

use feather_templates::store::TemplateKey;
use gpui::{Action as _, App, Context, FocusHandle, WeakEntity, Window};
use project::WorktreeId;
use ui::ContextMenu;
use util::{ResultExt as _, rel_path::RelPath};
use worktree::Entry;

use crate::{NewDirectory, NewFile, NewMenu, ProjectPanel};

/// The folder that something new is created in.
fn directory_of(entry: &Entry) -> Arc<RelPath> {
    if entry.is_dir() {
        entry.path.clone()
    } else {
        entry
            .path
            .parent()
            .map_or_else(RelPath::empty_arc, Into::into)
    }
}

#[derive(Clone)]
pub(crate) struct NewSubmenu {
    panel: WeakEntity<ProjectPanel>,
    focus_handle: FocusHandle,
    worktree_id: WorktreeId,
    directory: Arc<RelPath>,
    templates: Vec<TemplateKey>,
}

impl NewSubmenu {
    pub fn new(
        panel: &ProjectPanel,
        worktree_id: WorktreeId,
        entry: &Entry,
        cx: &Context<ProjectPanel>,
    ) -> Self {
        let fs = panel.project.read(cx).fs().clone();
        // The menu cannot wait for the disk, so a template added outside shows the next time.
        feather_templates::refresh_user_templates(fs, cx).detach();
        Self {
            panel: cx.weak_entity(),
            focus_handle: panel.focus_handle.clone(),
            worktree_id,
            directory: directory_of(entry),
            templates: feather_templates::template_keys(&panel.project, worktree_id, cx),
        }
    }

    /// Runs on the panel once the menu has closed, with the focus back in the panel.
    fn run(
        panel: &WeakEntity<ProjectPanel>,
        window: &mut Window,
        cx: &mut App,
        run: impl FnOnce(&mut ProjectPanel, &mut Window, &mut Context<ProjectPanel>) + 'static,
    ) {
        let panel = panel.clone();
        window.defer(cx, move |window, cx| {
            panel
                .update(cx, |panel, cx| {
                    window.focus(&panel.focus_handle, cx);
                    run(panel, window, cx);
                })
                .log_err();
        });
    }

    pub fn add_to(self, menu: ContextMenu) -> ContextMenu {
        menu.submenu("New", move |menu, _, cx| {
            let file_panel = self.panel.clone();
            let folder_panel = self.panel.clone();
            let mut menu = menu
                .context(self.focus_handle.clone())
                .entry("File", Some(NewFile.boxed_clone()), move |window, cx| {
                    Self::run(&file_panel, window, cx, |panel, window, cx| {
                        panel.new_file(&NewFile, window, cx);
                    });
                })
                // It belongs to no folder of the project.
                .entry(
                    "Scratch File",
                    Some(feather_templates::NewScratchFile.boxed_clone()),
                    |window, cx| {
                        window.dispatch_action(feather_templates::NewScratchFile.boxed_clone(), cx);
                    },
                )
                .entry(
                    "Directory",
                    Some(NewDirectory.boxed_clone()),
                    move |window, cx| {
                        Self::run(&folder_panel, window, cx, |panel, window, cx| {
                            panel.new_directory(&NewDirectory, window, cx);
                        });
                    },
                );
            // It is a scratch file, so it does not matter which folder is selected.
            if let Some(action) = feather_templates::new_http_request_action(cx) {
                let shown_action = action.boxed_clone();
                menu = menu.entry("HTTP Request", Some(shown_action), move |window, cx| {
                    window.dispatch_action(action.boxed_clone(), cx);
                });
            }
            if !self.templates.is_empty() {
                menu = menu.separator();
            }
            for key in &self.templates {
                let shared_name = self
                    .templates
                    .iter()
                    .filter(|other| other.name == key.name)
                    .count()
                    > 1;
                let label = if shared_name {
                    format!("{} (.{})", key.name, key.extension)
                } else {
                    key.name.clone()
                };
                let panel = self.panel.clone();
                let key = key.clone();
                let directory = self.directory.clone();
                let worktree_id = self.worktree_id;
                menu = menu.entry(label, None, move |window, cx| {
                    let key = key.clone();
                    let directory = directory.clone();
                    Self::run(&panel, window, cx, move |panel, window, cx| {
                        panel
                            .workspace
                            .update(cx, |workspace, cx| {
                                feather_templates::new_file_from_template(
                                    workspace,
                                    worktree_id,
                                    directory,
                                    key,
                                    window,
                                    cx,
                                );
                            })
                            .log_err();
                    });
                });
            }
            menu
        })
    }
}

impl ProjectPanel {
    pub(crate) fn new_menu(&mut self, _: &NewMenu, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry_id) = self
            .selection
            .map(|selection| selection.entry_id)
            .or(self.state.last_worktree_root_id)
        else {
            return;
        };
        let entry_id = self.resolve_entry(entry_id);
        let project = self.project.read(cx);
        let Some(worktree) = project.worktree_for_entry(entry_id, cx) else {
            return;
        };
        let worktree = worktree.read(cx);
        let Some(directory) = worktree.entry_for_id(entry_id).map(directory_of) else {
            return;
        };
        let worktree_id = worktree.id();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    feather_templates::toggle_new_menu(
                        workspace,
                        worktree_id,
                        directory,
                        NewFile.boxed_clone(),
                        NewDirectory.boxed_clone(),
                        window,
                        cx,
                    );
                })
                .log_err();
        });
    }
}
