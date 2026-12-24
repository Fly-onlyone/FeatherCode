//! The part of cron that agents use: numbers, `*`, steps, ranges and lists in five fields.

use chrono::{Datelike as _, Days, NaiveDate, NaiveDateTime, NaiveTime, Timelike as _};

/// A schedule for the 29th of February runs within this time.
const DAYS_TO_LOOK_AT: u64 = 366 * 8 + 1;
const DAY_NAMES: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

#[derive(Debug, PartialEq, Eq)]
struct Field {
    /// Sorted, and never empty.
    values: Vec<u32>,
    is_any: bool,
    /// The step of `*/5`.
    step: Option<u32>,
}

impl Field {
    fn parse(text: &str, lowest: u32, highest: u32) -> Option<Self> {
        let mut values = Vec::new();
        for part in text.split(',') {
            let (range, step) = match part.split_once('/') {
                Some((range, step)) => (range, Some(number(step)?)),
                None => (part, None),
            };
            let (first, last) = match range.split_once('-') {
                Some((first, last)) => (number(first)?, number(last)?),
                None if range == "*" => (lowest, highest),
                None => {
                    let first = number(range)?;
                    // `3/10` goes on to the end of the field.
                    (first, if step.is_some() { highest } else { first })
                }
            };
            if first < lowest || last > highest || first > last || step == Some(0) {
                return None;
            }
            values.extend((first..=last).step_by(step.unwrap_or(1).try_into().ok()?));
        }
        values.sort_unstable();
        values.dedup();
        Some(Self {
            values,
            is_any: text == "*",
            step: text
                .strip_prefix("*/")
                .and_then(number)
                .filter(|step| *step > 1),
        })
    }

    fn holds(&self, value: u32) -> bool {
        self.values.contains(&value)
    }

    fn only(&self) -> Option<u32> {
        match self.values.as_slice() {
            [value] => Some(*value),
            _ => None,
        }
    }
}

/// `parse` alone would accept a sign.
fn number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Cron {
    minutes: Field,
    hours: Field,
    days: Field,
    months: Field,
    weekdays: Field,
}

impl Cron {
    pub fn parse(text: &str) -> Option<Self> {
        let mut fields = text.split_whitespace();
        let cron = Self {
            minutes: Field::parse(fields.next()?, 0, 59)?,
            hours: Field::parse(fields.next()?, 0, 23)?,
            days: Field::parse(fields.next()?, 1, 31)?,
            months: Field::parse(fields.next()?, 1, 12)?,
            weekdays: {
                let mut weekdays = Field::parse(fields.next()?, 0, 7)?;
                // Both are Sunday.
                if weekdays.holds(7) {
                    weekdays.values.retain(|day| *day != 7);
                    if !weekdays.holds(0) {
                        weekdays.values.insert(0, 0);
                    }
                }
                weekdays
            },
        };
        fields.next().is_none().then_some(cron)
    }

    fn runs_on(&self, date: NaiveDate) -> bool {
        if !self.months.holds(date.month()) {
            return false;
        }
        let is_day = self.days.holds(date.day());
        let is_weekday = self.weekdays.holds(date.weekday().num_days_from_sunday());
        // As in every cron: when both are given, one of them is enough.
        if self.days.is_any || self.weekdays.is_any {
            is_day && is_weekday
        } else {
            is_day || is_weekday
        }
    }

    /// The first run after this time.
    pub fn next(&self, after: NaiveDateTime) -> Option<NaiveDateTime> {
        let mut date = after.date();
        for _ in 0..DAYS_TO_LOOK_AT {
            if self.runs_on(date) {
                let is_today = date == after.date();
                for hour in &self.hours.values {
                    if is_today && *hour < after.hour() {
                        continue;
                    }
                    for minute in &self.minutes.values {
                        let time = date.and_time(NaiveTime::from_hms_opt(*hour, *minute, 0)?);
                        if time > after {
                            return Some(time);
                        }
                    }
                }
            }
            date = date.checked_add_days(Days::new(1))?;
        }
        None
    }

