//! Edits of one resource holding a recurring series: one occurrence changed
//! (a RECURRENCE-ID override) or left out (EXDATE), a series ended before an
//! occurrence (RRULE UNTIL), and the occurrences a series still has.
//!
//! Untouched lines come back byte for byte, like in `ics::patch_event`.
use super::ics::{logical_lines, property, unfolded};
use super::{reminders, SaveError};
use crate::calendar::content_lines::{split_header_parts, split_header_value};
use crate::email::calendar::{normalize_tzid, recurrence_occurrences_within, RecurrenceOccurrence};
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;

const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
fn unsupported() -> SaveError {
    SaveError::Validation(UNSUPPORTED)
}

/// The key an occurrence goes by: its original start, as RFC3339 UTC.
pub(super) fn key(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[derive(Debug, Clone)]
struct Span {
    begin: usize,
    end: usize,
    /// Indices of the VEVENT's own properties.
    fields: Vec<usize>,
    /// The replaced occurrence's key, for an override.
    replaces: Option<String>,
}

/// How a series writes its times; everything added to it is written the same way.
#[derive(Debug, Clone)]
pub(super) enum Spelling {
    Date,
    Utc,
    Floating,
    Zone(Tz, String),
}

impl Spelling {
    /// `NAME;PARAMS:value` for `instant`.
    pub(super) fn line(&self, name: &str, instant: DateTime<Utc>) -> String {
        match self {
            Self::Date => format!("{name};VALUE=DATE:{}", instant.format("%Y%m%d")),
            Self::Utc => format!("{name}:{}", instant.format("%Y%m%dT%H%M%SZ")),
            Self::Floating => format!(
                "{name}:{}",
                instant
                    .with_timezone(&chrono::Local)
                    .format("%Y%m%dT%H%M%S")
            ),
            Self::Zone(zone, tzid) => format!(
                "{name};TZID={tzid}:{}",
                instant.with_timezone(zone).format("%Y%m%dT%H%M%S")
            ),
        }
    }
}

pub(super) struct Resource {
    lines: Vec<String>,
    uid: String,
    events: Vec<Span>,
    master: usize,
}

impl Resource {
    pub(super) fn parse(raw: &str, uid: &str) -> Result<Self, SaveError> {
        let mut resource = Self {
            lines: logical_lines(raw)?,
            uid: uid.to_string(),
            events: Vec::new(),
            master: 0,
        };
        resource.reindex()?;
        Ok(resource)
    }

    fn reindex(&mut self) -> Result<(), SaveError> {
        let mut stack: Vec<String> = Vec::new();
        let mut fields: Vec<usize> = Vec::new();
        let mut begin = 0;
        let mut events = Vec::new();
        for (index, line) in self.lines.iter().enumerate() {
            let (name, value) = property(line);
            match name.as_str() {
                "BEGIN" => {
                    if stack.is_empty() && value != "VCALENDAR" {
                        return Err(unsupported());
                    }
                    if value == "VEVENT" {
                        if stack.as_slice() != ["VCALENDAR"] {
                            return Err(unsupported());
                        }
                        fields.clear();
                        begin = index;
                    }
                    stack.push(value);
                }
                "END" => {
                    if stack.last() != Some(&value) {
                        return Err(unsupported());
                    }
                    if value == "VEVENT" {
                        let uid = fields
                            .iter()
                            .find_map(|&i| {
                                let (name, value) = property(&self.lines[i]);
                                (name == "UID").then_some(value)
                            })
                            .ok_or_else(unsupported)?;
                        if uid != self.uid {
                            return Err(unsupported());
                        }
                        let replaces = fields.iter().find_map(|&i| {
                            let (name, _) = property(&self.lines[i]);
                            (name == "RECURRENCE-ID").then(|| recurrence_key(&self.lines[i]))
                        });
                        events.push(Span {
                            begin,
                            end: index,
                            fields: fields.clone(),
                            replaces: replaces.map(|key| key.unwrap_or_default()),
                        });
                    }
                    stack.pop();
                }
                _ if stack.as_slice() == ["VCALENDAR", "VEVENT"] => fields.push(index),
                _ => {}
            }
        }
        let mut masters = events
            .iter()
            .enumerate()
            .filter(|(_, span)| span.replaces.is_none());
        let (master, _) = masters.next().ok_or_else(unsupported)?;
        if masters.next().is_some() || !stack.is_empty() {
            return Err(unsupported());
        }
        self.events = events;
        self.master = master;
        Ok(())
    }

    fn master(&self) -> &Span {
        &self.events[self.master]
    }

    /// Index, header (name and parameters) and value of a master property.
    fn field(&self, name: &str) -> Option<(usize, String, String)> {
        self.master().fields.iter().find_map(|&index| {
            let line = unfolded(&self.lines[index]);
            let (header, value) = split_header_value(&line)?;
            (property(&line).0 == name).then(|| (index, header.to_string(), value.to_string()))
        })
    }

    /// Whether the series has an RRULE.
    pub(super) fn rrule(&self) -> Option<String> {
        self.field("RRULE").map(|(_, _, value)| value)
    }

    pub(super) fn spelling(&self) -> Result<Spelling, SaveError> {
        let (_, header, value) = self.field("DTSTART").ok_or_else(unsupported)?;
        if value.trim().len() == 8 {
            return Ok(Spelling::Date);
        }
        let tzid = split_header_parts(&header)
            .into_iter()
            .skip(1)
            .find_map(|part| {
                let (name, value) = part.split_once('=')?;
                name.eq_ignore_ascii_case("TZID")
                    .then(|| value.trim_matches('"').to_string())
            });
        if let Some(tzid) = tzid {
            // Embedded definitions can differ from the system database.
            if self.lines.iter().any(|line| {
                let (name, value) = property(line);
                name == "BEGIN" && value == "VTIMEZONE"
            }) {
                return Err(unsupported());
            }
            let zone: Tz = normalize_tzid(&tzid).parse().map_err(|_| unsupported())?;
            return Ok(Spelling::Zone(zone, tzid));
        }
        Ok(if value.trim().ends_with('Z') {
            Spelling::Utc
        } else {
            Spelling::Floating
        })
    }

    /// The first occurrence's start: the master's DTSTART.
    pub(super) fn first_start(&self) -> Option<DateTime<Utc>> {
        let (_, header, value) = self.field("DTSTART")?;
        let tzid = split_header_parts(&header)
            .into_iter()
            .skip(1)
            .find_map(|part| {
                let (name, value) = part.split_once('=')?;
                name.eq_ignore_ascii_case("TZID")
                    .then(|| value.trim_matches('"').to_string())
            });
        let all_day = value.trim().len() == 8;
        let text =
            crate::email::calendar::normalize_ics_dt(value.trim(), tzid.as_deref(), all_day)?;
        DateTime::parse_from_rfc3339(&text)
            .ok()
            .map(|at| at.with_timezone(&Utc))
    }

    /// Replace, remove or add one master property.
    fn set(&mut self, name: &str, line: Option<String>) -> Result<(), SaveError> {
        match (self.field(name), line) {
            (Some((index, _, _)), Some(line)) => self.lines[index] = line,
            (Some((index, _, _)), None) => {
                self.lines.remove(index);
            }
            (None, Some(line)) => {
                let at = self
                    .master()
                    .fields
                    .last()
                    .map_or(self.master().end, |i| i + 1);
                self.lines.insert(at, line);
            }
            (None, None) => return Ok(()),
        }
        self.reindex()
    }

    /// SEQUENCE + 1 and a fresh DTSTAMP, as every change of a resource does.
    fn touch(&mut self) -> Result<(), SaveError> {
        let sequence = self
            .field("SEQUENCE")
            .map_or(Some(0), |(_, _, value)| value.trim().parse::<u32>().ok())
            .and_then(|value| value.checked_add(1))
            .ok_or_else(unsupported)?;
        self.set("SEQUENCE", Some(format!("SEQUENCE:{sequence}")))?;
        self.set(
            "DTSTAMP",
            Some(format!("DTSTAMP:{}", Utc::now().format("%Y%m%dT%H%M%SZ"))),
        )
    }

    fn remove_overrides(&mut self, wanted: impl Fn(&str) -> bool) -> Result<(), SaveError> {
        let mut spans: Vec<(usize, usize)> = self
            .events
            .iter()
            .filter(|span| span.replaces.as_deref().is_some_and(&wanted))
            .map(|span| (span.begin, span.end))
            .collect();
        spans.sort_unstable_by(|a, b| b.cmp(a));
        for (from, to) in spans {
            self.lines.drain(from..=to);
        }
        self.reindex()
    }

    fn text(&self) -> String {
        format!("{}\r\n", self.lines.join("\r\n"))
    }

    /// The master's VALARM blocks as they are written.
    fn master_alarm_lines(&self) -> Vec<String> {
        let unfolded_lines: Vec<String> = self.lines.iter().map(|line| unfolded(line)).collect();
        reminders::master_alarm_ranges(&unfolded_lines)
            .into_iter()
            .flat_map(|(from, to)| self.lines[from..=to].to_vec())
            .collect()
    }

    /// ORGANIZER and ATTENDEE lines, which an override repeats.
    fn participant_lines(&self) -> Vec<String> {
        self.master()
            .fields
            .iter()
            .filter(|&&index| {
                matches!(
                    property(&self.lines[index]).0.as_str(),
                    "ORGANIZER" | "ATTENDEE"
                )
            })
            .map(|&index| self.lines[index].clone())
            .collect()
    }

    fn override_sequence(&self, wanted: &str) -> u32 {
        self.events
            .iter()
            .find(|span| span.replaces.as_deref() == Some(wanted))
            .and_then(|span| {
                span.fields.iter().find_map(|&index| {
                    let (name, value) = property(&self.lines[index]);
                    (name == "SEQUENCE").then(|| value.trim().parse::<u32>().ok())?
                })
            })
            .map_or(0, |value| value.saturating_add(1))
    }
}

/// The key of a RECURRENCE-ID line.
fn recurrence_key(line: &str) -> Option<String> {
    let line = unfolded(line);
    let (header, value) = split_header_value(&line)?;
    let tzid = split_header_parts(header)
        .into_iter()
        .skip(1)
        .find_map(|part| {
            let (name, value) = part.split_once('=')?;
            name.eq_ignore_ascii_case("TZID")
                .then(|| value.trim_matches('"').to_string())
        });
    let value = value.trim();
    crate::email::calendar::normalize_ics_dt(value, tzid.as_deref(), value.len() == 8)
}

/// The occurrence of the series that starts, or started, at `at`.
pub(super) fn find_occurrence(raw: &str, at: DateTime<Utc>) -> Option<RecurrenceOccurrence> {
    let wanted = key(at);
    let after = at.checked_sub_signed(Duration::days(2))?;
    recurrence_occurrences_within(raw, after, 200, 730)?
        .into_iter()
        .find(|occurrence| {
            occurrence
                .override_event
                .as_deref()
                .map(|block| crate::email::calendar::override_fields(block).recurrence_id)
                .unwrap_or_else(|| Some(occurrence.starts_at.clone()))
                .as_deref()
                == Some(wanted.as_str())
        })
}

/// Leave one occurrence out of the series (EXDATE), dropping its override.
pub(super) fn exclude_occurrence(
    raw: &str,
    uid: &str,
    at: DateTime<Utc>,
) -> Result<String, SaveError> {
    let mut resource = Resource::parse(raw, uid)?;
    let spelling = resource.spelling()?;
    let wanted = key(at);
    resource.remove_overrides(|replaces| replaces == wanted)?;
    let line = spelling.line("EXDATE", at);
    let at_index = resource
        .master()
        .fields
        .last()
        .map_or(resource.master().end, |index| index + 1);
    resource.lines.insert(at_index, line);
    resource.reindex()?;
    resource.touch()?;
    Ok(resource.text())
}

/// What an overriding occurrence says.
pub(super) struct OccurrenceFields<'a> {
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub all_day: bool,
    /// `None` keeps the series' reminders.
    pub reminders: Option<&'a [i64]>,
}

