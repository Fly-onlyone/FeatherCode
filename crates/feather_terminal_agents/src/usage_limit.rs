//! When the usage limit of Claude Code resets, read from the sentence with which a turn ends there.
//! https://code.claude.com/docs/en/errors
//!
//! "You've hit your session limit · resets 3:45pm", "… · resets 12pm (Asia/Bangkok)",
//! "… · resets Mon 12:00am" and "… · resets Nov 18, 7pm". The zone in brackets is that of this
//! computer, where Claude Code runs, so the time is that of its clock.

use chrono::{Datelike as _, Days, NaiveDate, NaiveTime, TimeDelta, Weekday};
use feather_schedules::Time;

/// How long a limit counts whose time cannot be read: the length of the shortest window.
const UNKNOWN_WAIT: TimeDelta = TimeDelta::hours(5);
/// Claude Code does not wait for a reset that is further away.
/// https://code.claude.com/docs/en/interactive-mode#wait-for-a-usage-limit-to-reset
const LONGEST_WAIT: TimeDelta = TimeDelta::hours(24);
/// A time that has just passed is that of today: the last request can reach the limit at the minute
/// of the reset.
const JUST_PASSED: TimeDelta = TimeDelta::minutes(30);
/// Somebody has to raise these limits, and no time does. The last two are errors of the server, which
/// the same kind of event can tell.
const LIMITS_WITHOUT_RESET: [&str; 6] = [
    "spend limit",
    "shared budget",
    "ask your admin",
    "raise it",
    "not your usage limit",
    "request rejected",
];

/// When the agent can go on. `None` when it does not by itself: the limit is one that somebody has to
/// raise, or its reset is too far away.
pub(crate) fn reset_time(message: &str, now: Time) -> Option<Time> {
    let message = message.to_lowercase();
    let mut is_named = false;
    for (position, word) in message.match_indices("resets ") {
        is_named = true;
        let rest = message.get(position + word.len()..).unwrap_or_default();
        if let Some(time) = parse_time(rest, now) {
            return (time - now <= LONGEST_WAIT).then_some(time);
        }
    }
    if !is_named
        && LIMITS_WITHOUT_RESET
            .iter()
            .any(|limit| message.contains(limit))
    {
        return None;
    }
    Some(now + UNKNOWN_WAIT)
}

/// `text` begins with the time, and other words can follow.
fn parse_time(text: &str, now: Time) -> Option<Time> {
    let mut words = text
        .split(|character: char| character.is_whitespace() || character == ',')
        .filter(|word| !word.is_empty() && *word != "at")
        .peekable();

    let weekday = words.peek().and_then(|word| word.parse::<Weekday>().ok());
    if weekday.is_some() {
        words.next();
    }
    let month = words
        .peek()
        .and_then(|word| word.parse::<chrono::Month>().ok());
    let mut date = None;
    if let Some(month) = month {
        words.next();
        let day = words.next()?.parse::<u32>().ok()?;
        let year = words
            .peek()
            .filter(|word| word.len() == 4)
            .and_then(|word| word.parse::<i32>().ok());
        if year.is_some() {
            words.next();
        }
        date = Some((year, month.number_from_month(), day));
    }
    let time = parse_clock(words.next()?, words.next())?;

    let is_ahead = |candidate: &Time| *candidate + JUST_PASSED >= now;
    match (date, weekday) {
        (Some((Some(year), month, day)), _) => {
            Some(NaiveDate::from_ymd_opt(year, month, day)?.and_time(time))
        }
        (Some((None, month, day)), _) => [now.year() - 1, now.year(), now.year() + 1]
            .into_iter()
            .filter_map(|year| Some(NaiveDate::from_ymd_opt(year, month, day)?.and_time(time)))
            .find(is_ahead),
        // From yesterday on: its last minutes can have just passed.
        (None, weekday) => (0..=8)
            .filter_map(|days| now.date().pred_opt()?.checked_add_days(Days::new(days)))
            .filter(|date| weekday.is_none_or(|weekday| date.weekday() == weekday))
            .map(|date| date.and_time(time))
            .find(is_ahead),
    }
}

