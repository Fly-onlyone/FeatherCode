//! The jobs that a session of Claude Code has planned, read from its file. Claude Code brings them
//! back when the session is continued, and says so only at the end of the next turn.
//!
//! The lines are not documented. One that looks different counts as not there.

use std::io::{self, BufRead, Read as _};

use chrono::{DateTime, Utc};
use feather_schedules::{ScheduledJob, Time, local_time, waiting_jobs};
use serde::Deserialize;
use serde_json::Value;

/// A file can hold pictures and the output of whole commands. A call that plans a job, and its
/// answer, are far shorter.
const LONGEST_LINE: usize = 4 * 1024 * 1024;
/// A call without an answer is searched for in every later line.
const MOST_OPEN_CALLS: usize = 100;
/// It stands in the name of each tool that plans or deletes a job.
const TOOL_NAME: &str = "\"Cron";

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Line {
    #[serde(rename = "type")]
    kind: Option<String>,
    is_sidechain: Option<bool>,
    timestamp: Option<DateTime<Utc>>,
    message: Option<Message>,
    tool_use_result: Option<Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Message {
    content: Value,
}

/// What a call does when the tool has done it.
enum Call {
    Create {
        schedule: String,
        recurring: bool,
        prompt: String,
        planned_at: Time,
    },
    Delete {
        job_id: String,
    },
}

#[derive(Default)]
struct Reading {
    /// The calls that wait for their answers, by their ids.
    open_calls: Vec<(String, Call)>,
    jobs: Vec<ScheduledJob>,
}

impl Reading {
    /// Whether the line can plan or delete a job, or answer a call that does. To look for the words
    /// is much quicker than to read every line.
    fn concerns(&self, line: &str) -> bool {
        line.contains(TOOL_NAME) || self.open_calls.iter().any(|(id, _)| line.contains(id))
    }

    fn take(&mut self, line: Line) {
        // The jobs of a subagent are not those of the session.
        if line.is_sidechain == Some(true) {
            return;
        }
        let Some(blocks) = line
            .message
            .as_ref()
            .and_then(|message| message.content.as_array())
        else {
            return;
        };
        for block in blocks {
            match (line.kind.as_deref(), block["type"].as_str()) {
                (Some("assistant"), Some("tool_use")) => self.take_call(block, line.timestamp),
                (Some("user"), Some("tool_result")) => {
                    self.take_answer(block, line.tool_use_result.as_ref())
                }
                _ => {}
            }
        }
    }

    fn take_call(&mut self, block: &Value, time: Option<DateTime<Utc>>) {
        let Some(id) = block["id"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        let input = &block["input"];
        let call = match block["name"].as_str() {
            Some("CronCreate") => {
                let (Some(schedule), Some(prompt), Some(planned_at)) = (
                    input["cron"].as_str(),
                    input["prompt"].as_str(),
                    time.and_then(|time| local_time(time.timestamp_millis())),
                ) else {
                    return;
                };
                Call::Create {
                    schedule: schedule.to_owned(),
                    recurring: input["recurring"].as_bool().unwrap_or(true),
                    prompt: prompt.to_owned(),
                    planned_at,
                }
            }
            Some("CronDelete") => {
                let Some(job_id) = input["id"].as_str() else {
                    return;
                };
                Call::Delete {
                    job_id: job_id.to_owned(),
                }
            }
            _ => return,
        };
        if self.open_calls.len() >= MOST_OPEN_CALLS {
            self.open_calls.remove(0);
        }
        self.open_calls.push((id.to_owned(), call));
    }

    fn take_answer(&mut self, block: &Value, result: Option<&Value>) {
        let Some(position) = self
            .open_calls
            .iter()
            .position(|(id, _)| block["tool_use_id"].as_str() == Some(id.as_str()))
        else {
            return;
        };
        let (_, call) = self.open_calls.remove(position);
        if block["is_error"] == true {
            return;
        }
        match call {
            Call::Create {
                schedule,
                recurring,
                prompt,
                planned_at,
            } => {
                let Some(result) = result else {
                    return;
                };
                let Some(mut job) = result["id"].as_str().and_then(|id| {
                    ScheduledJob::new(id, &schedule, recurring, &prompt, planned_at)
                }) else {
                    return;
                };
                // Claude Code writes the time with a fraction.
                if !recurring
                    && let Some(runs_at) = result["nextFireAt"]
                        .as_f64()
                        .and_then(|milliseconds| local_time(milliseconds as i64))
                {
                    job.runs_at = Some(runs_at);
                }
                self.jobs.retain(|known| known.id != job.id);
                self.jobs.push(job);
            }
            Call::Delete { job_id } => self.jobs.retain(|job| job.id != job_id),
        }
    }
}

/// The jobs of the session in this file that still wait at `now`. A loop that chooses its own times
/// is not among them: it does not come back with its session.
pub fn jobs_of_session(file: &mut impl BufRead, now: Time) -> io::Result<Vec<ScheduledJob>> {
    let mut reading = Reading::default();
    let mut line = Vec::new();
    while read_line(file, &mut line)? {
        // The last line can be cut inside a character.
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        if reading.concerns(text)
            && let Ok(line) = serde_json::from_str::<Line>(text)
        {
            reading.take(line);
        }
    }
    Ok(waiting_jobs(&reading.jobs, now))
}

/// Puts the next line into `line`, or nothing when it is longer than the limit. Returns false at the
/// end of the file.
fn read_line(file: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<bool> {
    line.clear();
    let length = file
        .by_ref()
        .take(LONGEST_LINE as u64 + 1)
        .read_until(b'\n', line)?;
    if length > LONGEST_LINE && line.last() != Some(&b'\n') {
        file.skip_until(b'\n')?;
        line.clear();
    }
    Ok(length > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeDelta;
    use serde_json::json;
    use std::io::Cursor;

    const PLANNED: &str = "2026-12-01T10:00:00.000Z";

    fn planned_at() -> Time {
        let time = DateTime::parse_from_rfc3339(PLANNED).unwrap();
        local_time(time.timestamp_millis()).unwrap()
    }

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({
            "type": "assistant",
            "isSidechain": false,
            "timestamp": PLANNED,
            "message": {
                "role": "assistant",
                "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }],
            },
        })
    }

    fn answer(call: &str, is_error: bool, result: Value) -> Value {
        json!({
            "type": "user",
            "isSidechain": false,
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": call,
                    "is_error": is_error,
                    "content": "Done",
                }],
            },
            "toolUseResult": result,
        })
    }

    /// The call that plans a job that runs every hour, and its answer.
    fn hourly(call_id: &str, job_id: &str) -> [Value; 2] {
        let input = json!({ "cron": "23 * * * *", "prompt": "Check the build" });
        [
            call(call_id, "CronCreate", input),
            answer(call_id, false, json!({ "id": job_id, "recurring": true })),
        ]
    }

    fn lines(values: &[Value]) -> String {
        values.iter().map(|value| format!("{value}\n")).collect()
    }

    fn read(content: &str, now: Time) -> Vec<ScheduledJob> {
        jobs_of_session(&mut Cursor::new(content.as_bytes()), now).unwrap()
    }

    fn ids(content: &str) -> Vec<String> {
        read(content, planned_at() + TimeDelta::days(1))
            .into_iter()
            .map(|job| job.id)
            .collect()
    }

    #[test]
    fn test_a_planned_job_is_read() {
        let jobs = read(&lines(&hourly("toolu_1", "f8fcbe24")), planned_at());
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "f8fcbe24");
        assert_eq!(jobs[0].schedule, "23 * * * *");
        assert_eq!(jobs[0].prompt, "Check the build");
        assert!(jobs[0].recurring);
        assert_eq!(jobs[0].planned_at, Some(planned_at()));
    }

    #[test]
    fn test_a_call_without_a_good_answer_plans_nothing() {
        let [planned, _] = hourly("toolu_1", "f8fcbe24");
        let failed = answer("toolu_1", true, json!("Error: too many jobs"));
        assert!(ids(&lines(&[planned.clone(), failed])).is_empty());
        let without_id = answer("toolu_1", false, json!({ "recurring": true }));
        assert!(ids(&lines(&[planned.clone(), without_id])).is_empty());
        let of_another = answer("toolu_2", false, json!({ "id": "f8fcbe24" }));
        assert!(ids(&lines(&[planned.clone(), of_another])).is_empty());
        assert!(ids(&lines(&[planned])).is_empty());
    }

    #[test]
    fn test_a_deleted_job_is_gone() {
        let mut values = hourly("toolu_1", "f8fcbe24").to_vec();
        values.extend(hourly("toolu_2", "1a2b3c4d"));
        values.push(call("toolu_3", "CronDelete", json!({ "id": "f8fcbe24" })));
        let mut refused = values.clone();
        values.push(answer("toolu_3", false, json!({ "id": "f8fcbe24" })));
        assert_eq!(ids(&lines(&values)), ["1a2b3c4d"]);
        refused.push(answer("toolu_3", true, json!("Error: no")));
        assert_eq!(ids(&lines(&refused)), ["f8fcbe24", "1a2b3c4d"]);
    }

    #[test]
    fn test_a_job_that_ran_once_is_over() {
        let next = planned_at() + TimeDelta::hours(1);
        let time = DateTime::parse_from_rfc3339(PLANNED).unwrap() + TimeDelta::hours(1);
        let milliseconds = time.timestamp_millis() as f64 + 0.7;
        let input = json!({ "cron": "53 15 * * *", "recurring": false, "prompt": "Look once" });
        let content = lines(&[
            call("toolu_1", "CronCreate", input),
            answer(
                "toolu_1",
                false,
                json!({ "id": "f8fcbe24", "nextFireAt": milliseconds }),
            ),
        ]);
        let waiting = read(&content, planned_at());
        assert_eq!(waiting.len(), 1);
        assert!(!waiting[0].recurring);
        assert_eq!(waiting[0].runs_at, Some(next));
        assert!(read(&content, next + TimeDelta::hours(1)).is_empty());
    }

    #[test]
    fn test_a_recurring_job_ends_after_thirty_days() {
        let content = lines(&hourly("toolu_1", "f8fcbe24"));
        assert_eq!(read(&content, planned_at() + TimeDelta::days(29)).len(), 1);
        assert!(read(&content, planned_at() + TimeDelta::days(31)).is_empty());
    }

    #[test]
    fn test_the_jobs_of_a_subagent_do_not_count() {
        let mut values = hourly("toolu_1", "f8fcbe24");
        for value in &mut values {
            value["isSidechain"] = json!(true);
        }
        assert!(ids(&lines(&values)).is_empty());
    }

    #[test]
    fn test_a_last_line_that_is_cut_does_not_count() {
        let [planned, answered] = hourly("toolu_1", "f8fcbe24");
        let begun = lines(std::slice::from_ref(&planned));
        let answered = answered.to_string();
        let cut = &answered[..answered.len() / 2];
        assert!(ids(&format!("{begun}{cut}")).is_empty());
        // Complete but for the end of the line.
        assert_eq!(ids(&format!("{begun}{answered}")), ["f8fcbe24"]);

        let delete = call("toolu_2", "CronDelete", json!({ "id": "f8fcbe24" })).to_string();
        let cut = &delete[..delete.len() - 1];
        assert_eq!(ids(&format!("{begun}{answered}\n{cut}")), ["f8fcbe24"]);

        let mut inside_a_character = format!("{begun}{answered}\n\"Cron").into_bytes();
        inside_a_character.push(0xc3);
        let jobs = jobs_of_session(&mut Cursor::new(inside_a_character), planned_at()).unwrap();
        assert_eq!(jobs.len(), 1);
    }

    #[test]
    fn test_a_session_without_jobs_has_none() {
        for content in [
            String::new(),
            "not a session\n[]\n\"Cron\"\n".to_string(),
            lines(&[call(
                "toolu_1",
                "Bash",
                json!({ "command": "echo \"Cron\"" }),
            )]),
            lines(&[call(
                "toolu_1",
                "ScheduleWakeup",
                json!({ "delaySeconds": 60, "prompt": "Go on" }),
            )]),
        ] {
            assert!(ids(&content).is_empty(), "{content}");
        }
    }

    #[test]
    fn test_a_line_that_is_too_long_is_skipped() {
        let long = format!("\"Cron{}\n", "a".repeat(2 * LONGEST_LINE));
        let jobs = lines(&hourly("toolu_1", "f8fcbe24"));
        assert_eq!(ids(&format!("{long}{jobs}{long}")), ["f8fcbe24"]);
    }
}
