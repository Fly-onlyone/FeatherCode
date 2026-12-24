//! Several selected rows, and what they stand for on the shelf.

use super::{CommitPanel, Row};
use crate::{
    ExtendSelectionDown, ExtendSelectionUp, SelectAllRows,
    shelf::{ShelvedFile, ShelvedList},
};
use collections::{HashMap, HashSet};
use gpui::{App, Context, ScrollStrategy, Window};
use std::path::PathBuf;

/// A list, and its files when only a part of them is chosen.
pub(super) type ShelvedPart = (ShelvedList, Option<Vec<ShelvedFile>>);

impl CommitPanel {
    pub(super) fn is_selected(&self, index: usize) -> bool {
        match self.selected {
            Some(selected) if self.marked.contains(&selected) => self.marked.contains(&index),
            selected => selected == Some(index),
        }
    }

    /// In the order of the list. The row with the focus is one of them.
    pub(super) fn selected_rows(&self) -> Vec<&Row> {
        match self.selected {
            Some(selected) if self.marked.contains(&selected) => self
                .marked
                .iter()
                .filter_map(|index| self.rows.get(*index))
                .collect(),
            _ => self.selected_row().into_iter().collect(),
        }
    }

    /// The rows to select again after the list was made anew, and where the selection began. There
    /// are none for a single row.
    pub(super) fn marked_rows(&self) -> (HashSet<Row>, Option<Row>) {
        let rows = self.selected_rows();
        if rows.len() < 2 {
            return (HashSet::default(), None);
        }
        let anchor = self.anchor.and_then(|index| self.rows.get(index)).cloned();
        (rows.into_iter().cloned().collect(), anchor)
    }

    pub(super) fn restore_marks(&mut self, (marked, anchor): (HashSet<Row>, Option<Row>)) {
        self.marked = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| marked.contains(row))
            .map(|(index, _)| index)
            .collect();
        self.anchor = anchor.and_then(|anchor| self.rows.iter().position(|row| *row == anchor));
    }

    /// Selects from where the selection began to this row.
    pub(super) fn extend_selection_to(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.rows.len() {
            return;
        }
        let anchor = self
            .anchor
            .or(self.selected)
            .filter(|anchor| *anchor < self.rows.len())
            .unwrap_or(index);
        self.marked = (anchor.min(index)..=anchor.max(index)).collect();
        self.anchor = Some(anchor);
        self.selected = Some(index);
        self.scroll_handle
            .scroll_to_item(index, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Adds a row to the selection or takes it out. One row always stays selected.
    pub(super) fn toggle_selection_of(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.rows.len() {
            return;
        }
        if let Some(selected) = self.selected
            && !self.marked.contains(&selected)
        {
            self.marked = [selected].into();
        }
        if !self.marked.contains(&index) {
            self.marked.insert(index);
            self.selected = Some(index);
        } else if self.marked.len() > 1 {
            self.marked.remove(&index);
            if self.selected == Some(index) {
                self.selected = self.marked.last().copied();
            }
        }
        self.anchor = Some(index);
        cx.notify();
    }

    pub(super) fn extend_selection_up(
        &mut self,
        _: &ExtendSelectionUp,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_selection_to(self.selected.map_or(0, |index| index.saturating_sub(1)), cx);
    }

    pub(super) fn extend_selection_down(
        &mut self,
        _: &ExtendSelectionDown,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.extend_selection_to(self.selected.map_or(0, |index| index + 1), cx);
    }

    pub(super) fn select_all_rows(
        &mut self,
        _: &SelectAllRows,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.rows.is_empty() {
            return;
        }
        self.marked = (0..self.rows.len()).collect();
        self.selected = self.selected.or(Some(0));
        self.anchor = Some(0);
        cx.notify();
    }

    // The shelf

    /// The paths of the shelved files that a row of a file or a folder stands for.
    pub(super) fn shelved_paths(&self, row: &Row) -> Vec<String> {
        match row {
            Row::ShelvedFile { path, .. } => vec![path.clone()],
            Row::ShelvedFolder { key, .. } => {
                self.files_of_groups.get(key).cloned().unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// The selected rows that are whole lists.
    pub(super) fn selected_shelves(&self, cx: &App) -> Vec<ShelvedList> {
        self.selected_rows()
            .into_iter()
            .filter_map(|row| match row {
                Row::Shelved(file) => self.shelved_list(file, cx).cloned(),
                _ => None,
            })
            .collect()
    }

    /// What the selected rows stand for. A row of a list stands for all of it.
    fn selected_shelved_parts(&self, cx: &App) -> Vec<ShelvedPart> {
        let mut order: Vec<PathBuf> = Vec::new();
        let mut chosen: HashMap<PathBuf, Option<HashSet<String>>> = HashMap::default();
        for row in self.selected_rows() {
            let (Row::Shelved(list)
            | Row::ShelvedFile { list, .. }
            | Row::ShelvedFolder { list, .. }) = row
            else {
                continue;
            };
            let paths = chosen.entry(list.clone()).or_insert_with(|| {
                order.push(list.clone());
                Some(HashSet::default())
            });
            if matches!(row, Row::Shelved(_)) {
                *paths = None;
            } else if let Some(paths) = paths {
                paths.extend(self.shelved_paths(row));
            }
        }
        order
            .into_iter()
            .filter_map(|file| {
                let list = self.shelved_list(&file, cx)?.clone();
                let paths = chosen.remove(&file)?;
                Some(part_of(list, paths))
            })
            .collect()
    }

    pub(super) fn selected_shelved_files(&self, cx: &App) -> Vec<ShelvedFile> {
        self.selected_shelved_parts(cx)
            .into_iter()
            .flat_map(|(list, files)| files.unwrap_or(list.files))
            .collect()
    }

    /// What an unshelve takes: the ticked files of the selected lists, or without ticks what is
    /// selected. A selected file without a tick counts more than the ticks of others.
    pub(super) fn parts_to_unshelve(&mut self, cx: &mut Context<Self>) -> Vec<ShelvedPart> {
        if self.busy.is_some() {
            return Vec::new();
        }
        let parts: Vec<ShelvedPart> = self
            .selected_shelved_parts(cx)
            .into_iter()
            .map(|(list, files)| {
                let ticked: HashSet<String> = list
                    .files
                    .iter()
                    .map(|file| file.path().to_string())
                    .filter(|path| {
                        self.ticked_shelved
                            .contains(&(list.file.clone(), path.clone()))
                    })
                    .collect();
                let are_ticks_meant = !ticked.is_empty()
                    && files
                        .as_ref()
                        .is_none_or(|files| files.iter().any(|file| ticked.contains(file.path())));
                if are_ticks_meant {
                    part_of(list, Some(ticked))
                } else {
                    (list, files)
                }
            })
            .collect();
        if parts.is_empty() {
            self.show_error("Select shelved changes first.", cx);
        }
        parts
    }
}

fn part_of(list: ShelvedList, paths: Option<HashSet<String>>) -> ShelvedPart {
    let Some(paths) = paths else {
        return (list, None);
    };
    let files: Vec<ShelvedFile> = list
        .files
        .iter()
        .filter(|file| paths.contains(file.path()))
        .cloned()
        .collect();
    let is_part = files.len() < list.files.len();
    (list, is_part.then_some(files))
}
