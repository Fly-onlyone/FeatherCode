//! The branches and tags at the left of the log window.

use crate::{
    feather_branches::{
        BranchCommand, add_tracked_branch, branch_commands, run_branch_command, tracking_arrows,
    },
    feather_git_actions::{GitActions, current_branch_name},
    git_graph::handler,
};
use collections::HashSet;
use editor::{Editor, EditorEvent};
use git::{
    feather_operations::{GitRequest, GitResponse, short_reference},
    repository::Branch,
};
use gpui::{
    Action as _, Anchor, App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter,
    FocusHandle, Focusable, MouseDownEvent, Pixels, Point, ScrollStrategy, SharedString,
    Subscription, Task, UniformListScrollHandle, Window, actions, anchored, deferred, point, px,
    uniform_list,
};
use menu::{Confirm, SecondaryConfirm, SelectFirst, SelectLast, SelectNext, SelectPrevious};
use project::git_store::{Repository, RepositoryEvent};
use std::{collections::BTreeMap, ops::Range};
use ui::{
    ContextMenu, ListItem, ListItemSpacing, Metrics, PopoverMenu, Tooltip, WithScrollbar as _,
    prelude::*,
};
use util::ResultExt as _;

/// "More" of the toolbar: how the tree lists the branches.
fn more_menu(tree: Entity<BranchTree>, window: &mut Window, cx: &mut App) -> Entity<ContextMenu> {
    let (is_flat, hides_tags) = tree.read(cx).view_options();
    ContextMenu::build(window, cx, move |menu, _, _| {
        let folders = |is_open: bool| {
            let tree = tree.clone();
            move |_: &mut Window, cx: &mut App| {
                tree.update(cx, |tree, cx| tree.set_all_folders_open(is_open, cx));
            }
        };
        let show = |is_flat: bool, hides_tags: bool| {
            let tree = tree.clone();
            move |_: &mut Window, cx: &mut App| {
                tree.update(cx, |tree, cx| {
                    tree.set_view_options(is_flat, hides_tags, cx);
                    cx.emit(BranchTreeEvent::StateChanged);
                });
            }
        };
        menu.entry("Expand All", None, folders(true))
            .entry("Collapse All", None, folders(false))
            .separator()
            .toggleable_entry(
                "Group by Directory",
                !is_flat,
                IconPosition::Start,
                None,
                show(!is_flat, hides_tags),
            )
            .toggleable_entry(
                "Show Tags",
                !hides_tags,
                IconPosition::Start,
                None,
                show(is_flat, !hides_tags),
            )
    })
}

actions!(
    git_branch_tree,
    [
        /// Opens the menu of the selected branch or tag.
        OpenContextMenu,
        /// Closes the selected group, or goes to the group of the selected branch.
        CollapseSelected,
        /// Opens the selected group.
        ExpandSelected,
        /// Keeps the selected branch at the top of its group.
        ToggleFavorite,
        /// Renames the selected branch.
        RenameSelected,
        /// Deletes the selected branch.
        DeleteSelected,
    ]
);

pub(crate) enum BranchTreeEvent {
    /// The log should show only this branch or tag, or everything.
    Selected(Option<SharedString>),
    /// The favorites or what the tree lists changed, so it is remembered.
    StateChanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Group {
    Local,
    Remote,
    Tags,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Remote => "Remote",
            Self::Tags => "Tags",
        }
    }

    pub(crate) fn of(reference: &str) -> Option<Self> {
        if reference.starts_with("refs/heads/") {
            Some(Self::Local)
        } else if reference.starts_with("refs/remotes/") {
            Some(Self::Remote)
        } else if reference.starts_with("refs/tags/") {
            Some(Self::Tags)
        } else {
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    AllBranches,
    /// `key` is the group, or the group and the folder, and tells which ones are closed.
    Folder {
        key: SharedString,
        name: SharedString,
        depth: usize,
        is_open: bool,
    },
    Reference {
        reference: SharedString,
        name: SharedString,
        depth: usize,
        is_favorite: bool,
        is_head: bool,
    },
}

#[derive(Default)]
struct Folder {
    folders: BTreeMap<String, Folder>,
    /// The last part of the name and the whole reference.
    references: Vec<(String, SharedString)>,
}

impl Folder {
    fn insert(&mut self, path: &str, reference: &SharedString) {
        match path.split_once('/') {
            Some((folder, rest)) => self
                .folders
                .entry(folder.to_string())
                .or_default()
                .insert(rest, reference),
            None => self.references.push((path.to_string(), reference.clone())),
        }
    }
}

struct TreeBuilder<'a> {
    favorites: &'a HashSet<String>,
    closed: &'a HashSet<SharedString>,
    head: Option<&'a str>,
    /// While the user searches, everything is open.
    is_searching: bool,
    rows: Vec<Row>,
}

