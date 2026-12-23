//! Paste from History and Recent Locations.

use std::{cell::RefCell, collections::VecDeque};

use editor::Editor;
use gpui::{App, ClipboardItem, Context, Global, Window};
use util::ResultExt as _;
use workspace::Workspace;

use crate::{
    popup::{Choice, ChoicePopup},
    statements::can_edit_lines,
};

const MAX_CLIPBOARD_ENTRIES: usize = 50;
const MAX_CLIPBOARD_LABEL_CHARS: usize = 200;

/// What was copied or cut in this session, newest first. It is kept in memory only, because it can
/// hold passwords.
#[derive(Default)]
pub(crate) struct ClipboardHistory(RefCell<VecDeque<ClipboardItem>>);

impl Global for ClipboardHistory {}

impl ClipboardHistory {
    fn entries(&self) -> Vec<ClipboardItem> {
        self.0.borrow().iter().cloned().collect()
    }

    #[cfg(test)]
    pub fn texts(&self) -> Vec<String> {
        self.0
            .borrow()
            .iter()
            .filter_map(ClipboardItem::text)
            .collect()
    }
}

pub(crate) fn record_copy(item: &ClipboardItem, cx: &App) {
    let Some(text) = item.text().filter(|text| !text.is_empty()) else {
        return;
    };
    let Some(history) = cx.try_global::<ClipboardHistory>() else {
        return;
    };
    let mut entries = history.0.borrow_mut();
    entries.retain(|entry| entry.text().as_ref() != Some(&text));
    entries.push_front(item.clone());
    entries.truncate(MAX_CLIPBOARD_ENTRIES);
}

pub(crate) fn paste_from_history(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
) {
    if !can_edit_lines(editor, cx) {
        return;
    }
    let Some(workspace) = editor.workspace() else {
        return;
    };
    let entries = cx
        .try_global::<ClipboardHistory>()
        .map(ClipboardHistory::entries)
        .unwrap_or_default();
    let choices = entries.iter().map(clipboard_choice).collect();
    let editor = cx.entity().downgrade();
    // Deferred because the workspace may not be updated while one of its items is.
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| {
            ChoicePopup::toggle(
                workspace,
                "Paste from history",
                choices,
                move |index, window, cx| {
                    let Some(item) = entries.get(index) else {
                        return;
                    };
                    editor
                        .update(cx, |editor, cx| editor.paste_item(item, window, cx))
                        .log_err();
                },
                window,
                cx,
            );
        });
    });
}

fn clipboard_choice(item: &ClipboardItem) -> Choice {
    let text = item.text().unwrap_or_default();
    let label = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_CLIPBOARD_LABEL_CHARS)
        .collect::<String>();
    let line_count = text.lines().count();
    let detail = if line_count > 1 {
        format!("{line_count} lines")
    } else {
        String::new()
    };
    Choice {
        label: label.into(),
        detail: detail.into(),
    }
}

// Feather: Recent Locations is one of the search popups.
pub(crate) fn toggle_recent_locations(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    feather_search::toggle_recent_locations(workspace, window, cx);
}
