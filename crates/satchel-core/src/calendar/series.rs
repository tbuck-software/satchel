//! Recurring events: the rule the editor offers, how each provider spells it,
//! and the scope of an edit.
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Utc, Weekday};
use chrono_tz::Tz;
use serde::Deserialize;
use serde_json::{json, Value};

const INVALID: &str = "backend.errors.calendarRecurrenceInvalid";
const MAX_INTERVAL: u32 = 99;
const MAX_COUNT: u32 = 999;

/// Which occurrences an edit or a deletion reaches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/calendar/"))]
#[serde(rename_all = "snake_case")]
pub enum RecurrenceScope {
    /// Only the occurrence that was opened.
    #[default]
    This,
    /// That occurrence and every later one.
    Following,
    /// The whole series.
    All,
}

/// The rule as the editor sends it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "core/calendar/", optional_fields = nullable)
)]
pub struct RecurrenceInput {
    /// "daily", "weekly", "monthly" or "yearly".
    pub frequency: String,
    #[serde(default = "one")]
    pub interval: u32,
    /// Weekly only: "MO" … "SU". Empty means the weekday of the start.
    #[serde(default)]
    pub weekdays: Vec<String>,
    /// The last day, `YYYY-MM-DD`.
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub count: Option<u32>,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frequency {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleEnd {
    Never,
    Until(NaiveDate),
    Count(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecurrenceRule {
    pub frequency: Frequency,
    pub interval: u32,
    pub weekdays: Vec<Weekday>,
    pub end: RuleEnd,
}

fn weekday_code(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "MO",
        Weekday::Tue => "TU",
        Weekday::Wed => "WE",
        Weekday::Thu => "TH",
        Weekday::Fri => "FR",
        Weekday::Sat => "SA",
        Weekday::Sun => "SU",
    }
}

fn weekday_name(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "monday",
        Weekday::Tue => "tuesday",
        Weekday::Wed => "wednesday",
        Weekday::Thu => "thursday",
        Weekday::Fri => "friday",
        Weekday::Sat => "saturday",
        Weekday::Sun => "sunday",
    }
}

fn parse_weekday(code: &str) -> Option<Weekday> {
    [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ]
    .into_iter()
    .find(|day| weekday_code(*day).eq_ignore_ascii_case(code.trim()))
}

impl RecurrenceRule {
    pub fn parse(input: &RecurrenceInput) -> Result<Self, &'static str> {
        let frequency = match input.frequency.as_str() {
            "daily" => Frequency::Daily,
            "weekly" => Frequency::Weekly,
            "monthly" => Frequency::Monthly,
            "yearly" => Frequency::Yearly,
            _ => return Err(INVALID),
        };
        if !(1..=MAX_INTERVAL).contains(&input.interval) {
            return Err(INVALID);
        }
        let mut weekdays = Vec::new();
        for code in &input.weekdays {
            let day = parse_weekday(code).ok_or(INVALID)?;
            if !weekdays.contains(&day) {
                weekdays.push(day);
            }
        }
        if !weekdays.is_empty() && frequency != Frequency::Weekly {
            return Err(INVALID);
        }
        weekdays.sort_by_key(|day| day.num_days_from_monday());
        let end = match (&input.until, input.count) {
            (None, None) => RuleEnd::Never,
            (Some(until), None) => {
                RuleEnd::Until(NaiveDate::parse_from_str(until, "%Y-%m-%d").map_err(|_| INVALID)?)
            }
            (None, Some(count)) if (1..=MAX_COUNT).contains(&count) => RuleEnd::Count(count),
            _ => return Err(INVALID),
        };
        Ok(Self {
            frequency,
            interval: input.interval,
            weekdays,
            end,
        })
    }

    /// The weekdays a weekly rule meets on: the chosen ones, else `start`'s.
    fn days_or(&self, start: NaiveDate) -> Vec<Weekday> {
        if self.weekdays.is_empty() {
            vec![start.weekday()]
        } else {
            self.weekdays.clone()
        }
    }

    /// Whether a series ending in `until` ends before it starts.
    pub fn ends_before(&self, start: NaiveDate) -> bool {
        matches!(self.end, RuleEnd::Until(until) if until < start)
    }

    /// The RRULE value for a series whose first occurrence is on `start`
    /// (a local date in `zone`).
    pub fn rrule(&self, start: NaiveDate, all_day: bool, zone: Tz) -> String {
        let mut parts = vec![format!(
            "FREQ={}",
            match self.frequency {
                Frequency::Daily => "DAILY",
                Frequency::Weekly => "WEEKLY",
                Frequency::Monthly => "MONTHLY",
                Frequency::Yearly => "YEARLY",
            }
        )];
        if self.interval > 1 {
            parts.push(format!("INTERVAL={}", self.interval));
        }
        if self.frequency == Frequency::Weekly {
            let days = self.days_or(start);
            // A single weekday that is the start's own needs no BYDAY.
            if days.as_slice() != [start.weekday()] {
                parts.push(format!(
                    "BYDAY={}",
                    days.iter()
                        .map(|day| weekday_code(*day))
                        .collect::<Vec<_>>()
                        .join(",")
                ));
            }
        }
        match self.end {
            RuleEnd::Never => {}
            RuleEnd::Count(count) => parts.push(format!("COUNT={count}")),
            RuleEnd::Until(until) => parts.push(format!(
                "UNTIL={}",
                if all_day {
                    until.format("%Y%m%d").to_string()
                } else {
                    // The whole last day counts; UNTIL is a UTC instant.
                    until
                        .and_hms_opt(23, 59, 59)
                        .and_then(|local| zone.from_local_datetime(&local).latest())
                        .map(|instant| instant.with_timezone(&Utc))
                        .unwrap_or_else(|| until.and_hms_opt(23, 59, 59).unwrap().and_utc())
                        .format("%Y%m%dT%H%M%SZ")
                        .to_string()
                }
            )),
        }
        parts.join(";")
    }

    /// Graph's `recurrence` for a series starting on `start` in `zone_name`.
    pub fn graph(&self, start: NaiveDate, zone_name: &str) -> Value {
        let pattern = match self.frequency {
            Frequency::Daily => json!({ "type": "daily", "interval": self.interval }),
            Frequency::Weekly => json!({
                "type": "weekly",
                "interval": self.interval,
                "daysOfWeek": self.days_or(start).iter().map(|day| weekday_name(*day)).collect::<Vec<_>>(),
                "firstDayOfWeek": "monday",
            }),
            Frequency::Monthly => json!({
                "type": "absoluteMonthly",
                "interval": self.interval,
                "dayOfMonth": start.day(),
            }),
            Frequency::Yearly => json!({
                "type": "absoluteYearly",
                "interval": self.interval,
                "dayOfMonth": start.day(),
                "month": start.month(),
            }),
        };
        let date = |day: NaiveDate| day.format("%Y-%m-%d").to_string();
        let range = match self.end {
            RuleEnd::Never => json!({ "type": "noEnd", "startDate": date(start) }),
            RuleEnd::Until(until) => json!({
                "type": "endDate",
                "startDate": date(start),
                "endDate": date(until),
                "recurrenceTimeZone": zone_name,
            }),
            RuleEnd::Count(count) => json!({
                "type": "numbered",
                "startDate": date(start),
                "numberOfOccurrences": count,
                "recurrenceTimeZone": zone_name,
            }),
        };
        json!({ "pattern": pattern, "range": range })
    }
}

/// The zone an editor works in. Absent means UTC; a name that is no zone is
/// refused rather than guessed at.
pub fn parse_zone(name: Option<&str>) -> Result<Tz, &'static str> {
    match name.map(str::trim).filter(|name| !name.is_empty()) {
        None => Ok(chrono_tz::UTC),
        Some(name) => name
            .parse::<Tz>()
            .map_err(|_| "backend.errors.calendarTimeZoneInvalid"),
    }
}

