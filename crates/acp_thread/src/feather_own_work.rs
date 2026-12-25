//! What an agent does without a message of the user. It plans jobs for itself, as Claude Code does
//! for `/loop`, and begins a turn when one of them is due.
//!
//! ACP has no words for either. The jobs are read from the tool calls that plan them, and the
//! connection tells when the agent says that it runs, see `AcpThread::agent_reports_running`.

use agent_client_protocol::{v1::schema as acp_v1, v2::schema as acp_v2};
use anyhow::Result;
use chrono::{Days, NaiveDateTime, TimeDelta};
use feather_schedules::{
    MOST_JOBS, ScheduledJob, keep_planning_times, local_time, now, waiting_jobs,
};
use gpui::Context;
use serde_json::Value;

use crate::{AcpThread, AcpThreadEvent, RequestPermissionOutcome, ToolCall, ToolCallStatus};

/// The id of the one wakeup that a loop can have.
const WAKEUP: &str = "wakeup";
/// The bounds that Claude Code keeps a wakeup in, in seconds.
const SHORTEST_WAIT: i64 = 60;
const LONGEST_WAIT: i64 = 3600;
/// A date without a year that is further away was in the past when the history was written.
const DAYS_AHEAD: Days = Days::new(180);

#[derive(Default)]
pub(crate) struct OwnWork {
    jobs: Vec<PlannedJob>,
    /// The jobs are others than when `take_changed_jobs` was called last.
    has_changed_jobs: bool,
    /// What the agent said last about itself.
    agent_runs: bool,
    /// A turn runs that nobody sent a message for.
    turn_runs: bool,
}

struct PlannedJob {
    call: acp_v2::ToolCallId,
    job: ScheduledJob,
}

/// What a tool call about jobs has done. The answer of the tool comes only while the agent runs:
/// a history has the text for the model instead.
struct PlanningCall<'a> {
    input: &'a Value,
    answer: Option<&'a Value>,
    text: String,
}

impl PlanningCall<'_> {
    fn text_of(&self, field: &str) -> Option<&str> {
        self.input.get(field)?.as_str()
    }

    fn answered(&self, field: &str) -> Option<&Value> {
        self.answer?.get(field)
    }

    fn created_job(&self, call: &acp_v2::ToolCallId, now: NaiveDateTime) -> Option<ScheduledJob> {
        let id = self
            .answered("id")
            .and_then(Value::as_str)
            .or_else(|| job_id_in(&self.text))
            .unwrap_or(&call.0);
        let recurring = self
            .input
            .get("recurring")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let mut job = ScheduledJob::new(
            id,
            self.text_of("cron")?,
            recurring,
            self.text_of("prompt")?,
            now,
        )?;
        if !recurring && let Some(runs_at) = self.answered("nextFireAt").and_then(time_of) {
            job.runs_at = Some(runs_at);
        }
        Some(job)
    }

    fn wakeup(&self, now: NaiveDateTime) -> Option<ScheduledJob> {
        let is_true = |value: Option<&Value>| value.and_then(Value::as_bool) == Some(true);
        if is_true(self.input.get("stop")) || is_true(self.answered("stopped")) {
            return None;
        }
        let runs_at = match self.answered("scheduledFor").and_then(time_of) {
            Some(time) => time,
            None => {
                let seconds = self.input.get("delaySeconds")?.as_f64()? as i64;
                now + TimeDelta::seconds(seconds.clamp(SHORTEST_WAIT, LONGEST_WAIT))
            }
        };
        Some(ScheduledJob::once(
            WAKEUP,
            self.text_of("prompt").unwrap_or_default(),
            runs_at,
        ))
    }

    fn listed_jobs(&self, now: NaiveDateTime) -> Option<Vec<ScheduledJob>> {
        let jobs = self.answered("jobs")?.as_array()?;
        Some(
            jobs.iter()
                .filter_map(|job| {
                    let recurring = job.get("recurring").and_then(Value::as_bool) == Some(true);
                    let mut listed = ScheduledJob::new(
                        job.get("id")?.as_str()?,
                        job.get("cron")?.as_str()?,
                        recurring,
                        job.get("prompt")?.as_str()?,
                        now,
                    )?;
                    if !recurring && let Some(runs_at) = job.get("nextFireAt").and_then(time_of) {
                        listed.runs_at = Some(runs_at);
                    }
                    Some(listed)
                })
                .take(MOST_JOBS)
                .collect(),
        )
    }
}

