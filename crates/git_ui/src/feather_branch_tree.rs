//! The branches and tags at the left of the log window.

use crate::{
    feather_branches::{
        BranchCommand, add_tracked_branch, branch_commands, run_branch_command, tracking_arrows,
    },
    feather_branches_everywhere::{commands_everywhere, run_everywhere},
    feather_git_actions::{GitActions, current_branch_name},
    feather_log_repositories::{LogRepository, repository_color},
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
use project::git_store::{Repository, RepositoryEvent, RepositoryId};
use std::{collections::BTreeMap, ops::Range, rc::Rc};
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

/// The repositories that a row of the tree stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RowScope {
    /// All of the project. A branch that each of them has stands in the tree once.
    Every,
    Only(RepositoryId),
}

/// A row of the tree. What is done with it is done in its repositories, and nowhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeRow {
    row: Row,
    scope: RowScope,
    /// The number of the repository, for the row that opens its branches.
    repository_number: Option<usize>,
}

impl TreeRow {
    /// Whether two rows stand for the same thing, also when one was opened or closed since.
    fn is_same(&self, other: &TreeRow) -> bool {
        self.scope == other.scope
            && match (&self.row, &other.row) {
                (Row::AllBranches, Row::AllBranches) => true,
                (Row::Folder { key, .. }, Row::Folder { key: other, .. }) => key == other,
                (
                    Row::Reference { reference, .. },
                    Row::Reference {
                        reference: other, ..
                    },
                ) => reference == other,
                _ => false,
            }
    }
}

/// What the tree lists of one of several repositories.
struct RepositoryReferences {
    id: RepositoryId,
    name: SharedString,
    number: usize,
    /// In the order of the tree.
    references: Vec<SharedString>,
    favorites: HashSet<String>,
    head: Option<SharedString>,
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

    /// Each group starts with its favourites under their whole names. The others are in folders, one
    /// for each part of the name before a slash.
    fn push_references<'a>(
        &mut self,
        key: &str,
        depth: usize,
        references: impl IntoIterator<Item = &'a SharedString>,
        group_by_directory: bool,
    ) {
        let mut folder = Folder::default();
        for reference in references {
            let name = short_reference(reference);
            if self.favorites.contains(reference.as_str()) {
                self.push_reference(reference.clone(), name.to_string(), depth);
            } else if !group_by_directory {
                folder
                    .references
                    .push((name.to_string(), reference.clone()));
            } else {
                folder.insert(name, reference);
            }
        }
        self.push_content(key, depth, folder);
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

/// Whether the search field lets a reference of this group through.
fn is_listed(reference: &str, group: Group, search: &str) -> bool {
    Group::of(reference) == Some(group)
        && (search.is_empty() || short_reference(reference).to_lowercase().contains(search))
}

/// The branches and tags of one repository, in their groups.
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
            .filter(|reference| is_listed(reference, group, &search))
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
        builder.push_references(&key, 1, references, group_by_directory);
    }
    builder.rows
}