/// A `RRULE` value (or `RRULE:` line) without its COUNT and UNTIL, ended by `until`.
pub fn rrule_ended(rule: &str, until: &str) -> String {
    let prefix = if rule.len() >= 6 && rule[..6].eq_ignore_ascii_case("RRULE:") {
        "RRULE:"
    } else {
        ""
    };
    let body = &rule[prefix.len()..];
    let mut parts: Vec<&str> = body.split(';').filter(|part| !is_end_part(part)).collect();
    let until = format!("UNTIL={until}");
    parts.push(&until);
    format!("{prefix}{}", parts.join(";"))
}

/// The same rule with COUNT set to `count`.
pub fn rrule_with_count(rule: &str, count: usize) -> String {
    let prefix = if rule.len() >= 6 && rule[..6].eq_ignore_ascii_case("RRULE:") {
        "RRULE:"
    } else {
        ""
    };
    let body = &rule[prefix.len()..];
    let mut parts: Vec<&str> = body.split(';').filter(|part| !is_end_part(part)).collect();
    let count = format!("COUNT={count}");
    parts.push(&count);
    format!("{prefix}{}", parts.join(";"))
}

/// The COUNT of a rule, when it has one.
pub fn rrule_count(rule: &str) -> Option<usize> {
    rule.split(';').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        name.eq_ignore_ascii_case("COUNT")
            .then(|| value.trim().parse().ok())?
    })
}

