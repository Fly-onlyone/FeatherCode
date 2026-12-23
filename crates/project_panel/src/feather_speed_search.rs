//! Typing in the tree searches the rows that it shows, as the Speed Search of a JetBrains IDE.

use std::collections::HashSet;

use gpui::{Context, KeyDownEvent, Window, actions};
use ui::prelude::*;
use util::rel_path::RelPath;

use crate::{ProjectPanel, SelectedEntry, entry_file_name, feather_nodes::NodeId};

actions!(
    project_panel,
    [
        /// Removes the last letter of the search.
        SpeedSearchBackspace,
        /// Adds a space to the search.
        SpeedSearchSpace,
    ]
);

fn lowercase(character: char) -> char {
    character.to_lowercase().next().unwrap_or(character)
}

/// Whether a word starts at this letter: "project_panel.rs" and "ProjectPanel" have several.
fn starts_word(letters: &[(usize, char)], index: usize) -> bool {
    let Some((_, letter)) = letters.get(index).copied() else {
        return false;
    };
    let Some((_, previous)) = index
        .checked_sub(1)
        .and_then(|previous| letters.get(previous))
        .copied()
    else {
        return true;
    };
    (letter.is_alphanumeric() && !previous.is_alphanumeric())
        || (previous.is_lowercase() && letter.is_uppercase())
        || (letter.is_numeric() && !previous.is_numeric())
}

/// Matches the letters from `wanted_index` on, each one right after the one before or at the
/// start of a later word. A space lets the next letter be anywhere.
fn match_word_starts(
    query: &[char],
    letters: &[(usize, char)],
    wanted_index: usize,
    previous: Option<usize>,
    anywhere: bool,
    failed: &mut HashSet<(usize, Option<usize>)>,
    matched: &mut Vec<usize>,
) -> bool {
    let Some(wanted) = query.get(wanted_index).copied() else {
        return true;
    };
    if wanted == ' ' {
        return match_word_starts(
            query,
            letters,
            wanted_index + 1,
            previous,
            true,
            failed,
            matched,
        );
    }
    if failed.contains(&(wanted_index, previous)) {
        return false;
    }
    let start = previous.map_or(0, |previous| previous + 1);
    for index in start..letters.len() {
        let Some((position, letter)) = letters.get(index).copied() else {
            break;
        };
        let continues = previous.is_some() && index == start;
        if lowercase(letter) != wanted || !(continues || anywhere || starts_word(letters, index)) {
            continue;
        }
        matched.push(position);
        if match_word_starts(
            query,
            letters,
            wanted_index + 1,
            Some(index),
            false,
            failed,
            matched,
        ) {
            return true;
        }
        matched.pop();
    }
    failed.insert((wanted_index, previous));
    false
}

/// The byte positions in `name` of the letters that `query` finds, or `None` when it does not
/// match. A part of the name matches, and so do the first letters of its words.
pub(crate) fn matched_positions(query: &str, name: &str) -> Option<Vec<usize>> {
    let query: Vec<char> = query.chars().map(lowercase).collect();
    if query.is_empty() {
        return Some(Vec::new());
    }
    let letters: Vec<(usize, char)> = name.char_indices().collect();
    let in_one_piece = |start: &usize| {
        query.iter().enumerate().all(|(offset, wanted)| {
            letters
                .get(start + offset)
                .is_some_and(|(_, letter)| lowercase(*letter) == *wanted)
        })
    };
    let start = (0..letters.len())
        .filter(in_one_piece)
        .find(|start| starts_word(&letters, *start))
        .or_else(|| (0..letters.len()).find(in_one_piece));
    if let Some(start) = start {
        return Some(
            letters
                .iter()
                .skip(start)
                .take(query.len())
                .map(|(position, _)| *position)
                .collect(),
        );
    }
    let mut matched = Vec::new();
    match_word_starts(
        &query,
        &letters,
        0,
        None,
        false,
        &mut HashSet::new(),
        &mut matched,
    )
    .then_some(matched)
}

/// A row that the search can go to.
enum SearchRow {
    Entry(SelectedEntry),
    Node(NodeId),
}

impl ProjectPanel {
    /// The rows of the tree with the text they show, in their order.
    fn speed_search_rows(&self, cx: &App) -> Vec<(SearchRow, String)> {
        let project = self.project.read(cx);
        let mut rows = Vec::new();
        for visible in &self.state.visible_entries {
            let Some(worktree) = project.worktree_for_id(visible.worktree_id, cx) else {
                continue;
            };
            let root_name = worktree.read(cx).root_name();
            let shown_paths = visible.index.get_or_init(|| {
                visible
                    .entries
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect()
            });
            for entry in &visible.entries {
                let (_, difference) = Self::calculate_depth_and_difference(entry, shown_paths);
                let name = if difference > 1 {
                    entry
                        .path
                        .last_n_components(difference)
                        .map(RelPath::as_unix_str)
                        .unwrap_or_default()
                        .to_string()
                } else {
                    entry_file_name(entry, root_name).to_string()
                };
                rows.push((
                    SearchRow::Entry(SelectedEntry {
                        worktree_id: visible.worktree_id,
                        entry_id: entry.id,
                    }),
                    name,
                ));
            }
        }
        rows.extend(self.feather.extra.rows.iter().map(|row| {
            (
                SearchRow::Node(row.node.id.clone()),
                row.node.label.to_string(),
            )
        }));
        rows
    }