impl TreeBuilder<'_> {
    fn push_folder(&mut self, key: SharedString, name: &str, depth: usize, folder: Folder) {
        let is_open = self.is_searching || !self.closed.contains(&key);
        self.rows.push(Row::Folder {
            key: key.clone(),
            name: SharedString::from(name.to_string()),
            depth,
            is_open,
        });
        if is_open {
            self.push_content(&key, depth + 1, folder);
        }
    }

    fn push_content(&mut self, key: &str, depth: usize, folder: Folder) {
        for (name, content) in folder.folders {
            let folder_key = SharedString::from(format!("{key}/{name}"));
            self.push_folder(folder_key, &name, depth, content);
        }
        for (name, reference) in folder.references {
            self.push_reference(reference, name, depth);
        }
    }

    fn push_reference(&mut self, reference: SharedString, name: String, depth: usize) {
        self.rows.push(Row::Reference {
            is_favorite: self.favorites.contains(reference.as_str()),
            is_head: self.head == Some(reference.as_str()),
            reference,
            name: name.into(),
            depth,
        });
    }
}

/// Each group starts with its favourites under their whole names. The others are in folders, one
/// for each part of the name before a slash.
pub(crate) fn build_rows(
    references: &[SharedString],
    favorites: &HashSet<String>,
    closed: &HashSet<SharedString>,
    head: Option<&str>,
    search: &str,
    group_by_directory: bool,
) -> Vec<Row> {
    let search = search.trim().to_lowercase();
    let mut builder = TreeBuilder {
        favorites,
        closed,
        head,
        is_searching: !search.is_empty(),
        rows: vec![Row::AllBranches],
    };
    for group in [Group::Local, Group::Remote, Group::Tags] {
        let references = references
            .iter()
            .filter(|reference| Group::of(reference) == Some(group))
            .filter(|reference| {
                search.is_empty() || short_reference(reference).to_lowercase().contains(&search)
            })
            .collect::<Vec<_>>();
        if references.is_empty() {
            continue;
        }

        let key = SharedString::from(group.title());
        let is_open = builder.is_searching || !closed.contains(&key);
        builder.rows.push(Row::Folder {
            key: key.clone(),
            name: key.clone(),
            depth: 0,
            is_open,
        });
        if !is_open {
            continue;
        }
        let mut folder = Folder::default();
        for reference in references {
            let name = short_reference(reference);
            if favorites.contains(reference.as_str()) {
                builder.push_reference(reference.clone(), name.to_string(), 1);
            } else if !group_by_directory {
                folder
                    .references
                    .push((name.to_string(), reference.clone()));
            } else {
                folder.insert(name, reference);
            }
        }
        builder.push_content(&key, 1, folder);
    }
    builder.rows
}

/// The main branches are favorites until the user chooses others.
pub(crate) fn default_favorites() -> collections::HashSet<String> {
    ["refs/heads/main", "refs/heads/master"]
        .map(String::from)
        .into_iter()
        .collect()
}

