//! The stashes of the active repository, as a tab of the Commit window, and the dialog that makes
//! a new one.

use crate::{
    commit_view::{CommitView, CommitViewOptions},
    feather_fields_modal::{FieldsModal, ModalField, open_after_menu},
    feather_git_actions::{Finished, GitActions, ask, save_unsaved_files},
    feather_git_window::git_actions,
    feather_history::tab_stops,
    git_timestamp::format_git_timestamp,
};
use anyhow::Result;
use collections::{HashMap, HashSet};
use editor::Editor;
use file_icons::FileIcons;
use git::{
    normalize_branch_name,
    repository::{NewStash, StashedFile, UnstashOutcome},
    stash::StashEntry,
};
use gpui::{
    Action, Anchor, AnyElement, App, ClickEvent, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, MouseButton, MouseDownEvent, Pixels, Point, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, WeakEntity, Window, actions, anchored,
    deferred, point, px, uniform_list,
};
use menu::{Cancel, Confirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::{
    Project,
    git_store::{GitStoreEvent, Repository, RepositoryEvent},
};
use std::ops::Range;
use time::OffsetDateTime;
use ui::{
    Checkbox, ContextMenu, Disclosure, Metrics, ToolWindowHeader, Tooltip, WithScrollbar as _,
    field_shape, focus_ring_color, prelude::*,
};
use util::ResultExt as _;
use workspace::{ModalView, Workspace};

#[cfg(test)]
mod tests;

actions!(
    git,
    [
        /// Puts the changes of the selected stash into the files and deletes the stash.
        PopStash,
        /// Puts the changes of the selected stash into the files and keeps the stash.
        ApplyStash,
        /// Creates a branch from the selected stash.
        UnstashAs,
        /// Deletes the selected stash.
        DropStash,
        /// Deletes all stashes.
        ClearStashes,
        /// Puts the uncommitted changes into a new stash.
        StashChanges,
        /// Opens the selected stash.
        ExpandStash,
        /// Closes the selected stash.
        CollapseStash,
        /// Shows what can be done with the selected stash.
        OpenStashMenu,
    ]
);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Row {
    Stash(String),
    File { stash: String, index: usize },
    Note { stash: String, text: SharedString },
}

impl Row {
    fn stash(&self) -> &str {
        match self {
            Self::Stash(stash) | Self::File { stash, .. } | Self::Note { stash, .. } => stash,
        }
    }
}

struct OpenMenu {
    menu: Entity<ContextMenu>,
    position: Point<Pixels>,
    _subscription: Subscription,
}

pub struct StashTab {
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    actions: Entity<GitActions>,
    focus_handle: FocusHandle,
    scroll_handle: UniformListScrollHandle,
    entries: Vec<StashEntry>,
    rows: Vec<Row>,
    selected: Option<usize>,
    /// Stashes by the hash of their commit, because their numbers change.
    expanded: HashSet<String>,
    files: HashMap<String, Result<Vec<StashedFile>, SharedString>>,
    menu: Option<OpenMenu>,
    _subscriptions: [Subscription; 2],
}

impl StashTab {
    pub fn new(
        project: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let git_store = project.read(cx).git_store().clone();
        let subscription = cx.subscribe(&git_store, |this, _, event, cx| match event {
            GitStoreEvent::ActiveRepositoryChanged(_) => {
                this.expanded.clear();
                this.files.clear();
                this.selected = None;
                this.reload(cx);
            }
            GitStoreEvent::RepositoryUpdated(_, RepositoryEvent::StashEntriesChanged, true) => {
                this.reload(cx);
            }
            _ => {}
        });
        let actions = cx.new(|cx| GitActions::new(project.clone(), workspace.clone(), cx));
        let observation = cx.observe(&actions, |_, _, cx| cx.notify());
        let mut this = Self {
            project,
            workspace,
            actions,
            focus_handle: cx.focus_handle(),
            scroll_handle: UniformListScrollHandle::new(),
            entries: Vec::new(),
            rows: Vec::new(),
            selected: None,
            expanded: HashSet::default(),
            files: HashMap::default(),
            menu: None,
            _subscriptions: [subscription, observation],
        };
        this.reload(cx);
        this
    }

    pub fn count(&self) -> usize {
        self.entries.len()
    }

    fn repository(&self, cx: &App) -> Option<Entity<Repository>> {
        self.project.read(cx).active_repository(cx)
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.entries = self
            .repository(cx)
            .map(|repository| repository.read(cx).cached_stash().entries.to_vec())
            .unwrap_or_default();
        let entries = &self.entries;
        let is_there = |sha: &String| entries.iter().any(|entry| entry.oid.to_string() == *sha);
        self.expanded.retain(is_there);
        self.files.retain(|sha, _| is_there(sha));
        self.rebuild_rows(cx);
    }

    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let selected_row = self.selected_row().cloned();
        let mut rows = Vec::new();
        for entry in &self.entries {
            let stash = entry.oid.to_string();
            rows.push(Row::Stash(stash.clone()));
            if !self.expanded.contains(&stash) {
                continue;
            }
            match self.files.get(&stash) {
                Some(Ok(files)) => rows.extend((0..files.len()).map(|index| Row::File {
                    stash: stash.clone(),
                    index,
                })),
                Some(Err(error)) => rows.push(Row::Note {
                    stash,
                    text: error.clone(),
                }),
                None => rows.push(Row::Note {
                    stash,
                    text: "Loading…".into(),
                }),
            }
        }
        self.rows = rows;
        self.selected = selected_row
            .and_then(|selected| self.rows.iter().position(|row| *row == selected))
            .or_else(|| {
                let last = self.rows.len().checked_sub(1)?;
                self.selected.map(|selected| selected.min(last))
            });
        cx.notify();
    }

    fn selected_row(&self) -> Option<&Row> {
        self.rows.get(self.selected?)
    }

    fn entry(&self, stash: &str) -> Option<&StashEntry> {
        self.entries
            .iter()
            .find(|entry| entry.oid.to_string() == stash)
    }

    fn selected_entry(&self) -> Option<&StashEntry> {
        self.entry(self.selected_row()?.stash())
    }

    fn file(&self, stash: &str, index: usize) -> Option<&StashedFile> {
        self.files.get(stash)?.as_ref().ok()?.get(index)
    }

    pub(crate) fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(last) = self.rows.len().checked_sub(1) else {
            return;
        };
        let row = row.min(last);
        self.selected = Some(row);
        self.scroll_handle
            .scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(crate) fn set_open(&mut self, stash: &str, is_open: bool, cx: &mut Context<Self>) {
        if is_open {
            self.expanded.insert(stash.to_string());
            self.load_files(stash.to_string(), cx);
        } else {
            self.expanded.remove(stash);
        }
        self.rebuild_rows(cx);
    }

    fn load_files(&mut self, stash: String, cx: &mut Context<Self>) {
        if matches!(self.files.get(&stash), Some(Ok(_))) {
            return;
        }
        let Some(repository) = self.repository(cx) else {
            return;
        };
        let files = repository.update(cx, |repository, cx| {
            let stash = stash.clone();
            repository.feather_question(
                |git, environment| async move { git.stashed_files(&stash, &environment).await },
                cx,
            )
        });
        cx.spawn(async move |this, cx| {
            let files = files.await.map_err(|error| error.to_string().into());
            this.update(cx, |this, cx| {
                this.files.insert(stash, files);
                this.rebuild_rows(cx);
            })
            .ok();
        })
        .detach();
    }

    fn expand_selected(&mut self, _: &ExpandStash, _: &mut Window, cx: &mut Context<Self>) {
        let Some(selected) = self.selected else {
            return;
        };
        match self.rows.get(selected).cloned() {
            Some(Row::Stash(stash)) if !self.expanded.contains(&stash) => {
                self.set_open(&stash, true, cx);
            }
            _ => self.select(selected + 1, cx),
        }
    }

    fn collapse_selected(&mut self, _: &CollapseStash, _: &mut Window, cx: &mut Context<Self>) {
        let Some(stash) = self.selected_row().map(|row| row.stash().to_string()) else {
            return;
        };
        self.set_open(&stash, false, cx);
        let row = self
            .rows
            .iter()
            .position(|row| matches!(row, Row::Stash(sha) if *sha == stash));
        if let Some(row) = row {
            self.select(row, cx);
        }
    }

    /// Opens the difference of the selected file, or of the whole stash.
    fn show_difference(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(row), Some(entry), Some(repository)) = (
            self.selected_row(),
            self.selected_entry(),
            self.repository(cx),
        ) else {
            return;
        };
        let file_filter = match row {
            Row::File { stash, index } => self.file(stash, *index).map(|file| file.path.clone()),
            _ => None,
        };
        CommitView::open(
            entry.oid.to_string(),
            repository.downgrade(),
            self.workspace.clone(),
            CommitViewOptions {
                stash: Some(entry.index),
                file_filter,
                ..Default::default()
            },
            window,
            cx,
        );
    }

    fn take_selected(&mut self, removes_it: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(entry), Some(repository)) = (self.selected_entry(), self.repository(cx)) else {
            return;
        };
        let sha = entry.oid.to_string();
        let message = entry.message.clone();
        self.actions.update(cx, |actions, cx| {
            actions.take_stash(sha, message, removes_it, repository, window, cx);
        });
    }

    fn unstash_as(&mut self, _: &UnstashAs, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(entry), Some(repository)) = (self.selected_entry(), self.repository(cx)) else {
            return;
        };
        let sha = entry.oid.to_string();
        let title = format!("Unstash \"{}\" As", entry.message);
        let actions = self.actions.downgrade();
        open_after_menu(
            self.workspace.clone(),
            move |workspace, window, cx| {
                workspace.toggle_modal(window, cx, |window, cx| {
                    FieldsModal::new(
                        title,
                        vec![ModalField {
                            label: "As new branch",
                            placeholder: "feature/name",
                            initial_text: String::new(),
                        }],
                        vec!["Unstash"],
                        move |texts, _, window, cx| {
                            let branch =
                                normalize_branch_name(texts.first().map_or("", String::as_str));
                            anyhow::ensure!(!branch.is_empty(), "Enter a name");
                            actions.update(cx, |actions, cx| {
                                actions.branch_from_stash(
                                    sha.clone(),
                                    branch,
                                    repository.clone(),
                                    window,
                                    cx,
                                );
                            })
                        },
                        window,
                        cx,
                    )
                });
            },
            window,
            cx,
        );
    }

    fn drop_selected(&mut self, _: &DropStash, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(entry), Some(repository)) = (self.selected_entry(), self.repository(cx)) else {
            return;
        };
        let sha = entry.oid.to_string();
        let name = format!("stash@{{{}}}", entry.index);
        let message = entry.message.clone();
        self.actions.update(cx, |actions, cx| {
            actions.drop_stash(sha, name, message, repository, window, cx);
        });
    }

    fn clear(&mut self, _: &ClearStashes, window: &mut Window, cx: &mut Context<Self>) {
        let Some(repository) = self.repository(cx) else {
            return;
        };
        let stashes = self
            .entries
            .iter()
            .map(|entry| entry.oid.to_string())
            .collect();
        self.actions.update(cx, |actions, cx| {
            actions.clear_stashes(stashes, repository, window, cx);
        });
    }

    fn stash_changes(&mut self, _: &StashChanges, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        open_after_menu(
            workspace,
            |workspace, window, cx| open_stash_dialog(workspace, window, cx),
            window,
            cx,
        );
    }

    // Menu

    fn build_menu(&self, window: &mut Window, cx: &mut Context<Self>) -> Entity<ContextMenu> {
        let focus_handle = self.focus_handle.clone();
        ContextMenu::build(window, cx, move |menu, _, _| {
            menu.context(focus_handle)
                .action("Pop", PopStash.boxed_clone())
                .action("Apply", ApplyStash.boxed_clone())
                .action("Unstash As…", UnstashAs.boxed_clone())
                .action("Drop", DropStash.boxed_clone())
                .action("Clear", ClearStashes.boxed_clone())
                .separator()
                .action("Show Diff", Confirm.boxed_clone())
        })
    }

    fn open_menu(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_entry().is_none() {
            return;
        }
        let menu = self.build_menu(window, cx);
        let focus_handle = menu.focus_handle(cx);
        window.defer(cx, move |window, cx| window.focus(&focus_handle, cx));
        let subscription =
            cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
                if menu.focus_handle(cx).contains_focused(window, cx) {
                    this.focus_handle.focus(window, cx);
                }
                this.menu = None;
                cx.notify();
            });
        self.menu = Some(OpenMenu {
            menu,
            position,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn open_menu_of_selected(
        &mut self,
        _: &OpenStashMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = {
            let state = self.scroll_handle.0.borrow();
            let bounds = state.base_handle.bounds();
            let row_height = Metrics::get(cx)
                .row_height
                .rems()
                .to_pixels(window.rem_size());
            let row = self.selected.unwrap_or(0) as f32;
            let y = bounds.origin.y + state.base_handle.offset().y + row_height * (row + 1.);
            point(
                bounds.origin.x + px(24.),
                y.max(bounds.origin.y).min(bounds.bottom()),
            )
        };
        self.open_menu(position, window, cx);
    }

    // Drawing

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_selection = self.selected_entry().is_some();
        let has_stashes = !self.entries.is_empty();
        let button = |id: &'static str,
                      icon: IconName,
                      title: &'static str,
                      is_enabled: bool,
                      action: Box<dyn Action>| {
            let focus_handle = self.focus_handle.clone();
            let tooltip_action = action.boxed_clone();
            ToolWindowHeader::button(id, icon)
                .aria_label(title)
                .tab_index(0isize)
                .disabled(!is_enabled)
                .tooltip(move |_, cx| {
                    Tooltip::for_action_in(title, tooltip_action.as_ref(), &focus_handle, cx)
                })
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.focus_handle.focus(window, cx);
                    window.dispatch_action(action.boxed_clone(), cx);
                }))
        };
        h_flex()
            .id("stash-toolbar")
            .flex_none()
            .w_full()
            .px(Metrics::get(cx).header_inset.rems())
            .gap_0p5()
            .border_b_1()
            .border_color(cx.theme().colors().border_variant)
            .child(button(
                "stash-create",
                IconName::Plus,
                "Stash Changes…",
                true,
                StashChanges.boxed_clone(),
            ))
            .child(button(
                "stash-show-diff",
                IconName::Diff,
                "Show Diff",
                has_selection,
                Confirm.boxed_clone(),
            ))
            .child(button(
                "stash-branch",
                IconName::GitBranchPlus,
                "Unstash As…",
                has_selection,
                UnstashAs.boxed_clone(),
            ))
            .child(button(
                "stash-drop",
                IconName::Trash,
                "Drop",
                has_selection,
                DropStash.boxed_clone(),
            ))
            .child(button(
                "stash-clear",
                IconName::ListX,
                "Clear",
                has_stashes,
                ClearStashes.boxed_clone(),
            ))
    }

    fn render_row(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let row = self.rows.get(index)?;
        let is_selected = self.selected == Some(index);
        let is_focused = is_selected && self.focus_handle.is_focused(window);
        let metrics = Metrics::get(cx);
        let colors = cx.theme().colors();
        let (hover, selection) = (colors.element_hover, colors.element_selected);
        let (disclosure, level) = match row {
            Row::Stash(stash) => {
                let is_open = self.expanded.contains(stash);
                let stash = stash.clone();
                let disclosure = Disclosure::new(("stash-disclosure", index), is_open).on_click(
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_open(&stash, !is_open, cx);
                    }),
                );
                (disclosure.into_any_element(), 0.)
            }
            _ => (div().w(rems_from_px(20_f32)).into_any_element(), 1.),
        };
        // The disclosure has its icon that far inside of it.
        let left = metrics.tree_inset.rems().0 - rems_from_px(4_f32).0
            + level * metrics.tree_indent.rems().0;
        Some(
            h_flex()
                .id(("stash-row", index))
                .w_full()
                .h(metrics.row_height.rems())
                .pl(rems(left))
                .pr_2()
                .gap(metrics.row_icon_gap.rems())
                .when(is_selected, |this| this.bg(selection))
                .when(!is_selected, |this| this.hover(|style| style.bg(hover)))
                .border_1()
                .border_color(if is_focused {
                    focus_ring_color(cx)
                } else {
                    gpui::transparent_black()
                })
                .child(disclosure)
                .child(self.render_row_content(row, cx))
                .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    this.select(index, cx);
                    this.focus_handle.focus(window, cx);
                    if event.click_count() > 1 {
                        this.show_difference(&Confirm, window, cx);
                    }
                }))
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.select(index, cx);
                        this.open_menu(event.position, window, cx);
                    }),
                )
                .into_any_element(),
        )
    }

    fn render_row_content(&self, row: &Row, cx: &App) -> AnyElement {
        let small =
            |text: SharedString| Label::new(text).size(LabelSize::Small).color(Color::Muted);
        match row {
            Row::Stash(stash) => {
                let Some(entry) = self.entry(stash) else {
                    return div().into_any_element();
                };
                let date = OffsetDateTime::from_unix_timestamp(entry.timestamp)
                    .log_err()
                    .map(|date| {
                        format_git_timestamp(date, time_format::TimestampFormat::Relative, cx)
                    });
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Label::new(entry.message.clone()).truncate()),
                    )
                    .children(entry.branch.clone().map(|branch| {
                        h_flex()
                            .flex_none()
                            .max_w(relative(0.4))
                            .gap_1()
                            .child(
                                Icon::new(IconName::GitBranch)
                                    .size(IconSize::XSmall)
                                    .color(Color::Muted),
                            )
                            .child(small(branch.into()).truncate())
                    }))
                    .children(date.map(|date| small(date.into()).flex_none()))
                    .into_any_element()
            }
            Row::File { stash, index } => {
                let Some(file) = self.file(stash, *index) else {
                    return div().into_any_element();
                };
                let color = match file.status {
                    'A' => Color::Created,
                    'D' => Color::Deleted,
                    '?' => Color::Muted,
                    _ => Color::Modified,
                };
                let path = file.path.as_std_path();
                let folder = file
                    .path
                    .parent()
                    .map(|folder| folder.as_unix_str().to_string())
                    .filter(|folder| !folder.is_empty());
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(Metrics::get(cx).row_icon_gap.rems())
                    .children(FileIcons::get_icon(path, cx).map(|icon| {
                        div().flex_none().child(
                            Icon::from_path(icon)
                                .size(IconSize::Small)
                                .color(Color::Muted),
                        )
                    }))
                    // A name that is too long loses its middle, so that its end stays.
                    .child(
                        div()
                            .id("file-name")
                            .min_w_0()
                            .tooltip(ui::Tooltip::text(SharedString::from(
                                file.path.file_name().unwrap_or_default().to_string(),
                            )))
                            .child(
                                Label::new(file.path.file_name().unwrap_or_default().to_string())
                                    .color(color)
                                    .truncate_middle(),
                            ),
                    )
                    .children(folder.map(|folder| {
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(small(folder.into()).truncate_start())
                    }))
                    .into_any_element()
            }
            Row::Note { text, .. } => small(text.clone()).into_any_element(),
        }
    }

    fn render_buttons(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let is_disabled = self.selected_entry().is_none() || self.actions.read(cx).is_running();
        h_flex()
            .flex_none()
            .px(metrics.commit_message_inset_x.rems())
            .py(metrics.commit_message_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .border_t_1()
            .border_color(cx.theme().colors().border)
            .child(
                Button::new("pop-stash", "Pop")
                    .for_dialog()
                    .style(ButtonStyle::Filled)
                    .disabled(is_disabled)
                    .tab_index(0isize)
                    .tooltip(Tooltip::text(
                        "Put the changes into the files and delete the stash",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.take_selected(true, window, cx);
                    })),
            )
            .child(
                Button::new("apply-stash", "Apply")
                    .for_dialog()
                    .disabled(is_disabled)
                    .tab_index(0isize)
                    .tooltip(Tooltip::text(
                        "Put the changes into the files and keep the stash",
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.take_selected(false, window, cx);
                    })),
            )
    }

    #[cfg(test)]
    fn texts(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| match row {
                Row::Stash(stash) => self
                    .entry(stash)
                    .map(|entry| entry.message.clone())
                    .unwrap_or_default(),
                Row::File { stash, index } => self
                    .file(stash, *index)
                    .map(|file| format!("{} {}", file.status, file.path.as_unix_str()))
                    .unwrap_or_default(),
                Row::Note { text, .. } => text.to_string(),
            })
            .collect()
    }
}

