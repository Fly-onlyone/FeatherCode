//! An agent runs a hook at certain moments: Feather's own program, with the event as JSON on its
//! input. It writes what the event means into a small file that Feather watches. Of the event, only
//! the state, the id of the conversation and the beginnings of its scheduled prompts are kept.

use crate::{is_conversation_id, usage_limit::reset_time};
use anyhow::{Context as _, Result, ensure};
use feather_schedules::{MOST_JOBS, ScheduledJob, Time, keep_planning_times};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs,
    io::{self, Read as _},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(crate) const REPORT_ARGUMENT: &str = "--agent-report";
pub const REPORT_PATH_VARIABLE: &str = "FEATHER_AGENT_REPORT";
/// The event of a tool call holds the output of the tool.
const LONGEST_EVENT: u64 = 64 * 1024 * 1024;
const WRITE_ATTEMPTS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportedState {
    /// The agent has started, or a turn ended without news for the user.
    Ready,
    Working,
    /// The turn has ended. The agent goes on by itself when its background agents are done.
    Answered,
    Waiting,
    Done,
    Failed,
    /// The usage limit has ended the turn, see `AgentReport::limit_resets_at`.
    Paused,
    Ended,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentReport {
    pub state: ReportedState,
    /// The conversation that a later start can continue.
    pub conversation: Option<String>,
    /// Nanoseconds since 1970. Two reports with the same state are still two events.
    pub time: u64,
    /// What the agent says the conversation has cost so far. Feather never calculates it.
    ///
    /// No agent sends it with an event today, so it stays empty. Claude Code tells the amount only
    /// to a status line, and one that Feather set for a start would change what the user sees:
    /// without a status line of their own, Claude Code then leaves out hints of its footer, and
    /// with one, Feather would have to find and run it in their place.
    /// https://code.claude.com/docs/en/statusline
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_cost_usd: Option<f64>,
    /// The jobs that waited when the last turn ended. `None` while they are not known: the agent
    /// names them only at the end of a turn that no error cut, and has brought back those of its
    /// conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<Vec<ScheduledJob>>,
    /// When the program began the conversation that it is in, in nanoseconds since 1970. The id
    /// above stays that of the last one until the new one has a message. `None` for a program that
    /// does not say when it starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_began: Option<u64>,
    /// When the agent goes on, by the clock of this computer. Only a paused one has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_resets_at: Option<Time>,
}

/// Claude Code and Codex use the same names.
#[derive(Deserialize)]
struct HookEvent {
    hook_event_name: String,
    session_id: Option<String>,
    source: Option<String>,
    reason: Option<String>,
    notification_type: Option<String>,
    tool_name: Option<String>,
    error: Option<String>,
    /// After an error, the sentence that the user sees.
    last_assistant_message: Option<String>,
    background_tasks: Option<Vec<BackgroundTask>>,
    /// Read one by one, so that a strange entry does not hide the end of the turn.
    session_crons: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct BackgroundTask {
    #[serde(rename = "type")]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct SessionCron {
    id: String,
    schedule: String,
    recurring: bool,
    #[serde(default)]
    prompt: String,
}

fn jobs_of(crons: &serde_json::Value) -> Vec<ScheduledJob> {
    let listed_at = feather_schedules::now();
    crons
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cron| {
            let cron = SessionCron::deserialize(cron).ok()?;
            ScheduledJob::new(
                &cron.id,
                &cron.schedule,
                cron.recurring,
                &cron.prompt,
                listed_at,
            )
        })
        .take(MOST_JOBS)
        .collect()
}

impl AgentReport {
    /// `None` when the event changes nothing.
    pub fn from_event(
        event: &[u8],
        previous: Option<&AgentReport>,
        time: u64,
    ) -> Result<Option<Self>> {
        let event: HookEvent =
            serde_json::from_slice(event).context("the event of the agent is not readable")?;
        let is_waiting = previous.is_some_and(|report| report.state == ReportedState::Waiting);
        let mut has_conversation = true;
        let mut conversation_began = previous.and_then(|report| report.conversation_began);
        let mut jobs = previous.and_then(|report| report.jobs.clone());
        match event.hook_event_name.as_str() {
            "Stop" => {
                let mut listed = event.session_crons.as_ref().map_or_else(Vec::new, jobs_of);
                keep_planning_times(&mut listed, jobs.as_deref().unwrap_or_default());
                jobs = Some(listed);
            }
            // The turn can have planned some before the error, and the event does not name them.
            "StopFailure" => jobs = None,
            "SessionEnd" => jobs = Some(Vec::new()),
            "SessionStart" => match event.source.as_deref() {
                Some("startup" | "clear") => jobs = Some(Vec::new()),
                Some("resume" | "fork") => jobs = None,
                _ => {}
            },
            _ => {}
        }
        // Whatever else the agent reports ends the pause.
        let mut limit_resets_at = None;
        let state =
            match event.hook_event_name.as_str() {
                "SessionStart" => {
                    let source = event.source.as_deref();
                    if source == Some("compact") {
                        return Ok(None);
                    }
                    // A new conversation cannot be continued before it has a message.
                    has_conversation = matches!(source, Some("resume" | "fork"));
                    conversation_began = Some(time);
                    ReportedState::Ready
                }
                "UserPromptSubmit" => ReportedState::Working,
                "PreToolUse" if event.tool_name.as_deref() == Some("AskUserQuestion") => {
                    ReportedState::Waiting
                }
                "PermissionRequest" | "Elicitation" => ReportedState::Waiting,
                // Such an event can arrive after the end of the turn.
                "PostToolUse" | "PostToolUseFailure" | "ElicitationResult" if is_waiting => {
                    ReportedState::Working
                }
                "Notification" => match event.notification_type.as_deref() {
                    Some("permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog") => {
                        ReportedState::Waiting
                    }
                    // Claude Code does not send it while it waits for its usage limit.
                    Some("idle_prompt") => ReportedState::Ready,
                    Some("quota_auto_resume_fired") => ReportedState::Working,
                    // The computer slept past the reset, and the user has to press Enter.
                    Some("quota_auto_resume_stale") => ReportedState::Waiting,
                    Some("quota_auto_resume_disabled") => ReportedState::Failed,
                    _ => return Ok(None),
                },
                "Stop"
                    if event.background_tasks.iter().flatten().any(|task| {
                        matches!(task.kind.as_deref(), Some("subagent" | "workflow"))
                    }) =>
                {
                    ReportedState::Answered
                }
                "Stop" => ReportedState::Done,
                "StopFailure" => {
                    limit_resets_at = (event.error.as_deref() == Some("rate_limit"))
                        .then(|| {
                            let message = event.last_assistant_message.as_deref();
                            reset_time(message.unwrap_or_default(), feather_schedules::now())
                        })
                        .flatten();
                    match limit_resets_at {
                        Some(_) => ReportedState::Paused,
                        None => ReportedState::Failed,
                    }
                }
                "Interrupt" => ReportedState::Ready,
                // The program goes on with another conversation.
                "SessionEnd" if matches!(event.reason.as_deref(), Some("clear" | "resume")) => {
                    let had_jobs = previous
                        .and_then(|report| report.jobs.as_ref())
                        .is_some_and(|jobs| !jobs.is_empty());
                    if !had_jobs {
                        return Ok(None);
                    }
                    ReportedState::Ready
                }
                "SessionEnd" => ReportedState::Ended,
                _ => return Ok(None),
            };
        let conversation = event
            .session_id
            .filter(|id| has_conversation && is_conversation_id(id))
            .or_else(|| previous.and_then(|report| report.conversation.clone()));
        Ok(Some(Self {
            state,
            conversation,
            time,
            total_cost_usd: previous.and_then(|report| report.total_cost_usd),
            jobs,
            conversation_began,
            limit_resets_at,
        }))
    }

    pub fn from_file(content: &str) -> Result<Self> {
        serde_json::from_str(content).context("the report of an agent is not readable")
    }
}

/// Call it before anything else in `main`. Returns true when an agent started the program only to
/// report. A report that fails must not disturb the agent, so the program ends as if it had worked.
pub fn run_if_invoked() -> bool {
    if std::env::args_os().nth(1).as_deref() != Some(OsStr::new(REPORT_ARGUMENT)) {
        return false;
    }
    if let Err(error) = report() {
        eprintln!("{error:#}");
    }
    true
}

fn report() -> Result<()> {
    let path = std::env::var_os(REPORT_PATH_VARIABLE)
        .map(PathBuf::from)
        .context("no terminal of Feather waits for the report")?;
    let mut event = Vec::new();
    io::stdin()
        .lock()
        .take(LONGEST_EVENT)
        .read_to_end(&mut event)?;
    let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    write_report(&path, &event, u64::try_from(time)?)
}

fn write_report(path: &Path, event: &[u8], time: u64) -> Result<()> {
    // The variable is an input like any other. Only a report file is ever replaced.
    ensure!(
        path.is_absolute() && path.extension() == Some(OsStr::new("json")),
        "{} is no report file",
        path.display()
    );
    let previous = match fs::read_to_string(path) {
        Ok(content) => Some(AgentReport::from_file(&content)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let Some(report) = AgentReport::from_event(event, previous.as_ref(), time)? else {
        return Ok(());
    };
    let new_path = path.with_extension(format!("{}.new", std::process::id()));
    fs::write(&new_path, serde_json::to_vec(&report)?)?;
    let mut attempt = 1;
    loop {
        match fs::rename(&new_path, path) {
            Ok(()) => return Ok(()),
            // Windows refuses while Feather or another report has the file open.
            Err(error) if attempt == WRITE_ATTEMPTS => {
                fs::remove_file(&new_path)?;
                return Err(error.into());
            }
            Err(_) => {
                attempt += 1;
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn next(event: Value, previous: Option<&AgentReport>) -> Option<AgentReport> {
        AgentReport::from_event(event.to_string().as_bytes(), previous, 7).unwrap()
    }

    fn state(event: Value, previous: Option<ReportedState>) -> Option<ReportedState> {
        let previous = previous.map(|state| AgentReport {
            state,
            conversation: None,
            time: 1,
            total_cost_usd: None,
            jobs: None,
            conversation_began: None,
            limit_resets_at: None,
        });
        next(event, previous.as_ref()).map(|report| report.state)
    }

    #[test]
    fn test_a_turn_with_a_question() {
        use ReportedState::*;
        for (event, previous, expected) in [
            (
                json!({ "hook_event_name": "SessionStart", "source": "startup" }),
                None,
                Some(Ready),
            ),
            (
                json!({ "hook_event_name": "UserPromptSubmit", "prompt": "Fix it" }),
                Some(Ready),
                Some(Working),
            ),
            (
                json!({ "hook_event_name": "PostToolUse" }),
                Some(Working),
                None,
            ),
            (
                json!({ "hook_event_name": "PermissionRequest" }),
                Some(Working),
                Some(Waiting),
            ),
            (
                json!({ "hook_event_name": "PostToolUse" }),
                Some(Waiting),
                Some(Working),
            ),
            (
                json!({ "hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion" }),
                Some(Working),
                Some(Waiting),
            ),
            (
                json!({ "hook_event_name": "SessionStart", "source": "compact" }),
                Some(Working),
                None,
            ),
            (
                json!({ "hook_event_name": "Stop", "background_tasks": [] }),
                Some(Working),
                Some(Done),
            ),
            (
                json!({ "hook_event_name": "PostToolUse" }),
                Some(Done),
                None,
            ),
            (
                json!({ "hook_event_name": "StopFailure", "error": "server_error" }),
                Some(Working),
                Some(Failed),
            ),
            (
                json!({ "hook_event_name": "StopFailure", "error": "rate_limit" }),
                Some(Working),
                Some(Paused),
            ),
            (
                json!({ "hook_event_name": "SessionEnd", "reason": "clear" }),
                Some(Done),
                None,
            ),
            (
                json!({ "hook_event_name": "SessionEnd", "reason": "other" }),
                Some(Done),
                Some(Ended),
            ),
            (json!({ "hook_event_name": "New" }), Some(Working), None),
        ] {
            assert_eq!(state(event.clone(), previous), expected, "{event}");
        }
    }

    #[test]
    fn test_notifications_and_background_work() {
        use ReportedState::*;
        let notification =
            |kind: &str| json!({ "hook_event_name": "Notification", "notification_type": kind });
        assert_eq!(
            state(notification("permission_prompt"), Some(Working)),
            Some(Waiting)
        );
        assert_eq!(
            state(notification("idle_prompt"), Some(Working)),
            Some(Ready)
        );
        assert_eq!(state(notification("auth_success"), Some(Working)), None);

        let stop = |kind: &str| json!({ "hook_event_name": "Stop", "background_tasks": [{ "type": kind }] });
        assert_eq!(state(stop("subagent"), Some(Working)), Some(Answered));
        assert_eq!(state(stop("shell"), Some(Working)), Some(Done));
    }

    #[test]
    fn test_a_usage_limit_pauses_the_agent_until_it_goes_on() {
        let failed = |message: &str| {
            json!({
                "hook_event_name": "StopFailure",
                "error": "rate_limit",
                "last_assistant_message": message,
            })
        };
        let paused = next(
            failed("You've hit your session limit · resets 3:45pm"),
            None,
        )
        .unwrap();
        assert_eq!(paused.state, ReportedState::Paused);
        let resets_at = paused.limit_resets_at.unwrap();
        assert_eq!(resets_at.format("%H:%M").to_string(), "15:45");

        let notification =
            |kind: &str| json!({ "hook_event_name": "Notification", "notification_type": kind });
        for (event, expected) in [
            (
                notification("quota_auto_resume_fired"),
                ReportedState::Working,
            ),
            (
                notification("quota_auto_resume_stale"),
                ReportedState::Waiting,
            ),
            (
                notification("quota_auto_resume_disabled"),
                ReportedState::Failed,
            ),
            (notification("idle_prompt"), ReportedState::Ready),
            (
                json!({ "hook_event_name": "UserPromptSubmit" }),
                ReportedState::Working,
            ),
            (
                json!({ "hook_event_name": "SessionEnd", "reason": "other" }),
                ReportedState::Ended,
            ),
        ] {
            let after = next(event.clone(), Some(&paused)).unwrap();
            assert_eq!(after.state, expected, "{event}");
            assert_eq!(after.limit_resets_at, None, "{event}");
        }
        let before = stop(json!([cron("one", "53 15 * * *", false)]), None);
        let cut = next(failed(""), Some(&before)).unwrap();
        assert_eq!(cut.jobs, None, "the turn can have planned another");
        let idle = next(notification("idle_prompt"), Some(&cut)).unwrap();
        assert_eq!(idle.jobs, None);

        // They come late, and the agent still waits.
        for event in [
            json!({ "hook_event_name": "PostToolUse" }),
            notification("auth_success"),
        ] {
            assert_eq!(next(event.clone(), Some(&paused)), None, "{event}");
        }

        let message = "You've hit your monthly spend limit · raise it at https://claude.ai";
        let failed = next(failed(message), None).unwrap();
        assert_eq!(failed.state, ReportedState::Failed);
        assert_eq!(failed.limit_resets_at, None);
    }

    #[test]
    fn test_only_a_conversation_with_a_message_can_be_continued() {
        let started = next(
            json!({ "hook_event_name": "SessionStart", "source": "startup", "session_id": "one" }),
            None,
        )
        .unwrap();
        assert_eq!(started.conversation, None);
        let working = next(
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": "one" }),
            Some(&started),
        )
        .unwrap();
        assert_eq!(working.conversation.as_deref(), Some("one"));
        let cleared = next(
            json!({ "hook_event_name": "SessionStart", "source": "clear", "session_id": "two" }),
            Some(&working),
        )
        .unwrap();
        assert_eq!(cleared.conversation.as_deref(), Some("one"));
        let resumed = next(
            json!({ "hook_event_name": "SessionStart", "source": "resume", "session_id": "three" }),
            Some(&working),
        )
        .unwrap();
        assert_eq!(resumed.conversation.as_deref(), Some("three"));
        let strange = next(
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": "--help" }),
            Some(&resumed),
        )
        .unwrap();
        assert_eq!(strange.conversation.as_deref(), Some("three"));
    }

    #[test]
    fn test_a_cleared_conversation_is_told_before_its_first_prompt() {
        let event = |event: Value, previous: Option<&AgentReport>, time| {
            AgentReport::from_event(event.to_string().as_bytes(), previous, time).unwrap()
        };
        let start = |source: &str| json!({ "hook_event_name": "SessionStart", "source": source });
        let prompt = json!({ "hook_event_name": "UserPromptSubmit", "session_id": "one" });

        let started = event(start("startup"), None, 1).unwrap();
        assert_eq!(started.conversation_began, Some(1));
        let working = event(prompt.clone(), Some(&started), 2).unwrap();
        assert_eq!(working.conversation_began, Some(1));
        // The conversation goes on after it was summed up.
        assert_eq!(event(start("compact"), Some(&working), 3), None);

        let cleared = event(start("clear"), Some(&working), 4).unwrap();
        assert_eq!(cleared.conversation.as_deref(), Some("one"));
        assert_eq!(cleared.conversation_began, Some(4));
        // Feather can miss the report before this one.
        let working = event(prompt.clone(), Some(&cleared), 5).unwrap();
        assert_eq!(working.conversation_began, Some(4));
        // Codex does not tell its start.
        assert_eq!(event(prompt, None, 6).unwrap().conversation_began, None);
    }

    #[test]
    fn test_a_report_holds_no_text_of_the_conversation() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("report.json");
        let event = json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "one",
            "prompt": "a secret",
            "cwd": "/code/shop",
        })
        .to_string();
        write_report(&path, event.as_bytes(), 1).unwrap();
        write_report(&path, event.as_bytes(), 2).unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert!(!content.contains("secret") && !content.contains("shop"));
        assert_eq!(
            AgentReport::from_file(&content).unwrap(),
            AgentReport {
                state: ReportedState::Working,
                conversation: Some("one".into()),
                time: 2,
                total_cost_usd: None,
                jobs: None,
                conversation_began: None,
                limit_resets_at: None,
            }
        );
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    fn cron(id: &str, schedule: &str, recurring: bool) -> Value {
        json!({ "id": id, "schedule": schedule, "recurring": recurring, "prompt": "Check the build" })
    }

    fn stop(crons: Value, previous: Option<&AgentReport>) -> AgentReport {
        next(
            json!({ "hook_event_name": "Stop", "session_crons": crons }),
            previous,
        )
        .unwrap()
    }

    fn ids(report: &AgentReport) -> Vec<&str> {
        report
            .jobs
            .iter()
            .flatten()
            .map(|job| job.id.as_str())
            .collect()
    }

    #[test]
    fn test_the_jobs_are_those_of_the_last_end_of_a_turn() {
        let first = stop(
            json!([
                cron("one", "23 * * * *", true),
                cron("two", "0 9 * * 1-5", true)
            ]),
            None,
        );
        assert_eq!(first.state, ReportedState::Done);
        assert_eq!(ids(&first), ["one", "two"]);
        let working = next(
            json!({ "hook_event_name": "UserPromptSubmit" }),
            Some(&first),
        )
        .unwrap();
        assert_eq!(ids(&working), ["one", "two"]);
        let second = stop(json!([cron("two", "0 9 * * 1-5", true)]), Some(&working));
        assert_eq!(ids(&second), ["two"]);
        assert_eq!(ids(&stop(json!([]), Some(&second))), Vec::<&str>::new());
        // Codex and an older Claude Code do not send the list.
        let without = next(json!({ "hook_event_name": "Stop" }), Some(&second)).unwrap();
        assert_eq!(without.jobs, Some(Vec::new()));
    }

    #[test]
    fn test_the_jobs_end_with_the_conversation() {
        let with_job = stop(json!([cron("one", "23 * * * *", true)]), None);
        for reason in ["clear", "resume", "other"] {
            let ended = next(
                json!({ "hook_event_name": "SessionEnd", "reason": reason }),
                Some(&with_job),
            )
            .unwrap();
            assert_eq!(ended.jobs, Some(Vec::new()), "{reason}");
        }
        let cleared = next(
            json!({ "hook_event_name": "SessionStart", "source": "clear" }),
            Some(&with_job),
        )
        .unwrap();
        assert_eq!(cleared.jobs, Some(Vec::new()));
    }

    #[test]
    fn test_the_jobs_of_a_conversation_that_goes_on_are_not_known() {
        let start = |source: &str, previous: Option<&AgentReport>| {
            let event = json!({
                "hook_event_name": "SessionStart",
                "source": source,
                "session_id": "two",
            });
            next(event, previous).unwrap().jobs
        };
        let with_job = stop(json!([cron("one", "23 * * * *", true)]), None);
        assert_eq!(start("startup", None), Some(Vec::new()));
        assert_eq!(start("resume", None), None);
        assert_eq!(start("resume", Some(&with_job)), None);
    }

    #[test]
    fn test_a_job_keeps_its_age() {
        let mut first = stop(json!([cron("one", "23 * * * *", true)]), None);
        let planned_at = feather_schedules::now() - chrono::TimeDelta::days(20);
        for job in first.jobs.iter_mut().flatten() {
            job.planned_at = Some(planned_at);
        }
        let second = stop(json!([cron("one", "23 * * * *", true)]), Some(&first));
        assert_eq!(second.jobs.unwrap()[0].planned_at, Some(planned_at));
    }

    #[test]
    fn test_damaged_jobs_do_not_hide_the_others() {
        let mut crons = vec![
            json!(null),
            json!("text"),
            json!({ "id": 7, "schedule": "* * * * *", "recurring": true }),
            json!({ "id": "no-schedule", "recurring": true }),
            cron("never", "0 0 31 2 *", false),
            cron("good", "23 * * * *", true),
        ];
        assert_eq!(ids(&stop(json!(crons), None)), ["good"]);
        assert!(ids(&stop(json!({ "id": "one" }), None)).is_empty());
        crons.extend((0..200).map(|index| cron(&format!("job-{index}"), "23 * * * *", true)));
        assert_eq!(ids(&stop(json!(crons), None)).len(), MOST_JOBS);
    }

    #[test]
    fn test_an_older_report_and_a_past_job_can_be_read() {
        let old = AgentReport::from_file(r#"{"state":"done","conversation":"one","time":5}"#);
        let old = old.unwrap();
        assert_eq!((old.jobs, old.conversation_began), (None, None));

        let report = stop(json!([cron("once", "53 15 * * *", false)]), None);
        let written = serde_json::to_string(&report).unwrap();
        let read = AgentReport::from_file(&written).unwrap();
        assert_eq!(read, report);
        assert!(!read.jobs.unwrap()[0].is_over(feather_schedules::now()));

        let past = AgentReport::from_file(
            r#"{"state":"done","conversation":null,"time":5,"jobs":[{
                "id":"once","schedule":"53 15 * * *","recurring":false,"prompt":"Check",
                "runs_at":"2020-12-24T15:53:00"}]}"#,
        );
        assert!(past.unwrap().jobs.unwrap()[0].is_over(feather_schedules::now()));
    }

    #[test]
    fn test_a_report_goes_only_into_a_report_file() {
        let folder = tempfile::tempdir().unwrap();
        let event = br#"{ "hook_event_name": "Stop" }"#;
        assert!(write_report(Path::new("report.json"), event, 1).is_err());
        assert!(write_report(&folder.path().join("notes.txt"), event, 1).is_err());
        // The terminal is closed and its folder is gone.
        assert!(write_report(&folder.path().join("gone/report.json"), event, 1).is_err());
        assert!(!folder.path().join("gone").exists());
        // A file of something else is left alone.
        let other = folder.path().join("package.json");
        fs::write(&other, "{}").unwrap();
        assert!(write_report(&other, event, 1).is_err());
        assert_eq!(fs::read_to_string(&other).unwrap(), "{}");
    }
}
