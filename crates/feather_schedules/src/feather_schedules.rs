//! The jobs that an agent has planned for itself, such as those of `/loop` in Claude Code. They run
//! only while the process of the agent runs and has nothing else to do.

mod cron;

use chrono::{DateTime, Datelike as _, Days, Local, NaiveDateTime, TimeDelta};
use cron::Cron;
use serde::{Deserialize, Serialize};

/// Claude Code allows as many in one session.
pub const MOST_JOBS: usize = 50;
const LONGEST_ID: usize = 64;
const LONGEST_SCHEDULE: usize = 100;
const LONGEST_PROMPT: usize = 80;
/// The agent looks every second, and starts a job when its last turn is over.
const GRACE: TimeDelta = TimeDelta::minutes(2);
/// Claude Code ends a recurring job this long after it was planned.
const LONGEST_LIFE: TimeDelta = TimeDelta::days(30);
/// Claude Code goes on "shortly after" its usage limit resets, and the clock of this computer need
/// not be that of the server.
const GRACE_AFTER_LIMIT: TimeDelta = TimeDelta::minutes(15);
/// No agent names a job so: it writes eight letters and digits.
const LIMIT_RESET: &str = "usage-limit-reset";
/// What Claude Code runs for `/loop` without a text begins so. The user never wrote it.
const LOOP_WITHOUT_PROMPT: &str = "<<autonomous-loop";

/// The clock on this computer, which is what the agent goes by.
pub type Time = NaiveDateTime;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledJob {
    pub id: String,
    /// A cron expression with five fields.
    pub schedule: String,
    pub recurring: bool,
    /// The beginning of what the agent will be told.
    pub prompt: String,
    /// When a job runs that runs only once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_at: Option<NaiveDateTime>,
    /// When the agent planned the job, or when it was seen first. A recurring one ends some time
    /// later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_at: Option<NaiveDateTime>,
    /// The agent works on with this job after its usage limit has reset. It stands still only
    /// because of the limit, unlike one that waits for the time of any other job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_limit: bool,
}

pub fn now() -> NaiveDateTime {
    Local::now().naive_local()
}

/// The time of a number of milliseconds since 1970.
pub fn local_time(milliseconds: i64) -> Option<NaiveDateTime> {
    Some(
        DateTime::from_timestamp_millis(milliseconds)?
            .with_timezone(&Local)
            .naive_local(),
    )
}

impl ScheduledJob {
    /// `listed_at` is when the agent said that it has the job. `None` when the entry makes no sense.
    pub fn new(
        id: &str,
        schedule: &str,
        recurring: bool,
        prompt: &str,
        listed_at: NaiveDateTime,
    ) -> Option<Self> {
        let is_text = |text: &str, longest: usize| {
            !text.trim().is_empty()
                && text.chars().count() <= longest
                && !text.contains(char::is_control)
        };
        if !is_text(id, LONGEST_ID) || !is_text(schedule, LONGEST_SCHEDULE) {
            return None;
        }
        let runs_at = if recurring {
            None
        } else {
            // Without a time it would never be over.
            Some(Cron::parse(schedule)?.next(listed_at)?)
        };
        Some(Self {
            id: id.to_owned(),
            schedule: schedule.trim().to_owned(),
            recurring,
            prompt: shorten(prompt),
            runs_at,
            planned_at: Some(listed_at),
            after_limit: !recurring && names_limit_reset(prompt),
        })
    }

    /// A job that runs once at a time that the agent has told.
    pub fn once(id: &str, prompt: &str, runs_at: NaiveDateTime) -> Self {
        Self {
            id: id.to_owned(),
            schedule: String::new(),
            recurring: false,
            prompt: shorten(prompt),
            runs_at: Some(runs_at),
            planned_at: None,
            after_limit: names_limit_reset(prompt),
        }
    }

    /// The pause of an agent that has reached its usage limit. It waits as for a job.
    pub fn limit_reset(resets_at: NaiveDateTime) -> Self {
        Self {
            id: LIMIT_RESET.to_owned(),
            schedule: String::new(),
            recurring: false,
            prompt: "Goes on when the usage limit resets".to_owned(),
            runs_at: Some(resets_at),
            planned_at: None,
            after_limit: true,
        }
    }

    pub fn is_limit_reset(&self) -> bool {
        self.id == LIMIT_RESET
    }

    /// Whether the agent has run it, has missed it, or has ended it because of its age.
    pub fn is_over(&self, now: NaiveDateTime) -> bool {
        match self.runs_at {
            Some(runs_at) if self.is_limit_reset() => now > runs_at + GRACE_AFTER_LIMIT,
            Some(runs_at) => now > runs_at + GRACE,
            None => self
                .planned_at
                .is_some_and(|planned_at| now > planned_at + LONGEST_LIFE),
        }
    }