impl Focusable for StashTab {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StashTab {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.rows.is_empty();
        v_flex()
            .id("stash-tab")
            .size_full()
            .min_h_0()
            .child(self.render_toolbar(cx))
            .child(
                v_flex()
                    .key_context("GitStashList")
                    .track_focus(&self.focus_handle.clone().tab_index(0).tab_stop(true))
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                        this.select(this.selected.map_or(0, |row| row + 1), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| {
                        this.select(this.selected.map_or(0, |row| row.saturating_sub(1)), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.select(0, cx)))
                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                        this.select(usize::MAX, cx);
                    }))
                    .on_action(cx.listener(Self::expand_selected))
                    .on_action(cx.listener(Self::collapse_selected))
                    .on_action(cx.listener(Self::show_difference))
                    .on_action(cx.listener(|this, _: &PopStash, window, cx| {
                        this.take_selected(true, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ApplyStash, window, cx| {
                        this.take_selected(false, window, cx);
                    }))
                    .on_action(cx.listener(Self::unstash_as))
                    .on_action(cx.listener(Self::drop_selected))
                    .on_action(cx.listener(Self::clear))
                    .on_action(cx.listener(Self::stash_changes))
                    .on_action(cx.listener(Self::open_menu_of_selected))
                    .when(is_empty, |this| {
                        this.child(
                            div()
                                .px(Metrics::get(cx).header_inset.rems())
                                .py_2()
                                .child(Label::new("There are no stashes.").color(Color::Muted)),
                        )
                    })
                    .child(
                        uniform_list(
                            "stash-rows",
                            self.rows.len(),
                            cx.processor(|this, range: Range<usize>, window, cx| {
                                range
                                    .filter_map(|index| this.render_row(index, window, cx))
                                    .collect()
                            }),
                        )
                        .track_scroll(&self.scroll_handle)
                        .size_full(),
                    )
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
            .child(self.render_buttons(cx))
            .children(self.menu.as_ref().map(|menu| {
                deferred(
                    anchored()
                        .position(menu.position)
                        .anchor(Anchor::TopLeft)
                        .child(menu.menu.clone()),
                )
                .with_priority(1)
            }))
    }
}

impl GitActions {
    fn take_stash(
        &mut self,
        sha: String,
        message: String,
        removes_it: bool,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        let (job, done) = if removes_it {
            ("stash_pop", "Popped")
        } else {
            ("stash_apply", "Applied")
        };
        self.perform(
            "unstash",
            repository,
            window,
            cx,
            async move |repository, cx| {
                save_unsaved_files(project, cx).await?;
                let outcome = repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            job,
                            Some("git stash".into()),
                            move |git, environment| async move {
                                git.take_stash(&sha, removes_it, &environment).await
                            },
                        )
                    })
                    .await?;
                repository.update(cx, |repository, cx| repository.rescan(cx));
                match outcome? {
                    UnstashOutcome::Restored => Finished::message(format!("{done} \"{message}\"")),
                    // The files show the conflicts, and the stash is only dropped by hand.
                    UnstashOutcome::Conflicts(files) => Finished::message(format!(
                        "\"{message}\" conflicts with {}. Resolve them, then drop the stash",
                        match files.len() {
                            1 => "1 file".to_string(),
                            count => format!("{count} files"),
                        }
                    )),
                }
            },
        );
    }

    fn branch_from_stash(
        &mut self,
        sha: String,
        branch: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        self.perform(
            "unstash",
            repository,
            window,
            cx,
            async move |repository, cx| {
                save_unsaved_files(project, cx).await?;
                let name = branch.clone();
                repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            // The name says that files change.
                            "feather_checkout_stash",
                            Some("git stash branch".into()),
                            move |git, environment| async move {
                                git.branch_from_stash(&sha, &branch, &environment).await
                            },
                        )
                    })
                    .await??;
                repository.update(cx, |repository, cx| repository.rescan(cx));
                Finished::message(format!("Unstashed as {name}"))
            },
        );
    }

    fn drop_stash(
        &mut self,
        sha: String,
        name: String,
        message: String,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.perform(
            "drop",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let title = format!("Remove Stash {name}?");
                let detail = format!(
                    "Do you want to remove {name}?\n\"{message}\"\n\nThis cannot be undone."
                );
                if !ask(&title, &detail, "Drop", cx).await? {
                    return Ok(Finished::Nothing);
                }
                repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            "feather_operation",
                            Some("git stash drop".into()),
                            move |git, environment| async move {
                                git.drop_stash(&sha, &environment).await
                            },
                        )
                    })
                    .await??;
                repository.update(cx, |repository, cx| repository.rescan(cx));
                Finished::message(format!("Dropped \"{message}\""))
            },
        );
    }

    fn clear_stashes(
        &mut self,
        stashes: Vec<String>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if stashes.is_empty() {
            return;
        }
        self.perform(
            "clear",
            repository,
            window,
            cx,
            async move |repository, cx| {
                let count = match stashes.len() {
                    1 => "1 stash".to_string(),
                    count => format!("{count} stashes"),
                };
                let detail = format!("{count} will be removed. This cannot be undone.");
                if !ask("Remove All Stashes?", &detail, "Clear", cx).await? {
                    return Ok(Finished::Nothing);
                }
                repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            "feather_operation",
                            Some("git stash clear".into()),
                            move |git, environment| async move {
                                git.clear_stashes(&stashes, &environment).await
                            },
                        )
                    })
                    .await??;
                repository.update(cx, |repository, cx| repository.rescan(cx));
                Finished::message(format!("Removed {count}"))
            },
        );
    }

    fn stash_changes(
        &mut self,
        stash: NewStash,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.project.clone();
        self.perform(
            "stash",
            repository,
            window,
            cx,
            async move |repository, cx| {
                save_unsaved_files(project, cx).await?;
                repository
                    .update(cx, |repository, _| {
                        repository.feather_job(
                            "stash_entries",
                            Some("git stash".into()),
                            move |git, environment| async move {
                                git.stash_changes(&stash, &environment).await
                            },
                        )
                    })
                    .await??;
                repository.update(cx, |repository, cx| repository.rescan(cx));
                Finished::message("Stashed the changes")
            },
        );
    }
}