/// The branches and tags of several repositories. What all of them have stands once at the top of its
/// group. Below it, each repository has a row that opens the rest.
fn build_rows_of_several(
    repositories: &[RepositoryReferences],
    closed: &HashSet<SharedString>,
    search: &str,
    group_by_directory: bool,
) -> Vec<TreeRow> {
    let search = search.trim().to_lowercase();
    let is_searching = !search.is_empty();
    let mut rows = vec![TreeRow {
        row: Row::AllBranches,
        scope: RowScope::Every,
        repository_number: None,
    }];
    let Some((first, others)) = repositories.split_first() else {
        return rows;
    };
    let in_others = others
        .iter()
        .map(|repository| repository.references.iter().collect::<HashSet<_>>())
        .collect::<Vec<_>>();
    let is_common = |reference: &SharedString| {
        in_others
            .iter()
            .all(|references| references.contains(reference))
    };
    let common = first
        .references
        .iter()
        .filter(|reference| is_common(reference))
        .collect::<HashSet<_>>();
    // A mark is only right for the one row when it is right in every repository.
    let common_favorites = first
        .favorites
        .iter()
        .filter(|favorite| {
            others
                .iter()
                .all(|repository| repository.favorites.contains(favorite.as_str()))
        })
        .cloned()
        .collect::<HashSet<_>>();
    let common_head = first.head.as_deref().filter(|head| {
        others
            .iter()
            .all(|other| other.head.as_deref() == Some(*head))
    });

    for group in [Group::Local, Group::Remote, Group::Tags] {
        let common_references = first
            .references
            .iter()
            .filter(|reference| common.contains(reference) && is_listed(reference, group, &search))
            .collect::<Vec<_>>();
        let own_references = repositories
            .iter()
            .map(|repository| {
                let references = repository
                    .references
                    .iter()
                    .filter(|reference| {
                        !common.contains(reference) && is_listed(reference, group, &search)
                    })
                    .collect::<Vec<_>>();
                (repository, references)
            })
            .filter(|(_, references)| !references.is_empty())
            .collect::<Vec<_>>();
        if common_references.is_empty() && own_references.is_empty() {
            continue;
        }

        let key = SharedString::from(group.title());
        let is_open = is_searching || !closed.contains(&key);
        let folder_row = |key: &SharedString, name: &SharedString, depth, is_open| Row::Folder {
            key: key.clone(),
            name: name.clone(),
            depth,
            is_open,
        };
        rows.push(TreeRow {
            row: folder_row(&key, &key, 0, is_open),
            scope: RowScope::Every,
            repository_number: None,
        });
        if !is_open {
            continue;
        }

        let mut builder = TreeBuilder {
            favorites: &common_favorites,
            closed,
            head: common_head,
            is_searching,
            rows: Vec::new(),
        };
        builder.push_references(&key, 1, common_references, group_by_directory);
        rows.extend(builder.rows.into_iter().map(|row| TreeRow {
            row,
            scope: RowScope::Every,
            repository_number: None,
        }));

        for (repository, references) in own_references {
            // Two slashes keep it apart from a folder of branches with the same name.
            let key = SharedString::from(format!("{key}//{}", repository.name));
            let is_open = is_searching || !closed.contains(&key);
            rows.push(TreeRow {
                row: folder_row(&key, &repository.name, 1, is_open),
                scope: RowScope::Only(repository.id),
                repository_number: Some(repository.number),
            });
            if !is_open {
                continue;
            }
            let mut builder = TreeBuilder {
                favorites: &repository.favorites,
                closed,
                head: repository.head.as_deref(),
                is_searching,
                rows: Vec::new(),
            };
            builder.push_references(&key, 2, references, group_by_directory);
            rows.extend(builder.rows.into_iter().map(|row| TreeRow {
                row,
                scope: RowScope::Only(repository.id),
                repository_number: None,
            }));
        }
    }
    rows
}

/// The main branches are favorites until the user chooses others.
pub(crate) fn default_favorites() -> collections::HashSet<String> {
    ["refs/heads/main", "refs/heads/master"]
        .map(String::from)
        .into_iter()
        .collect()
}

/// What the tree knows of one repository.
struct TreeRepository {
    repository: LogRepository,
    tags: Vec<SharedString>,
    /// `None` until the user marks a branch, so that the main branches are at the top at first.
    favorites: Option<HashSet<String>>,
    /// `None` until they are known.
    my_branches: Option<collections::HashSet<String>>,
    load_tags: Task<()>,
    load_my_branches: Task<()>,
    _subscription: Subscription,
}

impl TreeRepository {
    fn effective_favorites(&self) -> HashSet<String> {
        self.favorites.clone().unwrap_or_else(default_favorites)
    }

    fn branch(&self, reference: &str, cx: &App) -> Option<Branch> {
        self.repository
            .entity
            .read(cx)
            .branch_list
            .iter()
            .find(|branch| branch.ref_name.as_str() == reference)
            .cloned()
    }

    fn head(&self, cx: &App) -> Option<SharedString> {
        let repository = self.repository.entity.read(cx);
        Some(repository.branch.as_ref()?.ref_name.clone())
    }
}

/// A branch or a tag, and the repositories in which something is done with it.
#[derive(Clone)]
struct Target {
    reference: SharedString,
    repositories: Vec<LogRepository>,
}