pub(crate) struct BranchTree {
    focus_handle: FocusHandle,
    repository: Entity<Repository>,
    actions: Entity<GitActions>,
    search_editor: Entity<Editor>,
    tags: Vec<SharedString>,
    /// `None` until the user marks a branch, so that the main branches are at the top at first.
    favorites: Option<HashSet<String>>,
    closed: HashSet<SharedString>,
    is_flat: bool,
    hides_tags: bool,
    /// Only branches whose own commits are all of the user, and the tags.
    shows_only_mine: bool,
    /// `None` until they are known.
    my_branches: Option<collections::HashSet<String>>,
    load_my_branches: Task<()>,
    rows: Vec<Row>,
    selected: Option<usize>,
    /// The branches the log shows, which are not always the row with the focus. Empty means all.
    shown_references: Vec<String>,
    scroll_handle: UniformListScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    load_tags: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<BranchTreeEvent> for BranchTree {}

impl BranchTree {
    pub(crate) fn new(
        repository: Entity<Repository>,
        actions: Entity<GitActions>,
        favorites: Option<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Find a branch or tag", window, cx);
            editor
        });
        let subscriptions = vec![
            cx.subscribe(&repository, |this, _, event, cx| match event {
                RepositoryEvent::BranchListChanged | RepositoryEvent::HeadChanged => {
                    this.reload_tags(cx);
                    this.reload_my_branches(cx);
                    this.rebuild(cx);
                }
                RepositoryEvent::TagsChanged => this.reload_tags(cx),
                _ => {}
            }),
            cx.subscribe(&search_editor, |this, _, event, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.rebuild(cx);
                }
            }),
        ];
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            repository,
            actions,
            search_editor,
            tags: Vec::new(),
            favorites: favorites.map(|favorites| favorites.into_iter().collect()),
            // A repository can have thousands of tags.
            closed: HashSet::from_iter([SharedString::from(Group::Tags.title())]),
            is_flat: false,
            hides_tags: false,
            shows_only_mine: false,
            my_branches: None,
            load_my_branches: Task::ready(()),
            rows: Vec::new(),
            selected: None,
            shown_references: Vec::new(),
            scroll_handle: UniformListScrollHandle::new(),
            context_menu: None,
            load_tags: Task::ready(()),
            _subscriptions: subscriptions,
        };
        this.reload_tags(cx);
        this.rebuild(cx);
        this
    }

    pub(crate) fn favorites(&self) -> Option<Vec<String>> {
        let mut favorites = self.favorites.as_ref()?.iter().cloned().collect::<Vec<_>>();
        favorites.sort();
        Some(favorites)
    }

    /// Marks what the log shows, after the filter was changed here or elsewhere.
    pub(crate) fn set_shown_references(&mut self, references: Vec<String>, cx: &mut Context<Self>) {
        if self.shown_references != references {
            self.shown_references = references;
            cx.notify();
        }
    }

    fn reload_tags(&mut self, cx: &mut Context<Self>) {
        if !self.actions.read(cx).are_available(cx) {
            return;
        }
        let request = self.repository.update(cx, |repository, cx| {
            repository.ask_git(GitRequest::Tags, cx)
        });
        self.load_tags = cx.spawn(async move |this, cx| {
            // Without tags the branches are still useful.
            let Some(GitResponse::Tags(tags)) = request.await.log_err() else {
                return;
            };
            this.update(cx, |this, cx| {
                this.tags = tags
                    .into_iter()
                    .map(|tag| format!("refs/tags/{tag}").into())
                    .collect();
                this.rebuild(cx);
            })
            .ok();
        });
    }

    fn reload_my_branches(&mut self, cx: &mut Context<Self>) {
        if !self.shows_only_mine || !self.actions.read(cx).project.read(cx).is_local() {
            return;
        }
        let question = self.repository.update(cx, |repository, cx| {
            repository.feather_question(
                |git, environment| async move { git.my_branches(&environment).await },
                cx,
            )
        });
        self.load_my_branches = cx.spawn(async move |this, cx| {
            // Without an answer all branches stay in the tree.
            let my_branches = question.await.log_err();
            this.update(cx, |this, cx| {
                this.my_branches = my_branches;
                this.rebuild(cx);
            })
            .ok();
        });
    }

    pub(crate) fn shows_only_mine(&self) -> bool {
        self.shows_only_mine
    }

    pub(crate) fn set_shows_only_mine(&mut self, is_on: bool, cx: &mut Context<Self>) {
        if self.shows_only_mine != is_on {
            self.shows_only_mine = is_on;
            self.reload_my_branches(cx);
            self.rebuild(cx);
        }
    }

    fn effective_favorites(&self) -> HashSet<String> {
        self.favorites.clone().unwrap_or_else(default_favorites)
    }

    /// Whether the folders are left out, and whether the tags are.
    pub(crate) fn view_options(&self) -> (bool, bool) {
        (self.is_flat, self.hides_tags)
    }

    pub(crate) fn set_view_options(
        &mut self,
        is_flat: bool,
        hides_tags: bool,
        cx: &mut Context<Self>,
    ) {
        if (self.is_flat, self.hides_tags) != (is_flat, hides_tags) {
            self.is_flat = is_flat;
            self.hides_tags = hides_tags;
            self.rebuild(cx);
        }
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let selected_row = self
            .selected
            .and_then(|index| self.rows.get(index))
            .cloned();
        let (references, head) = {
            let repository = self.repository.read(cx);
            let mut references = repository
                .branch_list
                .iter()
                .map(|branch| branch.ref_name.clone())
                // "origin/HEAD" only repeats another remote branch.
                .filter(|reference| {
                    !(reference.starts_with("refs/remotes/") && reference.ends_with("/HEAD"))
                })
                .collect::<Vec<_>>();
            if self.shows_only_mine
                && let Some(my_branches) = &self.my_branches
            {
                references.retain(|reference| my_branches.contains(reference.as_str()));
            }
            references.sort_by_key(|reference| reference.to_lowercase());
            if !self.hides_tags {
                references.extend(self.tags.iter().cloned());
            }
            let head = repository
                .branch
                .as_ref()
                .map(|branch| branch.ref_name.clone());
            (references, head)
        };
        self.rows = build_rows(
            &references,
            &self.effective_favorites(),
            &self.closed,
            head.as_deref(),
            &self.search_editor.read(cx).text(cx),
            !self.is_flat,
        );
        self.selected = selected_row.and_then(|selected| {
            self.rows.iter().position(|row| match (row, &selected) {
                (Row::AllBranches, Row::AllBranches) => true,
                (Row::Folder { key, .. }, Row::Folder { key: selected, .. }) => key == selected,
                (
                    Row::Reference { reference, .. },
                    Row::Reference {
                        reference: selected,
                        ..
                    },
                ) => reference == selected,
                _ => false,
            })
        });
        cx.notify();
    }

    fn select_row(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.rows.len() {
            return;
        }
        self.selected = Some(index);
        self.scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        let last = self.rows.len().saturating_sub(1);
        self.select_row(self.selected.map_or(0, |index| (index + 1).min(last)), cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.select_row(self.selected.map_or(0, |index| index.saturating_sub(1)), cx);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected {
            self.activate(index, cx);
        }
    }

    /// Shows the branch in the log, or opens and closes the folder.
    fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        let reference = match self.rows.get(index) {
            None => return,
            Some(Row::Folder { key, is_open, .. }) => {
                let (key, is_open) = (key.clone(), *is_open);
                self.set_folder_open(key, !is_open, cx);
                return;
            }
            Some(Row::AllBranches) => None,
            Some(Row::Reference { reference, .. }) => Some(reference.clone()),
        };
        cx.emit(BranchTreeEvent::Selected(reference));
    }

    fn set_folder_open(&mut self, key: SharedString, is_open: bool, cx: &mut Context<Self>) {
        if is_open {
            self.closed.remove(&key);
        } else {
            self.closed.insert(key);
        }
        self.rebuild(cx);
    }

    fn collapse_selected(&mut self, _: &CollapseSelected, _: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.selected else {
            return;
        };
        let depth = match self.rows.get(index) {
            Some(Row::Folder {
                key, is_open: true, ..
            }) => {
                let key = key.clone();
                self.set_folder_open(key, false, cx);
                return;
            }
            Some(Row::Folder { depth, .. } | Row::Reference { depth, .. }) => *depth,
            Some(Row::AllBranches) | None => return,
        };
        let parent = self.rows[..index].iter().rposition(
            |row| matches!(row, Row::Folder { depth: parent_depth, .. } if *parent_depth < depth),
        );
        if let Some(parent) = parent {
            self.select_row(parent, cx);
        }
    }

    fn expand_selected(&mut self, _: &ExpandSelected, _: &mut Window, cx: &mut Context<Self>) {
        let folder = self.selected.and_then(|index| self.rows.get(index));
        if let Some(Row::Folder {
            key,
            is_open: false,
            ..
        }) = folder
        {
            let key = key.clone();
            self.set_folder_open(key, true, cx);
        }
    }

    fn selected_reference(&self) -> Option<SharedString> {
        match self.rows.get(self.selected?)? {
            Row::Reference { reference, .. } => Some(reference.clone()),
            _ => None,
        }
    }

    fn branch(&self, reference: &str, cx: &App) -> Option<Branch> {
        self.repository
            .read(cx)
            .branch_list
            .iter()
            .find(|branch| branch.ref_name.as_str() == reference)
            .cloned()
    }

    pub(crate) fn toggle_favorite(&mut self, reference: &str, cx: &mut Context<Self>) {
        let mut favorites = self.effective_favorites();
        if !favorites.remove(reference) {
            favorites.insert(reference.to_string());
        }
        self.favorites = Some(favorites);
        cx.emit(BranchTreeEvent::StateChanged);
        self.rebuild(cx);
    }

    fn check_out(&self, reference: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        let repository = self.repository.clone();
        self.actions.update(cx, |actions, cx| {
            check_out(actions, reference, repository, window, cx);
        });
    }

    fn rename_selected(&mut self, _: &RenameSelected, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reference) = self.selected_reference() else {
            return;
        };
        if Group::of(&reference) == Some(Group::Local) {
            let repository = self.repository.clone();
            self.actions.update(cx, |actions, cx| {
                actions.rename_branch(
                    short_reference(&reference).to_string(),
                    repository,
                    window,
                    cx,
                );
            });
        }
    }

    fn delete_selected(&mut self, _: &DeleteSelected, window: &mut Window, cx: &mut Context<Self>) {
        let Some(branch) = self
            .selected_reference()
            .and_then(|reference| self.branch(&reference, cx))
        else {
            return;
        };
        if branch.is_head {
            return;
        }
        let repository = self.repository.clone();
        self.actions.update(cx, |actions, cx| {
            if branch.is_remote() {
                actions.delete_remote_branch(branch.ref_name.clone(), repository, window, cx);
            } else {
                actions.delete_branch(branch.name().to_string(), repository, window, cx);
            }
        });
    }

    fn open_context_menu(
        &mut self,
        _: &OpenContextMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bounds = self.scroll_handle.0.borrow().base_handle.bounds();
        let position = point(bounds.origin.x + px(24.), bounds.origin.y + px(24.));
        self.deploy_context_menu(position, window, cx);
    }

    fn deploy_context_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(reference) = self.selected_reference() else {
            return;
        };
        let menu = self.build_context_menu(reference, window, cx);
        window.focus(&menu.focus_handle(cx), cx);
        let subscription =
            cx.subscribe_in(&menu, window, |this, _, _: &DismissEvent, window, cx| {
                if let Some((menu, _, _)) = this.context_menu.take()
                    && menu.focus_handle(cx).contains_focused(window, cx)
                {
                    window.focus(&this.focus_handle, cx);
                }
                cx.notify();
            });
        self.context_menu = Some((menu, position, subscription));
        cx.notify();
    }

    fn build_context_menu(
        &self,
        reference: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let actions = self.actions.clone();
        let are_actions_available = actions.read(cx).are_available(cx);
        let repository = self.repository.clone();
        let branch = self.branch(&reference, cx);
        let is_head = branch.as_ref().is_some_and(|branch| branch.is_head);
        let upstream = branch.and_then(|branch| branch.upstream);
        let has_upstream = upstream.is_some();
        let is_favorite = self.effective_favorites().contains(reference.as_str());
        let current_branch = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|_| current_branch_name(&repository, cx));
        let name = SharedString::from(short_reference(&reference).to_string());
        let focus_handle = self.focus_handle.clone();
        let tree = cx.entity();
        let commands =
            branch_commands(&reference, is_head, has_upstream, current_branch.as_deref());

        ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.context(focus_handle).header(name.clone());
            if are_actions_available {
                for group in &commands {
                    for (command, label) in group {
                        let command = *command;
                        let shortcut = match command {
                            BranchCommand::Checkout => Some(SecondaryConfirm.boxed_clone()),
                            BranchCommand::Rename => Some(RenameSelected.boxed_clone()),
                            BranchCommand::Delete => Some(DeleteSelected.boxed_clone()),
                            _ => None,
                        };
                        let reference = reference.clone();
                        menu = menu.entry(
                            label.clone(),
                            shortcut,
                            handler(
                                &actions,
                                &repository,
                                move |actions, repository, window, cx| {
                                    run_branch_command(
                                        actions,
                                        command,
                                        reference.clone(),
                                        repository,
                                        window,
                                        cx,
                                    );
                                },
                            ),
                        );
                    }
                    menu = menu.separator();
                }
                menu = add_tracked_branch(
                    menu,
                    upstream.as_ref().map(|upstream| upstream.ref_name.clone()),
                    current_branch.as_deref(),
                    &actions,
                    &repository,
                    |_, _| {},
                );
            }
            menu.entry("Copy Name", None, move |_, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(name.to_string()));
            })
            .entry(
                if is_favorite {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                },
                Some(ToggleFavorite.boxed_clone()),
                move |_, cx| {
                    tree.update(cx, |tree, cx| tree.toggle_favorite(&reference, cx));
                },
            )
        })
    }

    fn new_branch_from_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = self
            .selected_reference()
            .unwrap_or_else(|| SharedString::from("HEAD"));
        self.run_command(BranchCommand::NewBranch, start, window, cx);
    }

    fn run_command(
        &mut self,
        command: BranchCommand,
        reference: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let repository = self.repository.clone();
        self.actions.update(cx, |actions, cx| {
            run_branch_command(actions, command, reference, repository, window, cx);
        });
    }

    fn set_all_folders_open(&mut self, is_open: bool, cx: &mut Context<Self>) {
        self.closed.clear();
        self.rebuild(cx);
        if !is_open {
            // Closing a group hides its folders, so their keys are collected first.
            let folders = self
                .rows
                .iter()
                .filter_map(|row| match row {
                    Row::Folder { key, .. } => Some(key.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            self.closed.extend(folders);
            self.rebuild(cx);
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let selected = self.selected_reference();
        let branch = selected
            .as_ref()
            .and_then(|reference| self.branch(reference, cx));
        let can_update = branch
            .as_ref()
            .is_some_and(|branch| !branch.is_remote() && branch.upstream.is_some());
        let can_delete = selected.is_some() && !branch.is_some_and(|branch| branch.is_head);
        let current = self
            .repository
            .read(cx)
            .branch
            .as_ref()
            .map(|branch| branch.ref_name.clone());
        let can_compare = current.is_some() && selected.is_some() && selected != current;
        let is_available = self.actions.read(cx).are_available(cx);
        let is_local = self.actions.read(cx).project.read(cx).is_local();
        let button = |id: &'static str, icon: IconName, label: &'static str| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Small)
                .tab_index(0isize)
                .aria_label(label)
                .tooltip(Tooltip::text(label))
        };

        let tree = cx.weak_entity();

        h_flex()
            .id("branches-toolbar")
            .overflow_x_scroll()
            .px(Metrics::get(cx).panel_toolbar_inset_x.rems())
            .gap_0p5()
            .child(
                button("branches-new", IconName::Plus, "New Branch…")
                    .disabled(!is_available)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.new_branch_from_selected(window, cx);
                    })),
            )
            .child(
                button("branches-update", IconName::Download, "Update Selected")
                    .disabled(!is_available || !can_update)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(reference) = this.selected_reference() {
                            this.run_command(BranchCommand::Update, reference, window, cx);
                        }
                    })),
            )
            .child(
                button("branches-delete", IconName::Trash, "Delete Branch")
                    .disabled(!is_available || !can_delete)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(reference) = this.selected_reference() {
                            this.run_command(BranchCommand::Delete, reference, window, cx);
                        }
                    })),
            )
            .child(
                button("branches-compare", IconName::Diff, "Compare with Current")
                    .disabled(!is_available || !can_compare)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(reference) = this.selected_reference() {
                            this.run_command(BranchCommand::Compare, reference, window, cx);
                        }
                    })),
            )
            .child(
                button("branches-mine", IconName::Person, "Show My Branches")
                    .tooltip(Tooltip::text(
                        "Show My Branches: all commits that only this branch has are yours",
                    ))
                    .disabled(!is_available || !is_local)
                    .toggle_state(self.shows_only_mine)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_shows_only_mine(!this.shows_only_mine, cx);
                        cx.emit(BranchTreeEvent::StateChanged);
                    })),
            )
            .child(
                button("branches-fetch", IconName::RotateCw, "Fetch All Remotes")
                    .disabled(!is_available)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let repository = this.repository.clone();
                        this.actions.update(cx, |actions, cx| {
                            actions.fetch_all(repository, window, cx);
                        });
                    })),
            )
            .child(
                button("branches-favorite", IconName::Star, "Mark as Favorite")
                    .disabled(selected.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(reference) = this.selected_reference() {
                            this.toggle_favorite(&reference, cx);
                        }
                    })),
            )
            // Feather: what a narrow pane has no room for, as a second row of buttons would take
            // the place of branches.
            .child(
                PopoverMenu::new("branches-more-menu")
                    .trigger_with_tooltip(
                        IconButton::new("branches-more", IconName::Ellipsis)
                            .icon_size(IconSize::Small)
                            .tab_index(0isize)
                            .aria_label("More"),
                        Tooltip::text("More"),
                    )
                    .anchor(Anchor::TopRight)
                    .menu(move |window, cx| Some(more_menu(tree.upgrade()?, window, cx))),
            )
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let is_focused = self.focus_handle.is_focused(window);
        // The first level stays free, as a row draws its arrow to its left.
        let indent = Metrics::get(cx).tree_indent.pixels();
        range
            .filter_map(|index| Some((index, self.rows.get(index)?)))
            .map(|(index, row)| {
                let is_selected = self.selected == Some(index);
                let item = ListItem::new(("branch-tree-row", index))
                    .spacing(ListItemSpacing::Dense)
                    .indent_step_size(indent)
                    .focused(is_selected && is_focused)
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                            window.focus(&this.focus_handle, cx);
                            this.select_row(index, cx);
                            if event.click_count() == 2
                                && let Some(reference) = this.selected_reference()
                            {
                                this.check_out(reference, window, cx);
                            } else if event.click_count() < 2 {
                                this.activate(index, cx);
                            }
                        }),
                    )
                    .on_secondary_mouse_down(cx.listener(
                        move |this, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.select_row(index, cx);
                            this.deploy_context_menu(event.position, window, cx);
                        },
                    ));
                match row {
                    Row::AllBranches => item
                        .aria_label("All Branches")
                        .indent_level(1)
                        .toggle_state(is_selected || self.shown_references.is_empty())
                        .start_slot(tree_icon(IconName::GitGraph, Color::Muted))
                        .child(Label::new("All Branches").size(LabelSize::Small))
                        .into_any_element(),
                    Row::Folder {
                        key,
                        name,
                        depth,
                        is_open,
                    } => {
                        let (key, is_open) = (key.clone(), *is_open);
                        item.toggle_state(is_selected)
                            .aria_label(name.clone())
                            .indent_level(*depth + 1)
                            .toggle(is_open)
                            .always_show_disclosure_icon(true)
                            .on_toggle(cx.listener(move |this, _, _, cx| {
                                this.set_folder_open(key.clone(), !is_open, cx);
                            }))
                            .child(
                                Label::new(name.clone())
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate(),
                            )
                            .into_any_element()
                    }
                    Row::Reference {
                        reference,
                        name,
                        depth,
                        is_favorite,
                        is_head,
                    } => {
                        let is_shown = self
                            .shown_references
                            .iter()
                            .any(|shown| reference == shown.as_str());
                        let icon = if *is_favorite {
                            tree_icon(IconName::StarFilled, Color::Warning)
                        } else if *is_head {
                            tree_icon(IconName::Check, Color::Accent)
                        } else {
                            tree_icon(IconName::GitBranch, Color::Muted)
                        };
                        let full_name = SharedString::from(short_reference(reference).to_string());
                        let arrows = self
                            .branch(reference, cx)
                            .and_then(|branch| tracking_arrows(&branch));
                        item.toggle_state(is_selected || is_shown)
                            .aria_label(name.clone())
                            .indent_level(*depth + 1)
                            .start_slot(icon)
                            .end_slot::<AnyElement>(arrows)
                            .child(
                                Label::new(name.clone())
                                    .size(LabelSize::Small)
                                    .when(*is_head, |label| label.color(Color::Accent))
                                    .truncate(),
                            )
                            .tooltip(Tooltip::text(full_name))
                            .into_any_element()
                    }
                }
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn activate_for_test(&mut self, reference: Option<&str>, cx: &mut Context<Self>) {
        let index = self
            .rows
            .iter()
            .position(|row| match (row, reference) {
                (Row::AllBranches, None) => true,
                (Row::Reference { reference: row, .. }, Some(reference)) => row == reference,
                _ => false,
            })
            .expect("the branch is not in the tree");
        self.select_row(index, cx);
        self.activate(index, cx);
    }
}

