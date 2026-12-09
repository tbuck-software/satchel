//! Dates of a split: where the new series starts, how its later dates move and
//! where the old rule ends.
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

use crate::calendar::{rescheduled_master, series, shifted_wall, SaveError, Shown};

const TIME_INVALID: &str = "backend.errors.calendarTimeInvalid";

/// The step from the old series' dates to the new one's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Shift {
    /// Original start of the occurrence the series splits at.
    pub boundary: DateTime<Utc>,
    /// First start and end of the new series.
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    /// IANA zone whose wall clock the series follows.
    pub zone: String,
    pub was_all_day: bool,
    pub all_day: bool,
}

/// The times the user gave the opened occurrence, where the new series' first
/// occurrence would not have them by itself (it had been moved on its own).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Selected {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub all_day: bool,
}

impl Selected {
    pub fn of(
        edited: (DateTime<Utc>, DateTime<Utc>),
        all_day: bool,
        shift: &Shift,
    ) -> Option<Self> {
        (edited != (shift.start, shift.end)).then_some(Self {
            start: edited.0,
            end: edited.1,
            all_day,
        })
    }
}

/// One edit of a shown occurrence, as far as it concerns dates.
pub(crate) struct Moved<'a> {
    pub edit: &'a Shown,
    pub shown_all_day: bool,
    pub edited_all_day: bool,
}

impl Shift {
    /// The new series' dates: the edit's step from the occurrence as shown,
    /// applied to the date the series had there.
    pub fn of(
        boundary: DateTime<Utc>,
        length: Duration,
        all_day: bool,
        zone: Tz,
        moved: &Moved<'_>,
    ) -> Result<Self, SaveError> {
        let invalid = || SaveError::Validation(TIME_INVALID);
        let toggled = moved.shown_all_day != moved.edited_all_day;
        let (start, end, new_all_day) = if toggled {
            let day = |at: DateTime<Utc>, whole: bool| local_day(at, whole, zone);
            let date = day(boundary, all_day)
                .checked_add_signed(
                    day(moved.edit.edited.0, moved.edited_all_day)
                        .signed_duration_since(day(moved.edit.shown.0, moved.shown_all_day)),
                )
                .ok_or_else(invalid)?;
            let start = if moved.edited_all_day {
                date.and_hms_opt(0, 0, 0).ok_or_else(invalid)?.and_utc()
            } else {
                at_wall(
                    date.and_time(moved.edit.edited.0.with_timezone(&zone).time()),
                    zone,
                )
            };
            let end = start
                .checked_add_signed(moved.edit.edited.1 - moved.edit.edited.0)
                .ok_or_else(invalid)?;
            (start, end, moved.edited_all_day)
        } else {
            let master_end = boundary.checked_add_signed(length).ok_or_else(invalid)?;
            let (start, end) = rescheduled_master(
                (boundary, master_end),
                moved.edit,
                (!all_day).then_some(zone),
            )?;
            (start, end, all_day)
        };
        Ok(Self {
            boundary,
            start,
            end,
            zone: zone.name().to_string(),
            was_all_day: all_day,
            all_day: new_all_day,
        })
    }

    pub fn zone(&self) -> Tz {
        self.zone.parse().unwrap_or(chrono_tz::UTC)
    }

    /// Whether later occurrences keep their dates and times.
    pub fn keeps_starts(&self) -> bool {
        self.boundary == self.start && self.was_all_day == self.all_day
    }

    /// Calendar days between the old and the new first date.
    pub fn days(&self) -> i64 {
        local_day(self.start, self.all_day, self.zone())
            .signed_duration_since(local_day(self.boundary, self.was_all_day, self.zone()))
            .num_days()
    }

    /// The new series' counterpart of the old occurrence date `at`.
    pub fn apply(&self, at: DateTime<Utc>) -> DateTime<Utc> {
        let zone = self.zone();
        if self.was_all_day == self.all_day {
            let moved = if self.all_day {
                at.checked_add_signed(self.start - self.boundary)
            } else {
                shifted_wall(at, self.boundary, self.start, zone).ok()
            };
            return moved.unwrap_or(at);
        }
        let day = local_day(at, self.was_all_day, zone);
        let day = day
            .checked_add_signed(Duration::days(self.days()))
            .unwrap_or(day);
        if self.all_day {
            day.and_time(chrono::NaiveTime::MIN).and_utc()
        } else {
            at_wall(day.and_time(self.start.with_timezone(&zone).time()), zone)
        }
    }
}

pub(crate) fn local_day(at: DateTime<Utc>, all_day: bool, zone: Tz) -> NaiveDate {
    if all_day {
        at.date_naive()
    } else {
        at.with_timezone(&zone).date_naive()
    }
}

fn at_wall(local: NaiveDateTime, zone: Tz) -> DateTime<Utc> {
    zone.from_local_datetime(&local)
        .earliest()
        .map_or_else(|| local.and_utc(), |at| at.with_timezone(&Utc))
}

const WEEKDAYS: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

