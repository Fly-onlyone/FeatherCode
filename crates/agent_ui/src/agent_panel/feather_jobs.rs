//! Feather: sessions that wait for a job which their agent has planned. The job runs only while
//! the process of the agent runs, so such a session is not done.

use super::*;
use ::feather_schedules::{ScheduledJob, local_time, now, waiting_jobs};

const JOBS_KEY_PREFIX: &str = "feather_agent_jobs";

fn jobs_key(conversation: &str) -> String {
    format!("{JOBS_KEY_PREFIX}:{conversation}")
}

/// An agent that continues a conversation brings its jobs back and says so only at the end of its
/// next turn, so they are remembered from the last one. `None` for a conversation that went on
/// without Feather until now.
pub(crate) fn remembered_jobs(conversation: &str, cx: &App) -> Option<Vec<ScheduledJob>> {
    let saved = KeyValueStore::global(cx)
        .read_kvp(&jobs_key(conversation))
        .log_err()
        .flatten()?;
    let jobs = serde_json::from_str::<Vec<ScheduledJob>>(&saved).log_err()?;
    Some(waiting_jobs(&jobs, now()))
}

/// Also remembers that there are none.
pub(crate) fn remember_jobs(conversation: &str, jobs: &[ScheduledJob], cx: &App) {
    let store = KeyValueStore::global(cx);
    let key = jobs_key(conversation);
    // A loop that chose its own times does not come back.
    let jobs = jobs
        .iter()
        .filter(|job| !job.schedule.is_empty())
        .collect::<Vec<_>>();
    let Some(text) = serde_json::to_string(&jobs).log_err() else {
        return;
    };
    cx.background_spawn(async move { store.write_kvp(key, text).await })
        .detach_and_log_err(cx);
}

/// When a session was used last. Opening it counts as a use, so ask before.
pub(crate) fn last_use_of_thread(
    thread_id: ThreadId,
    cx: &App,
) -> Option<::feather_schedules::Time> {
    let store = ThreadMetadataStore::try_global(cx)?;
    let updated_at = store.read(cx).entry(thread_id)?.updated_at;
    local_time(updated_at.timestamp_millis())
}

/// Tells the jobs in the history of a session how old they are.
pub(crate) fn restore_jobs_of_history(
    thread: &Entity<AcpThread>,
    last_used: Option<::feather_schedules::Time>,
    cx: &mut App,
) {
    if thread.read(cx).scheduled_jobs().is_empty() {
        return;
    }
    let session_id = thread.read(cx).session_id().0.clone();
    let remembered = remembered_jobs(&session_id, cx).unwrap_or_default();
    thread.update(cx, |thread, cx| {
        thread.set_age_of_history(&remembered, last_used, cx);
    });
    remember_changed_jobs(thread, cx);
}

pub(crate) fn remember_changed_jobs(thread: &Entity<AcpThread>, cx: &mut App) {
    let changed = thread.update(cx, |thread, _| thread.take_changed_jobs());
    if let Some(jobs) = changed {
        remember_jobs(&thread.read(cx).session_id().0, &jobs, cx);
    }
}

impl AgentPanel {
    /// Ends a thread that would go on by itself. Its conversation stays in the list of threads.
    pub fn end_thread(&mut self, thread_id: ThreadId, window: &mut Window, cx: &mut Context<Self>) {
        self.remove_retained_thread(&thread_id);
        if self.active_thread_id(cx) == Some(thread_id) {
            self.base_view = BaseView::Uninitialized;
            self.refresh_base_view_subscriptions(window, cx);
        }
        cx.emit(AgentPanelEvent::EntryChanged);
        cx.notify();
    }
}