/// Opens the dialog "Stash" for the active repository.
pub fn open_stash_dialog(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(repository) = workspace.project().read(cx).active_repository(cx) else {
        workspace.show_error("This project has no Git repository.", cx);
        return;
    };
    let Some(actions) = git_actions(workspace, cx) else {
        workspace.show_error("The Git window has not been loaded yet.", cx);
        return;
    };
    workspace.toggle_modal(window, cx, |window, cx| {
        StashDialog::new(actions, repository, window, cx)
    });
}

pub(crate) struct StashDialog {
    actions: Entity<GitActions>,
    repository: Entity<Repository>,
    editor: Entity<Editor>,
    keep_index: bool,
    include_untracked: bool,
}

impl StashDialog {
    fn new(
        actions: Entity<GitActions>,
        repository: Entity<Repository>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            actions,
            repository,
            editor: cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("Message", window, cx);
                editor
            }),
            keep_index: false,
            include_untracked: false,
        }
    }

    pub(crate) fn stash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stash = NewStash {
            message: self.editor.read(cx).text(cx),
            keep_index: self.keep_index,
            include_untracked: self.include_untracked,
        };
        let repository = self.repository.clone();
        cx.emit(DismissEvent);
        self.actions.update(cx, |actions, cx| {
            actions.stash_changes(stash, repository, window, cx);
        });
    }
}

