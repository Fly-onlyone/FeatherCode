//! Changelists as a JetBrains IDE keeps them in `.idea/workspace.xml`: the lists with their files
//! in `ChangeListManager`, and the lines of a file that is in more than one list in
//! `LineStatusTrackerManager`.

use anyhow::{Context as _, Result, bail, ensure};
use feather_idea::{
    ElementPath, IdeaDocument, NewElement,
    document::{element_children, find_component},
    paths::PathMacros,
    roxmltree::Node,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};
use uuid::Uuid;

const LISTS_COMPONENT: &str = "ChangeListManager";
const LINES_COMPONENT: &str = "LineStatusTrackerManager";
pub const DEFAULT_LIST_NAME: &str = "Changes";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Deleted,
    Modified,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeList {
    pub id: String,
    pub name: String,
    pub comment: String,
    /// New changes go to the active list.
    pub is_active: bool,
    /// Absolute paths with forward slashes.
    pub files: BTreeMap<String, ChangeKind>,
}

/// Line numbers from zero, in the last commit and in the working tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedLines {
    pub old: Range<usize>,
    pub new: Range<usize>,
    pub list: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeLists {
    /// Never empty, and always with exactly one active list.
    lists: Vec<ChangeList>,
    /// The files with lines in more than one list.
    lines: BTreeMap<String, Vec<ListedLines>>,
}

impl Default for ChangeLists {
    fn default() -> Self {
        let mut this = Self {
            lists: Vec::new(),
            lines: BTreeMap::new(),
        };
        this.repair();
        this
    }
}

impl ChangeLists {
    /// Whether the file has changelists at all. A list that Feather makes up has a new identifier
    /// each time.
    pub fn are_in(document: &IdeaDocument) -> Result<bool> {
        let tree = document.tree()?;
        Ok(
            list_elements(find_component(tree.root_element(), LISTS_COMPONENT))
                .next()
                .is_some(),
        )
    }

    pub fn read(document: &IdeaDocument, macros: &PathMacros) -> Result<Self> {
        let tree = document.tree()?;
        let root = tree.root_element();
        let mut lists: Vec<ChangeList> = Vec::new();
        if let Some(component) = find_component(root, LISTS_COMPONENT) {
            for element in element_children(component).filter(|child| child.has_tag_name("list")) {
                let name = element.attribute("name").unwrap_or(DEFAULT_LIST_NAME);
                let files = element_children(element)
                    .filter(|child| child.has_tag_name("change"))
                    .filter(|change| !is_directory(*change))
                    .flat_map(|change| files_of(change, macros));
                // JetBrains joins lists of the same name as well.
                if let Some(list) = lists.iter_mut().find(|list| list.name == name) {
                    list.files.extend(files);
                    list.is_active |= element.attribute("default") == Some("true");
                    continue;
                }
                lists.push(ChangeList {
                    id: element.attribute("id").unwrap_or_default().to_string(),
                    name: name.to_string(),
                    comment: element.attribute("comment").unwrap_or_default().to_string(),
                    is_active: element.attribute("default") == Some("true"),
                    files: files.collect(),
                });
            }
        }
        let mut lines = BTreeMap::new();
        if let Some(component) = find_component(root, LINES_COMPONENT) {
            for file in lines_elements(component) {
                if let Some(path) = file.attribute("path")
                    && let Some(listed) = listed_lines(file)
                {
                    lines.insert(macros.expand(path), listed);
                }
            }
        }
        let mut this = Self { lists, lines };
        this.repair();
        Ok(this)
    }

