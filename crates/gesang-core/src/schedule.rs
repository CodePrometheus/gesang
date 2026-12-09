//! Pure UTC cron and fixed-interval schedule evaluation using `jiff`.

use jiff::{
    SignedDuration, Timestamp,
    civil::{Date, DateTime},
    tz::TimeZone,
};
use serde::{Deserialize, Serialize};

use crate::{Error, Result};

/// Maximum number of years searched forward when resolving the next cron occurrence.
/// Eight years covers two full leap-year cycles (including century non-leap boundaries).
const MAX_CRON_SEARCH_YEARS: i16 = 8;

/// Recurrence specification for a durable 7x24 agent schedule.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum ScheduleSpec {
    /// Standard 5-field UTC cron expression (`minute hour day-of-month month day-of-week`).
    Cron {
        /// Five whitespace-separated cron fields evaluated in UTC.
        expression: String,
    },
    /// Fixed interval in positive milliseconds.
    EveryMs {
        /// Positive interval between consecutive fires in milliseconds.
        #[serde(rename = "intervalMs")]
        interval_ms: i64,
    },
}

impl ScheduleSpec {
    /// Validates the schedule specification without advancing any persisted state.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Cron { expression } => {
                CronExpression::parse(expression)?;
                Ok(())
            }
            Self::EveryMs { interval_ms } => {
                if *interval_ms <= 0 {
                    return Err(Error::InvalidCommand(
                        "schedule intervalMs must be positive".into(),
                    ));
                }
                Ok(())
            }
        }
    }

    /// Computes the next fire timestamp strictly after `after` in UTC.
    pub fn next_fire_after(&self, after: Timestamp) -> Result<Timestamp> {
        match self {
            Self::Cron { expression } => {
                let parsed = CronExpression::parse(expression)?;
                parsed.next_after(after)
            }
            Self::EveryMs { interval_ms } => {
                if *interval_ms <= 0 {
                    return Err(Error::InvalidCommand(
                        "schedule intervalMs must be positive".into(),
                    ));
                }
                after
                    .checked_add(SignedDuration::from_millis(*interval_ms))
                    .map_err(|_| {
                        Error::InvalidCommand("schedule deadline exceeds timestamp range".into())
                    })
            }
        }
    }
}

/// Parsed 5-field UTC cron expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronExpression {
    minutes: u64,
    hours: u32,
    days_of_month: u32,
    months: u16,
    days_of_week: u8,
    dom_wildcard: bool,
    dow_wildcard: bool,
}

impl CronExpression {
    /// Parses a standard 5-field UTC cron expression:
    /// `minute (0-59) hour (0-23) day-of-month (1-31) month (1-12) day-of-week (0-7, 0/7=Sun)`.
    pub fn parse(expression: &str) -> Result<Self> {
        let fields: Vec<&str> = expression.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(Error::InvalidCommand(format!(
                "cron expression must have exactly 5 fields, got {}",
                fields.len()
            )));
        }

        let (minutes, _) = parse_field(fields[0], 0, 59, FieldKind::Numeric)?;
        let (hours, _) = parse_field(fields[1], 0, 23, FieldKind::Numeric)?;
        let (days_of_month, dom_wildcard) = parse_field(fields[2], 1, 31, FieldKind::Numeric)?;
        let (months, _) = parse_field(fields[3], 1, 12, FieldKind::Month)?;
        let (raw_dow, dow_wildcard) = parse_field(fields[4], 0, 7, FieldKind::Weekday)?;

        // Normalize Sunday (7 -> 0) into bits 0..=6.
        let mut days_of_week = (raw_dow & 0x7F) as u8;
        if (raw_dow & (1 << 7)) != 0 {
            days_of_week |= 1;
        }

        let parsed = Self {
            minutes,
            hours: hours as u32,
            days_of_month: days_of_month as u32,
            months: months as u16,
            days_of_week,
            dom_wildcard,
            dow_wildcard,
        };

        if !parsed.has_reachable_calendar_date() {
            return Err(Error::InvalidCommand(
                "cron expression never matches any calendar date".into(),
            ));
        }