/// Replace one occurrence with an override VEVENT of its own.
pub(super) fn override_occurrence(
    raw: &str,
    uid: &str,
    at: DateTime<Utc>,
    fields: &OccurrenceFields<'_>,
) -> Result<String, SaveError> {
    let mut resource = Resource::parse(raw, uid)?;
    let spelling = resource.spelling()?;
    let wanted = key(at);
    let sequence = resource.override_sequence(&wanted);
    resource.remove_overrides(|replaces| replaces == wanted)?;
    // A date can only be spelled as a date; a time keeps the series' zone.
    let own = match (&spelling, fields.all_day) {
        (_, true) => Spelling::Date,
        (Spelling::Date, false) => Spelling::Utc,
        (other, false) => other.clone(),
    };
    let mut block = vec![
        "BEGIN:VEVENT".to_string(),
        format!("UID:{uid}"),
        format!("DTSTAMP:{}", Utc::now().format("%Y%m%dT%H%M%SZ")),
        spelling.line("RECURRENCE-ID", at),
        own.line("DTSTART", fields.starts_at),
        own.line("DTEND", fields.ends_at),
        format!("SUMMARY:{}", super::escape_ics(fields.title)),
    ];
    if let Some(description) = fields.description.filter(|text| !text.trim().is_empty()) {
        block.push(format!("DESCRIPTION:{}", super::escape_ics(description)));
    }
    if let Some(location) = fields.location.filter(|text| !text.trim().is_empty()) {
        block.push(format!("LOCATION:{}", super::escape_ics(location)));
    }
    block.push(format!("SEQUENCE:{sequence}"));
    block.extend(resource.participant_lines());
    match fields.reminders {
        Some(minutes) => block.extend(reminders::valarm_lines(minutes, fields.title)),
        None => block.extend(resource.master_alarm_lines()),
    }
    block.push("END:VEVENT".to_string());
    let closing = resource
        .lines
        .iter()
        .rposition(|line| property(line) == ("END".to_string(), "VCALENDAR".to_string()))
        .ok_or_else(unsupported)?;
    resource.lines.splice(closing..closing, block);
    resource.reindex()?;
    Ok(resource.text())
}