fn tree_icon(name: IconName, color: Color) -> Icon {
    Icon::new(name).size(IconSize::Small).color(color)
}

fn check_out(
    actions: &mut GitActions,
    reference: SharedString,
    repository: Entity<Repository>,
    window: &mut Window,
    cx: &mut Context<GitActions>,
) {
    run_branch_command(
        actions,
        BranchCommand::Checkout,
        reference,
        repository,
        window,
        cx,
    );
}

impl Focusable for BranchTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for BranchTree {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row_count = self.rows.len();
        let metrics = Metrics::get(cx);
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .px(metrics.panel_toolbar_inset_x.rems())
                    .py(metrics.panel_toolbar_inset_y.rems())
                    .child(
                        h_flex()
                            .w_full()
                            .min_h(metrics.control_height.rems())
                            .px(metrics.control_inset.rems())
                            .map(|this| {
                                let is_focused =
                                    self.search_editor.focus_handle(cx).is_focused(window);
                                ui::field_shape(this, is_focused, cx)
                            })
                            .child(self.search_editor.clone()),
                    ),
            )
            .child(self.render_toolbar(cx))
            .child(
                div()
                    .id("branch-tree")
                    .key_context("GitBranchTree")
                    .track_focus(&self.focus_handle.clone().tab_index(0).tab_stop(true))
                    .flex_1()
                    .min_h_0()
                    .on_action(cx.listener(Self::select_next))
                    .on_action(cx.listener(Self::select_previous))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.select_row(0, cx)))
                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                        this.select_row(this.rows.len().saturating_sub(1), cx);
                    }))
                    .on_action(cx.listener(Self::confirm))
                    .on_action(cx.listener(|this, _: &SecondaryConfirm, window, cx| {
                        if let Some(reference) = this.selected_reference() {
                            this.check_out(reference, window, cx);
                        }
                    }))
                    .on_action(cx.listener(Self::collapse_selected))
                    .on_action(cx.listener(Self::expand_selected))
                    .on_action(cx.listener(Self::open_context_menu))
                    .on_action(cx.listener(Self::rename_selected))
                    .on_action(cx.listener(Self::delete_selected))
                    .on_action(cx.listener(|this, _: &ToggleFavorite, _, cx| {
                        if let Some(reference) = this.selected_reference() {
                            this.toggle_favorite(&reference, cx);
                        }
                    }))
                    .child(
                        uniform_list(
                            "branch-tree-rows",
                            row_count,
                            cx.processor(Self::render_rows),
                        )
                        .size_full()
                        .py_1()
                        .track_scroll(&self.scroll_handle),
                    )
                    .vertical_scrollbar_for(&self.scroll_handle, window, cx),
            )
            .children(self.context_menu.as_ref().map(|(menu, position, _)| {
                deferred(anchored().position(*position).child(menu.clone())).with_priority(1)
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::AllBranches => "*".to_string(),
                Row::Folder {
                    name,
                    depth,
                    is_open,
                    ..
                } => format!(
                    "{}{}{name}",
                    "  ".repeat(*depth),
                    if *is_open { "- " } else { "+ " }
                ),
                Row::Reference {
                    name,
                    depth,
                    is_favorite,
                    ..
                } => format!(
                    "{}{name}{}",
                    "  ".repeat(*depth),
                    if *is_favorite { " *" } else { "" }
                ),
            })
            .collect()
    }

    fn references() -> Vec<SharedString> {
        [
            "refs/heads/feature/ünï/one",
            "refs/heads/feature/two",
            "refs/heads/main",
            "refs/heads/zeta",
            "refs/remotes/origin/feature/two",
            "refs/remotes/origin/main",
            "refs/tags/v1.0",
        ]
        .map(SharedString::from)
        .to_vec()
    }

    #[test]
    fn test_favorites_come_first_and_slashes_make_folders() {
        let favorites = ["refs/heads/zeta".to_string(), "refs/heads/main".into()]
            .into_iter()
            .collect();
        let closed = [SharedString::from("Tags")].into_iter().collect();
        let rows = build_rows(
            &references(),
            &favorites,
            &closed,
            Some("refs/heads/main"),
            "",
            true,
        );
        assert_eq!(
            names(&rows),
            [
                "*",
                "- Local",
                "  main *",
                "  zeta *",
                "  - feature",
                "    - ünï",
                "      one",
                "    two",
                "- Remote",
                "  - origin",
                "    - feature",
                "      two",
                "    main",
                "+ Tags",
            ]
        );
    }

    #[test]
    fn test_search_opens_the_folders_and_hides_the_rest() {
        let closed = [
            SharedString::from("Tags"),
            SharedString::from("Remote/origin"),
        ]
        .into_iter()
        .collect();
        let rows = build_rows(
            &references(),
            &HashSet::default(),
            &closed,
            None,
            " TWO ",
            true,
        );
        assert_eq!(
            names(&rows),
            [
                "*",
                "- Local",
                "  - feature",
                "    two",
                "- Remote",
                "  - origin",
                "    - feature",
                "      two",
            ]
        );
    }

    #[test]
    fn test_without_directories_the_whole_names_are_listed() {
        let closed = [SharedString::from("Tags")].into_iter().collect();
        let rows = build_rows(&references(), &HashSet::default(), &closed, None, "", false);
        assert_eq!(
            names(&rows),
            [
                "*",
                "- Local",
                "  feature/ünï/one",
                "  feature/two",
                "  main",
                "  zeta",
                "- Remote",
                "  origin/feature/two",
                "  origin/main",
                "+ Tags",
            ]
        );
    }
}
