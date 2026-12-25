//! The results of one search: the places, how they are grouped into a tree, and which of them
//! are excluded.

use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    sync::Arc,
};

use gpui::{Entity, ScrollStrategy, SharedString, UniformListScrollHandle};
use language::{Anchor, Buffer, BufferSnapshot, Point, ToOffset as _, ToPoint as _};

pub(crate) const ITEM_LIMIT: usize = 10_000;
/// The longest text of a line that a row shows, in bytes.
const LINE_LIMIT: usize = 200;
/// How much of a long line stays in front of the match.
const LINE_LEAD: usize = 40;

/// In the order in which JetBrains lists the groups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum UsageType {
    Write,
    Read,
    Call,
    Import,
    Comment,
    StringLiteral,
    Unclassified,
}

impl UsageType {
    pub fn label(self) -> &'static str {
        match self {
            Self::Write => "Value write",
            Self::Read => "Value read",
            Self::Call => "Function call",
            Self::Import => "Usage in import",
            Self::Comment => "Usage in comments",
            Self::StringLiteral => "Usage in string constants",
            Self::Unclassified => "Unclassified",
        }
    }
}

/// One place that a search found.
#[derive(Clone)]
pub(crate) struct Usage {
    pub buffer: Entity<Buffer>,
    pub range: Range<Anchor>,
    pub offset: usize,
    /// The directory as the tree names it, empty for a file at the root.
    pub directory: Arc<str>,
    pub file_name: Arc<str>,
    /// Zero-based.
    pub row: u32,
    /// The line without its indentation, cut to a readable length.
    pub text: SharedString,
    /// The match, as a byte range of `text`.
    pub highlight: Range<usize>,
    /// The matched text, by which a replacement sees that it is still there.
    pub found: String,
    pub usage_type: UsageType,
    pub excluded: bool,
}

impl Usage {
    pub fn new(
        buffer: Entity<Buffer>,
        snapshot: &BufferSnapshot,
        range: Range<Anchor>,
        directory: Arc<str>,
        file_name: Arc<str>,
    ) -> Self {
        let offsets = range.start.to_offset(snapshot)..range.end.to_offset(snapshot);
        let start: Point = range.start.to_point(snapshot);
        let end: Point = range.end.to_point(snapshot);
        let line = snapshot
            .text_for_range(
                Point::new(start.row, 0)..Point::new(start.row, snapshot.line_len(start.row)),
            )
            .collect::<String>();
        let match_end = if end.row == start.row {
            end.column as usize
        } else {
            line.len()
        };
        let (text, highlight) = shown_line(&line, start.column as usize..match_end);
        Self {
            buffer,
            found: snapshot.text_for_range(offsets.clone()).collect(),
            offset: offsets.start,
            range,
            directory,
            file_name,
            row: start.row,
            text: text.into(),
            highlight,
            usage_type: UsageType::Unclassified,
            excluded: false,
        }
    }
}

fn boundary_at_or_before(text: &str, mut index: usize) -> usize {
    index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The part of a line that a row shows, and the match in that part.
pub(crate) fn shown_line(line: &str, found: Range<usize>) -> (String, Range<usize>) {
    let found_start = boundary_at_or_before(line, found.start);
    let found_end = boundary_at_or_before(line, found.end).max(found_start);
    let mut start = (line.len() - line.trim_start().len()).min(found_start);
    let mut prefix = "";
    if found_start - start > LINE_LIMIT - LINE_LEAD {
        start = boundary_at_or_before(line, found_start - LINE_LEAD);
        prefix = "…";
    }
    let mut end = line.trim_end().len().max(start);
    let mut suffix = "";
    if end - start > LINE_LIMIT {
        end = boundary_at_or_before(line, start + LINE_LIMIT);
        suffix = "…";
    }
    let shown = line.get(start..end).unwrap_or_default().replace('\t', " ");
    let highlight = found_start.clamp(start, end) - start + prefix.len()
        ..found_end.clamp(start, end) - start + prefix.len();
    (format!("{prefix}{shown}{suffix}"), highlight)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Grouping {
    pub usage_type: bool,
    pub directory: bool,
    pub file: bool,
}

impl Default for Grouping {
    fn default() -> Self {
        Self {
            usage_type: true,
            directory: true,
            file: true,
        }
    }
}

/// Which kinds of access are listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Filters {
    pub read: bool,
    pub write: bool,
    pub import: bool,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            read: true,
            write: true,
            import: true,
        }
    }
}