fn is_end_part(part: &str) -> bool {
    part.split_once('=').is_some_and(|(name, _)| {
        ["COUNT", "UNTIL"]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n))
    })
}

/// An occurrence's identity inside its series: its original start.
pub const OCCURRENCE_SEPARATOR: &str = "#occ:";

/// `<row id>#occ:<original start>` as `(row id, original start)`.
///
/// A suffix that is not a timestamp is refused: reading it as "no occurrence"
/// would turn a one-occurrence change into one on the whole series.
pub fn split_occurrence_id(id: &str) -> Result<(&str, Option<DateTime<Utc>>), &'static str> {
    match id.split_once(OCCURRENCE_SEPARATOR) {
        Some((row, at)) => DateTime::parse_from_rfc3339(at)
            .map(|at| (row, Some(at.with_timezone(&Utc))))
            .map_err(|_| "backend.errors.calendarOccurrenceInvalid"),
        None => Ok((id, None)),
    }
}

pub fn occurrence_id(row_id: &str, at: &str) -> String {
    format!("{row_id}{OCCURRENCE_SEPARATOR}{at}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(frequency: &str) -> RecurrenceInput {
        RecurrenceInput {
            frequency: frequency.into(),
            interval: 1,
            weekdays: vec![],
            until: None,
            count: None,
        }
    }

    fn day(text: &str) -> NaiveDate {
        NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn the_common_rules_render_as_rrule() {
        let berlin = chrono_tz::Europe::Berlin;
        let start = day("2026-03-30"); // a Monday
        let parse = |input| RecurrenceRule::parse(&input).unwrap();
        assert_eq!(
            parse(rule("daily")).rrule(start, false, berlin),
            "FREQ=DAILY"
        );
        assert_eq!(
            parse(rule("weekly")).rrule(start, false, berlin),
            "FREQ=WEEKLY"
        );
        let mut weekly = rule("weekly");
        weekly.interval = 2;
        weekly.weekdays = vec!["FR".into(), "MO".into()];
        weekly.count = Some(6);
        assert_eq!(
            parse(weekly).rrule(start, false, berlin),
            "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,FR;COUNT=6"
        );
        assert_eq!(
            parse(rule("monthly")).rrule(start, false, berlin),
            "FREQ=MONTHLY"
        );
        assert_eq!(
            parse(rule("yearly")).rrule(start, true, berlin),
            "FREQ=YEARLY"
        );
    }

    #[test]
    fn until_covers_the_whole_last_day_in_the_editors_zone() {
        let mut input = rule("daily");
        input.until = Some("2026-07-01".into());
        let parsed = RecurrenceRule::parse(&input).unwrap();
        // Berlin is UTC+2 in July: 23:59:59 local is 21:59:59 UTC.
        assert_eq!(
            parsed.rrule(day("2026-06-01"), false, chrono_tz::Europe::Berlin),
            "FREQ=DAILY;UNTIL=20260701T215959Z"
        );
        assert_eq!(
            parsed.rrule(day("2026-06-01"), true, chrono_tz::Europe::Berlin),
            "FREQ=DAILY;UNTIL=20260701"
        );
        assert!(parsed.ends_before(day("2026-07-02")));
        assert!(!parsed.ends_before(day("2026-07-01")));
    }

    #[test]
    fn rules_the_editor_cannot_mean_are_refused() {
        let mut bad = rule("hourly");
        assert!(RecurrenceRule::parse(&bad).is_err());
        bad = rule("daily");
        bad.interval = 0;
        assert!(RecurrenceRule::parse(&bad).is_err());
        bad = rule("daily");
        bad.weekdays = vec!["MO".into()];
        assert!(RecurrenceRule::parse(&bad).is_err());
        bad = rule("weekly");
        bad.weekdays = vec!["XX".into()];
        assert!(RecurrenceRule::parse(&bad).is_err());
        bad = rule("daily");
        bad.until = Some("2026-01-01".into());
        bad.count = Some(3);
        assert!(RecurrenceRule::parse(&bad).is_err());
        bad = rule("daily");
        bad.count = Some(0);
        assert!(RecurrenceRule::parse(&bad).is_err());
        bad = rule("daily");
        bad.until = Some("soon".into());
        assert!(RecurrenceRule::parse(&bad).is_err());
    }

    #[test]
    fn graph_patterns_follow_the_rule() {
        let mut input = rule("weekly");
        input.weekdays = vec!["TU".into(), "TH".into()];
        input.until = Some("2026-12-31".into());
        let graph = RecurrenceRule::parse(&input)
            .unwrap()
            .graph(day("2026-04-07"), "Europe/Berlin");
        assert_eq!(graph["pattern"]["type"], "weekly");
        assert_eq!(
            graph["pattern"]["daysOfWeek"],
            json!(["tuesday", "thursday"])
        );
        assert_eq!(graph["range"]["type"], "endDate");
        assert_eq!(graph["range"]["endDate"], "2026-12-31");
        assert_eq!(graph["range"]["recurrenceTimeZone"], "Europe/Berlin");

        let yearly = RecurrenceRule::parse(&rule("yearly"))
            .unwrap()
            .graph(day("2026-04-07"), "UTC");
        assert_eq!(yearly["pattern"]["type"], "absoluteYearly");
        assert_eq!(yearly["pattern"]["month"], 4);
        assert_eq!(
            yearly["range"],
            json!({"type": "noEnd", "startDate": "2026-04-07"})
        );

        let mut counted = rule("monthly");
        counted.count = Some(4);
        let monthly = RecurrenceRule::parse(&counted)
            .unwrap()
            .graph(day("2026-04-07"), "UTC");
        assert_eq!(monthly["pattern"]["dayOfMonth"], 7);
        assert_eq!(monthly["range"]["numberOfOccurrences"], 4);
    }

    #[test]
    fn occurrence_ids_round_trip() {
        let id = occurrence_id("row", "2026-03-28T10:00:00Z");
        let (row, at) = split_occurrence_id(&id).unwrap();
        assert_eq!(row, "row");
        assert_eq!(at.unwrap().to_rfc3339(), "2026-03-28T10:00:00+00:00");
        assert_eq!(split_occurrence_id("plain"), Ok(("plain", None)));
        // A malformed suffix must not read as "the whole series".
        assert!(split_occurrence_id("row#occ:garbage").is_err());
        assert!(split_occurrence_id("row#occ:").is_err());
    }

    #[test]
    fn a_zone_is_validated_not_guessed() {
        assert_eq!(parse_zone(None), Ok(chrono_tz::UTC));
        assert_eq!(
            parse_zone(Some("Europe/Berlin")),
            Ok(chrono_tz::Europe::Berlin)
        );
        assert!(parse_zone(Some("Mars/Base")).is_err());
    }
}