fn part<'a>(rule: &'a str, name: &str) -> Option<&'a str> {
    rule.split(';').find_map(|part| {
        let (key, value) = part.split_once('=')?;
        key.eq_ignore_ascii_case(name).then(|| value.trim())
    })
}

/// `rule` for the new series: day parts and UNTIL move with it. `None` when the
/// rule cannot say the moved dates.
pub(crate) fn moved_rule(rule: &str, shift: &Shift) -> Option<String> {
    if shift.keeps_starts() {
        return Some(rule.to_string());
    }
    let days = shift.days();
    let zone = shift.zone();
    let to = local_day(shift.start, shift.all_day, zone);
    let frequency = part(rule, "FREQ")?.to_ascii_uppercase();
    let interval = part(rule, "INTERVAL").unwrap_or("1");
    let mut parts = Vec::new();
    for own in rule.split(';') {
        let Some((name, value)) = own.split_once('=') else {
            parts.push(own.to_string());
            continue;
        };
        let name = name.to_ascii_uppercase();
        let moved = match name.as_str() {
            "UNTIL" => moved_until(value.trim(), shift)?,
            "BYDAY" if days != 0 => {
                if frequency != "WEEKLY" {
                    return None;
                }
                let codes = value
                    .split(',')
                    .map(|code| {
                        WEEKDAYS
                            .iter()
                            .position(|day| day.eq_ignore_ascii_case(code.trim()))
                    })
                    .collect::<Option<Vec<_>>>()?;
                let moved = if codes.len() == 1 {
                    vec![to.weekday().num_days_from_monday() as usize]
                } else if interval == "1" {
                    let mut moved: Vec<usize> = codes
                        .iter()
                        .map(|day| (*day as i64 + days).rem_euclid(7) as usize)
                        .collect();
                    moved.sort_unstable();
                    moved
                } else {
                    // Which week a day falls in would change.
                    return None;
                };
                moved
                    .iter()
                    .map(|day| WEEKDAYS[*day])
                    .collect::<Vec<_>>()
                    .join(",")
            }
            "BYMONTHDAY" if days != 0 => {
                value.trim().parse::<u32>().ok()?;
                to.day().to_string()
            }
            "BYMONTH" if days != 0 => {
                value.trim().parse::<u32>().ok()?;
                to.month().to_string()
            }
            name if days != 0 && name.starts_with("BY") => return None,
            _ => value.to_string(),
        };
        parts.push(format!("{name}={moved}"));
    }
    Some(parts.join(";"))
}

enum Until {
    Date(NaiveDate),
    Instant(DateTime<Utc>),
}

fn parse_until(value: &str) -> Option<Until> {
    if value.len() == 8 {
        return NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()
            .map(Until::Date);
    }
    NaiveDateTime::parse_from_str(value.trim_end_matches('Z'), "%Y%m%dT%H%M%S")
        .ok()
        .map(|at| Until::Instant(at.and_utc()))
}

fn moved_until(value: &str, shift: &Shift) -> Option<String> {
    let zone = shift.zone();
    let until = parse_until(value)?;
    let days = Duration::days(shift.days());
    if shift.all_day {
        let date = match until {
            Until::Date(date) => date,
            Until::Instant(at) => local_day(at, false, zone),
        };
        return Some(date.checked_add_signed(days)?.format("%Y%m%d").to_string());
    }
    let at = match until {
        Until::Date(date) => at_wall(
            date.checked_add_signed(days)?.and_hms_opt(23, 59, 59)?,
            zone,
        ),
        Until::Instant(at) => shift.apply(at),
    };
    Some(at.format("%Y%m%dT%H%M%SZ").to_string())
}

/// `rule` (value or `RRULE:` line) ending just before the occurrence at `at`.
pub(crate) fn cut_rule(rule: &str, at: DateTime<Utc>, all_day: bool) -> Option<String> {
    let until = if all_day {
        at.date_naive().pred_opt()?.format("%Y%m%d").to_string()
    } else {
        at.checked_sub_signed(Duration::seconds(1))?
            .format("%Y%m%dT%H%M%SZ")
            .to_string()
    };
    Some(series::rrule_ended(rule, &until))
}

/// Whether the rule's UNTIL is exactly what a cut before `at` gives it.
pub(crate) fn ends_just_before(rule: &str, at: DateTime<Utc>) -> bool {
    match part(rule, "UNTIL").and_then(parse_until) {
        Some(Until::Date(date)) => {
            at.time() == chrono::NaiveTime::MIN && date.succ_opt() == Some(at.date_naive())
        }
        Some(Until::Instant(until)) => until + Duration::seconds(1) == at,
        None => false,
    }
}