/// The RRULE of `resource` ended just before `at`.
fn ended_rule(rule: &str, spelling: &Spelling, at: DateTime<Utc>) -> Result<String, SaveError> {
    let mut parts: Vec<&str> = rule
        .split(';')
        .filter(|part| {
            !part.split_once('=').is_some_and(|(name, _)| {
                ["COUNT", "UNTIL"]
                    .iter()
                    .any(|n| name.eq_ignore_ascii_case(n))
            })
        })
        .collect();
    let until = match spelling {
        Spelling::Date => at
            .date_naive()
            .pred_opt()
            .ok_or_else(unsupported)?
            .format("%Y%m%d")
            .to_string(),
        _ => at
            .checked_sub_signed(Duration::seconds(1))
            .ok_or_else(unsupported)?
            .format("%Y%m%dT%H%M%SZ")
            .to_string(),
    };
    let until = format!("UNTIL={until}");
    parts.push(&until);
    Ok(parts.join(";"))
}

/// End the series before the occurrence at `at`; later overrides go with it.
pub(super) fn end_series_before(
    raw: &str,
    uid: &str,
    at: DateTime<Utc>,
) -> Result<String, SaveError> {
    let mut resource = Resource::parse(raw, uid)?;
    let spelling = resource.spelling()?;
    let rule = resource.rrule().ok_or_else(unsupported)?;
    let ended = ended_rule(&rule, &spelling, at)?;
    resource.set("RRULE", Some(format!("RRULE:{ended}")))?;
    let wanted = key(at);
    resource.remove_overrides(|replaces| replaces >= wanted.as_str())?;
    resource.touch()?;
    Ok(resource.text())
}

