//! Edits of one resource holding a recurring series: one occurrence changed
//! (a RECURRENCE-ID override) or left out (EXDATE), a series ended before an
//! occurrence (RRULE UNTIL), and the occurrences a series still has.
//!
//! Untouched lines come back byte for byte, like in `ics::patch_event`.
use super::ics::{logical_lines, property, unfolded};
use super::split::{moved_rule, Shift};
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
            // The TZID names a zone of the tz database; a VTIMEZONE that
            // redefines it travels with the resource untouched.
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

/// The occurrence of the series that starts, or started, at `at`. An override
/// is found by its RECURRENCE-ID, wherever it was moved to.
pub(super) fn find_occurrence(raw: &str, at: DateTime<Utc>) -> Option<RecurrenceOccurrence> {
    let wanted = key(at);
    if let Some(moved) = crate::email::calendar::override_by_recurrence_id(raw, &wanted) {
        return Some(moved);
    }
    let after = at.checked_sub_signed(Duration::days(2))?;
    recurrence_occurrences_within(raw, after, 200, 730)?
        .into_iter()
        .find(|occurrence| occurrence.override_event.is_none() && occurrence.starts_at == wanted)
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

/// `(index, NAME)` of the properties a VEVENT block has itself, not of its children.
fn top_level(block: &[String]) -> Vec<(usize, String)> {
    let mut depth = 0usize;
    let mut found = Vec::new();
    for (index, line) in block.iter().enumerate() {
        let (name, _) = property(line);
        match name.as_str() {
            "BEGIN" => depth += 1,
            "END" => depth = depth.saturating_sub(1),
            _ if depth == 1 => found.push((index, name)),
            _ => {}
        }
    }
    found
}

/// Replace, remove or add one property of a VEVENT block, leaving the rest as it is.
fn set_prop(block: &mut Vec<String>, name: &str, line: Option<String>) {
    let found = top_level(block).into_iter().find(|(_, own)| own == name);
    match (found, line) {
        (Some((index, _)), Some(line)) => block[index] = line,
        (Some((index, _)), None) => {
            block.remove(index);
        }
        (None, Some(line)) => {
            // Before the first child component, or the closing END.
            let mut depth = 0usize;
            let mut at = block.len() - 1;
            for (index, own) in block.iter().enumerate() {
                let (kind, _) = property(own);
                if kind == "BEGIN" {
                    if depth == 1 {
                        at = index;
                        break;
                    }
                    depth += 1;
                } else if kind == "END" {
                    depth = depth.saturating_sub(1);
                }
            }
            block.insert(at, line);
        }
        (None, None) => {}
    }
}

/// Make a VEVENT block's reminders `wanted`: removed alarms go, new ones are
/// added, everything else (custom alarms, AUDIO, extra ones) stays verbatim.
fn set_alarms(block: &mut Vec<String>, wanted: &[i64], title: &str) {
    let unfolded_lines: Vec<String> = block.iter().map(|line| unfolded(line)).collect();
    let date = reminders::all_day_date(&unfolded_lines, false);
    let mut ranges = Vec::new();
    let mut leads = Vec::new();
    let mut depth = 0usize;
    let mut start = None;
    for (index, line) in unfolded_lines.iter().enumerate() {
        let (name, value) = property(line);
        match name.as_str() {
            "BEGIN" => {
                if depth == 1 && value == "VALARM" {
                    start = Some(index);
                }
                depth += 1;
            }
            "END" => {
                depth = depth.saturating_sub(1);
                if depth == 1 && value == "VALARM" {
                    if let Some(from) = start.take() {
                        leads.push(reminders::alarm_minutes(
                            &unfolded_lines[from..=index],
                            date,
                        ));
                        ranges.push((from, index));
                    }
                }
            }
            _ => {}
        }
    }
    let (drop, add) = reminders::alarm_changes(&leads, wanted);
    for ((from, to), drop) in ranges.into_iter().zip(drop).rev() {
        if drop {
            block.drain(from..=to);
        }
    }
    let end = block.len() - 1;
    block.splice(end..end, reminders::valarm_lines(&add, title, date));
}

impl Resource {
    /// The master VEVENT as a template for an override: everything it says
    /// (attachments, categories, participants, alarms) except what makes it
    /// the series.
    fn override_template(&self, at: DateTime<Utc>, spelling: &Spelling) -> Vec<String> {
        const SERIES_ONLY: [&str; 9] = [
            "RRULE", "RDATE", "EXRULE", "EXDATE", "SEQUENCE", "DTSTAMP", "DTSTART", "DTEND",
            "DURATION",
        ];
        let span = self.master();
        let mut depth = 0usize;
        let mut block = Vec::new();
        for line in &self.lines[span.begin..=span.end] {
            let (name, _) = property(line);
            match name.as_str() {
                "BEGIN" => {
                    depth += 1;
                    block.push(line.clone());
                }
                "END" => {
                    depth = depth.saturating_sub(1);
                    block.push(line.clone());
                }
                _ if depth == 1 && SERIES_ONLY.contains(&name.as_str()) => {}
                _ => block.push(line.clone()),
            }
        }
        set_prop(
            &mut block,
            "RECURRENCE-ID",
            Some(spelling.line("RECURRENCE-ID", at)),
        );
        block
    }
}

/// Replace one occurrence with an override VEVENT of its own. An existing
/// override is patched in place, so what the form does not edit (attachments,
/// the attendees' answers, custom alarms) stays.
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
    let existing = resource
        .events
        .iter()
        .find(|span| span.replaces.as_deref() == Some(wanted.as_str()))
        .cloned();
    // A date can only be spelled as a date; a time keeps the series' zone.
    let own = match (&spelling, fields.all_day) {
        (_, true) => Spelling::Date,
        (Spelling::Date, false) => Spelling::Utc,
        (other, false) => other.clone(),
    };
    let mut block = match &existing {
        Some(span) => resource.lines[span.begin..=span.end].to_vec(),
        None => resource.override_template(at, &spelling),
    };
    set_prop(&mut block, "UID", Some(format!("UID:{uid}")));
    set_prop(
        &mut block,
        "DTSTAMP",
        Some(format!("DTSTAMP:{}", Utc::now().format("%Y%m%dT%H%M%SZ"))),
    );
    set_prop(
        &mut block,
        "DTSTART",
        Some(own.line("DTSTART", fields.starts_at)),
    );
    set_prop(&mut block, "DTEND", Some(own.line("DTEND", fields.ends_at)));
    set_prop(&mut block, "DURATION", None);
    set_prop(
        &mut block,
        "SUMMARY",
        Some(format!("SUMMARY:{}", super::escape_ics(fields.title))),
    );
    for (name, value) in [
        ("DESCRIPTION", fields.description),
        ("LOCATION", fields.location),
    ] {
        set_prop(
            &mut block,
            name,
            value
                .filter(|text| !text.trim().is_empty())
                .map(|text| format!("{name}:{}", super::escape_ics(text))),
        );
    }
    set_prop(&mut block, "SEQUENCE", Some(format!("SEQUENCE:{sequence}")));
    if let Some(minutes) = fields.reminders {
        set_alarms(&mut block, minutes, fields.title);
    }
    match existing {
        Some(span) => {
            resource.lines.splice(span.begin..=span.end, block);
        }
        None => {
            let closing = resource
                .lines
                .iter()
                .rposition(|line| property(line) == ("END".to_string(), "VCALENDAR".to_string()))
                .ok_or_else(unsupported)?;
            resource.lines.splice(closing..closing, block);
        }
    }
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
        spelling => {
            let last = at
                .checked_sub_signed(Duration::seconds(1))
                .ok_or_else(unsupported)?;
            // UNTIL is written the way DTSTART is: floating stays floating.
            if matches!(spelling, Spelling::Floating) {
                last.with_timezone(&chrono::Local)
                    .format("%Y%m%dT%H%M%S")
                    .to_string()
            } else {
                last.format("%Y%m%dT%H%M%SZ").to_string()
            }
        }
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
    // A count cut short by a scan limit would repeat dates in the new series.
    const HORIZON_DAYS: i64 = 200_000;
    if (at - start).num_days() >= HORIZON_DAYS - 1 {
        return Err(unsupported());
    }
    let before = recurrence_occurrences_within(
        &mini.join("\r\n"),
        start - Duration::days(1),
        count.min(HORIZON_DAYS as usize),
        HORIZON_DAYS,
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

impl Resource {
    /// The instant of a master date property (`DTEND`, ...), when it has one.
    fn instant_of(&self, name: &str) -> Option<DateTime<Utc>> {
        let (_, header, value) = self.field(name)?;
        let tzid = split_header_parts(&header)
            .into_iter()
            .skip(1)
            .find_map(|part| {
                let (key, value) = part.split_once('=')?;
                key.eq_ignore_ascii_case("TZID")
                    .then(|| value.trim_matches('"').to_string())
            });
        let text = crate::email::calendar::normalize_ics_dt(
            value.trim(),
            tzid.as_deref(),
            value.trim().len() == 8,
        )?;
        DateTime::parse_from_rfc3339(&text)
            .ok()
            .map(|at| at.with_timezone(&Utc))
    }

    /// The master's left-out dates.
    fn exdates(&self) -> Result<Vec<DateTime<Utc>>, SaveError> {
        let mut dates = Vec::new();
        for &index in &self.master().fields {
            if property(&self.lines[index]).0 != "EXDATE" {
                continue;
            }
            let line = unfolded(&self.lines[index]);
            let (header, value) = split_header_value(&line).ok_or_else(unsupported)?;
            let tzid = split_header_parts(header)
                .into_iter()
                .skip(1)
                .find_map(|part| {
                    let (key, value) = part.split_once('=')?;
                    key.eq_ignore_ascii_case("TZID")
                        .then(|| value.trim_matches('"').to_string())
                });
            for date in value.split(',').map(str::trim) {
                let text = crate::email::calendar::normalize_ics_dt(
                    date,
                    tzid.as_deref(),
                    date.len() == 8,
                )
                .ok_or_else(unsupported)?;
                let at = DateTime::parse_from_rfc3339(&text).map_err(|_| unsupported())?;
                dates.push(at.with_timezone(&Utc));
            }
        }
        Ok(dates)
    }

    /// Keep, of every master EXDATE, the dates `keep` accepts (by key).
    fn retain_exdates(&mut self, keep: impl Fn(&str) -> bool) -> Result<(), SaveError> {
        let indices: Vec<usize> = self
            .master()
            .fields
            .iter()
            .copied()
            .filter(|&index| property(&self.lines[index]).0 == "EXDATE")
            .collect();
        for index in indices.into_iter().rev() {
            let line = unfolded(&self.lines[index]);
            let (header, value) = split_header_value(&line).ok_or_else(unsupported)?;
            let tzid = split_header_parts(header)
                .into_iter()
                .skip(1)
                .find_map(|part| {
                    let (key, value) = part.split_once('=')?;
                    key.eq_ignore_ascii_case("TZID")
                        .then(|| value.trim_matches('"').to_string())
                });
            let kept: Vec<&str> = value
                .split(',')
                .map(str::trim)
                .filter(|date| {
                    crate::email::calendar::normalize_ics_dt(date, tzid.as_deref(), date.len() == 8)
                        .is_none_or(|text| {
                            DateTime::parse_from_rfc3339(&text)
                                .map(|at| keep(&key(at.with_timezone(&Utc))))
                                .unwrap_or(true)
                        })
                })
                .collect();
            if kept.is_empty() {
                self.lines.remove(index);
            } else {
                self.lines[index] = format!("{header}:{}", kept.join(","));
            }
        }
        self.reindex()
    }
}

/// Refuse a series the account does not organize: an attendee's copy is not
/// theirs to reschedule, and a server would not schedule the change.
pub(super) fn require_organizer(raw: &str, uid: &str, email: &str) -> Result<(), SaveError> {
    let resource = Resource::parse(raw, uid)?;
    for &index in &resource.master().fields {
        let line = unfolded(&resource.lines[index]);
        let (name, value) = property(&line);
        if name == "ORGANIZER"
            && !value
                .to_ascii_lowercase()
                .strip_prefix("mailto:")
                .is_some_and(|address| address.eq_ignore_ascii_case(email))
        {
            return Err(unsupported());
        }
    }
    Ok(())
}

/// A series cut in two at an occurrence.
pub(super) struct Split {
    /// The original, ended before the occurrence.
    pub ended: String,
    /// The rest under `new_uid`: dates, exceptions, guests and alarms carried over.
    pub continuation: String,
}

/// Cut the series before `at`. Exceptions and left-out dates go to the half
/// they belong to; everything else the resource says is carried over as it is.
pub(super) fn split_at(
    raw: &str,
    uid: &str,
    new_uid: &str,
    at: DateTime<Utc>,
) -> Result<Split, SaveError> {
    let wanted = key(at);
    let check = Resource::parse(raw, uid)?;
    if check
        .master()
        .fields
        .iter()
        .any(|&index| matches!(property(&check.lines[index]).0.as_str(), "RDATE" | "EXRULE"))
    {
        return Err(unsupported());
    }
    if let Spelling::Zone(zone, tzid) = check.spelling()? {
        let lines: Vec<String> = check.lines.iter().map(|line| unfolded(line)).collect();
        let first = check.first_start().ok_or_else(unsupported)?;
        // The wall times of the series and of every exception; the window runs
        // to five years past the split, which is as far as a rule is followed.
        let mut times: Vec<chrono::NaiveTime> = vec![first.with_timezone(&zone).time()];
        for span in &check.events {
            let replaced = span
                .replaces
                .as_deref()
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok());
            if let Some(replaced) = replaced {
                times.push(replaced.with_timezone(&zone).time());
            }
        }
        times.sort_unstable();
        times.dedup();
        let end = at + Duration::days(365 * 5);
        if !super::vtimezone::agrees(&lines, &tzid, zone, (first.min(at), end), &times) {
            return Err(unsupported());
        }
    }
    let rule = continued_rule(raw, uid, at)?;
    let ended_text = end_series_before(raw, uid, at)?;
    let mut ended = Resource::parse(&ended_text, uid)?;
    ended.retain_exdates(|date| date < wanted.as_str())?;

    let mut next = Resource::parse(raw, uid)?;
    let spelling = next.spelling()?;
    let first = next.first_start().ok_or_else(unsupported)?;
    let last = next.instant_of("DTEND");
    next.remove_overrides(|replaces| replaces < wanted.as_str())?;
    next.retain_exdates(|date| date >= wanted.as_str())?;
    // The new master starts at the occurrence and keeps the length.
    if at != first {
        next.set("DTSTART", Some(spelling.line("DTSTART", at)))?;
        if let Some(last) = last {
            next.set("DTEND", Some(spelling.line("DTEND", at + (last - first))))?;
        }
    }
    next.set("RRULE", Some(format!("RRULE:{rule}")))?;
    let spans: Vec<Vec<usize>> = next.events.iter().map(|span| span.fields.clone()).collect();
    for fields in spans {
        if let Some(&index) = fields
            .iter()
            .find(|&&index| property(&next.lines[index]).0 == "UID")
        {
            next.lines[index] = format!("UID:{new_uid}");
        }
    }
    next.uid = new_uid.to_string();
    next.reindex()?;
    next.set(SPLIT_MARK, None)?;
    next.set("SEQUENCE", Some("SEQUENCE:0".to_string()))?;
    next.set(
        "DTSTAMP",
        Some(format!("DTSTAMP:{}", Utc::now().format("%Y%m%dT%H%M%SZ"))),
    )?;
    Ok(Split {
        ended: ended.text(),
        continuation: next.text(),
    })
}

/// Move a continuation to the dates `shift` gives it: rule, left-out dates and
/// exceptions follow; an exception moved on its own keeps its time.
pub(super) fn reschedule(raw: &str, uid: &str, shift: &Shift) -> Result<String, SaveError> {
    let mut resource = Resource::parse(raw, uid)?;
    let spelling = resource.spelling()?;
    let named = |name: &str| resource.lines.iter().any(|line| property(line).0 == name);
    let foreign_zone = matches!(spelling, Spelling::Zone(..))
        && resource
            .lines
            .iter()
            .any(|line| property(line) == ("BEGIN".to_string(), "VTIMEZONE".to_string()))
        && !named(super::vtimezone::GENERATED_MARK);
    if foreign_zone || matches!(spelling, Spelling::Floating) {
        return Err(unsupported());
    }
    let own = match (spelling, shift.all_day) {
        (_, true) => Spelling::Date,
        (Spelling::Date, false) => Spelling::Utc,
        (other, false) => other,
    };
    let first = resource.first_start().ok_or_else(unsupported)?;
    let old_length = resource.instant_of("DTEND").map(|end| end - first);
    let length = shift.end - shift.start;
    let rule = resource.rrule().ok_or_else(unsupported)?;
    let rule = moved_rule(&rule, shift).ok_or_else(unsupported)?;
    let excluded = resource.exdates()?;
    resource.retain_exdates(|_| false)?;
    resource.set("DTSTART", Some(own.line("DTSTART", shift.start)))?;
    resource.set("DTEND", Some(own.line("DTEND", shift.end)))?;
    resource.set("DURATION", None)?;
    resource.set("RRULE", Some(format!("RRULE:{rule}")))?;
    for at in excluded {
        let at_index = resource
            .master()
            .fields
            .last()
            .map_or(resource.master().end, |index| index + 1);
        resource
            .lines
            .insert(at_index, own.line("EXDATE", shift.apply(at)));
        resource.reindex()?;
    }
    // Back to front, so the earlier spans stay where they are.
    let overrides: Vec<Span> = resource
        .events
        .iter()
        .filter(|span| span.replaces.is_some())
        .cloned()
        .collect();
    for span in overrides.into_iter().rev() {
        let replaced = span
            .replaces
            .as_deref()
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|at| at.with_timezone(&Utc))
            .ok_or_else(unsupported)?;
        let mut block = resource.lines[span.begin..=span.end].to_vec();
        let instant = |name: &str| {
            top_level(&block)
                .into_iter()
                .find(|(_, own)| own == name)
                .and_then(|(index, _)| recurrence_key(&block[index]))
                .and_then(|text| DateTime::parse_from_rfc3339(&text).ok())
                .map(|at| at.with_timezone(&Utc))
        };
        let unmoved = instant("DTSTART") == Some(replaced)
            && instant("DTEND").map(|end| end - replaced) == old_length;
        let target = shift.apply(replaced);
        set_prop(
            &mut block,
            "RECURRENCE-ID",
            Some(own.line("RECURRENCE-ID", target)),
        );
        if unmoved {
            set_prop(&mut block, "DTSTART", Some(own.line("DTSTART", target)));
            set_prop(
                &mut block,
                "DTEND",
                Some(own.line("DTEND", target + length)),
            );
        }
        resource.lines.splice(span.begin..=span.end, block);
        resource.reindex()?;
    }
    Ok(resource.text())
}