    fn selected_row_index(&self, rows: &[(SearchRow, String)]) -> Option<usize> {
        let node = self.selected_node();
        rows.iter().position(|(row, _)| match row {
            SearchRow::Entry(entry) => self.selection == Some(*entry),
            SearchRow::Node(id) => node == Some(id),
        })
    }

    /// Selects the first row that matches, starting `step` rows from the selected one and going
    /// on in the direction of `forward`.
    fn go_to_match(&mut self, step: usize, forward: bool, cx: &mut Context<Self>) {
        let Some(query) = self.feather.speed_search.clone() else {
            return;
        };
        let rows = self.speed_search_rows(cx);
        let count = rows.len();
        if count == 0 {
            return;
        }
        let selected = self.selected_row_index(&rows).unwrap_or(0);
        let found = (step..count + step).find_map(|distance| {
            let distance = distance % count;
            let index = if forward {
                (selected + distance) % count
            } else {
                (selected + count - distance) % count
            };
            rows.get(index)
                .filter(|(_, name)| matched_positions(&query, name).is_some())
        });
        match found {
            Some((SearchRow::Entry(entry), _)) => {
                let entry = *entry;
                self.selection = Some(entry);
                self.marked_entries.clear();
                self.autoscroll(cx);
            }
            Some((SearchRow::Node(id), _)) => {
                let id = id.clone();
                self.select_node(id, cx);
            }
            None => {}
        }
        cx.notify();
    }

    /// Whether any row matches the search.
    pub(crate) fn speed_search_has_match(&self, cx: &App) -> bool {
        self.feather.speed_search.as_ref().is_none_or(|query| {
            self.speed_search_rows(cx)
                .iter()
                .any(|(_, name)| matched_positions(query, name).is_some())
        })
    }

    /// The letters of a row to highlight.
    pub(crate) fn speed_search_positions(&self, name: &str) -> Vec<usize> {
        self.feather
            .speed_search
            .as_ref()
            .and_then(|query| matched_positions(query, name))
            .unwrap_or_default()
    }

    pub(crate) fn speed_search_next(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        if self.feather.speed_search.is_none() {
            return false;
        }
        self.go_to_match(1, forward, cx);
        true
    }

    pub(crate) fn end_speed_search(&mut self, cx: &mut Context<Self>) -> bool {
        let was_searching = self.feather.speed_search.take().is_some();
        if was_searching {
            cx.notify();
        }
        was_searching
    }

    fn type_in_speed_search(&mut self, typed: &str, cx: &mut Context<Self>) {
        self.feather
            .speed_search
            .get_or_insert_default()
            .push_str(typed);
        self.go_to_match(0, true, cx);
        cx.notify();
    }

    pub(crate) fn speed_search_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Keys reach here only when nothing is bound to them, so that the keys of the tree
        // stay as they are.
        if !self.focus_handle.is_focused(window) || self.state.edit_state.is_some() {
            return;
        }
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.platform
            || modifiers.function
            || ((modifiers.control || modifiers.alt) && !event.prefer_character_input)
        {
            return;
        }
        let Some(typed) = keystroke.key_char.as_deref() else {
            return;
        };
        if typed.is_empty()
            || typed.chars().any(char::is_control)
            || (self.feather.speed_search.is_none() && typed.trim().is_empty())
        {
            return;
        }
        let typed = typed.to_string();
        self.type_in_speed_search(&typed, cx);
        cx.stop_propagation();
    }

    pub(crate) fn speed_search_backspace(
        &mut self,
        _: &SpeedSearchBackspace,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(query) = self.feather.speed_search.as_mut() else {
            return;
        };
        query.pop();
        if query.is_empty() {
            self.end_speed_search(cx);
        } else {
            self.go_to_match(0, true, cx);
            cx.notify();
        }
    }

    pub(crate) fn speed_search_space(
        &mut self,
        _: &SpeedSearchSpace,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.feather.speed_search.is_some() {
            self.type_in_speed_search(" ", cx);
        }
    }

    /// The field over the tree that shows what was typed.
    pub(crate) fn render_speed_search(&self, cx: &App) -> Option<impl IntoElement + use<>> {
        let query = self.feather.speed_search.clone()?;
        let color = if self.speed_search_has_match(cx) {
            Color::Default
        } else {
            Color::Error
        };
        Some(
            h_flex()
                .debug_selector(|| "project-panel-speed-search".into())
                .absolute()
                .top_0()
                .right_2()
                .gap_1()
                .px_2()
                .py_0p5()
                .elevation_2(cx)
                .child(
                    Icon::new(IconName::MagnifyingGlass)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(Label::new(query).color(color)),
        )
    }
}
