//! Feather: sessions that wait for a job which their agent has planned. The job runs only while
//! the process of the agent runs, so such a session is not done.

use super::*;
use ::feather_schedules::{ScheduledJob, now, waiting_jobs};

const JOBS_KEY_PREFIX: &str = "feather_terminal_agent_jobs";

fn jobs_key(conversation: &str) -> String {
    format!("{JOBS_KEY_PREFIX}:{conversation}")
}

/// An agent that continues a conversation brings its jobs back and says so only at the end of its
/// next turn, so they are remembered from the last one.
pub(super) fn remembered_jobs(conversation: Option<&str>, cx: &App) -> Vec<ScheduledJob> {
    let Some(conversation) = conversation else {
        return Vec::new();
    };
    let saved = KeyValueStore::global(cx)
        .read_kvp(&jobs_key(conversation))
        .log_err()
        .flatten();
    let jobs = saved.and_then(|text| serde_json::from_str::<Vec<ScheduledJob>>(&text).log_err());
    waiting_jobs(&jobs.unwrap_or_default(), now())
}

pub(super) fn remember_jobs(conversation: &str, jobs: &[ScheduledJob], cx: &App) {
    let store = KeyValueStore::global(cx);
    let key = jobs_key(conversation);
    let text = if jobs.is_empty() {
        None
    } else {
        serde_json::to_string(jobs).log_err()
    };
    cx.background_spawn(async move {
        match text {
            Some(text) => store.write_kvp(key, text).await,
            None => store.delete_kvp(key).await,
        }
    })
    .detach_and_log_err(cx);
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