fn time_of(milliseconds: &Value) -> Option<NaiveDateTime> {
    // Claude Code writes some times with a fraction.
    local_time(milliseconds.as_f64()? as i64)
}

/// "Scheduled recurring job 1a2b3c4d (Every hour)."
fn job_id_in(text: &str) -> Option<&str> {
    ["job ", "task "].into_iter().find_map(|word| {
        let (_, rest) = text.split_once(word)?;
        let id = rest
            .split(|character: char| !character.is_ascii_alphanumeric())
            .next()?;
        (id.len() == 8 && id.chars().all(|character| character.is_ascii_hexdigit())).then_some(id)
    })
}

/// The answer of a tool, which the adapter of Claude Code hands on.
fn answer_in(meta: Option<&acp_v1::Meta>) -> Option<Value> {
    meta?.get("claudeCode")?.get("toolResponse").cloned()
}

fn tool_name(call: &ToolCall) -> Option<&str> {
    if let Some(name) = call.name.as_ref().or(call.tool_name.as_ref()) {
        return Some(name.as_ref());
    }
    call.meta
        .as_ref()?
        .get("claudeCode")?
        .get("toolName")?
        .as_str()
}

// The jobs.

impl AcpThread {
    /// The jobs that the agent has planned in this session and that have yet to run.
    pub fn scheduled_jobs(&self) -> Vec<ScheduledJob> {
        if self.own_work.jobs.is_empty() {
            return Vec::new();
        }
        let jobs = self
            .own_work
            .jobs
            .iter()
            .map(|planned| planned.job.clone())
            .collect::<Vec<_>>();
        waiting_jobs(&jobs, now())
    }

    /// Reads what a tool call did to the jobs. Call it with the update after it was applied.
    pub(crate) fn read_jobs(
        &mut self,
        id: &acp_v2::ToolCallId,
        meta: Option<&acp_v1::Meta>,
        cx: &mut Context<Self>,
    ) {
        let Some((_, call)) = self.tool_call(id) else {
            return;
        };
        let Some(name) = tool_name(call) else {
            return;
        };
        if !matches!(
            name,
            "CronCreate" | "CronDelete" | "CronList" | "ScheduleWakeup"
        ) {
            return;
        }
        let answer = answer_in(meta);
        if answer.is_none() && call.status() != ToolCallStatus::Completed {
            return;
        }
        let empty = Value::Null;
        let planning = PlanningCall {
            input: call.raw_input.as_ref().unwrap_or(&empty),
            answer: answer.as_ref(),
            text: call
                .content()
                .iter()
                .map(|content| content.to_markdown(cx))
                .collect(),
        };
        let now = now();
        // The result comes in several updates, of which one has the answer.
        let is_known = self.own_work.jobs.iter().any(|known| known.call == *id);
        if is_known && planning.answer.is_none() {
            return;
        }
        let (jobs, is_replaced): (Vec<ScheduledJob>, Box<dyn Fn(&PlannedJob) -> bool>) = match name
        {
            "CronCreate" => {
                let id = id.clone();
                (
                    planning.created_job(&id, now).into_iter().collect(),
                    Box::new(move |known| known.call == id),
                )
            }
            "CronDelete" => {
                let Some(deleted) = planning.text_of("id").map(str::to_owned) else {
                    return;
                };
                let ends_loop = planning.answered("endedLoopWakeup").is_some();
                (
                    Vec::new(),
                    Box::new(move |known| {
                        known.job.id == deleted || (ends_loop && known.job.id == WAKEUP)
                    }),
                )
            }
            "CronList" => {
                let Some(listed) = planning.listed_jobs(now) else {
                    return;
                };
                (listed, Box::new(|_| true))
            }
            _ => (
                planning.wakeup(now).into_iter().collect(),
                Box::new(|known| known.job.id == WAKEUP),
            ),
        };
        let mut jobs = jobs;
        let known = self.own_work.jobs.iter().map(|known| known.job.clone());
        keep_planning_times(&mut jobs, &known.collect::<Vec<_>>());
        self.own_work
            .jobs
            .retain(|known| !is_replaced(known) && !known.job.is_over(now));
        self.own_work
            .jobs
            .extend(jobs.into_iter().map(|job| PlannedJob {
                call: id.clone(),
                job,
            }));
        self.own_work.jobs.truncate(MOST_JOBS);
        self.own_work.has_changed_jobs = true;
        cx.emit(AcpThreadEvent::StatusChanged);
        cx.notify();
    }