        Ok(parsed)
    }

    /// Computes the earliest matching UTC timestamp strictly after `after` (minute-aligned).
    pub fn next_after(&self, after: Timestamp) -> Result<Timestamp> {
        let utc = TimeZone::UTC;
        let dt = utc.to_datetime(after);
        // Truncate to minute and step forward by 1 minute so the result is strictly > after.
        let base = DateTime::new(
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            0,
            0,
        )
        .map_err(|_| Error::InvalidCommand("timestamp out of civil range".into()))?;
        let mut cursor = base
            .checked_add(SignedDuration::from_mins(1))
            .map_err(|_| Error::InvalidCommand("cron search exceeded civil range".into()))?;

        let max_year = cursor.year().saturating_add(MAX_CRON_SEARCH_YEARS);

        while cursor.year() <= max_year {
            let month = cursor.month() as u8;
            if !self.matches_month(month) {
                cursor = advance_to_next_month(cursor)?;
                continue;
            }

            if !self.matches_day(cursor.date()) {
                cursor = advance_to_next_day(cursor)?;
                continue;
            }

            let hour = cursor.hour() as u8;
            if !self.matches_hour(hour) {
                if let Some(next_hour) = next_set_bit(u64::from(self.hours), hour, 23) {
                    cursor = DateTime::new(
                        cursor.year(),
                        cursor.month(),
                        cursor.day(),
                        next_hour as i8,
                        0,
                        0,
                        0,
                    )
                    .map_err(|_| Error::InvalidCommand("invalid cron hour transition".into()))?;
                } else {
                    cursor = advance_to_next_day(cursor)?;
                }
                continue;
            }

            let minute = cursor.minute() as u8;
            if !self.matches_minute(minute) {
                if let Some(next_min) = next_set_bit(self.minutes, minute, 59) {
                    cursor = DateTime::new(
                        cursor.year(),
                        cursor.month(),
                        cursor.day(),
                        cursor.hour(),
                        next_min as i8,
                        0,
                        0,
                    )
                    .map_err(|_| Error::InvalidCommand("invalid cron minute transition".into()))?;
                } else {
                    cursor = advance_to_next_hour(cursor)?;
                }
                continue;
            }

            return utc
                .to_timestamp(cursor)
                .map_err(|_| Error::InvalidCommand("cron timestamp out of range".into()));
        }

        Err(Error::InvalidCommand(
            "cron expression did not match within search horizon".into(),
        ))
    }

    fn has_reachable_calendar_date(&self) -> bool {
        const MAX_DAYS: [u8; 12] = [31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
        if self.dom_wildcard {
            return true;
        }
        for month in 1..=12_u8 {
            if !self.matches_month(month) {
                continue;
            }
            let max_day = MAX_DAYS[(month - 1) as usize];
            for day in 1..=max_day {
                if (self.days_of_month & (1_u32 << day)) != 0 {
                    return true;
                }
            }
        }
        false
    }

    fn matches_month(&self, month: u8) -> bool {
        (self.months & (1_u16 << month)) != 0
    }

    fn matches_day(&self, date: Date) -> bool {
        let dom_match = (self.days_of_month & (1_u32 << (date.day() as u8))) != 0;
        let dow = date.weekday().to_sunday_zero_offset() as u8;
        let dow_match = (self.days_of_week & (1_u8 << dow)) != 0;

        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (true, false) => dow_match,
            (false, true) => dom_match,
            // Standard POSIX/Vixie cron: if both DOM and DOW are restricted, either may match.
            (false, false) => dom_match || dow_match,
        }
    }

    fn matches_hour(&self, hour: u8) -> bool {
        (self.hours & (1_u32 << hour)) != 0
    }

    fn matches_minute(&self, minute: u8) -> bool {
        (self.minutes & (1_u64 << minute)) != 0
    }
}

fn next_set_bit(mask: u64, from: u8, max: u8) -> Option<u8> {
    (from..=max).find(|&bit| (mask & (1_u64 << bit)) != 0)
}

