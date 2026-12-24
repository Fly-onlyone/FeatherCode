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
        }
    }

    /// Whether the agent has run it, has missed it, or has ended it because of its age.
    pub fn is_over(&self, now: NaiveDateTime) -> bool {
        match self.runs_at {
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
        format!("Scheduled: {}, {}", self.prompt, self.when(now))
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
        ] {
            let text = serde_json::to_string(&job).unwrap();
            assert_eq!(serde_json::from_str::<ScheduledJob>(&text).unwrap(), job);
        }
    }
}
