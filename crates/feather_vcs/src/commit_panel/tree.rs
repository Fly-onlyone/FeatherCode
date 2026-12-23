//! The rows of the changes and of the shelf: lists, and in them the files, grouped by repository,
//! module and folder.

use super::{CONFLICTS, CommitPanel, LAST_COMMIT, Row, UNVERSIONED};
use crate::{
    changelists::ChangeList,
    changes::{ChangedFile, Changes},
    messages::Grouping,
    modules::module_of,
    shelf::ShelvedList,
};
use collections::{BTreeMap, HashMap, HashSet};
use gpui::App;
use std::path::Path;
use util::paths::normalize_path;

/// The order in which groups enclose each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum GroupKind {
    Repository,
    Module,
    Folder,
}

/// A row that holds files. Groups of the same folder in two lists are two groups.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GroupKey {
    /// A changelist, or the file of a shelved list. `None` for unversioned files.
    pub list: Option<String>,
    pub kind: GroupKind,
    /// An absolute path with forward slashes.
    pub folder: String,
}

struct Group {
    kind: GroupKind,
    name: String,
    folder: String,
}

struct Node<T> {
    folder: String,
    groups: BTreeMap<(GroupKind, String), Node<T>>,
    files: Vec<T>,
}

#[derive(Default)]
pub(super) struct Rows {
    pub rows: Vec<Row>,
    /// How deep each row is.
    pub levels: Vec<usize>,
    pub files_of_groups: HashMap<GroupKey, Vec<String>>,
}

impl Rows {
    pub fn push(&mut self, level: usize, row: Row) {
        self.rows.push(row);
        self.levels.push(level);
    }
}

impl<T> Node<T> {
    fn new(folder: String) -> Self {
        Self {
            folder,
            groups: BTreeMap::default(),
            files: Vec::new(),
        }
    }

    fn add(&mut self, groups: Vec<Group>, file: T) {
        let mut node = self;
        for group in groups {
            node = node
                .groups
                .entry((group.kind, group.name))
                .or_insert_with(|| Node::new(group.folder));
        }
        node.files.push(file);
    }

    fn paths(&self, path_of: &impl Fn(&T) -> String, paths: &mut Vec<String>) {
        for node in self.groups.values() {
            node.paths(path_of, paths);
        }
        paths.extend(self.files.iter().map(path_of));
    }

    /// A folder that holds only another one gets no row of its own.
    fn joined_with_only_folder(mut self, kind: GroupKind, mut name: String) -> (String, Self) {
        while kind == GroupKind::Folder && self.files.is_empty() && self.groups.len() == 1 {
            let Some(((_, inner_name), inner)) = self.groups.pop_first() else {
                break;
            };
            name = format!("{name}/{inner_name}");
            self = inner;
        }
        (name, self)
    }
}

/// Draws lists and groups as they are, or all of them open.
struct Builder<'a> {
    panel: &'a CommitPanel,
    changes: &'a Changes,
    is_everything_open: bool,
    result: Rows,
}