/// Whether the rule's UNTIL already leaves out the occurrence at `at`.
pub(crate) fn rule_ends_before(rule: &str, at: DateTime<Utc>) -> bool {
    match part(rule, "UNTIL").and_then(parse_until) {
        Some(Until::Date(date)) => date < at.date_naive(),
        Some(Until::Instant(until)) => until < at,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn shift(boundary: &str, start: &str, all_day: bool) -> Shift {
        Shift {
            boundary: at(boundary),
            start: at(start),
            end: at(start) + Duration::hours(1),
            zone: "Europe/Berlin".into(),
            was_all_day: all_day,
            all_day,
        }
    }

    #[test]
    fn the_old_rule_ends_a_second_or_a_day_before_the_split() {
        // 09:00 Berlin after the March change is 07:00 UTC.
        assert_eq!(
            cut_rule("FREQ=DAILY;COUNT=10", at("2026-03-30T07:00:00Z"), false).as_deref(),
            Some("FREQ=DAILY;UNTIL=20260330T065959Z")
        );
        assert_eq!(
            cut_rule(
                "RRULE:FREQ=WEEKLY;UNTIL=20270101",
                at("2026-04-01T00:00:00Z"),
                true
            )
            .as_deref(),
            Some("RRULE:FREQ=WEEKLY;UNTIL=20260331")
        );
        assert!(rule_ends_before(
            "FREQ=DAILY;UNTIL=20260330T065959Z",
            at("2026-03-30T07:00:00Z")
        ));
        assert!(!rule_ends_before(
            "FREQ=DAILY;UNTIL=20260330T070000Z",
            at("2026-03-30T07:00:00Z")
        ));
        assert!(rule_ends_before(
            "FREQ=DAILY;UNTIL=20260331",
            at("2026-04-01T00:00:00Z")
        ));
        assert!(!rule_ends_before(
            "FREQ=DAILY;UNTIL=20260401",
            at("2026-04-01T00:00:00Z")
        ));
        assert!(!rule_ends_before("FREQ=DAILY", at("2026-04-01T00:00:00Z")));
    }

    #[test]
    fn later_dates_keep_the_new_wall_clock_across_daylight_saving() {
        // Split in winter, moved 09:00 -> 10:00 local.
        let moved = shift("2026-03-23T08:00:00Z", "2026-03-23T09:00:00Z", false);
        // A summer occurrence at 09:00 local goes to 10:00 local.
        assert_eq!(
            moved.apply(at("2026-04-06T07:00:00Z")),
            at("2026-04-06T08:00:00Z")
        );
        assert_eq!(moved.days(), 0);
        // UNTIL named the last 09:00; it names the last 10:00 now.
        assert_eq!(
            moved_rule("FREQ=WEEKLY;UNTIL=20260406T070000Z", &moved).as_deref(),
            Some("FREQ=WEEKLY;UNTIL=20260406T080000Z")
        );
    }

    #[test]
    fn day_parts_move_with_the_date() {
        // Monday to Tuesday.
        let moved = shift("2026-03-23T08:00:00Z", "2026-03-24T08:00:00Z", false);
        assert_eq!(
            moved_rule("FREQ=WEEKLY;BYDAY=MO", &moved).as_deref(),
            Some("FREQ=WEEKLY;BYDAY=TU")
        );
        assert_eq!(
            moved_rule("FREQ=WEEKLY;BYDAY=MO,FR", &moved).as_deref(),
            Some("FREQ=WEEKLY;BYDAY=TU,SA")
        );
        assert_eq!(
            moved_rule("FREQ=MONTHLY;BYMONTHDAY=23", &moved).as_deref(),
            Some("FREQ=MONTHLY;BYMONTHDAY=24")
        );
        assert_eq!(
            moved_rule("FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,FR", &moved),
            None
        );
        assert_eq!(moved_rule("FREQ=MONTHLY;BYDAY=4MO", &moved), None);
        assert_eq!(moved_rule("FREQ=MONTHLY;BYDAY=MO;BYSETPOS=4", &moved), None);
    }

    #[test]
    fn all_day_series_move_by_whole_days() {
        let moved = shift("2026-03-28T00:00:00Z", "2026-03-30T00:00:00Z", true);
        assert_eq!(
            moved.apply(at("2026-04-04T00:00:00Z")),
            at("2026-04-06T00:00:00Z")
        );
        assert_eq!(
            moved_rule("FREQ=WEEKLY;UNTIL=20260502", &moved).as_deref(),
            Some("FREQ=WEEKLY;UNTIL=20260504")
        );
    }

    #[test]
    fn switching_to_all_day_keeps_the_date() {
        let edit = Shown {
            shown: (at("2026-03-23T08:00:00Z"), at("2026-03-23T09:00:00Z")),
            edited: (at("2026-03-23T00:00:00Z"), at("2026-03-24T00:00:00Z")),
        };
        let moved = Shift::of(
            at("2026-03-23T08:00:00Z"),
            Duration::hours(1),
            false,
            chrono_tz::Europe::Berlin,
            &Moved {
                edit: &edit,
                shown_all_day: false,
                edited_all_day: true,
            },
        )
        .unwrap();
        assert!(moved.all_day && moved.days() == 0);
        assert_eq!(
            moved.apply(at("2026-04-06T07:00:00Z")),
            at("2026-04-06T00:00:00Z")
        );
        assert_eq!(
            moved_rule("FREQ=WEEKLY;UNTIL=20260406T070000Z", &moved).as_deref(),
            Some("FREQ=WEEKLY;UNTIL=20260406")
        );
    }
}