/// The first instant a series ended with UNTIL no longer reaches.
pub(super) fn until_of(raw: &str, uid: &str) -> Result<DateTime<Utc>, SaveError> {
    let rule = Resource::parse(raw, uid)?.rrule().ok_or_else(unsupported)?;
    let until = rule
        .split(';')
        .find_map(|part| part.strip_prefix("UNTIL="))
        .ok_or_else(unsupported)?;
    let at = if until.len() == 8 {
        chrono::NaiveDate::parse_from_str(until, "%Y%m%d")
            .ok()
            .and_then(|date| date.succ_opt())
            .and_then(|date| date.and_hms_opt(0, 0, 0))
    } else {
        chrono::NaiveDateTime::parse_from_str(until.trim_end_matches('Z'), "%Y%m%dT%H%M%S")
            .ok()
            .and_then(|at| at.checked_add_signed(Duration::seconds(1)))
    };
    at.map(|at| at.and_utc()).ok_or_else(unsupported)
}

/// Master property naming the operation that cut a series.
pub(super) const SPLIT_MARK: &str = "X-SATCHEL-SPLIT";

/// The resource with the cut of operation `op` marked on its master.
pub(super) fn marked(raw: &str, uid: &str, op: &str) -> Result<String, SaveError> {
    let mut resource = Resource::parse(raw, uid)?;
    resource.set(SPLIT_MARK, Some(format!("{SPLIT_MARK}:{op}")))?;
    Ok(resource.text())
}