    /// The updates so far were the history of a session that was opened again. Claude Code brings
    /// back what `CronCreate` planned, but no loop that chose its own times.
    pub fn history_was_loaded(&mut self, cx: &mut Context<Self>) {
        if self.own_work.jobs.is_empty() {
            return;
        }
        let latest = now().checked_add_days(DAYS_AHEAD);
        self.own_work.jobs.retain(|planned| {
            let job = &planned.job;
            if job.recurring {
                return true;
            }
            // The history does not say when it was written, so only a job with a date can be told
            // from one that has run.
            let mut fields = job.schedule.split_whitespace().skip(2);
            let has_date = fields.next().is_some_and(|day| day != "*")
                && fields.next().is_some_and(|month| month != "*");
            has_date && job.runs_at <= latest
        });
        cx.notify();
    }

    /// Says how old the jobs of a history can be, which does not tell it: as old as the ones that
    /// are remembered, or else as the last use of the session.
    pub fn set_age_of_history(
        &mut self,
        remembered: &[ScheduledJob],
        last_used: Option<NaiveDateTime>,
        cx: &mut Context<Self>,
    ) {
        for planned in &mut self.own_work.jobs {
            let job = &mut planned.job;
            if let Some(last_used) = last_used {
                job.planned_at = job.planned_at.map(|planned_at| planned_at.min(last_used));
            }
            keep_planning_times(std::slice::from_mut(job), remembered);
        }
        self.own_work.has_changed_jobs = true;
        cx.notify();
    }

    /// The jobs that wait, when they are others than at the last call.
    pub fn take_changed_jobs(&mut self) -> Option<Vec<ScheduledJob>> {
        std::mem::take(&mut self.own_work.has_changed_jobs).then(|| self.scheduled_jobs())
    }
}

// The turns.

impl AcpThread {
    /// The agent says that it runs, or that it is done. For a turn that the user began this is no
    /// news.
    pub fn agent_reports_running(&mut self, runs: bool, cx: &mut Context<Self>) {
        if self.uses_reported_activity() {
            return;
        }
        let ran = std::mem::replace(&mut self.own_work.agent_runs, runs);
        if !runs {
            self.end_own_turn(acp_v2::StopReason::EndTurn, cx);
        } else if !ran {
            self.begin_own_turn(cx);
        }
    }

    /// The agent can go on after the end of a turn without saying again that it runs.
    pub(crate) fn notice_own_output(
        &mut self,
        update: &acp_v1::SessionUpdate,
        cx: &mut Context<Self>,
    ) {
        let is_output = matches!(
            update,
            acp_v1::SessionUpdate::AgentMessageChunk(_)
                | acp_v1::SessionUpdate::AgentThoughtChunk(_)
                | acp_v1::SessionUpdate::ToolCall(_)
        );
        if is_output && self.own_work.agent_runs {
            self.begin_own_turn(cx);
        }
    }

    fn begin_own_turn(&mut self, cx: &mut Context<Self>) {
        if self.running_turn.is_some() || std::mem::replace(&mut self.own_work.turn_runs, true) {
            return;
        }
        self.set_foreground_state(
            acp_v2::StateUpdate::Running(acp_v2::RunningStateUpdate::new()),
            cx,
        );
        cx.emit(AcpThreadEvent::StatusChanged);
    }