    fn repair(&mut self) {
        if self.lists.is_empty() {
            self.lists.push(ChangeList {
                id: Uuid::new_v4().to_string(),
                name: DEFAULT_LIST_NAME.to_string(),
                comment: String::new(),
                is_active: true,
                files: BTreeMap::new(),
            });
        }
        for list in &mut self.lists {
            // Not a new identifier, which would be another one after each time the file is read.
            if list.id.is_empty() {
                list.id = list.name.clone();
            }
        }
        let active = self
            .lists
            .iter()
            .position(|list| list.is_active)
            .unwrap_or(0);
        for (index, list) in self.lists.iter_mut().enumerate() {
            list.is_active = index == active;
        }
        let ids: BTreeSet<&str> = self.lists.iter().map(|list| list.id.as_str()).collect();
        self.lines.retain(|_, lines| {
            let used: BTreeSet<&str> = lines.iter().map(|lines| lines.list.as_str()).collect();
            used.len() > 1 && used.is_subset(&ids)
        });
    }

    pub fn lists(&self) -> &[ChangeList] {
        &self.lists
    }

    pub fn list(&self, id: &str) -> Option<&ChangeList> {
        self.lists.iter().find(|list| list.id == id)
    }

    pub fn active(&self) -> &ChangeList {
        // `repair` keeps one list and one active list at all times.
        self.lists
            .iter()
            .find(|list| list.is_active)
            .unwrap_or(&self.lists[0])
    }

    pub fn lines(&self, path: &str) -> Option<&[ListedLines]> {
        self.lines.get(path).map(Vec::as_slice)
    }

    pub fn is_split(&self, path: &str) -> bool {
        self.lines.contains_key(path)
    }

    /// The list of a file that is in one list. A change that is in none is a new one.
    pub fn list_of(&self, path: &str) -> &ChangeList {
        self.lists
            .iter()
            .find(|list| list.files.contains_key(path))
            .unwrap_or_else(|| self.active())
    }

    /// Whether a JetBrains IDE would find anything here that it does not have by itself.
    pub fn is_default(&self) -> bool {
        self.lists.len() == 1
    }

    /// Whether the project's file says the same. It does not say exactly what kind of change a file
    /// has, because a JetBrains IDE looks for itself.
    pub fn is_stored_as(&self, stored: &Self) -> bool {
        self.lines == stored.lines
            && self.lists.len() == stored.lists.len()
            && self.lists.iter().zip(&stored.lists).all(|(list, stored)| {
                (&list.id, &list.name, list.is_active)
                    == (&stored.id, &stored.name, stored.is_active)
                    && list.files.keys().eq(stored.files.keys())
            })
    }

    /// Gives every change that is in no list to the active one, so that it stays there when another
    /// list becomes active.
    pub fn settle(&mut self, changes: &[(String, ChangeKind)]) {
        for (path, kind) in changes {
            let mut is_listed = false;
            for list in &mut self.lists {
                if let Some(listed) = list.files.get_mut(path) {
                    *listed = *kind;
                    is_listed = true;
                }
            }
            if !is_listed && let Some(list) = self.lists.iter_mut().find(|list| list.is_active) {
                list.files.insert(path.clone(), *kind);
            }
        }
    }

    /// Drops files that have no change any more. `is_gone` answers only for files it knows.
    pub fn forget(&mut self, is_gone: impl Fn(&str) -> bool) {
        for list in &mut self.lists {
            list.files.retain(|path, _| !is_gone(path));
        }
        self.lines.retain(|path, _| !is_gone(path));
    }

    pub fn create(&mut self, name: &str, comment: &str) -> Result<String> {
        let name = self.checked_name(name, None)?;
        let id = Uuid::new_v4().to_string();
        self.lists.push(ChangeList {
            id: id.clone(),
            name,
            comment: comment.to_string(),
            is_active: false,
            files: BTreeMap::new(),
        });
        Ok(id)
    }

    /// Like [`Self::create`] with an identifier the caller chose, so that a change that is made
    /// again after a conflict gives the same list.
    pub fn create_with_id(&mut self, id: &str, name: &str) -> Result<()> {
        if self.list(id).is_some() {
            return Ok(());
        }
        let created = self.create(name, "")?;
        if let Some(list) = self.lists.iter_mut().find(|list| list.id == created) {
            list.id = id.to_string();
        }
        Ok(())
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        let name = self.checked_name(name, Some(id))?;
        self.list_mut(id)?.name = name;
        Ok(())
    }