/// The operation that last cut the series, if one is named.
pub(super) fn split_mark(raw: &str, uid: &str) -> Option<String> {
    let resource = Resource::parse(raw, uid).ok()?;
    resource
        .field(SPLIT_MARK)
        .map(|(_, _, value)| value.trim().to_string())
}

/// What makes the series reach the dates it reaches: start and rule.
pub(super) fn shape(raw: &str, uid: &str) -> Option<String> {
    let resource = Resource::parse(raw, uid).ok()?;
    let line = |name: &str| {
        resource
            .field(name)
            .map(|(_, header, value)| format!("{header}:{value}"))
    };
    Some(format!("{:?} {:?}", line("DTSTART"), line("RRULE")))
}

/// The dates and texts of every VEVENT, for telling whether a resource still
/// says what was written; servers reorder and add properties.
pub(super) fn content(raw: &str, uid: &str) -> Option<Vec<String>> {
    const SAYS: [&str; 18] = [
        "DTSTART",
        "DTEND",
        "DURATION",
        "RRULE",
        "EXDATE",
        "RECURRENCE-ID",
        "SUMMARY",
        "LOCATION",
        "DESCRIPTION",
        "STATUS",
        "ATTENDEE",
        "ORGANIZER",
        "TRANSP",
        "CLASS",
        "CATEGORIES",
        "URL",
        "PRIORITY",
        "GEO",
    ];
    /// What an alarm says; the rest of it is the server's to write.
    const ALARM_SAYS: [&str; 4] = ["TRIGGER", "ACTION", "REPEAT", "DURATION"];
    let resource = Resource::parse(raw, uid).ok()?;
    let mut lines: Vec<String> = Vec::new();
    for span in &resource.events {
        let of = span.replaces.clone().unwrap_or_default();
        for &index in &span.fields {
            let line = unfolded(&resource.lines[index]);
            if SAYS.contains(&property(&line).0.as_str()) {
                lines.push(format!("{of} {line}"));
            }
        }
        let mut in_alarm = false;
        for line in &resource.lines[span.begin..=span.end] {
            let line = unfolded(line);
            match property(&line) {
                (name, value) if name == "BEGIN" && value == "VALARM" => in_alarm = true,
                (name, value) if name == "END" && value == "VALARM" => in_alarm = false,
                (name, _) if in_alarm && ALARM_SAYS.contains(&name.as_str()) => {
                    lines.push(format!("{of} ALARM {line}"));
                }
                _ => {}
            }
        }
    }
    lines.sort();
    Some(lines)
}