pub(crate) struct BranchTree {
    focus_handle: FocusHandle,
    repositories: Vec<TreeRepository>,
    actions: Entity<GitActions>,
    search_editor: Entity<Editor>,
    closed: HashSet<SharedString>,
    is_flat: bool,
    hides_tags: bool,
    /// Only branches whose own commits are all of the user, and the tags.
    shows_only_mine: bool,
    rows: Vec<TreeRow>,
    selected: Option<usize>,
    /// The branches the log shows, which are not always the row with the focus. Empty means all.
    shown_references: Vec<String>,
    scroll_handle: UniformListScrollHandle,
    context_menu: Option<(Entity<ContextMenu>, Point<Pixels>, Subscription)>,
    _subscription: Subscription,
}

impl EventEmitter<BranchTreeEvent> for BranchTree {}

impl BranchTree {
    pub(crate) fn new(
        repositories: Vec<(LogRepository, Option<Vec<String>>)>,
        actions: Entity<GitActions>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search_editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("Find a branch or tag", window, cx);
            editor
        });
        let subscription = cx.subscribe(&search_editor, |this, _, event, cx| {
            if matches!(event, EditorEvent::BufferEdited) {
                this.rebuild(cx);
            }
        });
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            repositories: Vec::new(),
            actions,
            search_editor,
            // A repository can have thousands of tags.
            closed: HashSet::from_iter([SharedString::from(Group::Tags.title())]),
            is_flat: false,
            hides_tags: false,
            shows_only_mine: false,
            rows: Vec::new(),
            selected: None,
            shown_references: Vec::new(),
            scroll_handle: UniformListScrollHandle::new(),
            context_menu: None,
            _subscription: subscription,
        };
        this.set_repositories(repositories, cx);
        this
    }

    /// Lists other repositories, each with its saved favorites. What is known of those that stay is
    /// kept.
    pub(crate) fn set_repositories(
        &mut self,
        repositories: Vec<(LogRepository, Option<Vec<String>>)>,
        cx: &mut Context<Self>,
    ) {
        let mut old = std::mem::take(&mut self.repositories);
        let mut new = Vec::new();
        for (repository, favorites) in repositories {
            let id = repository.id;
            match old.iter().position(|known| known.repository.id == id) {
                Some(index) => {
                    let mut known = old.swap_remove(index);
                    known.repository = repository;
                    self.repositories.push(known);
                }
                None => {
                    let subscription =
                        cx.subscribe(&repository.entity, move |this, _, event, cx| match event {
                            RepositoryEvent::BranchListChanged | RepositoryEvent::HeadChanged => {
                                this.reload_tags(id, cx);
                                this.reload_my_branches(id, cx);
                                this.rebuild(cx);
                            }
                            RepositoryEvent::TagsChanged => this.reload_tags(id, cx),
                            _ => {}
                        });
                    self.repositories.push(TreeRepository {
                        repository,
                        tags: Vec::new(),
                        favorites: favorites.map(|favorites| favorites.into_iter().collect()),
                        my_branches: None,
                        load_tags: Task::ready(()),
                        load_my_branches: Task::ready(()),
                        _subscription: subscription,
                    });
                    new.push(id);
                }
            }
        }
        for id in new {
            self.reload_tags(id, cx);
            self.reload_my_branches(id, cx);
        }
        self.rebuild(cx);
    }

    fn tree_repository(&self, id: RepositoryId) -> Option<&TreeRepository> {
        self.repositories
            .iter()
            .find(|repository| repository.repository.id == id)
    }

    fn tree_repository_mut(&mut self, id: RepositoryId) -> Option<&mut TreeRepository> {
        self.repositories
            .iter_mut()
            .find(|repository| repository.repository.id == id)
    }

    /// `None` until the user has marked a branch of this repository.
    pub(crate) fn favorites(&self, id: RepositoryId) -> Option<Vec<String>> {
        let favorites = self.tree_repository(id)?.favorites.as_ref()?;
        let mut favorites = favorites.iter().cloned().collect::<Vec<_>>();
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

    fn reload_tags(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        if !self.actions.read(cx).are_available(cx) {
            return;
        }
        let Some(repository) = self.tree_repository(id) else {
            return;
        };
        let request = repository.repository.entity.update(cx, |repository, cx| {
            repository.ask_git(GitRequest::Tags, cx)
        });
        let load = cx.spawn(async move |this, cx| {
            // Without tags the branches are still useful.
            let Some(GitResponse::Tags(tags)) = request.await.log_err() else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(repository) = this.tree_repository_mut(id) {
                    repository.tags = tags
                        .into_iter()
                        .map(|tag| format!("refs/tags/{tag}").into())
                        .collect();
                }
                this.rebuild(cx);
            })
            .ok();
        });
        if let Some(repository) = self.tree_repository_mut(id) {
            repository.load_tags = load;
        }
    }

    fn reload_my_branches(&mut self, id: RepositoryId, cx: &mut Context<Self>) {
        if !self.shows_only_mine || !self.actions.read(cx).project.read(cx).is_local() {
            return;
        }
        let Some(repository) = self.tree_repository(id) else {
            return;
        };
        let question = repository.repository.entity.update(cx, |repository, cx| {
            repository.feather_question(
                |git, environment| async move { git.my_branches(&environment).await },
                cx,
            )
        });
        let load = cx.spawn(async move |this, cx| {
            // Without an answer all branches stay in the tree.
            let my_branches = question.await.log_err();
            this.update(cx, |this, cx| {
                if let Some(repository) = this.tree_repository_mut(id) {
                    repository.my_branches = my_branches;
                }
                this.rebuild(cx);
            })
            .ok();
        });
        if let Some(repository) = self.tree_repository_mut(id) {
            repository.load_my_branches = load;
        }
    }

    pub(crate) fn shows_only_mine(&self) -> bool {
        self.shows_only_mine
    }

    pub(crate) fn set_shows_only_mine(&mut self, is_on: bool, cx: &mut Context<Self>) {
        if self.shows_only_mine != is_on {
            self.shows_only_mine = is_on;
            for repository in self.repository_ids() {
                self.reload_my_branches(repository, cx);
            }
            self.rebuild(cx);
        }
    }

    fn repository_ids(&self) -> Vec<RepositoryId> {
        self.repositories
            .iter()
            .map(|repository| repository.repository.id)
            .collect()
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
        let references = self
            .repositories
            .iter()
            .map(|repository| self.references_of(repository, cx))
            .collect::<Vec<_>>();
        let search = self.search_editor.read(cx).text(cx);
        self.rows = match references.as_slice() {
            [only] => build_rows(
                &only.references,
                &only.favorites,
                &self.closed,
                only.head.as_deref(),
                &search,
                !self.is_flat,
            )
            .into_iter()
            .map(|row| TreeRow {
                row,
                scope: RowScope::Only(only.id),
                repository_number: None,
            })
            .collect(),
            several => build_rows_of_several(several, &self.closed, &search, !self.is_flat),
        };
        self.selected = selected_row
            .and_then(|selected| self.rows.iter().position(|row| row.is_same(&selected)));
        cx.notify();
    }

    fn references_of(&self, known: &TreeRepository, cx: &App) -> RepositoryReferences {
        let repository = known.repository.entity.read(cx);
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
            && let Some(my_branches) = &known.my_branches
        {
            references.retain(|reference| my_branches.contains(reference.as_str()));
        }
        references.sort_by_key(|reference| reference.to_lowercase());
        if !self.hides_tags {
            references.extend(known.tags.iter().cloned());
        }
        RepositoryReferences {
            id: known.repository.id,
            name: known.repository.name.clone(),
            number: known.repository.number,
            references,
            favorites: known.effective_favorites(),
            head: known.head(cx),
        }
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
        let reference = match self.rows.get(index).map(|row| &row.row) {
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
        let depth = match self.rows.get(index).map(|row| &row.row) {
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
            |row| matches!(row.row, Row::Folder { depth: parent_depth, .. } if parent_depth < depth),
        );
        if let Some(parent) = parent {
            self.select_row(parent, cx);
        }
    }

    fn expand_selected(&mut self, _: &ExpandSelected, _: &mut Window, cx: &mut Context<Self>) {
        let folder = self
            .selected
            .and_then(|index| Some(&self.rows.get(index)?.row));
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

    /// The branch or tag of a row, with the repositories that the row stands for.
    fn target_at(&self, index: usize) -> Option<Target> {
        let row = self.rows.get(index)?;
        let Row::Reference { reference, .. } = &row.row else {
            return None;
        };
        Some(Target {
            reference: reference.clone(),
            repositories: self.repositories_of(row.scope),
        })
    }

    fn selected_target(&self) -> Option<Target> {
        self.target_at(self.selected?)
    }

    fn repositories_of(&self, scope: RowScope) -> Vec<LogRepository> {
        self.repositories
            .iter()
            .map(|repository| &repository.repository)
            .filter(|repository| match scope {
                RowScope::Every => true,
                RowScope::Only(id) => repository.id == id,
            })
            .cloned()
            .collect()
    }

    /// The branch in each repository of the target.
    fn branches_of(&self, target: &Target, cx: &App) -> Vec<Branch> {
        target
            .repositories
            .iter()
            .filter_map(|repository| {
                self.tree_repository(repository.id)?
                    .branch(&target.reference, cx)
            })
            .collect()
    }

    /// The popup of the branch widget marks a branch of one repository.
    pub(crate) fn toggle_favorite(
        &mut self,
        reference: &str,
        id: RepositoryId,
        cx: &mut Context<Self>,
    ) {
        let is_favorite = self
            .tree_repository(id)
            .is_some_and(|repository| repository.effective_favorites().contains(reference));
        self.set_favorite(reference, &[id], !is_favorite, cx);
    }

    fn set_favorite(
        &mut self,
        reference: &str,
        repositories: &[RepositoryId],
        is_favorite: bool,
        cx: &mut Context<Self>,
    ) {
        for id in repositories {
            let Some(repository) = self.tree_repository_mut(*id) else {
                continue;
            };
            let mut favorites = repository.effective_favorites();
            if is_favorite {
                favorites.insert(reference.to_string());
            } else {
                favorites.remove(reference);
            }
            repository.favorites = Some(favorites);
        }
        cx.emit(BranchTreeEvent::StateChanged);
        self.rebuild(cx);
    }

    fn is_favorite(&self, target: &Target) -> bool {
        target.repositories.iter().all(|repository| {
            self.tree_repository(repository.id)
                .is_some_and(|repository| {
                    repository
                        .effective_favorites()
                        .contains(target.reference.as_str())
                })
        })
    }

    fn toggle_favorite_of(&mut self, target: &Target, cx: &mut Context<Self>) {
        let is_favorite = self.is_favorite(target);
        let ids = target
            .repositories
            .iter()
            .map(|repository| repository.id)
            .collect::<Vec<_>>();
        self.set_favorite(&target.reference, &ids, !is_favorite, cx);
    }

    /// Runs an action in the repositories of the target: in the one that it has, or in all.
    fn run_command(
        &mut self,
        command: BranchCommand,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Target {
            reference,
            repositories,
        } = target;
        self.actions
            .update(cx, |actions, cx| match repositories.as_slice() {
                [] => {}
                [repository] => run_branch_command(
                    actions,
                    command,
                    reference,
                    repository.entity.clone(),
                    window,
                    cx,
                ),
                _ => run_everywhere(actions, command, reference, repositories, window, cx),
            });
    }

    fn rename_selected(&mut self, _: &RenameSelected, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(target) = self.selected_target()
            && Group::of(&target.reference) == Some(Group::Local)
        {
            self.run_command(BranchCommand::Rename, target, window, cx);
        }
    }

    fn delete_selected(&mut self, _: &DeleteSelected, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.selected_target() else {
            return;
        };
        let branches = self.branches_of(&target, cx);
        // A tag is deleted from its menu.
        if branches.is_empty() || branches.iter().any(|branch| branch.is_head) {
            return;
        }
        self.run_command(BranchCommand::Delete, target, window, cx);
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
        let Some(target) = self.selected_target() else {
            return;
        };
        let menu = self.build_context_menu(target, window, cx);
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
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ContextMenu> {
        let actions = self.actions.clone();
        let are_actions_available = actions.read(cx).are_available(cx);
        let is_favorite = self.is_favorite(&target);
        let name = SharedString::from(short_reference(&target.reference).to_string());
        let focus_handle = self.focus_handle.clone();
        let tree = cx.entity();
        let entries = target
            .repositories
            .iter()
            .filter_map(|repository| {
                let known = self.tree_repository(repository.id)?;
                Some(BranchEntries::new(&target.reference, known, &actions, cx))
            })
            .collect::<Vec<_>>();
        let everywhere = if entries.len() > 1 {
            commands_everywhere(&target.reference, &target.repositories, cx)
        } else {
            Vec::new()
        };

        ContextMenu::build(window, cx, move |menu, _, _| {
            let mut menu = menu.context(focus_handle).header(name.clone());
            if are_actions_available {
                if let [only] = entries.as_slice() {
                    menu = only.add_to(menu, true);
                } else {
                    let (actions, target) = (actions.clone(), Rc::new(target.clone()));
                    menu = menu.submenu("In All Repositories", move |mut menu, _, _| {
                        for (command, label) in &everywhere {
                            let command = *command;
                            let (actions, target) = (actions.clone(), target.clone());
                            menu = menu.entry(label.clone(), None, move |window, cx| {
                                let Target {
                                    reference,
                                    repositories,
                                } = target.as_ref().clone();
                                actions.update(cx, |actions, cx| {
                                    run_everywhere(
                                        actions,
                                        command,
                                        reference,
                                        repositories,
                                        window,
                                        cx,
                                    );
                                });
                            });
                        }
                        menu
                    });
                    for entries in entries {
                        menu = menu.submenu(format!("In {}", entries.place), move |menu, _, _| {
                            entries.add_to(menu, false)
                        });
                    }
                    menu = menu.separator();
                }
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
                    tree.update(cx, |tree, cx| tree.toggle_favorite_of(&target, cx));
                },
            )
        })
    }

    /// Without a selected branch, from what is checked out in the repositories of the selected row.
    fn new_branch_from_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.selected_target().unwrap_or_else(|| {
            let scope = self
                .selected
                .and_then(|index| self.rows.get(index))
                .map_or(RowScope::Every, |row| row.scope);
            Target {
                reference: SharedString::from("HEAD"),
                repositories: self.repositories_of(scope),
            }
        });
        self.run_command(BranchCommand::NewBranch, target, window, cx);
    }

    fn run_on_selected(
        &mut self,
        command: BranchCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(target) = self.selected_target() {
            self.run_command(command, target, window, cx);
        }
    }

    fn set_all_folders_open(&mut self, is_open: bool, cx: &mut Context<Self>) {
        self.closed.clear();
        self.rebuild(cx);
        if !is_open {
            // Closing a group hides its folders, so their keys are collected first.
            let folders = self
                .rows
                .iter()
                .filter_map(|row| match &row.row {
                    Row::Folder { key, .. } => Some(key.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            self.closed.extend(folders);
            self.rebuild(cx);
        }
    }

    fn render_toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let selected = self.selected_target();
        let branches = selected
            .as_ref()
            .map(|target| self.branches_of(target, cx))
            .unwrap_or_default();
        // Elsewhere a commit can be updated or deleted that nobody meant, so all have to agree.
        let is_in_one = selected
            .as_ref()
            .is_some_and(|target| target.repositories.len() == 1);
        let can_update = !branches.is_empty()
            && branches.iter().all(|branch| {
                !branch.is_remote() && branch.upstream.is_some() && (is_in_one || branch.is_head)
            });
        let can_delete = match &selected {
            Some(_) if is_in_one => !branches.iter().any(|branch| branch.is_head),
            Some(target) => {
                Group::of(&target.reference) == Some(Group::Local)
                    && !branches.iter().any(|branch| branch.is_head)
            }
            None => false,
        };
        let can_compare = match &selected {
            Some(target) if is_in_one => target
                .repositories
                .first()
                .and_then(|repository| self.tree_repository(repository.id)?.head(cx))
                .is_some_and(|head| head != target.reference),
            _ => false,
        };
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
                        this.run_on_selected(BranchCommand::Update, window, cx);
                    })),
            )
            .child(
                button("branches-delete", IconName::Trash, "Delete Branch")
                    .disabled(!is_available || !can_delete)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_on_selected(BranchCommand::Delete, window, cx);
                    })),
            )
            .child(
                button("branches-compare", IconName::Diff, "Compare with Current")
                    .when(selected.is_some() && !is_in_one, |button| {
                        button.tooltip(Tooltip::text(
                            "Compare with Current: all repositories have this branch. Choose the repository in its menu.",
                        ))
                    })
                    .disabled(!is_available || !can_compare)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.run_on_selected(BranchCommand::Compare, window, cx);
                    })),
            )
            .child(
                button("branches-mine", IconName::Person, "Show My Branches")
                    .tooltip(Tooltip::text(
                        "Show My Branches: only the branches whose own commits are all yours",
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
                        let mut repositories = this.repositories_of(RowScope::Every);
                        this.actions
                            .update(cx, |actions, cx| match repositories.len() {
                                1 => {
                                    if let Some(repository) = repositories.pop() {
                                        actions.fetch_all(repository.entity, window, cx);
                                    }
                                }
                                _ => actions.fetch_everywhere(repositories, window, cx),
                            });
                    })),
            )
            .child(
                button("branches-favorite", IconName::Star, "Mark as Favorite")
                    .disabled(selected.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(target) = this.selected_target() {
                            this.toggle_favorite_of(&target, cx);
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
                                && let Some(target) = this.selected_target()
                            {
                                this.run_command(BranchCommand::Checkout, target, window, cx);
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
                match &row.row {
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
                            .when_some(row.repository_number, |item, number| {
                                item.start_slot(tree_icon(
                                    IconName::Folder,
                                    Color::Custom(repository_color(number, cx)),
                                ))
                            })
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
                            .target_at(index)
                            .and_then(|target| tracking_arrows(&self.branches_of(&target, cx)));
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
    pub(crate) fn names_for_test(&self) -> Vec<String> {
        self.rows
            .iter()
            .filter_map(|row| match &row.row {
                Row::AllBranches => None,
                Row::Folder { name, .. } | Row::Reference { name, .. } => Some(name.to_string()),
            })
            .collect()
    }

    /// Does what the menu of the first row with this branch does.
    #[cfg(test)]
    pub(crate) fn run_for_test(
        &mut self,
        reference: &str,
        command: BranchCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .rows
            .iter()
            .position(
                |row| matches!(&row.row, Row::Reference { reference: row, .. } if row == reference),
            )
            .expect("the branch is not in the tree");
        self.select_row(index, cx);
        self.run_on_selected(command, window, cx);
    }

    #[cfg(test)]
    pub(crate) fn activate_for_test(&mut self, reference: Option<&str>, cx: &mut Context<Self>) {
        let index = self
            .rows
            .iter()
            .position(|row| match (&row.row, reference) {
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

/// The entries of the menu of a branch or a tag, for one repository.
struct BranchEntries {
    reference: SharedString,
    place: SharedString,
    commands: Vec<Vec<(BranchCommand, String)>>,
    upstream: Option<SharedString>,
    current_branch: Option<SharedString>,
    actions: Entity<GitActions>,
    repository: Entity<Repository>,
}

impl BranchEntries {
    fn new(
        reference: &SharedString,
        known: &TreeRepository,
        actions: &Entity<GitActions>,
        cx: &App,
    ) -> Self {
        let repository = known.repository.entity.clone();
        let branch = known.branch(reference, cx);
        let is_head = branch.as_ref().is_some_and(|branch| branch.is_head);
        let upstream = branch.and_then(|branch| branch.upstream);
        let current_branch = repository
            .read(cx)
            .branch
            .as_ref()
            .map(|_| current_branch_name(&repository, cx));
        Self {
            reference: reference.clone(),
            place: known.repository.name.clone(),
            commands: branch_commands(
                reference,
                is_head,
                upstream.is_some(),
                current_branch.as_deref(),
            ),
            upstream: upstream.map(|upstream| upstream.ref_name),
            current_branch,
            actions: actions.clone(),
            repository,
        }
    }

    /// The keys belong to the selected row, so only a menu that is about just that names them.
    fn add_to(&self, mut menu: ContextMenu, names_keys: bool) -> ContextMenu {
        for group in &self.commands {
            for (command, label) in group {
                let command = *command;
                let shortcut = match command {
                    BranchCommand::Checkout => Some(SecondaryConfirm.boxed_clone()),
                    BranchCommand::Rename => Some(RenameSelected.boxed_clone()),
                    BranchCommand::Delete => Some(DeleteSelected.boxed_clone()),
                    _ => None,
                }
                .filter(|_| names_keys);
                let reference = self.reference.clone();
                menu = menu.entry(
                    label.clone(),
                    shortcut,
                    handler(
                        &self.actions,
                        &self.repository,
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
        add_tracked_branch(
            menu,
            self.upstream.clone(),
            self.current_branch.as_deref(),
            &self.actions,
            &self.repository,
            |_, _| {},
        )
    }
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
                        this.run_on_selected(BranchCommand::Checkout, window, cx);
                    }))
                    .on_action(cx.listener(Self::collapse_selected))
                    .on_action(cx.listener(Self::expand_selected))
                    .on_action(cx.listener(Self::open_context_menu))
                    .on_action(cx.listener(Self::rename_selected))
                    .on_action(cx.listener(Self::delete_selected))
                    .on_action(cx.listener(|this, _: &ToggleFavorite, _, cx| {
                        if let Some(target) = this.selected_target() {
                            this.toggle_favorite_of(&target, cx);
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
    fn repository(
        number: usize,
        name: &str,
        references: &[&str],
        head: Option<&str>,
    ) -> RepositoryReferences {
        RepositoryReferences {
            id: RepositoryId(number as u64),
            name: name.to_string().into(),
            number,
            references: references
                .iter()
                .map(|reference| SharedString::from(reference.to_string()))
                .collect(),
            favorites: default_favorites(),
            head: head.map(|head| head.to_string().into()),
        }
    }

    #[test]
    fn test_what_all_repositories_have_stands_once() {
        let repositories = [
            repository(
                0,
                "backend",
                &[
                    "refs/heads/fix/api",
                    "refs/heads/main",
                    "refs/remotes/origin/main",
                ],
                Some("refs/heads/main"),
            ),
            repository(
                1,
                "web",
                &[
                    "refs/heads/fix/css",
                    "refs/heads/main",
                    "refs/remotes/origin/main",
                ],
                Some("refs/heads/fix/css"),
            ),
        ];
        let rows = build_rows_of_several(&repositories, &HashSet::default(), "", true);
        let scopes = rows.iter().map(|row| row.scope).collect::<Vec<_>>();
        let plain_rows = rows.iter().map(|row| row.row.clone()).collect::<Vec<_>>();
        assert_eq!(
            names(&plain_rows),
            [
                "*",
                "- Local",
                "  main *",
                "  - backend",
                "    - fix",
                "      api",
                "  - web",
                "    - fix",
                "      css",
                "- Remote",
                "  - origin",
                "    main",
            ]
        );
        let (backend, web) = (
            RowScope::Only(RepositoryId(0)),
            RowScope::Only(RepositoryId(1)),
        );
        assert_eq!(
            scopes[2..9],
            [RowScope::Every, backend, backend, backend, web, web, web]
        );
        // It is checked out in one of them only.
        assert!(matches!(
            plain_rows[2],
            Row::Reference { is_head: false, .. }
        ));

        // The folders of the two repositories open and close on their own.
        let closed = HashSet::from_iter([SharedString::from("Local//web/fix")]);
        let rows = build_rows_of_several(&repositories, &closed, "", true);
        let plain_rows = rows.into_iter().map(|row| row.row).collect::<Vec<_>>();
        assert_eq!(
            names(&plain_rows)[3..8],
            [
                "  - backend",
                "    - fix",
                "      api",
                "  - web",
                "    + fix"
            ]
        );
    }

    #[test]
    fn test_a_branch_that_one_repository_lacks_is_listed_in_the_others() {
        let main = &["refs/heads/main"][..];
        let repositories = [
            repository(0, "backend", &["refs/heads/main", "refs/heads/next"], None),
            repository(1, "docs", main, None),
            repository(2, "web", &["refs/heads/main", "refs/heads/next"], None),
        ];
        let rows = build_rows_of_several(&repositories, &HashSet::default(), "next", true);
        let next = rows
            .iter()
            .filter(|row| matches!(row.row, Row::Reference { .. }))
            .map(|row| row.scope)
            .collect::<Vec<_>>();
        assert_eq!(
            next,
            [
                RowScope::Only(RepositoryId(0)),
                RowScope::Only(RepositoryId(2))
            ]
        );
    }
}