/// The RRULE a series continuing from `at` takes: its own, with a COUNT
/// reduced by what ran before.
pub(super) fn continued_rule(raw: &str, uid: &str, at: DateTime<Utc>) -> Result<String, SaveError> {
    let resource = Resource::parse(raw, uid)?;
    let rule = resource.rrule().ok_or_else(unsupported)?;
    let count = rule.split(';').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        name.eq_ignore_ascii_case("COUNT")
            .then(|| value.trim().parse::<usize>().ok())?
    });
    let Some(count) = count else {
        return Ok(rule);
    };
    let spelling = resource.spelling()?;
    let start = resource.first_start().ok_or_else(unsupported)?;
    // The occurrences before `at`, counted on the bare rule: a left-out date
    // still counts towards COUNT.
    let mut mini = vec![
        "BEGIN:VCALENDAR".to_string(),
        "BEGIN:VEVENT".to_string(),
        "UID:count".to_string(),
    ];
    for name in ["DTSTART", "DTEND", "DURATION"] {
        if let Some((index, _, _)) = resource.field(name) {
            mini.push(resource.lines[index].clone());
        }
    }
    mini.push(format!("RRULE:{}", ended_rule(&rule, &spelling, at)?));
    mini.push("END:VEVENT".into());
    mini.push("END:VCALENDAR".into());
    let before = recurrence_occurrences_within(
        &mini.join("\r\n"),
        start - Duration::days(1),
        10_000,
        36_500,
    )
    .ok_or_else(unsupported)?
    .len();
    let remaining = count.checked_sub(before).filter(|left| *left > 0);
    let remaining = remaining.ok_or_else(unsupported)?;
    Ok(rule
        .split(';')
        .map(|part| {
            if part
                .split_once('=')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("COUNT"))
            {
                format!("COUNT={remaining}")
            } else {
                part.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(";"))
}

/// How the series' times are written, for a new series that follows it.
pub(super) fn spelling_of(raw: &str, uid: &str) -> Result<Spelling, SaveError> {
    Resource::parse(raw, uid)?.spelling()
}

/// Whether the resource holds a series (an RRULE on its master).
pub(super) fn is_series(raw: &str, uid: &str) -> Result<bool, SaveError> {
    Ok(Resource::parse(raw, uid)?.rrule().is_some())
}

/// The resource with its master repeating by `rrule` (a value, without `RRULE:`).
pub(super) fn with_rrule(raw: &str, uid: &str, rrule: &str) -> Result<String, SaveError> {
    let mut resource = Resource::parse(raw, uid)?;
    resource.set("RRULE", Some(format!("RRULE:{rrule}")))?;
    Ok(resource.text())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::calendar::recurrence_occurrences;

    const SERIES: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:series\r\nDTSTAMP:20260101T000000Z\r\nDTSTART;TZID=Europe/Berlin:20260330T090000\r\nDTEND;TZID=Europe/Berlin:20260330T100000\r\nRRULE:FREQ=DAILY;COUNT=10\r\nSUMMARY:Standup\r\nSEQUENCE:2\r\nORGANIZER;CN=Me:mailto:me@example.com\r\nATTENDEE;CN=Guest:mailto:guest@example.com\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn starts(raw: &str) -> Vec<String> {
        recurrence_occurrences(raw, at("2026-03-01T00:00:00Z"), 50)
            .unwrap()
            .into_iter()
            .map(|occurrence| occurrence.starts_at)
            .collect()
    }

    #[test]
    fn an_excluded_occurrence_disappears_and_the_rest_stays() {
        // 09:00 Berlin on March 31st (CEST, from the 29th) is 07:00 UTC.
        let raw = exclude_occurrence(SERIES, "series", at("2026-03-31T07:00:00Z")).unwrap();
        assert!(raw.contains("EXDATE;TZID=Europe/Berlin:20260331T090000"));
        assert!(raw.contains("SEQUENCE:3"));
        assert!(raw.contains("RRULE:FREQ=DAILY;COUNT=10"));
        assert!(raw.contains("TRIGGER:-PT15M"));
        let all = starts(&raw);
        assert_eq!(all.len(), 9);
        assert!(!all.contains(&"2026-03-31T07:00:00Z".to_string()));
    }

    #[test]
    fn an_override_replaces_its_occurrence_and_a_second_edit_replaces_the_override() {
        let first = override_occurrence(
            SERIES,
            "series",
            at("2026-04-01T07:00:00Z"),
            &OccurrenceFields {
                title: "Moved standup",
                description: None,
                location: Some("Room 2"),
                starts_at: at("2026-04-01T12:00:00Z"),
                ends_at: at("2026-04-01T12:30:00Z"),
                all_day: false,
                reminders: None,
            },
        )
        .unwrap();
        assert!(first.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260401T090000"));
        assert!(first.contains("DTSTART;TZID=Europe/Berlin:20260401T140000"));
        assert!(first.contains("SUMMARY:Moved standup"));
        assert!(first.contains("ATTENDEE;CN=Guest:mailto:guest@example.com"));
        // The override keeps the series' reminder.
        assert_eq!(first.matches("TRIGGER:-PT15M").count(), 2);
        let occurrences = recurrence_occurrences(&first, at("2026-03-01T00:00:00Z"), 50).unwrap();
        assert_eq!(occurrences.len(), 10);
        assert!(occurrences
            .iter()
            .any(|o| o.starts_at == "2026-04-01T12:00:00Z" && o.override_event.is_some()));
        assert!(!occurrences
            .iter()
            .any(|o| o.starts_at == "2026-04-01T07:00:00Z"));

        let second = override_occurrence(
            &first,
            "series",
            at("2026-04-01T07:00:00Z"),
            &OccurrenceFields {
                title: "Moved again",
                description: None,
                location: None,
                starts_at: at("2026-04-01T13:00:00Z"),
                ends_at: at("2026-04-01T14:00:00Z"),
                all_day: false,
                reminders: Some(&[5]),
            },
        )
        .unwrap();
        assert_eq!(second.matches("RECURRENCE-ID").count(), 1);
        assert!(second.contains("SUMMARY:Moved again") && !second.contains("Moved standup"));
        assert!(second.contains("SEQUENCE:1"));
        assert_eq!(second.matches("TRIGGER:-PT5M").count(), 1);
    }

    #[test]
    fn ending_a_series_before_an_occurrence_keeps_the_earlier_ones() {
        let raw = end_series_before(SERIES, "series", at("2026-04-02T07:00:00Z")).unwrap();
        assert!(raw.contains("RRULE:FREQ=DAILY;UNTIL=20260402T065959Z"));
        assert!(!raw.contains("COUNT"));
        let all = starts(&raw);
        assert_eq!(
            all.first().map(String::as_str),
            Some("2026-03-30T07:00:00Z")
        );
        assert_eq!(all.last().map(String::as_str), Some("2026-04-01T07:00:00Z"));
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn a_continuing_series_has_the_count_that_is_left() {
        // Three occurrences ran before April 2nd (30th, 31st, 1st): seven are left.
        assert_eq!(
            continued_rule(SERIES, "series", at("2026-04-02T07:00:00Z")).unwrap(),
            "FREQ=DAILY;COUNT=7"
        );
        let unbounded = SERIES.replace(";COUNT=10", "");
        assert_eq!(
            continued_rule(&unbounded, "series", at("2026-04-02T07:00:00Z")).unwrap(),
            "FREQ=DAILY"
        );
        // Nothing is left to continue when the split is past the last one.
        assert!(continued_rule(SERIES, "series", at("2026-04-20T07:00:00Z")).is_err());
    }

    #[test]
    fn all_day_series_use_dates_throughout() {
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:day\r\nDTSTART;VALUE=DATE:20260330\r\nDTEND;VALUE=DATE:20260331\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Holiday\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let excluded = exclude_occurrence(raw, "day", at("2026-04-01T00:00:00Z")).unwrap();
        assert!(excluded.contains("EXDATE;VALUE=DATE:20260401"));
        let ended = end_series_before(raw, "day", at("2026-04-01T00:00:00Z")).unwrap();
        assert!(ended.contains("RRULE:FREQ=DAILY;UNTIL=20260331"));
        let moved = override_occurrence(
            raw,
            "day",
            at("2026-04-01T00:00:00Z"),
            &OccurrenceFields {
                title: "Holiday",
                description: None,
                location: None,
                starts_at: at("2026-04-02T00:00:00Z"),
                ends_at: at("2026-04-03T00:00:00Z"),
                all_day: true,
                reminders: None,
            },
        )
        .unwrap();
        assert!(moved.contains("RECURRENCE-ID;VALUE=DATE:20260401"));
        assert!(moved.contains("DTSTART;VALUE=DATE:20260402"));
    }

    #[test]
    fn an_occurrence_is_found_by_its_original_start() {
        let found = find_occurrence(SERIES, at("2026-04-03T07:00:00Z")).unwrap();
        assert_eq!(found.starts_at, "2026-04-03T07:00:00Z");
        assert_eq!(found.ends_at, "2026-04-03T08:00:00Z");
        assert!(find_occurrence(SERIES, at("2026-04-03T08:00:00Z")).is_none());
        let moved = override_occurrence(
            SERIES,
            "series",
            at("2026-04-03T07:00:00Z"),
            &OccurrenceFields {
                title: "x",
                description: None,
                location: None,
                starts_at: at("2026-04-03T15:00:00Z"),
                ends_at: at("2026-04-03T16:00:00Z"),
                all_day: false,
                reminders: None,
            },
        )
        .unwrap();
        // An override is still addressed by the start it replaced.
        let found = find_occurrence(&moved, at("2026-04-03T07:00:00Z")).unwrap();
        assert_eq!(found.starts_at, "2026-04-03T15:00:00Z");
    }

    #[test]
    fn a_series_that_cannot_be_followed_is_refused() {
        let embedded = SERIES.replace(
            "BEGIN:VEVENT",
            "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT",
        );
        assert!(exclude_occurrence(&embedded, "series", at("2026-04-01T07:00:00Z")).is_err());
        assert!(exclude_occurrence(SERIES, "other", at("2026-04-01T07:00:00Z")).is_err());
        let no_rule = SERIES.replace("RRULE:FREQ=DAILY;COUNT=10\r\n", "");
        assert!(end_series_before(&no_rule, "series", at("2026-04-01T07:00:00Z")).is_err());
        assert!(is_series(SERIES, "series").unwrap());
        assert!(!is_series(&no_rule, "series").unwrap());
        let repeated = with_rrule(&no_rule, "series", "FREQ=WEEKLY").unwrap();
        assert!(repeated.contains("RRULE:FREQ=WEEKLY"));
    }
}
