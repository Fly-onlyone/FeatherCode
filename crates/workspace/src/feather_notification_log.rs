//! Every balloon and toast of the IDE, kept for the Notifications tool window. The list lives in
//! memory only, because a message can name files and hold text of them.

use std::{collections::VecDeque, rc::Rc, time::SystemTime};

use gpui::{App, EntityId, Global, SharedString, Window};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationSeverity {
    #[default]
    Information,
    Warning,
    Error,
}

#[derive(Clone)]
pub struct NotificationAction {
    pub label: SharedString,
    pub run: Rc<dyn Fn(&mut Window, &mut App)>,
}

#[derive(Clone, Default)]
pub struct NotificationRecord {
    pub title: Option<SharedString>,
    pub text: SharedString,
    pub severity: NotificationSeverity,
    pub actions: Vec<NotificationAction>,
    /// An offer to do something, which stays apart from the events until the user takes it up.
    pub is_suggestion: bool,
}

#[derive(Clone)]
pub struct LoggedNotification {
    pub id: u64,
    /// `None` for a notification that every window shows.
    pub workspace: Option<EntityId>,
    pub time: SystemTime,
    pub record: NotificationRecord,
    pub is_read: bool,
}

impl LoggedNotification {
    fn is_shown_in(&self, workspace: EntityId) -> bool {
        self.workspace.is_none_or(|owner| owner == workspace)
    }
}

/// The newest notification is first.
#[derive(Default)]
pub struct NotificationLog {
    entries: VecDeque<LoggedNotification>,
    next_id: u64,
}

impl Global for NotificationLog {}

impl NotificationLog {
    const LIMIT: usize = 200;

    pub fn record(workspace: Option<EntityId>, record: NotificationRecord, cx: &mut App) {
        let log = cx.default_global::<Self>();
        // The same message again moves to the top and does not repeat.
        log.entries.retain(|entry| {
            entry.workspace != workspace
                || entry.record.text != record.text
                || entry.record.title != record.title
        });
        log.next_id += 1;
        log.entries.push_front(LoggedNotification {
            id: log.next_id,
            workspace,
            time: SystemTime::now(),
            record,
            is_read: false,
        });
        log.entries.truncate(Self::LIMIT);
    }

    pub fn entries(workspace: EntityId, cx: &App) -> Vec<LoggedNotification> {
        cx.try_global::<Self>()
            .map(|log| {
                log.entries
                    .iter()
                    .filter(|entry| entry.is_shown_in(workspace))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn unread_count(workspace: EntityId, cx: &App) -> usize {
        cx.try_global::<Self>().map_or(0, |log| {
            log.entries
                .iter()
                .filter(|entry| !entry.is_read && entry.is_shown_in(workspace))
                .count()
        })
    }

    pub fn mark_read(workspace: EntityId, cx: &mut App) {
        // Writing the global notifies its observers, so an observer that calls this must not
        // write it again when there is nothing new.
        if Self::unread_count(workspace, cx) == 0 {
            return;
        }
        for entry in &mut cx.default_global::<Self>().entries {
            if entry.is_shown_in(workspace) {
                entry.is_read = true;
            }
        }
    }

    pub fn remove(id: u64, cx: &mut App) {
        cx.default_global::<Self>()
            .entries
            .retain(|entry| entry.id != id);
    }

    /// Removes the events of a window, or with `suggestions_too` everything of it.
    pub fn clear(workspace: EntityId, suggestions_too: bool, cx: &mut App) {
        cx.default_global::<Self>().entries.retain(|entry| {
            !entry.is_shown_in(workspace) || (entry.record.is_suggestion && !suggestions_too)
        });
    }

    /// Drops what belongs to a window that is gone.
    pub fn forget(workspace: EntityId, cx: &mut App) {
        cx.default_global::<Self>()
            .entries
            .retain(|entry| entry.workspace != Some(workspace));
    }
}
