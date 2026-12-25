//! The header of the Project tool window, with the actions of the one in a JetBrains IDE.

use std::sync::Arc;

use fs::Fs;
use gpui::{
    Action, Anchor, App, Context, Entity, KeyDownEvent, MouseButton, MouseDownEvent, Window,
};
use project::{ProjectEntryId, WorktreeId};
use settings::{
    ProjectPanelSettingsContent, ProjectPanelSortMode, ProjectPanelSortOrder, ProjectPanelTimeSort,
    Settings as _, update_settings_file,
};
use ui::{ContextMenu, Metrics, PopoverMenu, ToolWindowHeader, Tooltip, prelude::*};
use util::ResultExt as _;
use workspace::{CloseActiveDock, PreviewTabsSettings, RevealInProjectPanel, SelectedEntry};

use crate::{
    CollapseAllEntries, ExpandSelectedEntryAndChildren, FocusHeader, ProjectPanel,
    ToggleHideGitIgnore, ToggleHideHidden, feather_views::ProjectView,
    project_panel_settings::ProjectPanelSettings,
};

/// The group of the whole tool window: the actions show while the pointer is over it.
pub(crate) const WINDOW_GROUP: &str = "project-tool-window";

/// The choices of "Sort By" as a JetBrains IDE names them: the order of the names, or the time.
const SORT_BY: [(ProjectPanelSortOrder, ProjectPanelTimeSort, &str); 7] = [
    (
        ProjectPanelSortOrder::Default,
        ProjectPanelTimeSort::Off,
        "Name",
    ),
    (
        ProjectPanelSortOrder::Extension,
        ProjectPanelTimeSort::Off,
        "Type",
    ),
    (
        ProjectPanelSortOrder::Default,
        ProjectPanelTimeSort::NewestFirst,
        "Modification Time (Newest First)",
    ),
    (
        ProjectPanelSortOrder::Default,
        ProjectPanelTimeSort::OldestFirst,
        "Modification Time (Oldest First)",
    ),
    (
        ProjectPanelSortOrder::Upper,
        ProjectPanelTimeSort::Off,
        "Name, Uppercase First",
    ),
    (
        ProjectPanelSortOrder::Lower,
        ProjectPanelTimeSort::Off,
        "Name, Lowercase First",
    ),
    (
        ProjectPanelSortOrder::Unicode,
        ProjectPanelTimeSort::Off,
        "Name, Unicode Order",
    ),
];

fn update_panel_settings(
    fs: Arc<dyn Fs>,
    cx: &App,
    update: impl FnOnce(&mut ProjectPanelSettingsContent) + Send + 'static,
) {
    update_settings_file(fs, cx, move |settings, _| {
        update(settings.project_panel.get_or_insert_default())
    });
}