impl EventEmitter<DismissEvent> for StashDialog {}
impl ModalView for StashDialog {}

impl Focusable for StashDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for StashDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = Metrics::get(cx);
        let focus_handle = self.editor.focus_handle(cx);
        let is_focused = focus_handle.is_focused(window);
        // A button can have the focus, and Enter or Space presses it.
        let option = |id: &'static str, label: &'static str, is_on: bool| {
            h_flex()
                .id(id)
                .tab_index(0)
                .gap(metrics.checkbox_gap.rems())
                .focus_visible(|style| style.border_color(focus_ring_color(cx)))
                .border_1()
                .border_color(gpui::transparent_black())
                .child(
                    Checkbox::new((id, 0usize), is_on.into())
                        .label(label)
                        .visualization_only(true),
                )
        };
        v_flex()
            .key_context("GitStashDialog")
            .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &Confirm, window, cx| {
                // Enter on a button presses that button and nothing else.
                if this.editor.focus_handle(cx).is_focused(window) {
                    this.stash(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .map(tab_stops)
            .elevation_3(cx)
            .w(rems(32.))
            .px(metrics.dialog_inset_x.rems())
            .py(metrics.dialog_inset_y.rems())
            .gap(metrics.dialog_button_gap.rems())
            .child(Headline::new("Stash").size(HeadlineSize::XSmall))
            .child(
                v_flex()
                    .gap(metrics.dialog_label_gap.rems())
                    .child(
                        Label::new("Message:")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        field_shape(
                            h_flex()
                                .track_focus(&focus_handle.tab_index(0).tab_stop(true))
                                .min_h(metrics.control_height.rems())
                                .px(metrics.control_inset.rems()),
                            is_focused,
                            cx,
                        )
                        .child(self.editor.clone()),
                    ),
            )
            .child(
                option("stash-keep-index", "Keep index", self.keep_index).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.keep_index = !this.keep_index;
                        cx.notify();
                    },
                )),
            )
            .child(
                option(
                    "stash-include-untracked",
                    "Include untracked",
                    self.include_untracked,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.include_untracked = !this.include_untracked;
                    cx.notify();
                })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(metrics.dialog_button_gap.rems())
                    .child(
                        Button::new("cancel-stash", "Cancel")
                            .for_dialog()
                            .tab_index(0isize)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    )
                    .child(
                        Button::new("create-stash", "Create Stash")
                            .for_dialog()
                            .style(ButtonStyle::Filled)
                            .tab_index(0isize)
                            .on_click(cx.listener(|this, _, window, cx| this.stash(window, cx))),
                    ),
            )
    }
}
