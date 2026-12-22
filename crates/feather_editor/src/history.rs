//! Paste from History and Recent Locations.

use std::{cell::RefCell, collections::VecDeque};

use editor::Editor;
use gpui::{App, ClipboardItem, Context, Global, TaskExt as _, WeakEntity, Window};
use language::Point;
use project::ProjectPath;
use util::ResultExt as _;
use workspace::{Workspace, notifications::NotifyTaskExt as _};

use crate::{
    popup::{Choice, ChoicePopup},
    statements::can_edit_lines,
};

const MAX_CLIPBOARD_ENTRIES: usize = 50;
const MAX_CLIPBOARD_LABEL_CHARS: usize = 200;
const MAX_LOCATIONS: usize = 50;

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

/// The places in the navigation history of all panes, newest first.
fn visited_rows(workspace: &Workspace, cx: &App) -> Vec<(ProjectPath, u32)> {
    let mut visits = Vec::new();
    for pane in workspace.panes() {
        pane.read(cx)
            .nav_history()
            .for_each_entry(cx, &mut |entry, (project_path, _)| {
                if let Some(row) = entry.row {
                    visits.push((entry.timestamp, project_path, row));
                }
            });
    }
    visits.sort_by_key(|visit| std::cmp::Reverse(visit.0));

    let mut locations: Vec<(ProjectPath, u32)> = Vec::new();
    for (_, project_path, row) in visits {
        let location = (project_path, row);
        if !locations.contains(&location) {
            locations.push(location);
        }
    }
    locations.truncate(MAX_LOCATIONS);
    locations
}

pub(crate) fn toggle_recent_locations(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let visited = visited_rows(workspace, cx);
    let project = workspace.project().clone();

    cx.spawn_in(window, async move |workspace, cx| {
        let mut locations = Vec::new();
        let mut choices = Vec::new();
        for (project_path, row) in visited {
            let open_buffer = project.update(cx, |project, cx| {
                project.open_buffer(project_path.clone(), cx)
            });
            let Some(buffer) = open_buffer.await.log_err() else {
                continue;
            };
            let choice = buffer.read_with(cx, |buffer, cx| {
                let row = row.min(buffer.max_point().row);
                let line = buffer
                    .text_for_range(Point::new(row, 0)..Point::new(row, buffer.line_len(row)))
                    .collect::<String>();
                let file_name = buffer
                    .file()
                    .map(|file| file.file_name(cx).to_string())
                    .unwrap_or_default();
                Choice {
                    label: format!("{file_name}:{}", row + 1).into(),
                    detail: line.trim().to_string().into(),
                }
            });
            locations.push((project_path, row));
            choices.push(choice);
        }

        workspace.update_in(cx, |workspace, window, cx| {
            let weak_workspace = workspace.weak_handle();
            ChoicePopup::toggle(
                workspace,
                "Recent locations",
                choices,
                move |index, window, cx| {
                    let Some((project_path, row)) = locations.get(index) else {
                        return;
                    };
                    open_location(&weak_workspace, project_path.clone(), *row, window, cx);
                },
                window,
                cx,
            );
        })
    })
    .detach_and_log_err(cx);
}

fn open_location(
    workspace: &WeakEntity<Workspace>,
    project_path: ProjectPath,
    row: u32,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(open) = workspace
        .update(cx, |workspace, cx| {
            workspace.open_path(project_path, None, true, window, cx)
        })
        .log_err()
    else {
        return;
    };
    window
        .spawn(cx, async move |cx| {
            let item = open.await?;
            cx.update(|window, cx| {
                if let Some(editor) = item.act_as::<Editor>(cx) {
                    editor.update(cx, |editor, cx| {
                        editor.go_to_singleton_buffer_point(Point::new(row, 0), window, cx)
                    });
                }
            })
        })
        .detach_and_notify_err(workspace.clone(), window, cx);
}