    pub fn set_active(&mut self, id: &str) -> Result<()> {
        self.list_mut(id)?;
        for list in &mut self.lists {
            list.is_active = list.id == id;
        }
        Ok(())
    }

    /// The files of a deleted list go to the active one.
    pub fn delete(&mut self, id: &str) -> Result<()> {
        ensure!(
            self.lists.len() > 1,
            "The last changelist cannot be deleted."
        );
        let position = self.position(id)?;
        let deleted = self.lists.remove(position);
        self.repair_active(deleted.is_active);
        let active = self.active().id.clone();
        for lines in self.lines.values_mut().flatten() {
            if lines.list == id {
                lines.list = active.clone();
            }
        }
        for (path, kind) in deleted.files {
            self.list_mut(&active)?.files.insert(path, kind);
        }
        self.repair();
        Ok(())
    }

    fn repair_active(&mut self, is_needed: bool) {
        if is_needed && let Some(first) = self.lists.first_mut() {
            first.is_active = true;
        }
    }

    pub fn move_file(&mut self, path: &str, kind: ChangeKind, id: &str) -> Result<()> {
        self.position(id)?;
        self.lines.remove(path);
        for list in &mut self.lists {
            if list.id == id {
                list.files.insert(path.to_string(), kind);
            } else {
                list.files.remove(path);
            }
        }
        Ok(())
    }

    /// Says for every changed line of a file in which list it is.
    pub fn set_lines(
        &mut self,
        path: &str,
        kind: ChangeKind,
        lines: Vec<ListedLines>,
    ) -> Result<()> {
        let used: BTreeSet<String> = lines.iter().map(|lines| lines.list.clone()).collect();
        for id in &used {
            self.position(id)?;
        }
        let Some(first) = used.first() else {
            return Ok(());
        };
        if used.len() == 1 {
            return self.move_file(path, kind, first);
        }
        for list in &mut self.lists {
            if used.contains(&list.id) {
                list.files.insert(path.to_string(), kind);
            } else {
                list.files.remove(path);
            }
        }
        self.lines.insert(path.to_string(), lines);
        Ok(())
    }

    fn checked_name(&self, name: &str, id: Option<&str>) -> Result<String> {
        let name = name.trim();
        ensure!(!name.is_empty(), "A changelist needs a name.");
        ensure!(
            !self
                .lists
                .iter()
                .any(|list| list.name == name && Some(list.id.as_str()) != id),
            "There is already a changelist with the name \"{name}\"."
        );
        Ok(name.to_string())
    }

    fn position(&self, id: &str) -> Result<usize> {
        self.lists
            .iter()
            .position(|list| list.id == id)
            .context("This changelist does not exist any more.")
    }

    fn list_mut(&mut self, id: &str) -> Result<&mut ChangeList> {
        self.lists
            .iter_mut()
            .find(|list| list.id == id)
            .context("This changelist does not exist any more.")
    }

    /// Changes only the elements that say something else than these lists.
    pub fn write(&self, document: &mut IdeaDocument, macros: &PathMacros) -> Result<()> {
        let component = document.find_or_create_component(LISTS_COMPONENT)?;
        self.remove_other_lists(document, &component)?;
        for list in &self.lists {
            write_list(document, &component, list, macros)?;
        }
        self.write_lines(document, macros)
    }

    /// Also removes the second list of a name, whose files are in the first one now.
    fn remove_other_lists(
        &self,
        document: &mut IdeaDocument,
        component: &ElementPath,
    ) -> Result<()> {
        let removed: Vec<ElementPath> = {
            let tree = document.tree()?;
            let mut kept = BTreeSet::new();
            list_elements(find_component(tree.root_element(), LISTS_COMPONENT))
                .filter(|element| {
                    let list = self.lists.iter().find(|list| is_element_of(*element, list));
                    !list.is_some_and(|list| kept.insert(list.id.as_str()))
                })
                .map(ElementPath::of)
                .collect()
        };
        debug_assert!(!removed.contains(component));
        document.remove_elements(&removed)
    }