impl CommitPanel {
    pub(super) fn change_rows(&self, is_everything_open: bool, cx: &App) -> Rows {
        let changes = self.changes.read(cx);
        let grouping = self.messages.grouping();
        let mut builder = Builder {
            panel: self,
            changes,
            is_everything_open,
            result: Rows::default(),
        };
        let mut lists: Vec<&ChangeList> = changes.lists().lists().iter().collect();
        lists.sort_by_key(|list| !list.is_active);
        // Files with conflicts come first, whatever list they belong to.
        let conflicts: Vec<(&ChangeList, &ChangedFile)> = lists
            .iter()
            .flat_map(|list| {
                changes
                    .files_in(&list.id)
                    .filter(|file| file.status.is_conflicted())
                    .map(move |file| (*list, file))
            })
            .collect();
        if !conflicts.is_empty() {
            builder.result.push(0, Row::Group(CONFLICTS));
            if builder.is_open(CONFLICTS) {
                for (list, file) in conflicts {
                    builder.add_file(1, Some(&list.id), file);
                }
            }
        }
        for list in lists {
            builder.result.push(0, Row::List(list.id.clone()));
            if builder.is_open(&list.id) {
                let files = changes
                    .files_in(&list.id)
                    .filter(|file| !file.status.is_conflicted());
                let files = grouped(files, changes, grouping, cx);
                builder.add_node(1, Some(&list.id), files);
            }
        }
        if changes.unversioned().next().is_some() {
            builder.result.push(0, Row::Group(UNVERSIONED));
            if builder.is_open(UNVERSIONED) {
                let files = grouped(changes.unversioned(), changes, grouping, cx);
                builder.add_node(1, None, files);
            }
        }
        let mut result = builder.result;
        if let Some(amend) = &self.amend {
            result.push(0, Row::Group(LAST_COMMIT));
            if !self.collapsed.contains(LAST_COMMIT) {
                for (status, path) in &amend.files {
                    result.push(1, Row::CommittedFile(*status, path.clone()));
                }
            }
        }
        result
    }

    /// The files of an open shelved list, below their folders.
    pub(super) fn push_shelved_files(&self, list: &ShelvedList, rows: &mut Rows, cx: &App) {
        let changes = self.changes.read(cx);
        let grouping = self.messages.shelf_grouping();
        let mut root = Node::new(String::new());
        for file in &list.files {
            let path = match changes.root() {
                Some(project_root) => crate::changes::key_of(&normalize_path(
                    &project_root.join(Path::new(file.path())),
                )),
                None => file.path().to_string(),
            };
            let repository = changes.repository_of(&path, cx);
            let groups = groups_of(&path, repository, changes, grouping, cx);
            root.add(groups, file.path().to_string());
        }
        push_shelved_node(1, list, root, &self.collapsed, rows);
    }

    /// Every changed file once, in the order of the tree, also when its group is closed.
    pub(crate) fn files_in_order(&self, cx: &App) -> Vec<String> {
        let mut known = HashSet::default();
        self.change_rows(true, cx)
            .rows
            .into_iter()
            .filter_map(|row| match row {
                Row::File { path, .. } => Some(path),
                _ => None,
            })
            .filter(|path| known.insert(path.clone()))
            .collect()
    }
}

impl Builder<'_> {
    fn is_open(&self, key: &str) -> bool {
        self.is_everything_open || !self.panel.collapsed.contains(key)
    }

    fn add_node(&mut self, level: usize, list: Option<&str>, node: Node<&ChangedFile>) {
        for ((kind, name), child) in node.groups {
            let (name, child) = child.joined_with_only_folder(kind, name);
            let key = GroupKey {
                list: list.map(str::to_string),
                kind,
                folder: child.folder.clone(),
            };
            let mut paths = Vec::new();
            child.paths(&|file: &&ChangedFile| file.path.clone(), &mut paths);
            self.result.files_of_groups.insert(key.clone(), paths);
            let is_open = self.is_open(&collapse_key(&key));
            self.result.push(
                level,
                Row::Folder {
                    key,
                    name: name.into(),
                },
            );
            if is_open {
                self.add_node(level + 1, list, child);
            }
        }
        for file in node.files {
            self.add_file(level, list, file);
        }
    }

    fn add_file(&mut self, level: usize, list: Option<&str>, file: &ChangedFile) {
        let path = file.path.clone();
        let list = list.map(str::to_string);
        self.result.push(
            level,
            Row::File {
                list: list.clone(),
                path: path.clone(),
            },
        );
        if !self.panel.expanded.contains(&(list.clone(), path.clone())) {
            return;
        }
        if self.changes.is_loading_lines(&path) {
            self.result.push(level + 1, Row::Note("Loading…".into()));
        } else if self.changes.hunks(&path).is_none() {
            self.result.push(
                level + 1,
                Row::Note("This file can only be chosen as a whole.".into()),
            );
        } else {
            for index in self.changes.hunks_in(&path, list.as_deref()) {
                self.result.push(
                    level + 1,
                    Row::Hunk {
                        list: list.clone(),
                        path: path.clone(),
                        index,
                    },
                );
            }
        }
    }
}