fn options_menu(
    fs: Arc<dyn Fs>,
    focus_handle: gpui::FocusHandle,
    panel_id: gpui::EntityId,
    window: &mut Window,
    cx: &mut App,
) -> Entity<ContextMenu> {
    let settings = *ProjectPanelSettings::get_global(cx);
    ContextMenu::build(window, cx, move |menu, window, cx| {
        let toggle = |menu: ContextMenu,
                      label: &'static str,
                      is_on: bool,
                      action: Option<Box<dyn Action>>,
                      write: fn(&mut ProjectPanelSettingsContent, bool)| {
            let fs = fs.clone();
            menu.toggleable_entry(label, is_on, IconPosition::Start, action, move |_, cx| {
                update_panel_settings(fs.clone(), cx, move |settings| write(settings, !is_on));
            })
        };

        let menu = menu.context(focus_handle);
        let preview_tabs = PreviewTabsSettings::get_global(cx);
        let is_preview_on = preview_tabs.enabled && preview_tabs.enable_preview_from_project_panel;
        let menu = toggle(
            menu,
            "Open Files with Single Click",
            settings.open_files_with_single_click,
            None,
            |settings, is_on| settings.open_files_with_single_click = Some(is_on),
        );
        let preview_fs = fs.clone();
        let menu = menu.toggleable_entry(
            "Enable Preview Tab",
            is_preview_on,
            IconPosition::Start,
            None,
            move |_, cx| {
                update_settings_file(preview_fs.clone(), cx, move |settings, _| {
                    let preview_tabs = settings.preview_tabs.get_or_insert_default();
                    preview_tabs.enabled = Some(!is_preview_on);
                    preview_tabs.enable_preview_from_project_panel = Some(!is_preview_on);
                });
            },
        );
        let menu = toggle(
            menu,
            "Always Select Opened File",
            settings.auto_reveal_entries,
            None,
            |settings, is_on| settings.auto_reveal_entries = Some(is_on),
        )
        .separator();
        // Feather: the options of a JetBrains IDE.
        let menu = toggle(
            menu,
            "Compact Middle Directories",
            settings.auto_fold_dirs,
            None,
            |settings, is_on| settings.auto_fold_dirs = Some(is_on),
        );
        let menu = toggle(
            menu,
            "Hide Ignored Files",
            settings.hide_gitignore,
            Some(ToggleHideGitIgnore.boxed_clone()),
            |settings, is_on| settings.hide_gitignore = Some(is_on),
        );
        let menu = toggle(
            menu,
            "Hide Hidden Files",
            settings.hide_hidden,
            Some(ToggleHideHidden.boxed_clone()),
            |settings, is_on| settings.hide_hidden = Some(is_on),
        );
        let menu = toggle(
            menu,
            "External Libraries",
            settings.external_libraries,
            None,
            |settings, is_on| settings.external_libraries = Some(is_on),
        );
        let menu = toggle(
            menu,
            "Scratches and Consoles",
            settings.scratches_and_consoles,
            None,
            |settings, is_on| settings.scratches_and_consoles = Some(is_on),
        )
        .separator();

        let order_fs = fs.clone();
        let menu = menu.submenu("Sort By", move |mut menu, _, _| {
            for (order, time, label) in SORT_BY {
                let fs = order_fs.clone();
                let is_chosen = settings.sort_by_time == time
                    && (time != ProjectPanelTimeSort::Off || settings.sort_order == order);
                menu = menu.toggleable_entry(
                    label,
                    is_chosen,
                    IconPosition::Start,
                    None,
                    move |_, cx| {
                        update_panel_settings(fs.clone(), cx, move |settings| {
                            settings.sort_order = Some(order);
                            settings.sort_by_time = Some(time);
                        });
                    },
                );
            }
            menu
        });
        let menu = toggle(
            menu,
            "Folders Always on Top",
            settings.sort_mode == ProjectPanelSortMode::DirectoriesFirst,
            None,
            |settings, is_on| {
                settings.sort_mode = Some(if is_on {
                    ProjectPanelSortMode::DirectoriesFirst
                } else {
                    ProjectPanelSortMode::Mixed
                })
            },
        );
        // View Mode, Move to, Resize and Hide, as every tool window has them.
        workspace::add_tool_window_entries(menu.separator(), panel_id, window, cx)
    })
}