    fn write_lines(&self, document: &mut IdeaDocument, macros: &PathMacros) -> Result<()> {
        if document.component(LINES_COMPONENT)?.is_none() && self.lines.is_empty() {
            return Ok(());
        }
        let component = document.find_or_create_component(LINES_COMPONENT)?;
        let mut unwritten: BTreeMap<&str, &Vec<ListedLines>> = self
            .lines
            .iter()
            .map(|(path, lines)| (path.as_str(), lines))
            .collect();
        let removed: Vec<ElementPath> = {
            let tree = document.tree()?;
            find_component(tree.root_element(), LINES_COMPONENT)
                .into_iter()
                .flat_map(lines_elements)
                .filter(|file| {
                    let path = macros.expand(file.attribute("path").unwrap_or_default());
                    let is_current =
                        listed_lines(*file).as_ref() == unwritten.get(path.as_str()).copied();
                    if is_current {
                        unwritten.remove(path.as_str());
                    }
                    !is_current
                })
                .map(ElementPath::of)
                .collect()
        };
        document.remove_elements(&removed)?;
        for (path, lines) in unwritten {
            let ranges = lines
                .iter()
                .fold(NewElement::new("ranges"), |ranges, lines| {
                    ranges.child(
                        NewElement::new("range")
                            .attribute("start1", lines.old.start.to_string())
                            .attribute("end1", lines.old.end.to_string())
                            .attribute("start2", lines.new.start.to_string())
                            .attribute("end2", lines.new.end.to_string())
                            .attribute("changelist", lines.list.as_str()),
                    )
                });
            let file = NewElement::new("file")
                .attribute("path", macros.collapse(path))
                .child(ranges);
            document.add_element(&component, &file)?;
        }
        Ok(())
    }
}

fn write_list(
    document: &mut IdeaDocument,
    component: &ElementPath,
    list: &ChangeList,
    macros: &PathMacros,
) -> Result<()> {
    let find = |document: &IdeaDocument| -> Result<Option<ElementPath>> {
        let tree = document.tree()?;
        Ok(
            list_elements(find_component(tree.root_element(), LISTS_COMPONENT))
                .find(|element| is_element_of(*element, list))
                .map(ElementPath::of),
        )
    };
    let element = match find(document)? {
        Some(element) => element,
        None => {
            let position = {
                let tree = document.tree()?;
                list_elements(find_component(tree.root_element(), LISTS_COMPONENT)).count()
            };
            // JetBrains writes the lists before its options.
            document.insert_element(
                component,
                position,
                &NewElement::new("list")
                    .attribute("id", list.id.as_str())
                    .attribute("name", list.name.as_str())
                    .attribute("comment", list.comment.as_str()),
            )?
        }
    };
    document.set_attribute(&element, "id", &list.id)?;
    document.set_attribute(&element, "name", &list.name)?;
    if list.is_active {
        document.set_attribute(&element, "default", "true")?;
    } else {
        document.remove_attribute(&element, "default")?;
    }

    let mut unwritten = list.files.clone();
    let removed: Vec<ElementPath> = {
        let tree = document.tree()?;
        let Some(node) = list_elements(find_component(tree.root_element(), LISTS_COMPONENT))
            .find(|element| is_element_of(*element, list))
        else {
            bail!("the changelist \"{}\" could not be written", list.name);
        };
        element_children(node)
            .filter(|child| child.has_tag_name("change"))
            .filter(|change| !is_directory(*change))
            .filter(|change| {
                let files = files_of(*change, macros);
                let is_current = !files.is_empty()
                    && files
                        .iter()
                        .all(|(path, kind)| list.files.get(path) == Some(kind));
                if is_current {
                    for (path, _) in files {
                        unwritten.remove(&path);
                    }
                }
                !is_current
            })
            .map(ElementPath::of)
            .collect()
    };
    document.remove_elements(&removed)?;
    for (path, kind) in unwritten {
        let path = macros.collapse(&path);
        let mut change = NewElement::new("change");
        if kind != ChangeKind::Added {
            change = change
                .attribute("beforePath", path.as_str())
                .attribute("beforeDir", "false");
        }
        if kind != ChangeKind::Deleted {
            change = change
                .attribute("afterPath", path.as_str())
                .attribute("afterDir", "false");
        }
        document.add_element(&element, &change)?;
    }
    Ok(())
}