impl Filters {
    fn allows(&self, usage_type: UsageType) -> bool {
        match usage_type {
            // A call reads what it calls.
            UsageType::Read | UsageType::Call => self.read,
            UsageType::Write => self.write,
            UsageType::Import => self.import,
            UsageType::Comment | UsageType::StringLiteral | UsageType::Unclassified => true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GroupKind {
    UsageType,
    Directory,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Row {
    Group {
        key: Arc<str>,
        kind: GroupKind,
        label: SharedString,
        depth: usize,
        count: usize,
        /// Whether all of its usages are excluded.
        excluded: bool,
    },
    Usage {
        index: usize,
        depth: usize,
    },
}

/// What is selected, named so that it stays selected while rows come and go.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Selection {
    Group(Arc<str>),
    Usage(usize),
}

#[derive(Default)]
pub(crate) struct Results {
    pub usages: Vec<Usage>,
    pub grouping: Grouping,
    pub filters: Filters,
    pub rows: Vec<Row>,
    collapsed: HashSet<Arc<str>>,
    selection: Option<Selection>,
    pub scroll_handle: UniformListScrollHandle,
}

/// The names of the groups that hold one usage, from the outermost one, each with its key.
fn groups_of(usage: &Usage, grouping: Grouping) -> Vec<(Arc<str>, GroupKind, SharedString)> {
    let mut parts: Vec<(GroupKind, &str, SharedString)> = Vec::new();
    if grouping.usage_type {
        let label = usage.usage_type.label();
        parts.push((GroupKind::UsageType, label, label.into()));
    }
    if grouping.directory && !usage.directory.is_empty() {
        parts.push((
            GroupKind::Directory,
            &usage.directory,
            usage.directory.to_string().into(),
        ));
    }
    if grouping.file {
        let label = if grouping.directory || usage.directory.is_empty() {
            usage.file_name.to_string()
        } else {
            format!("{}  {}", usage.file_name, usage.directory)
        };
        parts.push((GroupKind::File, &usage.file_name, label.into()));
    }

    let mut key = String::new();
    parts
        .into_iter()
        .map(|(kind, part, label)| {
            // Two files of one name in different directories are two groups.
            if kind == GroupKind::File {
                key.push_str(&usage.directory);
                key.push('/');
            }
            key.push_str(part);
            key.push('\u{1}');
            (Arc::from(key.as_str()), kind, label)
        })
        .collect()
}

impl Results {
    /// Takes in as many as the limit leaves room for, and tells whether some were left out.
    pub fn add(&mut self, usages: impl IntoIterator<Item = Usage>) -> bool {
        for usage in usages {
            if self.usages.len() >= ITEM_LIMIT {
                return true;
            }
            self.usages.push(usage);
        }
        false
    }

    pub fn clear(&mut self) {
        self.usages.clear();
        self.rows.clear();
        self.selection = None;
    }

    pub fn file_count(&self) -> usize {
        self.usages
            .iter()
            .map(|usage| (&usage.directory, &usage.file_name))
            .collect::<HashSet<_>>()
            .len()
    }

    /// The usages that the filters let through, in the order of the tree.
    pub fn ordered(&self) -> Vec<usize> {
        let mut indices = (0..self.usages.len())
            .filter(|index| {
                self.usages
                    .get(*index)
                    .is_some_and(|usage| self.filters.allows(usage.usage_type))
            })
            .collect::<Vec<_>>();
        let by_type = self.grouping.usage_type;
        indices.sort_by(|left, right| {
            let (Some(left), Some(right)) = (self.usages.get(*left), self.usages.get(*right))
            else {
                return std::cmp::Ordering::Equal;
            };
            let left_type = by_type.then_some(left.usage_type);
            let right_type = by_type.then_some(right.usage_type);
            (left_type, &left.directory, &left.file_name, left.offset).cmp(&(
                right_type,
                &right.directory,
                &right.file_name,
                right.offset,
            ))
        });
        indices
    }

    /// Builds the rows anew. The selection stays on what it was on.
    pub fn rebuild(&mut self) {
        let ordered = self.ordered();
        let groups = ordered
            .iter()
            .filter_map(|index| Some((*index, self.usages.get(*index)?)))
            .map(|(index, usage)| (index, groups_of(usage, self.grouping), usage.excluded))
            .collect::<Vec<_>>();

        let mut counts: HashMap<Arc<str>, (usize, usize)> = HashMap::new();
        for (_, path, excluded) in &groups {
            for (key, _, _) in path {
                let count = counts.entry(key.clone()).or_default();
                count.0 += 1;
                count.1 += usize::from(*excluded);
            }
        }

        let mut rows = Vec::new();
        let mut open: Vec<Arc<str>> = Vec::new();
        for (index, path, _) in groups {
            let shared = open
                .iter()
                .zip(&path)
                .take_while(|(open, (key, _, _))| *open == key)
                .count();
            open.truncate(shared);
            let mut hidden = open.iter().any(|key| self.collapsed.contains(key));
            for (depth, (key, kind, label)) in path.iter().enumerate().skip(shared) {
                if !hidden {
                    let (count, excluded) = counts.get(key).copied().unwrap_or_default();
                    rows.push(Row::Group {
                        key: key.clone(),
                        kind: *kind,
                        label: label.clone(),
                        depth,
                        count,
                        excluded: excluded == count,
                    });
                }
                open.push(key.clone());
                hidden |= self.collapsed.contains(key);
            }
            if !hidden {
                rows.push(Row::Usage {
                    index,
                    depth: path.len(),
                });
            }
        }
        self.rows = rows;
        // Replace Selected and Exclude must not reach a hit that a filter has hidden.
        if let Some(index) = self.selected_usage()
            && !self
                .usages
                .get(index)
                .is_some_and(|usage| self.filters.allows(usage.usage_type))
        {
            self.selection = None;
        }
    }

    fn selection_of(row: &Row) -> Selection {
        match row {
            Row::Group { key, .. } => Selection::Group(key.clone()),
            Row::Usage { index, .. } => Selection::Usage(*index),
        }
    }

    pub fn selected_row(&self) -> Option<usize> {
        let selection = self.selection.as_ref()?;
        self.rows
            .iter()
            .position(|row| Self::selection_of(row) == *selection)
    }

    pub fn selected_usage(&self) -> Option<usize> {
        match self.selection {
            Some(Selection::Usage(index)) => Some(index),
            _ => None,
        }
    }

    pub fn select(&mut self, row: usize) {
        if let Some(selected) = self.rows.get(row) {
            self.selection = Some(Self::selection_of(selected));
            self.scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    pub fn select_next(&mut self) {
        let next = match self.selected_row() {
            Some(row) if row + 1 < self.rows.len() => row + 1,
            _ => 0,
        };
        self.select(next);
    }

    pub fn select_previous(&mut self) {
        let previous = match self.selected_row() {
            Some(row) if row > 0 => row - 1,
            _ => self.rows.len().saturating_sub(1),
        };
        self.select(previous);
    }

    pub fn select_last(&mut self) {
        self.select(self.rows.len().saturating_sub(1));
    }

    pub fn is_expanded(&self, key: &str) -> bool {
        !self.collapsed.contains(key)
    }

    pub fn toggle(&mut self, key: &Arc<str>) {
        if !self.collapsed.remove(key) {
            self.collapsed.insert(key.clone());
        }
        self.rebuild();
        // A hit inside the group that was just closed has no row any more.
        if self.selection.is_some() && self.selected_row().is_none() {
            self.selection = Some(Selection::Group(key.clone()));
        }
    }

    pub fn expand_all(&mut self) {
        self.collapsed.clear();
        self.rebuild();
    }

    pub fn collapse_all(&mut self) {
        let grouping = self.grouping;
        self.collapsed = self
            .usages
            .iter()
            .flat_map(|usage| groups_of(usage, grouping))
            .map(|(key, _, _)| key)
            .collect();
        self.rebuild();
        if self.selected_row().is_none() {
            self.select(0);
        }
    }

    /// Opens the selected group, or moves into it when it is open already.
    pub fn expand_selected(&mut self) {
        let Some(Selection::Group(key)) = self.selection.clone() else {
            return;
        };
        if self.is_expanded(&key) {
            self.select_next();
        } else {
            self.toggle(&key);
        }
    }

    /// Closes the selected group, or moves to the group of the selected row.
    pub fn collapse_selected(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let depth = match self.rows.get(row) {
            Some(Row::Group { key, depth, .. }) => {
                let (key, depth) = (key.clone(), *depth);
                if self.is_expanded(&key) {
                    self.toggle(&key);
                    return;
                }
                depth
            }
            Some(Row::Usage { depth, .. }) => *depth,
            None => return,
        };
        let parent = self
            .rows
            .iter()
            .take(row)
            .rposition(|row| matches!(row, Row::Group { depth: other, .. } if *other < depth));
        if let Some(parent) = parent {
            self.select(parent);
        }
    }

    /// Moves to the usage before or after the selected one, past closed groups and excluded
    /// usages, and wraps at the ends. Returns it.
    pub fn step(&mut self, forward: bool) -> Option<usize> {
        let mut ordered = self.ordered();
        if !forward {
            ordered.reverse();
        }
        let start = match self.selection.clone() {
            Some(Selection::Usage(index)) => ordered
                .iter()
                .position(|other| *other == index)
                .map(|position| position + 1),
            Some(Selection::Group(key)) => {
                let grouping = self.grouping;
                let holds = |index: &usize| {
                    self.usages.get(*index).is_some_and(|usage| {
                        groups_of(usage, grouping)
                            .iter()
                            .any(|(other, _, _)| *other == key)
                    })
                };
                // Backwards from a group means what is above its row.
                if forward {
                    ordered.iter().position(holds)
                } else {
                    ordered.iter().rposition(holds).map(|position| position + 1)
                }
            }
            None => None,
        }
        .unwrap_or(0);
        let next = (0..ordered.len())
            .filter_map(|offset| ordered.get((start + offset) % ordered.len()).copied())
            .find(|index| self.usages.get(*index).is_some_and(|usage| !usage.excluded))?;
        self.reveal(next);
        Some(next)
    }

    fn reveal(&mut self, index: usize) {
        let Some(usage) = self.usages.get(index) else {
            return;
        };
        for (key, _, _) in groups_of(usage, self.grouping) {
            self.collapsed.remove(&key);
        }
        self.selection = Some(Selection::Usage(index));
        self.rebuild();
        if let Some(row) = self.selected_row() {
            self.scroll_handle
                .scroll_to_item(row, ScrollStrategy::Nearest);
        }
    }

    /// The usages of the selected row: itself, or all in the selected group.
    pub fn under_selection(&self) -> Vec<usize> {
        match &self.selection {
            Some(Selection::Usage(index)) => vec![*index],
            Some(Selection::Group(key)) => self
                .ordered()
                .into_iter()
                .filter(|index| {
                    self.usages.get(*index).is_some_and(|usage| {
                        groups_of(usage, self.grouping)
                            .iter()
                            .any(|(other, _, _)| other == key)
                    })
                })
                .collect(),
            None => Vec::new(),
        }
    }

    pub fn set_excluded(&mut self, excluded: bool) {
        for index in self.under_selection() {
            if let Some(usage) = self.usages.get_mut(index) {
                usage.excluded = excluded;
            }
        }
        self.rebuild();
    }

    /// What Delete does: excludes the selected row, or takes it back in when it is excluded.
    pub fn toggle_excluded(&mut self) {
        let exclude = self
            .under_selection()
            .into_iter()
            .any(|index| self.usages.get(index).is_some_and(|usage| !usage.excluded));
        self.set_excluded(exclude);
        if exclude && self.selected_usage().is_some() {
            self.select_next();
        }
    }

    /// Takes away the usages at these indices, which a replacement has used up.
    pub fn remove(&mut self, removed: &HashSet<usize>) {
        let mut index = 0;
        self.usages.retain(|_| {
            let keep = !removed.contains(&index);
            index += 1;
            keep
        });
        self.selection = None;
        self.rebuild();
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, TestAppContext};

    use super::*;

    fn usage(
        directory: &str,
        file_name: &str,
        row: u32,
        usage_type: UsageType,
        cx: &mut TestAppContext,
    ) -> Usage {
        let buffer = cx.new(|cx| Buffer::local("let one = 1;\n".repeat(20), cx));
        let snapshot = buffer.read_with(cx, |buffer, _| buffer.snapshot());
        let range =
            snapshot.anchor_after(Point::new(row, 4))..snapshot.anchor_before(Point::new(row, 7));
        let mut usage = Usage::new(buffer, &snapshot, range, directory.into(), file_name.into());
        usage.usage_type = usage_type;
        usage
    }

    fn shown(results: &Results) -> Vec<String> {
        results
            .rows
            .iter()
            .map(|row| match row {
                Row::Group {
                    label,
                    depth,
                    count,
                    ..
                } => format!("{}{label} {count}", " ".repeat(*depth)),
                Row::Usage { index, depth } => {
                    let usage = &results.usages[*index];
                    let excluded = if usage.excluded { " excluded" } else { "" };
                    format!("{}{}{excluded}", " ".repeat(*depth), usage.row + 1)
                }
            })
            .collect()
    }

    fn sample(cx: &mut TestAppContext) -> Results {
        let mut results = Results::default();
        results.add([
            usage("src", "b.rs", 3, UsageType::Read, cx),
            usage("src", "a.rs", 1, UsageType::Read, cx),
            usage("src", "a.rs", 0, UsageType::Write, cx),
            usage("", "main.rs", 2, UsageType::Read, cx),
        ]);
        results.rebuild();
        results
    }

    #[gpui::test]
    fn the_tree_goes_by_kind_directory_and_file(cx: &mut TestAppContext) {
        let results = sample(cx);
        assert_eq!(
            shown(&results),
            [
                "Value write 1",
                " src 1",
                "  a.rs 1",
                "   1",
                "Value read 3",
                " main.rs 1",
                "  3",
                " src 2",
                "  a.rs 1",
                "   2",
                "  b.rs 1",
                "   4",
            ]
        );
    }

    #[gpui::test]
    fn without_groups_the_usages_are_a_list_by_file(cx: &mut TestAppContext) {
        let mut results = sample(cx);
        results.grouping = Grouping {
            usage_type: false,
            directory: false,
            file: false,
        };
        results.rebuild();
        assert_eq!(shown(&results), ["3", "1", "2", "4"]);
    }

    #[gpui::test]
    fn the_next_occurrence_opens_closed_groups_and_passes_excluded_ones(cx: &mut TestAppContext) {
        let mut results = sample(cx);
        results.collapse_all();
        assert_eq!(shown(&results), ["Value write 1", "Value read 3"]);

        let first = results.step(true).expect("a usage");
        assert_eq!(results.usages[first].row, 0);
        let second = results.step(true).expect("a usage");
        assert_eq!(results.usages[second].row, 2);
        results.toggle_excluded();

        results.step(false);
        let back = results.selected_usage().expect("a usage");
        assert_eq!(results.usages[back].row, 0);
        let past = results.step(true).expect("a usage");
        assert_eq!(results.usages[past].row, 1, "the excluded one is passed");
        results.step(true);
        let wrapped = results.step(true).expect("a usage");
        assert_eq!(results.usages[wrapped].row, 0);
    }

    #[gpui::test]
    fn delete_excludes_a_group_and_takes_it_back(cx: &mut TestAppContext) {
        let mut results = sample(cx);
        results.select(4);
        results.toggle_excluded();
        assert_eq!(
            results.usages.iter().filter(|usage| usage.excluded).count(),
            3
        );
        results.toggle_excluded();
        assert!(results.usages.iter().all(|usage| !usage.excluded));
    }

    #[gpui::test]
    fn a_hidden_kind_of_access_is_not_listed(cx: &mut TestAppContext) {
        let mut results = sample(cx);
        results.filters.read = false;
        results.rebuild();
        assert_eq!(
            shown(&results),
            ["Value write 1", " src 1", "  a.rs 1", "   1"]
        );
    }

    #[gpui::test]
    fn a_hit_that_loses_its_row_is_not_acted_on(cx: &mut TestAppContext) {
        let mut results = sample(cx);
        results.select(3);
        assert_eq!(results.under_selection(), [2]);
        results.filters.write = false;
        results.rebuild();
        assert_eq!(results.selected_usage(), None);
        assert!(results.under_selection().is_empty());
        results.toggle_excluded();
        assert!(results.usages.iter().all(|usage| !usage.excluded));

        results.filters.write = true;
        results.rebuild();
        results.select(3);
        let file = match &results.rows[2] {
            Row::Group { key, .. } => key.clone(),
            Row::Usage { .. } => panic!("the third row is a file"),
        };
        results.toggle(&file);
        assert_eq!(results.selected_usage(), None);
        assert_eq!(results.selected_row(), Some(2), "the closed group");
    }

    #[test]
    fn a_long_line_is_cut_around_its_match() {
        let line = format!("    {}needle{}", "a".repeat(500), "b".repeat(500));
        let (text, highlight) = shown_line(&line, 504..510);
        assert_eq!(&text[highlight], "needle");
        assert!(text.len() < 220);

        let (text, highlight) = shown_line("\tlet needle = 1;", 5..11);
        assert_eq!(text, "let needle = 1;");
        assert_eq!(&text[highlight], "needle");
    }
}