fn push_shelved_node(
    level: usize,
    list: &ShelvedList,
    node: Node<String>,
    collapsed: &HashSet<String>,
    rows: &mut Rows,
) {
    for ((kind, name), child) in node.groups {
        let (name, child) = child.joined_with_only_folder(kind, name);
        let key = GroupKey {
            list: Some(list.file.to_string_lossy().into_owned()),
            kind,
            folder: child.folder.clone(),
        };
        let mut paths = Vec::new();
        child.paths(&String::clone, &mut paths);
        rows.files_of_groups.insert(key.clone(), paths);
        let is_open = !collapsed.contains(&collapse_key(&key));
        rows.push(
            level,
            Row::ShelvedFolder {
                list: list.file.clone(),
                key,
                name: name.into(),
            },
        );
        if is_open {
            push_shelved_node(level + 1, list, child, collapsed, rows);
        }
    }
    for path in node.files {
        rows.push(
            level,
            Row::ShelvedFile {
                list: list.file.clone(),
                path,
            },
        );
    }
}

/// By which a closed group is remembered. No name of a list has a line break.
pub(super) fn collapse_key(key: &GroupKey) -> String {
    format!(
        "{}\n{:?}\n{}",
        key.list.as_deref().unwrap_or(UNVERSIONED),
        key.kind,
        key.folder
    )
}

fn grouped<'a>(
    files: impl Iterator<Item = &'a ChangedFile>,
    changes: &Changes,
    grouping: Grouping,
    cx: &App,
) -> Node<&'a ChangedFile> {
    let mut root = Node::new(String::new());
    for file in files {
        let repository_folder = file
            .path
            .strip_suffix(file.repo_path.as_unix_str())
            .map(|folder| folder.trim_end_matches('/'))
            .unwrap_or_default();
        let repository = (
            file.repository.read(cx).display_name().to_string(),
            repository_folder.to_string(),
        );
        let groups = groups_of(&file.path, Some(repository), changes, grouping, cx);
        root.add(groups, file);
    }
    root
}

/// `repository` is the name and the folder of the repository that holds the file.
fn groups_of(
    path: &str,
    repository: Option<(String, String)>,
    changes: &Changes,
    grouping: Grouping,
    cx: &App,
) -> Vec<Group> {
    let project_folder = changes.root().map(crate::changes::key_of);
    let mut start = project_folder
        .filter(|folder| is_inside(path, folder))
        .or_else(|| repository.as_ref().map(|(_, folder)| folder.clone()))
        .unwrap_or_default();
    let mut groups = Vec::new();
    if grouping.by_repository
        && changes.has_several_repositories(cx)
        && let Some((name, folder)) = repository
    {
        start = folder;
        groups.push(Group {
            kind: GroupKind::Repository,
            name,
            folder: start.clone(),
        });
    }
    // With one module, it would only be one more level around everything.
    if grouping.by_module
        && changes.modules().len() > 1
        && let Some((module, folder)) = module_of(changes.modules(), path)
    {
        if is_inside(folder, &start) || folder == start {
            start = folder.to_string();
        }
        groups.push(Group {
            kind: GroupKind::Module,
            name: module.name.clone(),
            folder: folder.to_string(),
        });
    }
    if grouping.by_folder
        && let Some((folders, _)) = path
            .strip_prefix(&start)
            .and_then(|path| path.strip_prefix('/'))
            .and_then(|path| path.rsplit_once('/'))
    {
        let mut folder = start;
        for name in folders.split('/') {
            folder = format!("{folder}/{name}");
            groups.push(Group {
                kind: GroupKind::Folder,
                name: name.to_string(),
                folder: folder.clone(),
            });
        }
    }
    groups
}

fn is_inside(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.starts_with('/'))
}