    /// `None` for a schedule that would need a long sentence.
    pub fn in_words(&self) -> Option<String> {
        if !self.days.is_any || !self.months.is_any {
            return None;
        }
        let every_day = self.weekdays.is_any;
        if every_day && self.hours.is_any {
            if self.minutes.is_any {
                return Some("every minute".to_owned());
            }
            if let Some(step) = self.minutes.step {
                // Other steps begin anew with every hour.
                return (60 % step == 0).then(|| format!("every {step} minutes"));
            }
            return match self.minutes.values.as_slice() {
                [minute] => Some(format!("every hour at :{minute:02}")),
                [first, second] => Some(format!("every hour at :{first:02} and :{second:02}")),
                _ => None,
            };
        }
        let minute = self.minutes.only()?;
        if let Some(step) = self.hours.step {
            return (every_day && 24 % step == 0)
                .then(|| format!("every {step} hours at :{minute:02}"));
        }
        let hour = self.hours.only()?;
        let days = if every_day {
            "every day".to_owned()
        } else if self.weekdays.values == [1, 2, 3, 4, 5] {
            "on weekdays".to_owned()
        } else {
            let day = usize::try_from(self.weekdays.only()?).ok()?;
            format!("every {}", DAY_NAMES.get(day)?)
        };
        Some(format!("{days} at {hour:02}:{minute:02}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn the_next_run_is_found() {
        // The 24th of December 2026 is a Thursday.
        for (schedule, after, next) in [
            ("*/5 * * * *", "2026-12-24 15:10", "2026-12-24 15:15"),
            ("7,37 * * * *", "2026-12-24 15:40", "2026-12-24 16:07"),
            ("0 9 * * 1-5", "2026-12-25 09:00", "2026-12-28 09:00"),
            ("0 9 * * 7", "2026-12-24 15:10", "2026-12-27 09:00"),
            ("30 14 15 3 *", "2026-12-24 15:10", "2027-03-15 14:30"),
            ("0 0 29 2 *", "2026-12-24 15:10", "2028-02-29 00:00"),
            ("0 0 1 * 5", "2026-12-24 15:10", "2026-12-25 00:00"),
            ("10/20 8 * * *", "2026-12-24 08:10", "2026-12-24 08:30"),
        ] {
            let cron = Cron::parse(schedule).unwrap();
            assert_eq!(cron.next(at(after)), Some(at(next)), "{schedule}");
        }
    }

    #[test]
    fn simple_schedules_have_words() {
        for (schedule, words) in [
            ("* * * * *", Some("every minute")),
            ("*/5 * * * *", Some("every 5 minutes")),
            ("*/7 * * * *", None),
            ("23 * * * *", Some("every hour at :23")),
            ("7,37 * * * *", Some("every hour at :07 and :37")),
            ("5 */2 * * *", Some("every 2 hours at :05")),
            ("0 9 * * *", Some("every day at 09:00")),
            ("0 9 * * 1-5", Some("on weekdays at 09:00")),
            ("0 9 * * 1", Some("every Monday at 09:00")),
            ("0 9 * * 7", Some("every Sunday at 09:00")),
            ("0 9 1 * *", None),
            ("0 9 * * 1,3", None),
            ("1,2,3 * * * *", None),
        ] {
            let cron = Cron::parse(schedule).unwrap();
            assert_eq!(cron.in_words().as_deref(), words, "{schedule}");
        }
    }

    #[test]
    fn everything_else_is_refused() {
        for schedule in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "5-1 * * * *",
            "*/0 * * * *",
            "+5 * * * *",
            "* * * JAN *",
            ", * * * *",
        ] {
            assert_eq!(Cron::parse(schedule), None, "{schedule}");
        }
        assert_eq!(
            Cron::parse("0 0 31 2 *").and_then(|cron| cron.next(at("2026-12-24 15:10"))),
            None
        );
    }
}