impl ProjectPanel {
    /// What a single click does to a file that it does not open.
    pub(crate) fn select_clicked(
        &mut self,
        entry_id: ProjectEntryId,
        worktree_id: WorktreeId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked_entries.clear();
        self.selection = Some(SelectedEntry {
            worktree_id,
            entry_id,
        });
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// The entry of the file in the active tab, when the tree can show it.
    fn opened_entry(&self, cx: &App) -> Option<ProjectEntryId> {
        let project = self.project.read(cx);
        let entry_id = project.active_entry()?;
        project
            .worktree_for_entry(entry_id, cx)?
            .read(cx)
            .is_visible()
            .then_some(entry_id)
    }

    fn select_opened_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry_id) = self.opened_entry(cx) else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        self.reveal_entry(self.project.clone(), entry_id, false, window, cx)
            .log_err();
    }

    fn hide_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The workspace closes the dock that has the focus.
        window.focus(&self.focus_handle, cx);
        window.dispatch_action(CloseActiveDock.boxed_clone(), cx);
    }

    pub(crate) fn focus_header(
        &mut self,
        _: &FocusHeader,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.header_focus_handle, cx);
        self.move_header_focus(true, window, cx);
        if self.header_focus_handle.is_focused(window) {
            window.focus(&self.focus_handle, cx);
        }
    }

    /// Moves to the next or the previous action, and stays where it is at the ends.
    fn move_header_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        let is_in_header = window
            .focused(cx)
            .is_some_and(|handle| self.header_focus_handle.contains(&handle, window));
        if !is_in_header && let Some(previous) = previous {
            window.focus(&previous, cx);
        }
    }

    fn header_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.options_menu_handle.is_deployed() || self.feather.view_menu_handle.is_deployed() {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        match event.keystroke.key.as_str() {
            "tab" if modifiers.shift => self.move_header_focus(false, window, cx),
            _ if modifiers.modified() => return,
            "right" => self.move_header_focus(true, window, cx),
            "left" => self.move_header_focus(false, window, cx),
            "tab" | "down" | "escape" => window.focus(&self.focus_handle, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(crate) fn render_header(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let shows_actions = self.focus_handle.contains_focused(window, cx)
            || self.header_focus_handle.contains_focused(window, cx)
            || self.options_menu_handle.is_deployed()
            || self.feather.view_menu_handle.is_deployed()
            || self.context_menu.is_some();
        let has_entries = !self.state.visible_entries.is_empty();
        let in_own_window = self
            .workspace
            .upgrade()
            .is_some_and(|workspace| workspace.read(cx).own_tool_window().is_some());
        let view = self.feather.view;
        let focus_handle = self.focus_handle.clone();
        let button = |id: &'static str,
                      icon: IconName,
                      label: &'static str,
                      action: Box<dyn Action>,
                      is_enabled: bool| {
            let focus_handle = focus_handle.clone();
            ToolWindowHeader::button(id, icon)
                .aria_label(label)
                .tab_index(0isize)
                .disabled(!is_enabled)
                .tooltip(move |_, cx| Tooltip::for_action_in(label, &*action, &focus_handle, cx))
        };

        // The buttons show while the tool window is used or the pointer is over it.
        let on_hover = |button: IconButton| match shows_actions {
            true => button,
            false => button.visible_on_hover(WINDOW_GROUP),
        };
        // These give way in a narrow tool window. The keys and the menu of a folder have them.
        let select_opened = on_hover(
            button(
                "select-opened-file",
                IconName::Crosshair,
                "Select Opened File",
                RevealInProjectPanel::default().boxed_clone(),
                self.opened_entry(cx).is_some(),
            )
            .on_click(cx.listener(|this, _, window, cx| this.select_opened_file(window, cx))),
        );
        // Feather: a view with a longer name has no room for all buttons beside it, and keeps
        // those that mean something there.
        let expand_selected = (view == ProjectView::Project).then(|| {
            on_hover(
                button(
                    "expand-selected",
                    IconName::ExpandVertical,
                    "Expand Selected",
                    ExpandSelectedEntryAndChildren.boxed_clone(),
                    has_entries && self.selection.is_some(),
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.expand_selected_entry_and_children(
                        &ExpandSelectedEntryAndChildren,
                        window,
                        cx,
                    )
                })),
            )
        });
        let collapse_all = (!view.expands_everything()).then(|| {
            on_hover(
                button(
                    "collapse-all",
                    IconName::ListCollapse,
                    "Collapse All",
                    CollapseAllEntries.boxed_clone(),
                    has_entries,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.collapse_all_entries(&CollapseAllEntries, window, cx)
                })),
            )
        });

        let actions = h_flex()
            .flex_none()
            .gap(Metrics::get(cx).action_gap.rems())
            .when(!shows_actions, |this| this.visible_on_hover(WINDOW_GROUP))
            .child(
                PopoverMenu::new("project-options-menu")
                    .with_handle(self.options_menu_handle.clone())
                    .trigger_with_tooltip(
                        ToolWindowHeader::button("project-options", IconName::Settings)
                            .aria_label("Options")
                            .tab_index(0isize),
                        Tooltip::text("Options"),
                    )
                    .anchor(Anchor::TopRight)
                    .menu({
                        let fs = self.fs.clone();
                        let focus_handle = self.focus_handle.clone();
                        let panel_id = cx.entity_id();
                        move |window, cx| {
                            Some(options_menu(
                                fs.clone(),
                                focus_handle.clone(),
                                panel_id,
                                window,
                                cx,
                            ))
                        }
                    }),
            )
            // In a window of its own the title bar minimizes and closes it.
            .when(!in_own_window, |this| {
                this.child(
                    button(
                        "hide-project",
                        IconName::Dash,
                        "Hide",
                        CloseActiveDock.boxed_clone(),
                        true,
                    )
                    .on_click(cx.listener(|this, _, window, cx| this.hide_window(window, cx))),
                )
            });

        div()
            .debug_selector(|| "project-panel-header".into())
            .flex_none()
            .w_full()
            .track_focus(&self.header_focus_handle)
            .tab_group()
            .on_key_down(cx.listener(Self::header_key_down))
            // A click on the header makes the tool window the active one.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    window.prevent_default();
                }),
            )
            .child(
                ToolWindowHeader::new("project-panel-header")
                    // The title is the switcher of the views.
                    .child(
                        div()
                            .min_w_0()
                            .pr(Metrics::get(cx).row_icon_gap.rems())
                            .child(self.render_view_switcher(cx)),
                    )
                    .minor_action(select_opened)
                    .map(|header| match expand_selected {
                        Some(button) => header.minor_action(button),
                        None => header,
                    })
                    .map(|header| match collapse_all {
                        Some(button) => header.minor_action(button),
                        None => header,
                    })
                    .action(actions),
            )
    }
}