    /// "every hour at :23", "today at 15:53", or the cron expression when it is not a simple one.
    pub fn when(&self, now: NaiveDateTime) -> String {
        let Some(runs_at) = self.runs_at else {
            return Cron::parse(&self.schedule)
                .and_then(|cron| cron.in_words())
                .unwrap_or_else(|| self.schedule.clone());
        };
        let time = runs_at.format("%H:%M");
        let today = now.date();
        if runs_at.date() == today {
            format!("today at {time}")
        } else if today.checked_add_days(Days::new(1)) == Some(runs_at.date()) {
            format!("tomorrow at {time}")
        } else {
            format!("on {} {} at {time}", runs_at.day(), runs_at.format("%B"))
        }
    }

    /// "Check the build, every hour at :23 (next at about 16:23)". The agent starts a recurring job
    /// some minutes late.
    pub fn details(&self, now: NaiveDateTime) -> String {
        let text = format!("{}, {}", self.prompt, self.when(now));
        let next = Cron::parse(&self.schedule)
            .filter(|_| self.recurring)
            .and_then(|cron| cron.next(now));
        match next {
            Some(next) if next.date() == now.date() => {
                format!("{text} (next at about {})", next.format("%H:%M"))
            }
            Some(next) => format!("{text} (next on {} {})", next.day(), next.format("%B")),
            None => text,
        }
    }

    /// "Scheduled: Check the build, every hour at :23".
    pub fn label(&self, now: NaiveDateTime) -> String {
        let text = format!("{}, {}", self.prompt, self.when(now));
        if self.is_limit_reset() {
            return text;
        }
        format!("Scheduled: {text}")
    }
}

/// The jobs that still wait. Call it whenever a list is used: time passes without a new one.
pub fn waiting_jobs(jobs: &[ScheduledJob], now: NaiveDateTime) -> Vec<ScheduledJob> {
    jobs.iter()
        .filter(|job| !job.is_over(now))
        .take(MOST_JOBS)
        .cloned()
        .collect()
}

/// The one for which an agent stands still only because of its usage limit.
pub fn pause_among(jobs: &[ScheduledJob]) -> Option<&ScheduledJob> {
    jobs.iter().find(|job| job.after_limit)
}

/// A new list says nothing about the age of its jobs, so those that are known keep theirs.
pub fn keep_planning_times(jobs: &mut [ScheduledJob], known: &[ScheduledJob]) {
    for job in jobs {
        let known = known
            .iter()
            .find(|known| known.id == job.id)
            .and_then(|known| known.planned_at);
        if let Some(known) = known {
            job.planned_at = Some(job.planned_at.map_or(known, |listed| listed.min(known)));
        }
    }
}

/// An agent that stops before its usage limit, or that does not go on by itself after it, plans a
/// job for the time after the reset. Nothing but the words of its prompt tells that job from others.
fn names_limit_reset(prompt: &str) -> bool {
    let prompt = prompt.to_lowercase();
    let mut words = prompt.split(|character: char| !character.is_alphanumeric());
    let has_reset = words
        .clone()
        .any(|word| matches!(word, "reset" | "resets" | "resetting"));
    has_reset && words.any(|word| matches!(word, "limit" | "limits"))
}