/// How the series' times are written, for a new series that follows it.
pub(super) fn spelling_of(raw: &str, uid: &str) -> Result<Spelling, SaveError> {
    Resource::parse(raw, uid)?.spelling()
}

/// Whether the resource holds a recurrence set (RRULE or RDATE on its master).
pub(super) fn is_series(raw: &str, uid: &str) -> Result<bool, SaveError> {
    let resource = Resource::parse(raw, uid)?;
    Ok(resource.rrule().is_some() || resource.field("RDATE").is_some())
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
    fn an_override_with_new_reminders_keeps_the_audio_alarm_it_did_not_touch() {
        let series = SERIES.replace(
            "END:VEVENT",
            "BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\nEND:VEVENT",
        );
        let raw = override_occurrence(
            &series,
            "series",
            at("2026-04-01T07:00:00Z"),
            &OccurrenceFields {
                title: "Standup",
                description: None,
                location: None,
                starts_at: at("2026-04-01T07:00:00Z"),
                ends_at: at("2026-04-01T08:00:00Z"),
                all_day: false,
                // 15 minutes becomes 30; the hour stays.
                reminders: Some(&[30, 60]),
            },
        )
        .unwrap();
        let exception = &raw[raw.rfind("BEGIN:VEVENT").unwrap()..];
        assert!(exception.contains("ACTION:AUDIO\r\nTRIGGER:-PT1H"));
        assert!(exception.contains("TRIGGER:-PT30M"));
        assert!(!exception.contains("TRIGGER:-PT15M"));
        assert_eq!(exception.matches("BEGIN:VALARM").count(), 2);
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
    fn a_series_with_an_embedded_zone_is_editable_and_others_are_refused() {
        let embedded = SERIES.replace(
            "BEGIN:VEVENT",
            "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nX-SATCHEL-GENERATED:1\r\nEND:VTIMEZONE\r\nBEGIN:VEVENT",
        );
        assert!(exclude_occurrence(&embedded, "series", at("2026-04-01T07:00:00Z")).is_ok());
        let unknown = SERIES.replace("TZID=Europe/Berlin", "TZID=Nowhere/Land");
        if unknown != SERIES {
            assert!(exclude_occurrence(&unknown, "series", at("2026-04-01T07:00:00Z")).is_err());
        }
        assert!(exclude_occurrence(SERIES, "other", at("2026-04-01T07:00:00Z")).is_err());
        let no_rule = SERIES.replace("RRULE:FREQ=DAILY;COUNT=10\r\n", "");
        assert!(end_series_before(&no_rule, "series", at("2026-04-01T07:00:00Z")).is_err());
        assert!(is_series(SERIES, "series").unwrap());
        assert!(!is_series(&no_rule, "series").unwrap());
        let repeated = with_rrule(&no_rule, "series", "FREQ=WEEKLY").unwrap();
        assert!(repeated.contains("RRULE:FREQ=WEEKLY"));
    }

    #[test]
    fn a_floating_series_ends_with_a_floating_until() {
        let floating = SERIES.replace(";TZID=Europe/Berlin", "");
        let split = split_at(&floating, "series", "next", at("2026-04-02T09:00:00Z")).unwrap();
        let rule = split
            .ended
            .lines()
            .find(|line| line.starts_with("RRULE:"))
            .unwrap();
        assert!(rule.contains("UNTIL=2026040"), "{rule}");
        assert!(!rule.ends_with('Z'), "{rule}");
    }

    #[test]
    fn a_long_count_is_counted_up_to_the_split() {
        let long = SERIES
            .replace(";TZID=Europe/Berlin:20260330T090000", ":20260330T090000Z")
            .replace(";TZID=Europe/Berlin:20260330T100000", ":20260330T100000Z")
            .replace("COUNT=10", "COUNT=12000");
        let boundary = at("2026-03-30T09:00:00Z") + Duration::days(11_000);
        assert_eq!(
            continued_rule(&long, "series", boundary).unwrap(),
            "FREQ=DAILY;COUNT=1000"
        );
    }
}