fn advance_to_next_month(cursor: DateTime) -> Result<DateTime> {
    let (year, month) = if cursor.month() == 12 {
        (cursor.year().saturating_add(1), 1)
    } else {
        (cursor.year(), cursor.month() + 1)
    };
    DateTime::new(year, month, 1, 0, 0, 0, 0)
        .map_err(|_| Error::InvalidCommand("cron month advance out of range".into()))
}

fn advance_to_next_day(cursor: DateTime) -> Result<DateTime> {
    let next_date = cursor
        .date()
        .tomorrow()
        .map_err(|_| Error::InvalidCommand("cron day advance out of range".into()))?;
    DateTime::new(
        next_date.year(),
        next_date.month(),
        next_date.day(),
        0,
        0,
        0,
        0,
    )
    .map_err(|_| Error::InvalidCommand("cron day advance out of range".into()))
}

fn advance_to_next_hour(cursor: DateTime) -> Result<DateTime> {
    let truncated = DateTime::new(
        cursor.year(),
        cursor.month(),
        cursor.day(),
        cursor.hour(),
        0,
        0,
        0,
    )
    .map_err(|_| Error::InvalidCommand("cron hour advance out of range".into()))?;
    truncated
        .checked_add(SignedDuration::from_hours(1))
        .map_err(|_| Error::InvalidCommand("cron hour advance out of range".into()))
}

#[derive(Clone, Copy)]
enum FieldKind {
    Numeric,
    Month,
    Weekday,
}