fn shorten(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    if line.is_empty() || line.starts_with(LOOP_WITHOUT_PROMPT) {
        return "Loop".to_owned();
    }
    let line = line
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect::<String>();
    if line.chars().count() <= LONGEST_PROMPT {
        return line;
    }
    let beginning = line.chars().take(LONGEST_PROMPT - 1).collect::<String>();
    format!("{}…", beginning.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    fn job(schedule: &str, recurring: bool, listed_at: &str) -> Option<ScheduledJob> {
        ScheduledJob::new(
            "1a2b3c4d",
            schedule,
            recurring,
            "Check the build",
            at(listed_at),
        )
    }

    #[test]
    fn a_job_that_runs_once_is_over_after_its_time() {
        let job = job("53 15 * * *", false, "2026-12-24 15:10").unwrap();
        assert_eq!(job.runs_at, Some(at("2026-12-24 15:53")));
        assert!(!job.is_over(at("2026-12-24 15:54")));
        assert!(job.is_over(at("2026-12-24 15:56")));
        assert!(waiting_jobs(&[job], at("2026-12-25 09:00")).is_empty());
    }

    #[test]
    fn a_pause_is_over_a_while_after_the_limit_has_reset() {
        let pause = ScheduledJob::limit_reset(at("2026-12-24 23:45"));
        assert!(pause.is_limit_reset() && pause.after_limit);
        assert!(!pause.is_over(at("2026-12-25 00:00")));
        assert!(pause.is_over(at("2026-12-25 00:01")));
        for text in [
            pause.label(at("2026-12-24 20:00")),
            pause.details(at("2026-12-24 20:00")),
        ] {
            assert_eq!(text, "Goes on when the usage limit resets, today at 23:45");
        }
    }

    #[test]
    fn a_job_for_the_time_after_the_limit_is_known_by_its_prompt() {
        let now = at("2026-12-24 15:10");
        let waits = |prompt: &str, recurring: bool| {
            ScheduledJob::new("one", "53 15 * * *", recurring, prompt, now)
                .unwrap()
                .after_limit
        };
        for prompt in [
            "The 5-hour limit was reset at 15:50. Go on with the task.",
            "Timer: read the limit first (window resets at 17:10)",
            "Go on:\n\nthe usage LIMIT has Reset",
        ] {
            assert!(waits(prompt, false), "{prompt}");
            assert!(!waits(prompt, true), "a repeated look: {prompt}");
            assert!(ScheduledJob::once("one", prompt, now).after_limit);
        }
        for prompt in [
            "Check the build",
            "Raise the limit of the pool",
            "Reset the database",
            "Look at the unlimited plan and the presets",
        ] {
            assert!(!waits(prompt, false), "{prompt}");
        }
    }

    #[test]
    fn a_recurring_job_is_over_after_thirty_days() {
        let job = job("23 * * * *", true, "2026-12-24 15:10").unwrap();
        assert!(!job.is_over(at("2027-01-23 15:10")));
        assert!(job.is_over(at("2027-01-23 15:11")));
        assert_eq!(
            job.label(at("2026-12-24 15:10")),
            "Scheduled: Check the build, every hour at :23"
        );
    }

    #[test]
    fn a_job_that_is_listed_again_does_not_become_younger() {
        let known = job("23 * * * *", true, "2026-12-01 15:10").unwrap();
        let mut listed = vec![
            job("23 * * * *", true, "2026-12-24 15:10").unwrap(),
            ScheduledJob {
                id: "another".into(),
                ..job("23 * * * *", true, "2026-12-24 15:10").unwrap()
            },
        ];
        keep_planning_times(&mut listed, &[known]);
        assert_eq!(listed[0].planned_at, Some(at("2026-12-01 15:10")));
        assert_eq!(listed[1].planned_at, Some(at("2026-12-24 15:10")));
    }

    #[test]
    fn the_details_name_the_next_run() {
        let hourly = job("23 * * * *", true, "2026-12-24 15:10").unwrap();
        assert_eq!(
            hourly.details(at("2026-12-24 15:30")),
            "Check the build, every hour at :23 (next at about 16:23)"
        );
        assert_eq!(
            hourly.details(at("2026-12-24 23:30")),
            "Check the build, every hour at :23 (next on 25 December)"
        );
        let once = job("53 15 * * *", false, "2026-12-24 15:10").unwrap();
        assert_eq!(
            once.details(at("2026-12-24 15:30")),
            "Check the build, today at 15:53"
        );
    }

    #[test]
    fn the_time_is_told_in_words() {
        let job = job("53 15 * * *", false, "2026-12-24 15:10").unwrap();
        for (now, words) in [
            ("2026-12-24 15:10", "today at 15:53"),
            ("2026-12-23 23:59", "tomorrow at 15:53"),
            ("2026-12-01 08:00", "on 24 December at 15:53"),
        ] {
            assert_eq!(job.when(at(now)), words);
        }
    }

    #[test]
    fn damaged_entries_are_left_out() {
        let now = at("2026-12-24 15:10");
        for (id, schedule, recurring) in [
            ("", "* * * * *", true),
            ("one", "", true),
            ("one", "soon", false),
            ("one", "99 15 * * *", false),
            ("one", "0 0 31 2 *", false),
            ("one\ntwo", "* * * * *", true),
        ] {
            assert_eq!(
                ScheduledJob::new(id, schedule, recurring, "Check", now),
                None,
                "{id:?} {schedule:?}"
            );
        }
        let long = "9".repeat(LONGEST_SCHEDULE + 1);
        assert_eq!(ScheduledJob::new("one", &long, true, "Check", now), None);
    }

    #[test]
    fn a_prompt_is_one_short_line() {
        assert_eq!(
            shorten("\n  Check the build  \nand the tests"),
            "Check the build"
        );
        assert_eq!(shorten("<<autonomous-loop-dynamic>>"), "Loop");
        assert_eq!(shorten(" \n "), "Loop");
        let short = shorten(&"ö".repeat(500));
        assert_eq!(short.chars().count(), LONGEST_PROMPT);
        assert!(short.ends_with('…'));
    }

    #[test]
    fn a_job_survives_its_file() {
        for job in [
            job("53 15 * * *", false, "2026-12-24 15:10").unwrap(),
            job("23 * * * *", true, "2026-12-24 15:10").unwrap(),
            ScheduledJob::limit_reset(at("2026-12-24 23:45")),
        ] {
            let text = serde_json::to_string(&job).unwrap();
            assert_eq!(serde_json::from_str::<ScheduledJob>(&text).unwrap(), job);
        }
    }
}