fn list_elements<'a, 'input>(
    component: Option<Node<'a, 'input>>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    component
        .into_iter()
        .flat_map(element_children)
        .filter(|child| child.has_tag_name("list"))
}

fn lines_elements<'a, 'input>(
    component: Node<'a, 'input>,
) -> impl Iterator<Item = Node<'a, 'input>> {
    element_children(component).filter(|child| child.has_tag_name("file"))
}

fn is_element_of(element: Node, list: &ChangeList) -> bool {
    match element.attribute("id") {
        Some(id) => id == list.id,
        None => element.attribute("name").unwrap_or(DEFAULT_LIST_NAME) == list.name,
    }
}

fn is_directory(change: Node) -> bool {
    [change.attribute("beforeDir"), change.attribute("afterDir")].contains(&Some("true"))
}

/// A renamed file gives both of its paths, because Git shows it as two changes.
fn files_of(change: Node, macros: &PathMacros) -> Vec<(String, ChangeKind)> {
    let path = |name: &str| {
        change
            .attribute(name)
            .filter(|path| !path.is_empty())
            .map(|path| macros.expand(path))
    };
    match (path("beforePath"), path("afterPath")) {
        (Some(before), Some(after)) if before != after => {
            vec![(before, ChangeKind::Deleted), (after, ChangeKind::Added)]
        }
        (Some(path), Some(_)) => vec![(path, ChangeKind::Modified)],
        (Some(path), None) => vec![(path, ChangeKind::Deleted)],
        (None, Some(path)) => vec![(path, ChangeKind::Added)],
        (None, None) => Vec::new(),
    }
}

fn listed_lines(file: Node) -> Option<Vec<ListedLines>> {
    let ranges = element_children(file).find(|child| child.has_tag_name("ranges"))?;
    element_children(ranges)
        .filter(|child| child.has_tag_name("range"))
        .map(|range| {
            let number = |name: &str| range.attribute(name)?.parse::<usize>().ok();
            Some(ListedLines {
                old: number("start1")?..number("end1")?,
                new: number("start2")?..number("end2")?,
                list: range.attribute("changelist")?.to_string(),
            })
        })
        .collect()
}

/// Which list each changed range of a file belongs to, although the file was edited or committed
/// since the lines were listed. Lines that are not known are new, so they go to the active list.
pub fn lists_of_ranges(
    ranges: &[(Range<usize>, Range<usize>)],
    listed: &[ListedLines],
    active: &str,
) -> Vec<String> {
    let touches =
        |one: &Range<usize>, other: &Range<usize>| one.start <= other.end && other.start <= one.end;
    ranges
        .iter()
        .map(|(old, new)| {
            listed
                .iter()
                .find(|lines| lines.old == *old && lines.new == *new)
                // An edit above moves the new lines, and a commit moves the old ones.
                .or_else(|| listed.iter().find(|lines| lines.old == *old))
                .or_else(|| listed.iter().find(|lines| lines.new == *new))
                .or_else(|| {
                    listed
                        .iter()
                        .find(|lines| touches(&lines.old, old) && touches(&lines.new, new))
                })
                .map_or(active, |lines| lines.list.as_str())
                .to_string()
        })
        .collect()
}

#[cfg(test)]
mod tests;