fn parse_field(field: &str, min: u8, max: u8, kind: FieldKind) -> Result<(u64, bool)> {
    if field.is_empty() {
        return Err(Error::InvalidCommand("empty cron field".into()));
    }
    let wildcard = field == "*";
    let mut mask = 0_u64;
    for part in field.split(',') {
        if part.is_empty() {
            return Err(Error::InvalidCommand(format!(
                "invalid empty list item in cron field '{field}'"
            )));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((lhs, rhs)) => {
                let step: u8 = rhs.parse().map_err(|_| {
                    Error::InvalidCommand(format!("invalid cron step '{rhs}' in '{field}'"))
                })?;
                if step == 0 {
                    return Err(Error::InvalidCommand(format!(
                        "cron step must be positive in '{field}'"
                    )));
                }
                (lhs, step)
            }
            None => (part, 1),
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_atom(a, min, max, kind)?;
            let end = parse_atom(b, min, max, kind)?;
            if start > end {
                return Err(Error::InvalidCommand(format!(
                    "cron range start exceeds end in '{part}'"
                )));
            }
            (start, end)
        } else {
            let value = parse_atom(range_part, min, max, kind)?;
            let end = if part.contains('/') { max } else { value };
            (value, end)
        };

        let mut v = start;
        while v <= end {
            mask |= 1_u64 << v;
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }
    Ok((mask, wildcard))
}

fn parse_atom(token: &str, min: u8, max: u8, kind: FieldKind) -> Result<u8> {
    let value = match kind {
        FieldKind::Numeric => token.parse::<u8>().ok(),
        FieldKind::Month => {
            token
                .parse::<u8>()
                .ok()
                .or_else(|| match token.to_ascii_lowercase().as_str() {
                    "jan" => Some(1),
                    "feb" => Some(2),
                    "mar" => Some(3),
                    "apr" => Some(4),
                    "may" => Some(5),
                    "jun" => Some(6),
                    "jul" => Some(7),
                    "aug" => Some(8),
                    "sep" => Some(9),
                    "oct" => Some(10),
                    "nov" => Some(11),
                    "dec" => Some(12),
                    _ => None,
                })
        }
        FieldKind::Weekday => {
            token
                .parse::<u8>()
                .ok()
                .or_else(|| match token.to_ascii_lowercase().as_str() {
                    "sun" => Some(0),
                    "mon" => Some(1),
                    "tue" => Some(2),
                    "wed" => Some(3),
                    "thu" => Some(4),
                    "fri" => Some(5),
                    "sat" => Some(6),
                    _ => None,
                })
        }
    }
    .ok_or_else(|| Error::InvalidCommand(format!("invalid cron token '{token}'")))?;

    if value < min || value > max {
        return Err(Error::InvalidCommand(format!(
            "cron value {value} out of range {min}..={max}"
        )));
    }
    Ok(value)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn cron_crosses_month_and_year_boundaries() {
        let spec = ScheduleSpec::Cron {
            expression: "0 0 1 * *".into(),
        };
        assert_eq!(
            spec.next_fire_after(ts("2025-01-31T23:59:00Z")).unwrap(),
            ts("2025-02-01T00:00:00Z")
        );
        assert_eq!(
            spec.next_fire_after(ts("2025-12-15T10:30:00Z")).unwrap(),
            ts("2026-01-01T00:00:00Z")
        );
    }

    #[test]
    fn cron_handles_leap_year_feb_29() {
        let spec = ScheduleSpec::Cron {
            expression: "0 0 29 2 *".into(),
        };
        assert_eq!(
            spec.next_fire_after(ts("2024-02-28T12:00:00Z")).unwrap(),
            ts("2024-02-29T00:00:00Z")
        );
        assert_eq!(
            spec.next_fire_after(ts("2024-02-29T00:00:00Z")).unwrap(),
            ts("2028-02-29T00:00:00Z")
        );
    }

    #[test]
    fn cron_handles_weekdays_and_sunday_alias_seven() {
        // 2026-04-03 is Friday; 2026-04-06 is Monday.
        let weekdays = ScheduleSpec::Cron {
            expression: "30 9 * * 1-5".into(),
        };
        assert_eq!(
            weekdays
                .next_fire_after(ts("2026-04-03T10:00:00Z"))
                .unwrap(),
            ts("2026-04-06T09:30:00Z")
        );

        // Sunday via 7 -> 2026-04-05.
        let sunday = ScheduleSpec::Cron {
            expression: "0 12 * * 7".into(),
        };
        assert_eq!(
            sunday.next_fire_after(ts("2026-04-04T00:00:00Z")).unwrap(),
            ts("2026-04-05T12:00:00Z")
        );
    }

    #[test]
    fn cron_handles_steps_and_posix_dom_dow_union() {
        let stepped = ScheduleSpec::Cron {
            expression: "*/15 1-5/2 * * *".into(),
        };
        assert_eq!(
            stepped.next_fire_after(ts("2026-04-01T01:14:59Z")).unwrap(),
            ts("2026-04-01T01:15:00Z")
        );
        assert_eq!(
            stepped.next_fire_after(ts("2026-04-01T01:45:00Z")).unwrap(),
            ts("2026-04-01T03:00:00Z")
        );

        // Both DOM (15) and DOW (Mon=1) restricted -> matches whichever comes first.
        let either = ScheduleSpec::Cron {
            expression: "0 0 15 * 1".into(),
        };
        // 2026-04-13 is Monday, 2026-04-15 is Wednesday.
        assert_eq!(
            either.next_fire_after(ts("2026-04-10T00:00:00Z")).unwrap(),
            ts("2026-04-13T00:00:00Z")
        );
    }

    #[test]
    fn cron_rejects_invalid_and_impossible_expressions() {
        for bad in [
            "* * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * * 13 *",
            "* * * * 8",
            "*/0 * * * *",
            "10-5 * * * *",
            "0 0 31 2 *",
            "0 0 31 4 *",
        ] {
            let spec = ScheduleSpec::Cron {
                expression: bad.into(),
            };
            assert!(spec.validate().is_err(), "expected error for '{bad}'");
        }
    }

    #[test]
    fn interval_schedule_validates_and_advances() {
        assert!(ScheduleSpec::EveryMs { interval_ms: 0 }.validate().is_err());
        assert!(
            ScheduleSpec::EveryMs { interval_ms: -10 }
                .validate()
                .is_err()
        );
        let spec = ScheduleSpec::EveryMs { interval_ms: 5_000 };
        assert!(spec.validate().is_ok());
        assert_eq!(
            spec.next_fire_after(ts("2026-04-01T00:00:00Z")).unwrap(),
            ts("2026-04-01T00:00:05Z")
        );
    }
}
