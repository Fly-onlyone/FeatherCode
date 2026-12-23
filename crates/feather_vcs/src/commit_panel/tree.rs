//! The rows of the changes: lists, and in them the files, grouped by repository, module and folder.

use super::{CONFLICTS, CommitPanel, LAST_COMMIT, Row, UNVERSIONED};
use crate::{
    changelists::ChangeList,
    changes::{ChangedFile, Changes},
    messages::Grouping,
    modules::module_of,
};
use collections::{BTreeMap, HashMap, HashSet};
use gpui::App;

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
    /// `None` for unversioned files.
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

struct Node<'a> {
    folder: String,
    groups: BTreeMap<(GroupKind, String), Node<'a>>,
    files: Vec<&'a ChangedFile>,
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

impl<'a> Node<'a> {
    fn new(folder: String) -> Self {
        Self {
            folder,
            groups: BTreeMap::default(),
            files: Vec::new(),
        }
    }

    fn add(&mut self, groups: Vec<Group>, file: &'a ChangedFile) {
        let mut node = self;
        for group in groups {
            node = node
                .groups
                .entry((group.kind, group.name))
                .or_insert_with(|| Node::new(group.folder));
        }
        node.files.push(file);
    }

    fn paths(&self, paths: &mut Vec<String>) {
        for node in self.groups.values() {
            node.paths(paths);
        }
        paths.extend(self.files.iter().map(|file| file.path.clone()));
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

    fn add_node(&mut self, level: usize, list: Option<&str>, node: Node) {
        for ((kind, mut name), mut child) in node.groups {
            // A folder that holds only another one gets no row of its own.
            while kind == GroupKind::Folder && child.files.is_empty() && child.groups.len() == 1 {
                let Some(((_, inner_name), inner)) = child.groups.pop_first() else {
                    break;
                };
                name = format!("{name}/{inner_name}");
                child = inner;
            }
            let key = GroupKey {
                list: list.map(str::to_string),
                kind,
                folder: child.folder.clone(),
            };
            let mut paths = Vec::new();
            child.paths(&mut paths);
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
) -> Node<'a> {
    let mut root = Node::new(String::new());
    for file in files {
        root.add(groups_of(file, changes, grouping, cx), file);
    }
    root
}

fn groups_of(file: &ChangedFile, changes: &Changes, grouping: Grouping, cx: &App) -> Vec<Group> {
    let repository_folder = file
        .path
        .strip_suffix(file.repo_path.as_unix_str())
        .map(|folder| folder.trim_end_matches('/'))
        .unwrap_or_default();
    let project_folder = changes.root().map(crate::changes::key_of);
    let mut start = project_folder
        .filter(|folder| is_inside(&file.path, folder))
        .unwrap_or_else(|| repository_folder.to_string());
    let mut groups = Vec::new();
    if grouping.by_repository && changes.has_several_repositories(cx) {
        start = repository_folder.to_string();
        groups.push(Group {
            kind: GroupKind::Repository,
            name: file.repository.read(cx).display_name().to_string(),
            folder: start.clone(),
        });
    }
    // With one module, it would only be one more level around everything.
    if grouping.by_module
        && changes.modules().len() > 1
        && let Some((module, folder)) = module_of(changes.modules(), &file.path)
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
        && let Some((folders, _)) = file
            .path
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