    fn end_own_turn(&mut self, reason: acp_v2::StopReason, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.own_work.turn_runs) || self.running_turn.is_some() {
            return;
        }
        self.flush_streaming_text(cx);
        self.shrink_message_source_capacity(self.activity.first_entry_index());
        self.set_foreground_state(
            acp_v2::StateUpdate::Idle(
                acp_v2::IdleStateUpdate::new().stop_reason(Some(reason.clone())),
            ),
            cx,
        );
        cx.emit(AcpThreadEvent::StatusChanged);
        cx.emit(AcpThreadEvent::Stopped {
            activity_generation: self.activity.generation(),
            activity_duration: self.activity.duration(),
            stop_reason: Some(reason),
        });
    }

    /// The user stops the agent, or sends a message, which the agent takes into the turn that runs.
    pub(crate) fn stop_own_turn(
        &mut self,
        outcome: &RequestPermissionOutcome,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        // What still comes from the agent belongs to the turn that ends here.
        self.own_work.agent_runs = false;
        if !self.own_work.turn_runs {
            return Ok(());
        }
        if !matches!(outcome, RequestPermissionOutcome::Cancelled) {
            self.own_work.turn_runs = false;
            return Ok(());
        }
        self.connection.cancel(self.session_id(), cx)?;
        self.mark_stopped_at_end(cx);
        self.cancel_pending_turn_entries(cx);
        self.end_own_turn(acp_v2::StopReason::Cancelled, cx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, path::Path, rc::Rc};

    use agent_client_protocol::v1::schema as acp_v1;
    use chrono::TimeDelta;
    use feather_schedules::{ScheduledJob, now};
    use gpui::{Entity, Subscription, TestAppContext};
    use project::{FakeFs, Project};
    use serde_json::{Value, json};
    use settings::SettingsStore;
    use util::path_list::PathList;

    use super::job_id_in;
    use crate::{
        AcpThread, AcpThreadEvent, AgentConnection as _, StubAgentConnection, ThreadStatus,
    };

    async fn new_thread(
        connection: &StubAgentConnection,
        cx: &mut TestAppContext,
    ) -> Entity<AcpThread> {
        cx.update(|cx| {
            let mut settings_store = SettingsStore::test(cx);
            settings_store.register_setting::<feature_flags::FeatureFlagsSettings>();
            cx.set_global(settings_store);
        });
        let project = Project::test(FakeFs::new(cx.executor()), [], cx).await;
        cx.update(|cx| {
            Rc::new(connection.clone()).new_session(
                project,
                PathList::new(&[Path::new("/test")]),
                cx,
            )
        })
        .await
        .expect("a session")
    }

    fn update(thread: &Entity<AcpThread>, update: Value, cx: &mut TestAppContext) {
        let update = serde_json::from_value(update).expect("an update of a session");
        thread
            .update(cx, |thread, cx| thread.handle_session_update(update, cx))
            .expect("the update applies");
    }

    /// What the adapter of Claude Code sends for a tool. A history has no `answer`.
    fn use_tool(
        thread: &Entity<AcpThread>,
        tool: &str,
        input: Value,
        text: &str,
        answer: Option<Value>,
        cx: &mut TestAppContext,
    ) {
        let id = thread.read_with(cx, |thread, _| format!("call-{}", thread.entries().len()));
        let meta = json!({ "claudeCode": { "toolName": tool } });
        update(
            thread,
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": id,
                "title": tool,
                "status": "pending",
                "rawInput": input,
                "_meta": meta,
            }),
            cx,
        );
        update(
            thread,
            json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": id,
                "status": "completed",
                "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
                "_meta": meta,
            }),
            cx,
        );
        if let Some(answer) = answer {
            update(
                thread,
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "_meta": { "claudeCode": { "toolName": tool, "toolResponse": answer } },
                }),
                cx,
            );
        }
    }

    fn jobs(thread: &Entity<AcpThread>, cx: &TestAppContext) -> Vec<String> {
        thread.read_with(cx, |thread, _| {
            thread
                .scheduled_jobs()
                .into_iter()
                .map(|job| job.id)
                .collect()
        })
    }

    #[test]
    fn the_id_of_a_job_is_in_the_text_for_the_model() {
        assert_eq!(
            job_id_in("Scheduled recurring job 1a2b3c4d (Every hour at :23)."),
            Some("1a2b3c4d")
        );
        assert_eq!(
            job_id_in("Scheduled one-shot task 1a2b3c4d (Today at 15:53)."),
            Some("1a2b3c4d")
        );
        assert_eq!(job_id_in("Scheduled a job for you"), None);
        assert_eq!(job_id_in("Done"), None);
    }

    #[gpui::test]
    async fn the_jobs_follow_the_tools_of_the_agent(cx: &mut TestAppContext) {
        let thread = new_thread(&StubAgentConnection::new(), cx).await;
        let in_an_hour = (chrono::Utc::now() + TimeDelta::hours(1)).timestamp_millis();
        use_tool(
            &thread,
            "CronCreate",
            json!({ "cron": "23 * * * *", "prompt": "Check the build" }),
            "Scheduled recurring job aaaaaaaa (Every hour at :23).",
            Some(json!({ "id": "aaaaaaaa", "recurring": true })),
            cx,
        );
        use_tool(
            &thread,
            "CronCreate",
            json!({ "cron": "0 9 * * 1", "prompt": "Weekly", "recurring": true }),
            "Scheduled recurring job bbbbbbbb (Every Monday).",
            None,
            cx,
        );
        use_tool(
            &thread,
            "ScheduleWakeup",
            json!({ "delaySeconds": 600, "prompt": "/loop check", "reason": "soon" }),
            "Next wakeup scheduled",
            None,
            cx,
        );
        assert_eq!(jobs(&thread, cx), ["aaaaaaaa", "bbbbbbbb", "wakeup"]);
        assert!(thread.read_with(cx, |thread, cx| thread.needs_agent_process(cx)));

        // A loop has one wakeup.
        use_tool(
            &thread,
            "ScheduleWakeup",
            json!({ "delaySeconds": 60, "prompt": "/loop check", "reason": "soon" }),
            "Next wakeup scheduled",
            None,
            cx,
        );
        use_tool(
            &thread,
            "CronDelete",
            json!({ "id": "aaaaaaaa" }),
            "Cancelled job aaaaaaaa.",
            None,
            cx,
        );
        assert_eq!(jobs(&thread, cx), ["bbbbbbbb", "wakeup"]);
        use_tool(
            &thread,
            "ScheduleWakeup",
            json!({ "stop": true }),
            "The loop ended",
            None,
            cx,
        );
        assert_eq!(jobs(&thread, cx), ["bbbbbbbb"]);

        // The list of the agent is the truth.
        use_tool(
            &thread,
            "CronList",
            json!({}),
            "",
            Some(json!({ "jobs": [
                { "id": "cccccccc", "cron": "* * * * *", "prompt": "Often", "recurring": true },
                { "id": "dddddddd", "cron": "* * * * *", "prompt": "Once", "nextFireAt": in_an_hour },
                { "id": "damaged" },
            ] })),
            cx,
        );
        assert_eq!(jobs(&thread, cx), ["cccccccc", "dddddddd"]);
        use_tool(
            &thread,
            "CronList",
            json!({}),
            "",
            Some(json!({ "jobs": [] })),
            cx,
        );
        assert!(jobs(&thread, cx).is_empty());
        assert!(!thread.read_with(cx, |thread, cx| thread.needs_agent_process(cx)));
    }

    #[gpui::test]
    async fn a_job_that_ran_or_failed_does_not_wait(cx: &mut TestAppContext) {
        let thread = new_thread(&StubAgentConnection::new(), cx).await;
        use_tool(
            &thread,
            "CronCreate",
            json!({ "cron": "0 9 * * *", "prompt": "Once", "recurring": false }),
            "Scheduled one-shot task",
            Some(
                json!({ "id": "aaaaaaaa", "recurring": false, "nextFireAt": 1_600_000_000_000_i64 }),
            ),
            cx,
        );
        update(
            &thread,
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "refused",
                "title": "CronCreate",
                "status": "failed",
                "rawInput": { "cron": "23 * * * *", "prompt": "Check the build" },
                "_meta": { "claudeCode": { "toolName": "CronCreate" } },
            }),
            cx,
        );
        assert!(jobs(&thread, cx).is_empty());
    }

    #[gpui::test]
    async fn a_history_brings_back_only_what_the_agent_restores(cx: &mut TestAppContext) {
        let thread = new_thread(&StubAgentConnection::new(), cx).await;
        for (id, cron, recurring) in [
            ("aaaaaaaa", "23 * * * *", true),
            // It may have run long ago.
            ("bbbbbbbb", "53 15 * * *", false),
        ] {
            use_tool(
                &thread,
                "CronCreate",
                json!({ "cron": cron, "prompt": "Check", "recurring": recurring }),
                &format!("Scheduled job {id}"),
                None,
                cx,
            );
        }
        let soon = now() + TimeDelta::days(3);
        let past = now() - TimeDelta::days(3);
        for (id, time) in [("cccccccc", soon), ("dddddddd", past)] {
            use_tool(
                &thread,
                "CronCreate",
                json!({
                    "cron": time.format("%-M %-H %-d %-m *").to_string(),
                    "prompt": "Check",
                    "recurring": false,
                }),
                &format!("Scheduled job {id}"),
                None,
                cx,
            );
        }
        use_tool(
            &thread,
            "ScheduleWakeup",
            json!({ "delaySeconds": 600, "prompt": "/loop check", "reason": "soon" }),
            "Next wakeup scheduled",
            None,
            cx,
        );
        thread.update(cx, |thread, cx| thread.history_was_loaded(cx));
        assert_eq!(jobs(&thread, cx), ["aaaaaaaa", "cccccccc"]);
    }

    #[gpui::test]
    async fn a_recurring_job_of_an_old_history_does_not_wait(cx: &mut TestAppContext) {
        let day = |days: i64| Some(now() - TimeDelta::days(days));
        for (last_used, remembered, waits) in [
            (None, None, true),
            (day(20), None, true),
            (day(40), None, false),
            // The session was used since, but the job is no younger for that.
            (day(1), day(40), false),
            (day(1), day(20), true),
        ] {
            let thread = new_thread(&StubAgentConnection::new(), cx).await;
            use_tool(
                &thread,
                "CronCreate",
                json!({ "cron": "23 * * * *", "prompt": "Check", "recurring": true }),
                "Scheduled job aaaaaaaa",
                None,
                cx,
            );
            thread.update(cx, |thread, cx| {
                thread.history_was_loaded(cx);
                let remembered = thread
                    .scheduled_jobs()
                    .into_iter()
                    .map(|job| ScheduledJob {
                        planned_at: remembered,
                        ..job
                    })
                    .collect::<Vec<_>>();
                thread.set_age_of_history(&remembered, last_used, cx);
                let changed = thread.take_changed_jobs().unwrap();
                assert_eq!(
                    changed.len(),
                    usize::from(waits),
                    "{last_used:?} {remembered:?}"
                );
                assert!(thread.take_changed_jobs().is_none());
            });
        }
    }

    fn count_ends(
        thread: &Entity<AcpThread>,
        cx: &mut TestAppContext,
    ) -> (Rc<RefCell<usize>>, Subscription) {
        let ends = Rc::new(RefCell::new(0));
        let subscription = cx.update(|cx| {
            let ends = ends.clone();
            cx.subscribe(thread, move |_, event, _| {
                if matches!(event, AcpThreadEvent::Stopped { .. }) {
                    *ends.borrow_mut() += 1;
                }
            })
        });
        (ends, subscription)
    }

    fn status(thread: &Entity<AcpThread>, cx: &TestAppContext) -> ThreadStatus {
        thread.read_with(cx, |thread, _| thread.status())
    }

    fn say_running(thread: &Entity<AcpThread>, runs: bool, cx: &mut TestAppContext) {
        thread.update(cx, |thread, cx| thread.agent_reports_running(runs, cx));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn a_turn_of_the_agent_shows_as_work(cx: &mut TestAppContext) {
        let connection = StubAgentConnection::new();
        let thread = new_thread(&connection, cx).await;
        let (ends, _subscription) = count_ends(&thread, cx);

        // The turn of the user is the business of the prompt.
        let turn = thread.update(cx, |thread, cx| thread.send_raw("Hello", cx));
        cx.run_until_parked();
        say_running(&thread, true, cx);
        let session_id = thread.read_with(cx, |thread, _| thread.session_id().clone());
        connection.end_turn(session_id, acp_v1::StopReason::EndTurn);
        turn.await.expect("the turn ends");
        cx.run_until_parked();
        assert_eq!(status(&thread, cx), ThreadStatus::Idle);
        say_running(&thread, false, cx);
        assert_eq!(*ends.borrow(), 1);

        say_running(&thread, true, cx);
        assert_eq!(status(&thread, cx), ThreadStatus::Generating);
        say_running(&thread, true, cx);
        say_running(&thread, false, cx);
        assert_eq!(status(&thread, cx), ThreadStatus::Idle);
        assert_eq!(*ends.borrow(), 2);
    }

    #[gpui::test]
    async fn the_user_can_stop_a_turn_of_the_agent(cx: &mut TestAppContext) {
        let connection = StubAgentConnection::new();
        let thread = new_thread(&connection, cx).await;
        let (ends, _subscription) = count_ends(&thread, cx);
        say_running(&thread, true, cx);
        let text = |text: &str| {
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text },
            })
        };
        update(&thread, text("Checking"), cx);

        thread
            .update(cx, |thread, cx| thread.cancel(cx))
            .await
            .expect("the turn stops");
        assert_eq!(connection.take_cancel_calls().len(), 1);
        assert_eq!(status(&thread, cx), ThreadStatus::Idle);
        assert!(thread.read_with(cx, |thread, _| thread.is_stopped_after(0)));
        // What was on its way does not begin another turn.
        update(&thread, text(" the build"), cx);
        say_running(&thread, false, cx);
        assert_eq!(status(&thread, cx), ThreadStatus::Idle);
        assert_eq!(*ends.borrow(), 1);
    }
}