/// "3:45pm", "12pm", "3:45 pm" and "15:45".
fn parse_clock(word: &str, next: Option<&str>) -> Option<NaiveTime> {
    let word = word.trim_end_matches(|character: char| !character.is_alphanumeric());
    let (clock, half) = if let Some(clock) = word.strip_suffix("am") {
        (clock, Some(0))
    } else if let Some(clock) = word.strip_suffix("pm") {
        (clock, Some(12))
    } else {
        let half = match next {
            Some("am") => Some(0),
            Some("pm") => Some(12),
            _ => None,
        };
        (word, half)
    };
    let (hour, minute) = match clock.split_once(':') {
        Some((hour, minute)) => (hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?),
        // A bare number could be anything.
        None => (clock.parse::<u32>().ok().filter(|_| half.is_some())?, 0),
    };
    let hour = match half {
        Some(half) if (1..=12).contains(&hour) => hour % 12 + half,
        Some(_) => return None,
        None => hour,
    };
    NaiveTime::from_hms_opt(hour, minute, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Time {
        Time::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    #[track_caller]
    fn check(message: &str, now: &str, expected: Option<&str>) {
        assert_eq!(
            reset_time(message, at(now)),
            expected.map(at),
            "{message:?} at {now}"
        );
    }

    #[test]
    fn the_sentences_of_claude_code_are_read() {
        // 2026-12-24 is a Thursday.
        let now = "2026-12-24 11:10";
        for (time, expected) in [
            ("3:45pm", "2026-12-24 15:45"),
            ("12:30pm (Asia/Bangkok)", "2026-12-24 12:30"),
            ("12pm (Asia/Bangkok)", "2026-12-24 12:00"),
            ("12am", "2026-12-25 00:00"),
            (
                "7pm (Europe/Berlin) (error type rate_limit, HTTP 429)",
                "2026-12-24 19:00",
            ),
            ("3:45 PM", "2026-12-24 15:45"),
            ("15:45", "2026-12-24 15:45"),
            ("Fri 12:00am", "2026-12-25 00:00"),
            ("Thu 3pm", "2026-12-24 15:00"),
            ("Dec 25, 7am (Asia/Bangkok)", "2026-12-25 07:00"),
            ("Dec 25 at 7:05am", "2026-12-25 07:05"),
            ("Dec 25, 2026, 7am", "2026-12-25 07:00"),
        ] {
            for name in ["session", "5-hour", "Opus"] {
                check(
                    &format!("You've hit your {name} limit · resets {time}"),
                    now,
                    Some(expected),
                );
            }
        }
    }

    #[test]
    fn a_time_is_the_next_one() {
        let message = "You've hit your session limit · resets 1:10am";
        check(message, "2026-12-24 22:00", Some("2026-12-25 01:10"));
        check(message, "2026-12-31 22:00", Some("2027-01-01 01:10"));
        check(message, "2026-12-25 00:30", Some("2026-12-25 01:10"));
        // The reset was a moment ago, and not in a day from now.
        check(message, "2026-12-25 01:11", Some("2026-12-25 01:10"));
        check(
            "You've hit your session limit · resets Jan 1, 1am",
            "2026-12-31 22:00",
            Some("2027-01-01 01:00"),
        );
        for time in ["11:50pm", "Dec 31, 11:50pm"] {
            check(
                &format!("You've hit your session limit · resets {time}"),
                "2027-01-01 00:05",
                Some("2026-12-31 23:50"),
            );
        }
    }

    #[test]
    fn nobody_waits_longer_than_a_day() {
        check(
            "You've hit your weekly limit · resets Mon 12:00am",
            "2026-12-24 11:10",
            None,
        );
        check(
            "You've hit your Opus limit · resets Nov 18, 7pm (Asia/Bangkok)",
            "2026-11-15 11:10",
            None,
        );
        check(
            "You've hit your weekly limit · resets Mon 12:00am",
            "2026-12-27 11:10",
            Some("2026-12-28 00:00"),
        );
    }

    #[test]
    fn a_limit_that_somebody_has_to_raise_is_no_pause() {
        let now = "2026-12-24 11:10";
        for message in [
            "You've hit your monthly spend limit · raise it at https://claude.ai/settings/usage",
            "You've hit your team's shared budget · ask your admin to raise it",
            "You've hit your individual usage limit · ask your admin for a higher limit",
            "API Error: Server is temporarily limiting requests (not your usage limit)",
            "API Error: Request rejected (429)",
        ] {
            check(message, now, None);
        }
        // The window of the plan is what ran out, and it comes back.
        check(
            "You've hit your monthly spend limit · raise it at https://claude.ai/settings/usage · \
             your 5-hour limit resets 12pm (Asia/Bangkok)",
            now,
            Some("2026-12-24 12:00"),
        );
    }

    #[test]
    fn a_time_that_cannot_be_read_counts_as_five_hours() {
        let now = "2026-12-24 22:10";
        for message in [
            "",
            "API Error: Rate limit reached",
            "You've hit your session limit",
            "You've hit your session limit · resets soon",
            "You've hit your session limit · resets 25:10",
            "You've hit your session limit · resets 13pm",
            "You've hit your session limit · resets Feb 31, 1pm",
            "You've hit your session limit · resets ",
            "You've hit your session limit · resets ö",
        ] {
            check(message, now, Some("2026-12-25 03:10"));
        }
    }
}
