//! The entries of a tab's menu that JetBrains IDEs have and the upstream menu lacks.

use std::sync::Arc;

use util::rel_path::RelPath;

use super::*;

/// Close All closes pinned tabs too, so there is an entry that keeps them. Both ask before a tab
/// with unsaved changes closes.
pub(super) fn close_all_entries(
    menu: ContextMenu,
    pane: &Entity<Pane>,
    window: &mut Window,
) -> ContextMenu {
    let close_all = CloseAllItems {
        save_intent: None,
        close_pinned: true,
    };
    let close_unpinned = CloseAllItems {
        save_intent: None,
        close_pinned: false,
    };
    menu.entry(
        "Close All",
        None,
        window.handler_for(pane, move |pane, window, cx| {
            pane.close_all_items(&close_all, window, cx)
                .detach_and_log_err(cx)
        }),
    )
    .entry(
        "Close All but Pinned",
        Some(close_unpinned.boxed_clone()),
        window.handler_for(pane, move |pane, window, cx| {
            pane.close_all_items(&close_unpinned, window, cx)
                .detach_and_log_err(cx)
        }),
    )
    .entry(
        "Reopen Closed Tab",
        Some(ReopenClosedItem.boxed_clone()),
        window.handler_for(pane, move |pane, window, cx| {
            let workspace = pane.workspace.clone();
            // Reopening changes this pane, which is being updated now.
            window.defer(cx, move |window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace
                            .reopen_closed_item(window, cx)
                            .detach_and_log_err(cx)
                    })
                    .log_err();
            });
        }),
    )
}

pub(super) fn open_in_new_window_entry(
    menu: ContextMenu,
    pane: &Entity<Pane>,
    item_id: EntityId,
    window: &mut Window,
    cx: &App,
) -> ContextMenu {
    let reason = {
        let pane = pane.read(cx);
        pane.items()
            .find(|item| item.item_id() == item_id)
            .and_then(|item| feather_side_windows::reason_to_stay(pane, item.as_ref(), window, cx))
    };
    menu.item(ContextMenuItem::Entry(
        ContextMenuEntry::new("Open in New Window")
            .action(feather_side_windows::OpenInNewWindow.boxed_clone())
            .disabled(reason.is_some())
            .when_some(reason, |entry, reason| {
                entry.documentation_aside(DocumentationSide::Right, move |_| {
                    Label::new(reason).into_any_element()
                })
            })
            .handler(window.handler_for(pane, move |pane, window, cx| {
                let source = cx.entity();
                let workspace = pane.workspace.clone();
                // Moving reads this pane, which is being updated now.
                window.defer(cx, move |window, cx| {
                    workspace
                        .update(cx, |workspace, cx| {
                            workspace.move_to_new_window(source, item_id, None, window, cx);
                        })
                        .log_err();
                });
            })),
    ))
}

impl Pane {
    pub(crate) fn is_item_pinned(&self, item_id: EntityId) -> bool {
        self.index_for_item_id(item_id)
            .is_some_and(|index| self.is_tab_pinned(index))
    }

    pub(crate) fn pin_item(
        &mut self,
        item_id: EntityId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.index_for_item_id(item_id)
            && !self.is_tab_pinned(index)
        {
            self.pin_tab_at(index, window, cx);
        }
    }
}

pub(super) fn move_to_opposite_group_entry(
    menu: ContextMenu,
    pane: &Entity<Pane>,
    item_id: EntityId,
    window: &mut Window,
    cx: &App,
) -> ContextMenu {
    let has_another_group = pane
        .read(cx)
        .workspace
        .upgrade()
        .is_some_and(|workspace| workspace.read(cx).panes().len() > 1);
    menu.item(ContextMenuItem::Entry(
        ContextMenuEntry::new("Move to Opposite Group")
            .disabled(!has_another_group)
            .handler(window.handler_for(pane, move |pane, window, cx| {
                let source = cx.entity();
                let workspace = pane.workspace.clone();
                window.defer(cx, move |window, cx| {
                    let Some(workspace) = workspace.upgrade() else {
                        return;
                    };
                    let panes = workspace.read(cx).panes().to_vec();
                    let Some(index) = panes.iter().position(|pane| *pane == source) else {
                        return;
                    };
                    let Some(destination) = panes
                        .get((index + 1) % panes.len())
                        .filter(|destination| **destination != source)
                        .cloned()
                    else {
                        return;
                    };
                    let destination_index = destination.read(cx).items_len();
                    move_item(
                        &source,
                        &destination,
                        item_id,
                        destination_index,
                        true,
                        window,
                        cx,
                    );
                });
            })),
    ))
}

pub(super) fn copy_path_submenu(
    menu: ContextMenu,
    pane: &Entity<Pane>,
    abs_path: Option<PathBuf>,
    relative_path: Option<Arc<RelPath>>,
) -> ContextMenu {
    if abs_path.is_none() && relative_path.is_none() {
        return menu;
    }
    let pane = pane.clone();
    menu.submenu("Copy Path/Reference\u{2026}", move |mut menu, window, _| {
        if let Some(abs_path) = abs_path.clone() {
            let file_name = abs_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned());
            menu = menu.entry(
                "Absolute Path",
                Some(Box::new(zed_actions::workspace::CopyPath)),
                move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        abs_path.to_string_lossy().into_owned(),
                    ));
                },
            );
            if let Some(file_name) = file_name {
                menu = menu.entry("File Name", None, move |_, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(file_name.clone()));
                });
            }
        }
        if let Some(relative_path) = relative_path.clone() {
            menu = menu.entry(
                "Path From Content Root",
                Some(Box::new(zed_actions::workspace::CopyRelativePath)),
                window.handler_for(&pane, move |pane, _, cx| {
                    let Some(project) = pane.project.upgrade() else {
                        return;
                    };
                    let path_style = project.update(cx, |project, cx| project.path_style(cx));
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        relative_path.display(path_style).to_string(),
                    ));
                }),
            );
        }
        menu
    })
}

pub(super) fn reveal_in_submenu(
    menu: ContextMenu,
    pane: &Entity<Pane>,
    reveal_path: Option<PathBuf>,
    is_remote: bool,
    project_entry: Option<ProjectEntryId>,
) -> ContextMenu {
    if reveal_path.is_none() && project_entry.is_none() {
        return menu;
    }
    let pane = pane.clone();
    menu.submenu("Reveal In", move |mut menu, window, _| {
        if let Some(reveal_path) = reveal_path.clone() {
            menu = menu.entry(
                ui::utils::reveal_in_file_manager_label(is_remote),
                Some(Box::new(zed_actions::editor::RevealInFileManager)),
                window.handler_for(&pane, move |pane, _, cx| {
                    if let Some(project) = pane.project.upgrade() {
                        project.update(cx, |project, cx| {
                            project.reveal_path(&reveal_path, cx);
                        });
                    } else {
                        cx.reveal_path(&reveal_path);
                    }
                }),
            );
        }
        if let Some(entry_id) = project_entry {
            menu = menu.entry(
                "Reveal In Project Panel",
                Some(Box::new(RevealInProjectPanel::default())),
                window.handler_for(&pane, move |pane, _, cx| {
                    pane.project
                        .update(cx, |_, cx| {
                            cx.emit(project::Event::RevealInProjectPanel(entry_id))
                        })
                        .log_err();
                }),
            );
        }
        menu
    })
}
