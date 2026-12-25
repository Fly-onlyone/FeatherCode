//! The toolbars of the Commit window and of the shelf, and their menus.

use super::{CommitPanel, PanelTab, Row, SHELVED_BEFORE};
use crate::{
    ApplyPatch, ApplyPatchFromClipboard, CollapseAll, CreatePatch, DeleteSelected, ExpandAll,
    ImportPatches, MoveToChangelist, NewChangelist, RefreshChanges, RenameSelected, Rollback,
    SetActiveChangelist, ShelveSilently, ShowViewOptions, UnshelveSilently, messages::Grouping,
};
use gpui::{Action, Anchor, AnyElement, App, Context, Entity, WeakEntity, Window};
use menu::Confirm;
use ui::{
    ContextMenu, Metrics, PopoverMenu, PopoverMenuHandle, ToolWindowHeader, Tooltip, prelude::*,
};
use util::ResultExt as _;

impl CommitPanel {
    pub(super) fn render_toolbar(&self, cx: &Context<Self>) -> AnyElement {
        let is_commit = self.tab == PanelTab::Commit;
        let bar = h_flex()
            .id("commit-toolbar")
            .flex_none()
            .w_full()
            .px(Metrics::get(cx).header_inset.rems())
            .gap_0p5()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant);
        let bar = if is_commit {
            bar.child(self.toolbar_button(
                "commit-refresh",
                IconName::RotateCw,
                "Refresh",
                Box::new(RefreshChanges),
                cx,
            ))
            .child(self.toolbar_button(
                "commit-rollback",
                IconName::Undo,
                "Rollback…",
                Box::new(Rollback),
                cx,
            ))
            .child(self.toolbar_button(
                "commit-show-diff",
                IconName::Diff,
                "Show Diff",
                Box::new(Confirm),
                cx,
            ))
            .child(self.menu_button(
                "commit-changelists",
                IconName::ListTree,
                "Changelists",
                Self::changelists_menu,
                PopoverMenuHandle::default(),
                cx,
            ))
            .child(self.toolbar_button(
                "commit-shelve",
                IconName::Archive,
                "Shelve Silently",
                Box::new(ShelveSilently),
                cx,
            ))
            .child(self.menu_button(
                "commit-patches",
                IconName::FileDiff,
                "Patches",
                Self::patches_menu,
                PopoverMenuHandle::default(),
                cx,
            ))
        } else {
            bar.child(self.toolbar_button(
                "shelf-unshelve",
                IconName::BoxOpen,
                "Unshelve Silently",
                Box::new(UnshelveSilently),
                cx,
            ))
            .child(self.toolbar_button(
                "shelf-show-diff",
                IconName::Diff,
                "Show Diff",
                Box::new(Confirm),
                cx,
            ))
        };
        bar.child(div().flex_1())
            .child(self.menu_button(
                "commit-view-options",
                IconName::Eye,
                "View Options",
                Self::view_options_menu,
                self.view_options_button.clone(),
                cx,
            ))
            .child(self.toolbar_button(
                "commit-expand-all",
                IconName::ExpandVertical,
                "Expand All",
                Box::new(ExpandAll),
                cx,
            ))
            .child(self.toolbar_button(
                "commit-collapse-all",
                IconName::ListCollapse,
                "Collapse All",
                Box::new(CollapseAll),
                cx,
            ))
            .into_any_element()
    }

    fn toolbar_button(
        &self,
        id: &'static str,
        icon: IconName,
        title: &'static str,
        action: Box<dyn Action>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let focus_handle = self.list_focus_handle.clone();
        let tooltip_action = action.boxed_clone();
        ToolWindowHeader::button(id, icon)
            .aria_label(title)
            .tab_index(0isize)
            .tooltip(move |_, cx| {
                Tooltip::for_action_in(title, tooltip_action.as_ref(), &focus_handle, cx)
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                // The actions of the list are handled where the list has the focus.
                this.list_focus_handle.focus(window, cx);
                window.dispatch_action(action.boxed_clone(), cx);
            }))
    }

    fn menu_button(
        &self,
        id: &'static str,
        icon: IconName,
        title: &'static str,
        build: fn(WeakEntity<Self>, &mut Window, &mut App) -> Option<Entity<ContextMenu>>,
        handle: PopoverMenuHandle<ContextMenu>,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        PopoverMenu::new(SharedString::from(format!("{id}-menu")))
            .trigger_with_tooltip(
                ToolWindowHeader::button(id, icon)
                    .aria_label(title)
                    .tab_index(0isize),
                Tooltip::text(title),
            )
            .menu(move |window, cx| build(this.clone(), window, cx))
            .with_handle(handle)
            .anchor(Anchor::TopLeft)
    }

    /// Puts the menu into the list, so that its actions reach the selected row.
    fn list_menu(
        this: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
        build: impl FnOnce(ContextMenu) -> ContextMenu,
    ) -> Option<Entity<ContextMenu>> {
        let focus_handle = this
            .read_with(cx, |this, _| this.list_focus_handle.clone())
            .log_err()?;
        Some(ContextMenu::build(window, cx, |menu, _, _| {
            build(menu.context(focus_handle))
        }))
    }

    fn changelists_menu(
        this: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let (has_list, is_list) = this
            .read_with(cx, |this, _| {
                (
                    this.selected_list().is_some(),
                    matches!(this.selected_rows().as_slice(), [Row::List(_)]),
                )
            })
            .log_err()?;
        Self::list_menu(&this, window, cx, |menu| {
            menu.action("New Changelist…", Box::new(NewChangelist))
                .action_disabled_when(!is_list, "Edit Changelist…", Box::new(RenameSelected))
                .action_disabled_when(!is_list, "Delete Changelist", Box::new(DeleteSelected))
                .action_disabled_when(
                    !has_list,
                    "Set Active Changelist",
                    Box::new(SetActiveChangelist),
                )
                .action_disabled_when(
                    !has_list,
                    "Move to Another Changelist…",
                    Box::new(MoveToChangelist),
                )
        })
    }

    fn patches_menu(
        this: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let has_files = this
            .read_with(cx, |this, cx| !this.selected_paths(cx).is_empty())
            .log_err()?;
        Self::list_menu(&this, window, cx, |menu| {
            menu.action_disabled_when(
                !has_files,
                "Create Patch from Local Changes…",
                Box::new(CreatePatch),
            )
            .action("Apply Patch…", Box::new(ApplyPatch))
            .action(
                "Apply Patch from Clipboard…",
                Box::new(ApplyPatchFromClipboard),
            )
            .separator()
            .action("Import Patches to the Shelf…", Box::new(ImportPatches))
        })
    }

    pub(super) fn view_options_menu(
        this: WeakEntity<Self>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>> {
        let (is_shelf, grouping, shows_unshelved) = this
            .read_with(cx, |this, _| {
                let is_shelf = this.tab == PanelTab::Shelf;
                (
                    is_shelf,
                    if is_shelf {
                        this.messages.shelf_grouping()
                    } else {
                        this.messages.grouping()
                    },
                    this.messages.shows_unshelved(),
                )
            })
            .log_err()?;
        Some(ContextMenu::build(window, cx, move |menu, _, _| {
            let menu = if is_shelf {
                let this = this.clone();
                menu.header("Show").toggleable_entry(
                    "Already Unshelved",
                    shows_unshelved,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        this.update(cx, |this, cx| {
                            this.messages.set_shows_unshelved(!shows_unshelved);
                            this.collapsed.remove(SHELVED_BEFORE);
                            this.save_messages_later(cx);
                            this.rebuild_rows(cx);
                        })
                        .log_err();
                    },
                )
            } else {
                menu
            };
            let choices = [
                (
                    "Directory",
                    grouping.by_folder,
                    Grouping {
                        by_folder: !grouping.by_folder,
                        ..grouping
                    },
                ),
                (
                    "Module",
                    grouping.by_module,
                    Grouping {
                        by_module: !grouping.by_module,
                        ..grouping
                    },
                ),
                (
                    "Repository",
                    grouping.by_repository,
                    Grouping {
                        by_repository: !grouping.by_repository,
                        ..grouping
                    },
                ),
            ];
            choices
                .into_iter()
                .fold(menu.header("Group By"), |menu, (label, is_on, new)| {
                    let this = this.clone();
                    menu.toggleable_entry(label, is_on, IconPosition::Start, None, move |_, cx| {
                        this.update(cx, |this, cx| this.set_grouping(new, cx))
                            .log_err();
                    })
                })
        }))
    }

    pub(crate) fn set_grouping(&mut self, grouping: Grouping, cx: &mut Context<Self>) {
        if self.tab == PanelTab::Shelf {
            self.messages.set_shelf_grouping(grouping);
        } else {
            self.messages.set_grouping(grouping);
        }
        self.save_messages_later(cx);
        self.rebuild_rows(cx);
    }

    pub(super) fn show_view_options(
        &mut self,
        _: &ShowViewOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let button = (self.tab != PanelTab::Stash).then(|| self.view_options_button.clone());
        self.open_menu_of_button(button, Self::view_options_menu, window, cx);
    }

    pub(super) fn expand_all(&mut self, _: &ExpandAll, _: &mut Window, cx: &mut Context<Self>) {
        self.collapsed.clear();
        if self.tab == PanelTab::Shelf {
            self.expanded_shelves = self
                .changes
                .read(cx)
                .shelved()
                .iter()
                .map(|list| list.file.clone())
                .collect();
        }
        self.rebuild_rows(cx);
    }

    /// Closes everything below the changelists, and the changelists stay open like in a JetBrains
    /// IDE when they are the only thing left.
    pub(super) fn collapse_all(&mut self, _: &CollapseAll, _: &mut Window, cx: &mut Context<Self>) {
        self.expanded.clear();
        self.expanded_shelves.clear();
        let closed: Vec<String> = self
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::List(id) => Some(id.clone()),
                Row::Group(group) => Some(group.to_string()),
                Row::Folder { key, .. } | Row::ShelvedFolder { key, .. } => {
                    Some(super::tree::collapse_key(key))
                }
                _ => None,
            })
            .collect();
        self.collapsed.extend(closed);
        self.rebuild_rows(cx);
    }
}
