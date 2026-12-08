//! Detection + persistence of calendar invitations (RFC 5545 / iCalendar) carried as
//! email body parts or `text/calendar` attachments. Used by the sync ingest pipeline
//! to surface invites as native RSVP cards instead of raw text.

use super::text::strip_html_tags;
use crate::calendar::content_lines::{
    parse_ready, split_header_parts, split_header_value, unfold_lines,
};
use icalendar::{Calendar, CalendarComponent, Component, EventLike};

const ICS_BEGIN: &str = "BEGIN:VCALENDAR";
const ICS_END: &str = "END:VCALENDAR";

/// Try to extract an iCalendar block from the message bodies. Returns the raw
/// VCALENDAR text on success.
pub fn extract_ics_block(body_text: Option<&str>, body_html: Option<&str>) -> Option<String> {
    if let Some(text) = body_text {
        if let Some(block) = extract_block(text) {
            return Some(block);
        }
    }
    if let Some(html) = body_html {
        // Strip rough HTML tags so that text/calendar embedded in HTML wrappers is found.
        let stripped = strip_html_tags(html);
        if let Some(block) = extract_block(&stripped) {
            return Some(block);
        }
    }
    None
}

fn extract_block(haystack: &str) -> Option<String> {
    let start = haystack.find(ICS_BEGIN)?;
    let end_rel = haystack[start..].find(ICS_END)?;
    let end = start + end_rel + ICS_END.len();
    Some(haystack[start..end].to_string())
}

#[derive(Debug, Clone)]
pub struct ParsedInvite {
    pub uid: String,
    pub organizer_email: Option<String>,
    pub organizer_name: Option<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub all_day: bool,
    pub sequence: Option<i64>,
    pub method: Option<String>,
    /// Value of RECURRENCE-ID for an overridden occurrence. Absence identifies
    /// the recurring master and therefore means an RSVP applies to the series.
    pub recurrence_id: Option<String>,
    pub recurring: bool,
    /// A master RRULE without COUNT or UNTIL is intentionally unbounded. The UI
    /// must make that scope explicit before sending a series-wide response.
    pub recurrence_unbounded: bool,
    /// True for METHOD:CANCEL or STATUS:CANCELLED — the organizer called the
    /// meeting off. Previously indistinguishable from a fresh invitation.
    pub cancelled: bool,
    pub raw_ics: String,
}

/// iTIP methods that answer an invitation instead of extending one (RFC 5546
/// §3.2): an attendee's REPLY, COUNTER or REFRESH to the organizer, and the
/// organizer's DECLINECOUNTER. Such a message reports somebody's answer, so
/// it is nothing to accept or decline, and it usually carries no title and
/// no time. Satchel sends REPLYs itself; one of them reached the organizer's
/// other account and stood in the calendar as an untitled invitation.
pub const NON_INVITATION_METHODS: [&str; 4] = ["REPLY", "COUNTER", "REFRESH", "DECLINECOUNTER"];

/// Whether a calendar message with this `METHOD` is an invitation. A missing
/// method (a plain `.ics` file) counts as one.
pub fn is_invitation_method(method: Option<&str>) -> bool {
    method.is_none_or(|method| {
        !NON_INVITATION_METHODS
            .iter()
            .any(|other| method.trim().eq_ignore_ascii_case(other))
    })
}

/// The same rule as [`is_invitation_method`] as an SQL predicate over
/// `column`, for rows stored before ingest learned to skip them.
pub fn invitation_method_sql(column: &str) -> String {
    let methods = NON_INVITATION_METHODS
        .iter()
        .map(|method| format!("'{method}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("UPPER(TRIM(COALESCE({column}, ''))) NOT IN ({methods})")
}

impl ParsedInvite {
    /// See [`is_invitation_method`].
    pub fn is_invitation(&self) -> bool {
        is_invitation_method(self.method.as_deref())
    }
}

pub fn parse_invite(raw_ics: &str) -> Option<ParsedInvite> {
    let text = parse_ready(raw_ics)?;
    let calendar = text.parse::<Calendar>().ok()?;

    let method = extract_method_from_raw(raw_ics);

    for component in calendar.components.iter() {
        if let CalendarComponent::Event(event) = component {
            let uid = event.get_uid().unwrap_or("").to_string();
            if uid.trim().is_empty() {
                continue;
            }

            // icalendar exposes property_value() but strips parameters like CN=,
            // so we re-parse the raw ORGANIZER line to recover the display name.
            let (organizer_email, organizer_name) = parse_organizer_from_raw(raw_ics);
            let summary = event.get_summary().map(str::to_string);
            let description = event.get_description().map(str::to_string);
            let location = event.get_location().map(str::to_string);
            let (starts_at, ends_at, all_day) = parse_event_times(raw_ics);
            let sequence = event
                .property_value("SEQUENCE")
                .and_then(|s| s.parse::<i64>().ok());
            let recurrence_id = event
                .property_value("RECURRENCE-ID")
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let rrule = event.property_value("RRULE");
            let recurring = rrule.is_some()
                || event.property_value("RDATE").is_some()
                || recurrence_id.is_some();
            let recurrence_unbounded = recurrence_id.is_none()
                && rrule.is_some_and(|rule| {
                    !rule.split(';').any(|part| {
                        part.split_once('=').is_some_and(|(key, _)| {
                            key.eq_ignore_ascii_case("COUNT") || key.eq_ignore_ascii_case("UNTIL")
                        })
                    })
                });

            let cancelled = method
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("CANCEL"))
                || event
                    .property_value("STATUS")
                    .is_some_and(|s| s.eq_ignore_ascii_case("CANCELLED"));

            return Some(ParsedInvite {
                uid,
                organizer_email,
                organizer_name,
                summary,
                description,
                location,
                starts_at,
                ends_at,
                all_day,
                sequence,
                method: method.clone(),
                recurrence_id,
                recurring,
                recurrence_unbounded,
                cancelled,
                raw_ics: raw_ics.to_string(),
            });
        }
    }
    None
}

/// Build the minimal RFC 5546 METHOD:REPLY for exactly the invitation parsed
/// above. A recurring master intentionally has no RECURRENCE-ID (series-wide
/// reply); an overridden occurrence preserves the original property including
/// its TZID parameters. RRULE is optional in a REPLY and omitting it prevents a
/// receiver from expanding the response into one component per occurrence.
pub fn build_invite_reply_ics(
    invite: &ParsedInvite,
    account_email: &str,
    account_name: Option<&str>,
    partstat: &str,
) -> Result<String, String> {
    let text = parse_ready(&invite.raw_ics)
        .ok_or_else(|| "stored ICS is too deeply nested or too long".to_string())?;
    let calendar = text
        .parse::<Calendar>()
        .map_err(|err| format!("failed to parse stored ICS: {err}"))?;
    let unfolded = unfold_ics(&invite.raw_ics);
    let raw_event = first_event_block(&unfolded);

    let has_source_event = calendar.components.iter().any(|component| {
        let CalendarComponent::Event(event) = component else {
            return false;
        };
        if event.get_uid().unwrap_or("") != invite.uid {
            return false;
        }
        let recurrence_id = event
            .property_value("RECURRENCE-ID")
            .map(str::trim)
            .filter(|value| !value.is_empty());
        recurrence_id == invite.recurrence_id.as_deref()
    });
    if !has_source_event {
        return Err(
            "stored invitation no longer contains the selected recurrence component".to_string(),
        );
    }

    // `Calendar::new()` injects its own VERSION/PRODID/CALSCALE values. Build
    // the envelope explicitly so each required property occurs exactly once.
    let mut reply = Calendar::empty();
    reply.append_property(("VERSION", "2.0"));
    reply.append_property(("PRODID", "-//Satchel//EN"));
    reply.append_property(("CALSCALE", "GREGORIAN"));
    reply.append_property(("METHOD", "REPLY"));

    let mut event = icalendar::Event::new();
    event.uid(&invite.uid);
    if let Some(sequence) = invite.sequence {
        event.append_property(("SEQUENCE", sequence.to_string().as_str()));
    }
    if let Some(organizer) = invite.organizer_email.as_deref() {
        event.append_property(("ORGANIZER", format!("mailto:{organizer}").as_str()));
    }

    if invite.recurrence_id.is_some() {
        let recurrence_line = find_property_line(raw_event, "RECURRENCE-ID")
            .ok_or_else(|| "recurring instance has no RECURRENCE-ID property".to_string())?;
        let (header, value) = split_header_value(recurrence_line)
            .ok_or_else(|| "invalid RECURRENCE-ID property".to_string())?;
        let mut property = icalendar::Property::new("RECURRENCE-ID", value.trim());
        for parameter in split_header_parts(header).into_iter().skip(1) {
            if let Some((key, value)) = parameter.split_once('=') {
                property.append_parameter((key.trim(), value.trim()));
            }
        }
        event.append_property(property);
    }

    let mut attendee =
        icalendar::Property::new("ATTENDEE", format!("mailto:{account_email}").as_str());
    attendee.append_parameter(("PARTSTAT", partstat));
    attendee.append_parameter(("CUTYPE", "INDIVIDUAL"));
    attendee.append_parameter(("ROLE", "REQ-PARTICIPANT"));
    if let Some(name) = account_name.filter(|name| !name.is_empty()) {
        attendee.append_parameter(("CN", name));
    }
    event.append_property(attendee);
    event.append_property((
        "DTSTAMP",
        chrono::Utc::now()
            .format("%Y%m%dT%H%M%SZ")
            .to_string()
            .as_str(),
    ));

    reply.push(event);
    Ok(reply.to_string())
}

fn find_property_line<'a>(event: &'a str, name: &str) -> Option<&'a str> {
    event.lines().find(|line| {
        let line = line.trim();
        line.get(..name.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
            && matches!(line[name.len()..].chars().next(), Some(';') | Some(':'))
    })
}

fn extract_method_from_raw(raw: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim_start_matches('\u{feff}').trim();
        if let Some(rest) = trimmed.strip_prefix("METHOD:") {
            let value = rest.trim().to_string();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn parse_organizer_from_raw(raw_ics: &str) -> (Option<String>, Option<String>) {
    let unfolded = unfold_ics(raw_ics);
    for line in first_event_block(&unfolded).lines() {
        let trimmed = line.trim();
        if !trimmed.to_ascii_uppercase().starts_with("ORGANIZER") {
            continue;
        }
        // Split into "ORGANIZER[;params]" and "value"
        let Some((header, value)) = split_header_value(trimmed) else {
            continue;
        };
        let mut name: Option<String> = None;
        for param in split_header_parts(header).into_iter().skip(1) {
            if let Some(rest) = param.trim().strip_prefix("CN=") {
                let cleaned = rest.trim_matches('"').to_string();
                if !cleaned.is_empty() {
                    name = Some(cleaned);
                }
            } else if let Some(rest) = param.trim().strip_prefix("cn=") {
                let cleaned = rest.trim_matches('"').to_string();
                if !cleaned.is_empty() {
                    name = Some(cleaned);
                }
            }
        }
        let email = value
            .trim()
            .trim_start_matches("mailto:")
            .trim_start_matches("MAILTO:")
            .trim_start_matches("Mailto:")
            .to_string();
        let email = if email.is_empty() { None } else { Some(email) };
        return (email, name);
    }
    (None, None)
}

/// A DTSTART/DTEND line split into its TZID parameter and raw value.
struct IcsDateTime<'a> {
    tzid: Option<&'a str>,
    value: &'a str,
}

/// Find a date-time property in the raw ICS, preserving its parameters.
///
/// `icalendar`'s `property_value()` strips parameters, which silently discards
/// TZID — the difference between "14:30 Berlin" and "14:30 UTC".
fn find_dt_property<'a>(unfolded: &'a str, name: &str) -> Option<IcsDateTime<'a>> {
    for line in unfolded.lines() {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if !upper.starts_with(name) {
            continue;
        }
        // Must be followed by a parameter or the value separator, so DTSTAMP
        // does not match a search for DTSTART.
        let after = trimmed[name.len()..].chars().next();
        if !matches!(after, Some(';') | Some(':')) {
            continue;
        }
        let (header, value) = split_header_value(trimmed)?;
        let tzid = split_header_parts(header)
            .into_iter()
            .skip(1)
            .find_map(|param| {
                let param = param.trim();
                let (key, val) = param.split_once('=')?;
                key.eq_ignore_ascii_case("TZID")
                    .then(|| val.trim_matches('"'))
            });
        return Some(IcsDateTime {
            tzid,
            value: value.trim(),
        });
    }
    None
}

/// The first VEVENT block of the unfolded ICS.
///
/// DTSTART also appears inside VTIMEZONE transition rules, where it carries
/// the historical epoch of the DST rule (usually 1970). Scanning the whole
/// file made such invites start in 1970 while the end date stayed correct.
fn first_event_block(unfolded: &str) -> &str {
    let Some(begin) = unfolded.find("BEGIN:VEVENT") else {
        return unfolded;
    };
    let rest = &unfolded[begin..];
    match rest.find("END:VEVENT") {
        Some(end) => &rest[..end],
        None => rest,
    }
}

fn unfold_ics(raw: &str) -> String {
    unfold_lines(raw).join("\n")
}

fn parse_event_times(raw_ics: &str) -> (Option<String>, Option<String>, bool) {
    let unfolded = unfold_ics(raw_ics);
    let event = first_event_block(&unfolded);
    let start = find_dt_property(event, "DTSTART");
    let end = find_dt_property(event, "DTEND");

    let all_day = start
        .as_ref()
        .map(|dt| dt.value.len() == 8 && dt.value.chars().all(|c| c.is_ascii_digit()))
        .unwrap_or(false);

    (
        start.and_then(|dt| normalize_ics_dt(dt.value, dt.tzid, all_day)),
        end.and_then(|dt| normalize_ics_dt(dt.value, dt.tzid, all_day)),
        all_day,
    )
}

/// Convert an iCalendar date-time to RFC3339 UTC.
///
/// Three forms per RFC 5545 §3.3.5, all of which used to be treated as UTC:
///   - `20260315T143000Z`             — already UTC
///   - `TZID=Europe/Berlin:20260315T143000` — local to that zone
///   - `20260315T143000`              — floating; local to the viewer
///
/// Ignoring TZID shifted appointments by the zone's offset (one or two hours
/// for most European senders), which is worse than showing nothing.
pub(crate) fn normalize_ics_dt(value: &str, tzid: Option<&str>, all_day: bool) -> Option<String> {
    use chrono::{NaiveDate, TimeZone};

    // Untrusted text: the slices below are only on char boundaries for ASCII.
    if !value.is_ascii() {
        return None;
    }
    if all_day && value.len() == 8 {
        return Some(format!(
            "{}-{}-{}T00:00:00Z",
            &value[0..4],
            &value[4..6],
            &value[6..8],
        ));
    }

    if value.len() < 15 {
        return None;
    }
    let date_part = &value[0..8];
    let time_part = &value[9..15];
    if !date_part.chars().all(|c| c.is_ascii_digit())
        || !time_part.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }

    let naive = NaiveDate::from_ymd_opt(
        date_part[0..4].parse().ok()?,
        date_part[4..6].parse().ok()?,
        date_part[6..8].parse().ok()?,
    )?
    .and_hms_opt(
        time_part[0..2].parse().ok()?,
        time_part[2..4].parse().ok()?,
        time_part[4..6].parse().ok()?,
    )?;

    // Trailing Z wins over any TZID: an explicit UTC stamp is unambiguous.
    if value.ends_with('Z') {
        return Some(format_utc(chrono::Utc.from_utc_datetime(&naive)));
    }

    if let Some(tzid) = tzid {
        if let Some(utc) = resolve_in_zone(tzid, naive) {
            return Some(format_utc(utc));
        }
        // Unknown zone: fall through to floating rather than silently
        // pretending the wall-clock time is UTC.
    }

    // Floating time is defined as local to whoever is looking at it.
    local_to_utc(naive).map(format_utc)
}

fn format_utc(dt: chrono::DateTime<chrono::Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn resolve_in_zone(
    tzid: &str,
    naive: chrono::NaiveDateTime,
) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;

    let zone: chrono_tz::Tz = normalize_tzid(tzid).parse().ok()?;
    // A wall-clock time can be ambiguous (DST fall-back) or nonexistent
    // (spring-forward). Prefer the earlier instant; never drop the event.
    match zone.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) => Some(dt.with_timezone(&chrono::Utc)),
        chrono::LocalResult::Ambiguous(earlier, _) => Some(earlier.with_timezone(&chrono::Utc)),
        chrono::LocalResult::None => {
            // Skipped hour: shift forward until the clock exists again.
            let shifted = naive.checked_add_signed(chrono::Duration::hours(1))?;
            zone.from_local_datetime(&shifted)
                .earliest()
                .map(|dt| dt.with_timezone(&chrono::Utc))
        }
    }
}

/// Map common non-IANA zone names onto IANA identifiers.
///
/// Exchange and Outlook still emit Windows zone names, and some servers prefix
/// the identifier with a solidus per RFC 5545's "globally unique" form.
pub(crate) fn normalize_tzid(tzid: &str) -> String {
    crate::calendar::zones::iana_name(tzid)
}

pub(crate) fn local_to_utc(naive: chrono::NaiveDateTime) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;
    chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|dt| dt.with_timezone(&chrono::Utc))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecurrenceOccurrence {
    pub starts_at: String,
    pub ends_at: String,
    /// The VEVENT of a RECURRENCE-ID override that replaced this occurrence,
    /// from `BEGIN:VEVENT` on, for callers that read its TRANSP or PARTSTAT.
    pub override_event: Option<String>,
    /// Whether the occurrence is a date. An override may differ from its series.
    pub all_day: bool,
}

/// What an overriding VEVENT of a series says about itself, from its block as
/// [`RecurrenceOccurrence::override_event`] hands it out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct OverrideFields {
    /// The replaced occurrence's start, as RFC3339 UTC.
    pub recurrence_id: Option<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
}

pub(crate) fn override_fields(block: &str) -> OverrideFields {
    let text = |name: &str| {
        block
            .lines()
            // Child components (VALARM) have a DESCRIPTION of their own.
            .take_while(|line| !line.trim().eq_ignore_ascii_case("BEGIN:VALARM"))
            .find_map(|line| {
                let line = line.trim();
                let prefix = line.get(..name.len())?;
                if !prefix.eq_ignore_ascii_case(name)
                    || !matches!(line[name.len()..].chars().next(), Some(';' | ':'))
                {
                    return None;
                }
                let (_, value) = split_header_value(line)?;
                Some(unescape_ics_text(value))
            })
            .filter(|value| !value.trim().is_empty())
    };
    OverrideFields {
        recurrence_id: find_dt_property(block, "RECURRENCE-ID")
            .and_then(|id| normalize_ics_dt(id.value, id.tzid, id.value.len() == 8)),
        summary: text("SUMMARY"),
        description: text("DESCRIPTION"),
        location: text("LOCATION"),
    }
}

fn unescape_ics_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n' | 'N') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Every VEVENT block of the unfolded ICS, each from `BEGIN:VEVENT` up to
/// (not including) its `END:VEVENT`.
fn event_blocks(unfolded: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut rest = unfolded;
    while let Some(begin) = rest.find("BEGIN:VEVENT") {
        let from = &rest[begin..];
        match from.find("END:VEVENT") {
            Some(end) => {
                blocks.push(&from[..end]);
                rest = &from[end + "END:VEVENT".len()..];
            }
            None => {
                blocks.push(from);
                break;
            }
        }
    }
    blocks
}

/// The span of a VEVENT without DTEND: its DURATION, else RFC 5545's default
/// (one day for a date, nothing for a date-time — shown as one hour, as before).
fn event_span(event: &str, start: chrono::NaiveDateTime, all_day: bool) -> chrono::Duration {
    if let Some(end) =
        find_dt_property(event, "DTEND").and_then(|value| parse_ics_naive(value.value, all_day))
    {
        return end - start;
    }
    if let Some(span) =
        find_dt_property(event, "DURATION").and_then(|value| parse_ics_duration(value.value))
    {
        return span;
    }
    if all_day {
        chrono::Duration::days(1)
    } else {
        chrono::Duration::hours(1)
    }
}

/// Dates and instants a series leaves out (EXDATE) or replaces (RECURRENCE-ID).
#[derive(Default)]
struct Excluded {
    dates: std::collections::HashSet<chrono::NaiveDate>,
    instants: std::collections::HashSet<String>,
}

impl Excluded {
    fn add(&mut self, value: &str, tzid: Option<&str>) {
        let value = value.trim();
        if value.len() == 8 {
            if let Ok(date) = chrono::NaiveDate::parse_from_str(value, "%Y%m%d") {
                self.dates.insert(date);
            }
        } else if let Some(instant) = normalize_ics_dt(value, tzid, false) {
            self.instants.insert(instant);
        }
    }

    fn contains(&self, date: chrono::NaiveDate, start: &str) -> bool {
        self.dates.contains(&date) || self.instants.contains(start)
    }
}

/// All EXDATE values of a VEVENT, whatever the line count or list length.
fn exdates(event: &str) -> Excluded {
    let mut excluded = Excluded::default();
    for line in event.lines() {
        let trimmed = line.trim();
        let upper = trimmed.to_ascii_uppercase();
        if !upper.starts_with("EXDATE") || !matches!(upper.as_bytes().get(6), Some(b';' | b':')) {
            continue;
        }
        let Some((header, values)) = split_header_value(trimmed) else {
            continue;
        };
        let tzid = split_header_parts(header)
            .into_iter()
            .skip(1)
            .find_map(|param| {
                let (key, value) = param.trim().split_once('=')?;
                key.eq_ignore_ascii_case("TZID")
                    .then(|| value.trim_matches('"'))
            });
        for value in values.split(',') {
            excluded.add(value, tzid);
        }
    }
    excluded
}

/// An RFC 5545 DURATION (`PT1H30M`, `P1D`, `P1W`, `-PT15M`). A value that does
/// not fit chrono's range is rejected, not wrapped or panicked on.
pub(crate) fn parse_ics_duration(value: &str) -> Option<chrono::Duration> {
    let value = value.trim();
    let (negative, value) = match value.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, value.strip_prefix('+').unwrap_or(value)),
    };
    let rest = value.strip_prefix(['P', 'p'])?;
    let mut total = chrono::Duration::zero();
    let mut number = String::new();
    let mut in_time = false;
    for ch in rest.chars() {
        match ch.to_ascii_uppercase() {
            'T' => in_time = true,
            digit if digit.is_ascii_digit() => number.push(digit),
            unit => {
                let amount: i64 = number.parse().ok()?;
                number.clear();
                let part = match (unit, in_time) {
                    ('W', false) => chrono::Duration::try_weeks(amount),
                    ('D', false) => chrono::Duration::try_days(amount),
                    ('H', true) => chrono::Duration::try_hours(amount),
                    ('M', true) => chrono::Duration::try_minutes(amount),
                    ('S', true) => chrono::Duration::try_seconds(amount),
                    _ => return None,
                }?;
                total = total.checked_add(&part)?;
            }
        }
    }
    if !number.is_empty() {
        return None;
    }
    if negative {
        chrono::Duration::zero().checked_sub(&total)
    } else {
        Some(total)
    }
}

/// Expand the common RFC 5545 recurrence forms used by CalDAV into upcoming
/// concrete instances. CalDAV returns a recurring resource once, with the
/// original DTSTART in the past; without this step a current series silently
/// disappears from compact views that only query future timestamps.
///
/// DAILY, WEEKLY and MONTHLY with INTERVAL, COUNT, UNTIL, BYDAY and
/// BYMONTHDAY are expanded, YEARLY on the date of DTSTART; anything else
/// (BYSETPOS, BYMONTH, …)
/// yields nothing, and callers fall back to the first occurrence. EXDATE
/// removes occurrences (still counted towards COUNT, as RFC 5545 has it). A
/// RECURRENCE-ID override in the same resource replaces its occurrence: it
/// comes back at the override's own time with the override's VEVENT
/// attached, or not at all when the override is cancelled.
pub fn upcoming_recurrence_occurrences(
    raw_ics: &str,
    after: chrono::DateTime<chrono::Utc>,
    limit: usize,
) -> Vec<RecurrenceOccurrence> {
    recurrence_occurrences(raw_ics, after, limit).unwrap_or_default()
}

/// [`upcoming_recurrence_occurrences`], telling apart a series that has no
/// occurrence left (`Some` of an empty list: every one is past, excluded or
/// cancelled) from one this expander cannot follow (`None`: no RRULE, or a
/// rule part or RDATE it does not support). Only for `None` should a caller
/// fall back to the event's own DTSTART.
pub fn recurrence_occurrences(
    raw_ics: &str,
    after: chrono::DateTime<chrono::Utc>,
    limit: usize,
) -> Option<Vec<RecurrenceOccurrence>> {
    recurrence_occurrences_within(raw_ics, after, limit, 730)
}

/// [`recurrence_occurrences`] looking `horizon_days` past `after` instead of
/// two years: counting what a series had before a split reaches back to its
/// first occurrence.
pub(crate) fn recurrence_occurrences_within(
    raw_ics: &str,
    after: chrono::DateTime<chrono::Utc>,
    limit: usize,
    horizon_days: i64,
) -> Option<Vec<RecurrenceOccurrence>> {
    use chrono::{Datelike, Duration};

    if limit == 0 {
        return Some(Vec::new());
    }
    let unfolded = unfold_ics(raw_ics);
    let blocks = event_blocks(&unfolded);
    // The master is the VEVENT without a RECURRENCE-ID; overrides may come first.
    let event = blocks
        .iter()
        .copied()
        .find(|block| find_dt_property(block, "RECURRENCE-ID").is_none())
        .unwrap_or_else(|| first_event_block(&unfolded));
    let rrule = event.lines().find_map(|line| {
        line.trim()
            .strip_prefix("RRULE:")
            .or_else(|| line.trim().strip_prefix("rrule:"))
    })?;
    let start_prop = find_dt_property(event, "DTSTART")?;
    let all_day = start_prop.value.len() == 8;
    let anchor = parse_ics_naive(start_prop.value, all_day)?;
    let duration = event_span(event, anchor, all_day);
    let excluded = exdates(event);
    let mut replaced = Excluded::default();
    let mut overrides = Vec::new();
    for block in blocks.iter().filter(|block| !std::ptr::eq(**block, event)) {
        let Some(recurrence_id) = find_dt_property(block, "RECURRENCE-ID") else {
            continue;
        };
        replaced.add(recurrence_id.value, recurrence_id.tzid);
        let cancelled = block
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case("STATUS:CANCELLED"));
        if cancelled {
            continue;
        }
        if let Some(found) = override_occurrence(block, duration) {
            if found_ends_after(&found, after) {
                overrides.push(found);
            }
        }
    }

    let mut freq = "";
    let mut interval = 1_i64;
    let mut count = None;
    let mut until = None;
    let mut by_days = Vec::new();
    let mut by_month_days = Vec::new();
    let mut week_start = chrono::Weekday::Mon;
    for part in rrule.split(';') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        match key.to_ascii_uppercase().as_str() {
            "FREQ" => freq = value,
            "INTERVAL" => interval = value.parse::<i64>().unwrap_or(1).max(1),
            "COUNT" => count = value.parse::<usize>().ok(),
            "UNTIL" => {
                // A date UNTIL includes that whole day, whatever the series'
                // time of day; an UNTIL that cannot be read is not guessed at.
                until = Some(if value.trim().len() == 8 {
                    Until::Date(chrono::NaiveDate::parse_from_str(value.trim(), "%Y%m%d").ok()?)
                } else {
                    Until::Instant(
                        normalize_ics_dt(value, start_prop.tzid, false)
                            .and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
                            .map(|value| value.with_timezone(&chrono::Utc))?,
                    )
                });
            }
            "BYDAY" => {
                by_days.extend(value.split(',').filter_map(parse_by_day));
            }
            "BYMONTHDAY" => {
                for day in value.split(',') {
                    let day = day
                        .trim()
                        .parse::<i32>()
                        .ok()
                        .filter(|day| *day != 0 && (-31..=31).contains(day))?;
                    by_month_days.push(day);
                }
            }
            // Where a week begins, for WEEKLY with INTERVAL > 1.
            "WKST" => week_start = parse_by_day(value).map(|(_, weekday)| weekday)?,
            // Vendor extensions say nothing about which dates match.
            other if other.starts_with("X-") => {}
            // BYSETPOS, BYMONTH, BYWEEKNO, BYYEARDAY, BYHOUR, BYMINUTE,
            // BYSECOND and anything newer change which dates match. Ignoring
            // them would invent occurrences ("last weekday of the month"
            // would become every weekday), so the series is not expanded.
            _ => return None,
        }
    }
    // Extra dates of a series are not followed either.
    if event.lines().any(|line| {
        let upper = line.trim().to_ascii_uppercase();
        upper.starts_with("RDATE") && matches!(upper.as_bytes().get(5), Some(b';' | b':'))
    }) {
        return None;
    }
    let freq_upper = freq.to_ascii_uppercase();
    // BYMONTHDAY narrows a monthly rule only; elsewhere it is not followed.
    if !by_month_days.is_empty() && freq_upper != "MONTHLY" {
        return None;
    }
    if !matches!(
        freq_upper.as_str(),
        "DAILY" | "WEEKLY" | "MONTHLY" | "YEARLY"
    ) {
        return None;
    }
    // A yearly rule on the date of DTSTART only; day-of-week rules are not followed.
    if freq_upper == "YEARLY" && !by_days.is_empty() {
        return None;
    }

    let anchor_date = anchor.date();
    let scan_end = after
        .date_naive()
        .checked_add_signed(Duration::days(horizon_days))
        .unwrap_or(chrono::NaiveDate::MAX);
    let mut date = anchor_date;
    let mut matched = 0_usize;
    let mut occurrences = Vec::new();
    let mut scanned = 0_u32;
    while date <= scan_end {
        // A DTSTART centuries back would otherwise cost a time-zone lookup per day.
        scanned += 1;
        if scanned > MAX_SCANNED_DAYS {
            return None;
        }
        let days = (date - anchor_date).num_days();
        let months = (date.year() - anchor_date.year()) as i64 * 12 + date.month() as i64
            - anchor_date.month() as i64;
        let matches = match freq.to_ascii_uppercase().as_str() {
            // "Every weekday" is DAILY narrowed by BYDAY.
            "DAILY" => {
                days >= 0
                    && days % interval == 0
                    && (by_days.is_empty()
                        || by_days
                            .iter()
                            .any(|(_, weekday)| *weekday == date.weekday()))
            }
            "WEEKLY" => {
                // Weeks are counted from the WKST-aligned week of DTSTART:
                // "every other week on Mon, Wed, Fri" from a Wednesday keeps
                // that week's Friday and skips the whole next week.
                let (Some(this_week), Some(first_week)) = (
                    week_begin(date, week_start),
                    week_begin(anchor_date, week_start),
                ) else {
                    return None;
                };
                let weeks = this_week.signed_duration_since(first_week).num_days() / 7;
                days >= 0
                    && weeks % interval == 0
                    && if by_days.is_empty() {
                        date.weekday() == anchor_date.weekday()
                    } else {
                        by_days
                            .iter()
                            .any(|(_, weekday)| *weekday == date.weekday())
                    }
            }
            "MONTHLY" => {
                months >= 0 && months % interval == 0 && {
                    // Both given: a day must satisfy both (Friday the 13th).
                    let month_day = by_month_days.is_empty()
                        || by_month_days
                            .iter()
                            .any(|day| matches_month_day(date, *day));
                    let week_day = by_days.is_empty()
                        || by_days.iter().any(|(ordinal, weekday)| {
                            *weekday == date.weekday()
                                && ordinal
                                    .is_none_or(|ordinal| matches_month_ordinal(date, ordinal))
                        });
                    if by_month_days.is_empty() && by_days.is_empty() {
                        date.day() == anchor_date.day()
                    } else {
                        month_day && week_day
                    }
                }
            }
            "YEARLY" => {
                let years = (date.year() - anchor_date.year()) as i64;
                years >= 0
                    && years % interval == 0
                    && date.month() == anchor_date.month()
                    && date.day() == anchor_date.day()
            }
            _ => false,
        };

        if matches {
            matched += 1;
            if count.is_some_and(|count| matched > count) {
                break;
            }
            let candidate = date.and_time(anchor.time());
            if let Some(start) = recurrence_to_utc(candidate, &start_prop, all_day) {
                let past_until = match until {
                    Some(Until::Instant(until)) => start > until,
                    Some(Until::Date(until)) => date > until,
                    None => false,
                };
                if past_until {
                    break;
                }
                let start_text = format_utc(start);
                if excluded.contains(date, &start_text) || replaced.contains(date, &start_text) {
                    let Some(next) = date.succ_opt() else {
                        break;
                    };
                    date = next;
                    continue;
                }
                let Some(end) = candidate
                    .checked_add_signed(duration)
                    .and_then(|end| recurrence_to_utc(end, &start_prop, all_day))
                    .or_else(|| start.checked_add_signed(duration))
                else {
                    break;
                };
                if end >= after {
                    occurrences.push(RecurrenceOccurrence {
                        starts_at: start_text,
                        ends_at: format_utc(end),
                        override_event: None,
                        all_day,
                    });
                    if occurrences.len() == limit {
                        break;
                    }
                }
            }
        }
        let Some(next) = date.succ_opt() else {
            break;
        };
        date = next;
    }
    occurrences.extend(overrides);
    occurrences.sort_by(|a, b| a.starts_at.cmp(&b.starts_at));
    occurrences.truncate(limit);
    Some(occurrences)
}

/// The occurrence an override VEVENT shows, at its own time and date type.
fn override_occurrence(block: &str, series_span: chrono::Duration) -> Option<RecurrenceOccurrence> {
    let start = find_dt_property(block, "DTSTART")?;
    let all_day = start.value.len() == 8;
    let naive = parse_ics_naive(start.value, all_day)?;
    let span = if find_dt_property(block, "DTEND").is_some()
        || find_dt_property(block, "DURATION").is_some()
    {
        event_span(block, naive, all_day)
    } else {
        series_span
    };
    let start_utc = recurrence_to_utc(naive, &start, all_day)?;
    let end_utc = naive
        .checked_add_signed(span)
        .and_then(|end| recurrence_to_utc(end, &start, all_day))
        .or_else(|| start_utc.checked_add_signed(span))?;
    Some(RecurrenceOccurrence {
        starts_at: format_utc(start_utc),
        ends_at: format_utc(end_utc),
        override_event: Some(block.to_string()),
        all_day,
    })
}

fn found_ends_after(found: &RecurrenceOccurrence, after: chrono::DateTime<chrono::Utc>) -> bool {
    chrono::DateTime::parse_from_rfc3339(&found.ends_at)
        .is_ok_and(|end| end.with_timezone(&chrono::Utc) >= after)
}

/// The live override of a resource that replaces the occurrence `recurrence_id`
/// (RFC 3339 UTC), wherever it was moved to; `None` when it is cancelled or absent.
pub(crate) fn override_by_recurrence_id(
    raw_ics: &str,
    recurrence_id: &str,
) -> Option<RecurrenceOccurrence> {
    let unfolded = unfold_ics(raw_ics);
    let blocks = event_blocks(&unfolded);
    let master = blocks
        .iter()
        .copied()
        .find(|block| find_dt_property(block, "RECURRENCE-ID").is_none())?;
    let start = find_dt_property(master, "DTSTART")?;
    let master_span = event_span(
        master,
        parse_ics_naive(start.value, start.value.len() == 8)?,
        start.value.len() == 8,
    );
    blocks.iter().copied().find_map(|block| {
        let id = find_dt_property(block, "RECURRENCE-ID")?;
        if normalize_ics_dt(id.value, id.tzid, id.value.len() == 8).as_deref()
            != Some(recurrence_id)
            || block
                .lines()
                .any(|line| line.trim().eq_ignore_ascii_case("STATUS:CANCELLED"))
        {
            return None;
        }
        override_occurrence(block, master_span)
    })
}

/// Days a recurrence expansion may walk from DTSTART (about 550 years).
const MAX_SCANNED_DAYS: u32 = 200_000;

/// The last day a series may run, from its UNTIL.
#[derive(Clone, Copy)]
enum Until {
    Instant(chrono::DateTime<chrono::Utc>),
    Date(chrono::NaiveDate),
}

/// The first day of the week holding `date`, weeks beginning on `week_start`.
fn week_begin(date: chrono::NaiveDate, week_start: chrono::Weekday) -> Option<chrono::NaiveDate> {
    use chrono::Datelike;
    let back = (7 + date.weekday().num_days_from_monday() - week_start.num_days_from_monday()) % 7;
    date.checked_sub_signed(chrono::Duration::days(i64::from(back)))
}

/// BYMONTHDAY: `n` counts from the start of the month, `-n` from its end.
fn matches_month_day(date: chrono::NaiveDate, day: i32) -> bool {
    use chrono::Datelike;
    if day > 0 {
        return date.day() as i32 == day;
    }
    let next_month = if date.month() == 12 {
        chrono::NaiveDate::from_ymd_opt(date.year() + 1, 1, 1)
    } else {
        chrono::NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1)
    };
    let Some(days_in_month) = next_month
        .and_then(|first| first.pred_opt())
        .map(|last| last.day() as i32)
    else {
        return false;
    };
    date.day() as i32 == days_in_month + 1 + day
}

fn parse_ics_naive(value: &str, all_day: bool) -> Option<chrono::NaiveDateTime> {
    use chrono::NaiveDate;
    if all_day && value.len() == 8 {
        return NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()?
            .and_hms_opt(0, 0, 0);
    }
    chrono::NaiveDateTime::parse_from_str(value.trim_end_matches('Z'), "%Y%m%dT%H%M%S").ok()
}

fn parse_by_day(value: &str) -> Option<(Option<i32>, chrono::Weekday)> {
    let value = value.trim().to_ascii_uppercase();
    if value.len() < 2 || !value.is_ascii() {
        return None;
    }
    let (ordinal, day) = value.split_at(value.len() - 2);
    let weekday = match day {
        "MO" => chrono::Weekday::Mon,
        "TU" => chrono::Weekday::Tue,
        "WE" => chrono::Weekday::Wed,
        "TH" => chrono::Weekday::Thu,
        "FR" => chrono::Weekday::Fri,
        "SA" => chrono::Weekday::Sat,
        "SU" => chrono::Weekday::Sun,
        _ => return None,
    };
    let ordinal = if ordinal.is_empty() {
        None
    } else {
        ordinal.parse::<i32>().ok()
    };
    Some((ordinal, weekday))
}

fn matches_month_ordinal(date: chrono::NaiveDate, ordinal: i32) -> bool {
    use chrono::Datelike;
    if ordinal > 0 {
        return ((date.day() - 1) / 7 + 1) as i32 == ordinal;
    }
    let next_month = if date.month() == 12 {
        chrono::NaiveDate::from_ymd_opt(date.year() + 1, 1, 1)
    } else {
        chrono::NaiveDate::from_ymd_opt(date.year(), date.month() + 1, 1)
    };
    let Some(last_day) = next_month.and_then(|date| date.pred_opt()) else {
        return false;
    };
    -(((last_day.day() - date.day()) / 7 + 1) as i32) == ordinal
}

fn recurrence_to_utc(
    naive: chrono::NaiveDateTime,
    original: &IcsDateTime<'_>,
    all_day: bool,
) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone;
    if all_day || original.value.ends_with('Z') {
        return Some(chrono::Utc.from_utc_datetime(&naive));
    }
    original
        .tzid
        .and_then(|tzid| resolve_in_zone(tzid, naive))
        .or_else(|| local_to_utc(naive))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nPRODID:-//Test//EN\r\nBEGIN:VEVENT\r\nUID:abc-123@example.com\r\nORGANIZER;CN=Alice:mailto:alice@example.com\r\nSUMMARY:Wochenplanung\r\nLOCATION:Raum 4.2\r\nDTSTART:20260315T143000Z\r\nDTEND:20260315T153000Z\r\nSEQUENCE:0\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn multibyte_text_in_dates_and_rules_is_rejected_not_sliced() {
        // Each of these used to cut a char in half and panic.
        for value in [
            "2026\u{fffd}\u{fffd}\u{fffd}1013T100000Z",
            "2026\u{e9}\u{e9}\u{e9}",
        ] {
            assert_eq!(normalize_ics_dt(value, None, false), None);
            assert_eq!(normalize_ics_dt(value, None, true), None);
        }
        assert_eq!(normalize_ics_dt("2026\u{e9}\u{e9}", None, true), None);
        assert_eq!(parse_by_day("1\u{e9}"), None);
        assert_eq!(parse_by_day("\u{e9}MO"), None);
        assert_eq!(parse_by_day("-1fr"), Some((Some(-1), chrono::Weekday::Fri)));
    }

    #[test]
    fn week_begin_stops_at_the_lower_end_of_chrono_s_dates() {
        use chrono::Weekday::*;
        let none = [Mon, Tue, Wed, Thu, Fri, Sat, Sun]
            .into_iter()
            .filter(|day| week_begin(chrono::NaiveDate::MIN, *day).is_none())
            .count();
        assert_eq!(none, 6);
        assert!(week_begin(chrono::NaiveDate::MAX, chrono::Weekday::Mon).is_some());
    }

    #[test]
    fn mixed_line_endings_cannot_hide_nesting_from_the_guard() {
        let deep = "BEGIN:VCALENDAR\nBEGIN:X-A\rBEGIN:X-B\r\nBEGIN:X-C\nBEGIN:X-D\rBEGIN:X-E\nBEGIN:X-F\rBEGIN:X-G\nBEGIN:X-H\rEND:X-H\nEND:X-G\r\nEND:VCALENDAR\n";
        assert!(parse_invite(deep).is_none());
    }

    #[test]
    fn a_by_day_cut_inside_a_multibyte_char_is_rejected() {
        // len() - 2 lands inside the two-byte character.
        assert_eq!(parse_by_day("\u{e9}1"), None);
        assert_eq!(parse_by_day("1\u{e9}1"), None);
    }

    #[test]
    fn nesting_beyond_the_limit_is_refused_before_the_recursive_parser() {
        let wrap = |depth: usize| {
            let inner = SAMPLE_ICS
                .replace("BEGIN:VCALENDAR\r\n", "")
                .replace("END:VCALENDAR\r\n", "");
            format!(
                "BEGIN:VCALENDAR\r\n{}{inner}{}END:VCALENDAR\r\n",
                "BEGIN:X-N\r\n".repeat(depth),
                "END:X-N\r\n".repeat(depth)
            )
        };
        // The limit itself is pinned in content_lines; this checks it guards the parser.
        assert!(parse_invite(SAMPLE_ICS).is_some());
        let first_refused = crate::calendar::content_lines::MAX_COMPONENT_DEPTH - 1;
        assert!(parse_invite(&wrap(first_refused)).is_none());
        // Deep enough to overflow the stack of the parser if it were reached.
        assert!(parse_invite(&wrap(200_000)).is_none());
    }

    #[test]
    fn a_quoted_organizer_name_with_a_colon_keeps_the_address() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:q\r\nORGANIZER;CN=\"Support: Europe; EMEA\":mailto:help@example.com\r\nDTSTART:20260315T143000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let parsed = parse_invite(ics).expect("parses");
        assert_eq!(parsed.organizer_email.as_deref(), Some("help@example.com"));
        assert_eq!(
            parsed.organizer_name.as_deref(),
            Some("Support: Europe; EMEA")
        );
    }

    #[test]
    fn durations_stop_at_chrono_s_range_on_both_sides() {
        // i64::MAX milliseconds is the largest span chrono holds.
        assert!(parse_ics_duration("PT9223372036854775S").is_some());
        assert_eq!(parse_ics_duration("PT9223372036854776S"), None);
        assert_eq!(parse_ics_duration("P9223372036854775807D"), None);
        assert_eq!(parse_ics_duration("P9223372036854775807W"), None);
        // Each part fits, their sum does not.
        assert_eq!(parse_ics_duration("PT9223372036854775S1S"), None);
        assert!(parse_ics_duration("-PT9223372036854775S").is_some());
        assert_eq!(parse_ics_duration("-PT9223372036854775S1S"), None);
        assert_eq!(
            parse_ics_duration("pt15m"),
            Some(chrono::Duration::minutes(15))
        );
    }

    #[test]
    fn a_huge_duration_or_a_date_at_the_end_of_time_does_not_panic_recurrence() {
        let ics = |start: &str, extra: &str| {
            format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:r\r\nDTSTART:{start}\r\n{extra}RRULE:FREQ=DAILY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
        };
        let after = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .unwrap()
            .to_utc();
        // Overflows when added to the start: dropped, not a panic.
        let huge = ics("20261201T100000Z", "DURATION:PT9223372036854775S\r\n");
        let _ = upcoming_recurrence_occurrences(&huge, after, 5);
        let last_day = ics("99991231T230000Z", "DURATION:PT9223372036854775S\r\n");
        let late = chrono::DateTime::parse_from_rfc3339("9999-12-30T00:00:00Z")
            .unwrap()
            .to_utc();
        let _ = upcoming_recurrence_occurrences(&last_day, late, 5);
        let near_end = chrono::DateTime::<chrono::Utc>::MAX_UTC;
        let _ = upcoming_recurrence_occurrences(&last_day, near_end, 5);
    }

    #[test]
    fn a_series_anchored_centuries_back_is_not_walked_day_by_day() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:old\r\nDTSTART:14000101T100000Z\r\nRRULE:FREQ=DAILY\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let after = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
            .unwrap()
            .to_utc();
        assert!(upcoming_recurrence_occurrences(ics, after, 5).is_empty());
    }

    #[test]
    fn extracts_block() {
        let found = extract_ics_block(Some(&format!("Hi\n{SAMPLE_ICS}\nbye")), None);
        assert!(found.is_some());
        assert!(found.unwrap().starts_with("BEGIN:VCALENDAR"));
    }

    #[test]
    fn parses_invite() {
        let parsed = parse_invite(SAMPLE_ICS).expect("parses");
        assert_eq!(parsed.uid, "abc-123@example.com");
        assert_eq!(parsed.organizer_email.as_deref(), Some("alice@example.com"));
        assert_eq!(parsed.organizer_name.as_deref(), Some("Alice"));
        assert_eq!(parsed.summary.as_deref(), Some("Wochenplanung"));
        assert_eq!(parsed.starts_at.as_deref(), Some("2026-03-15T14:30:00Z"));
        assert_eq!(parsed.method.as_deref(), Some("REQUEST"));
    }

    const TZ_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:tz-1@example.com\r\nSUMMARY:Standup\r\nDTSTART;TZID=Europe/Berlin:20260315T143000\r\nDTEND;TZID=Europe/Berlin:20260315T150000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    const CANCEL_ICS: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:CANCEL\r\nBEGIN:VEVENT\r\nUID:abc-123@example.com\r\nSUMMARY:Wochenplanung\r\nDTSTART:20260315T143000Z\r\nSEQUENCE:1\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn a_reply_is_not_an_invitation() {
        // What Satchel itself sends when one account accepts: no SUMMARY, no
        // DTSTART, just the attendee's answer.
        let reply = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Satchel//Calendar//EN\r\nMETHOD:REPLY\r\nBEGIN:VEVENT\r\nUID:7c671mi9@google.com\r\nDTSTAMP:20261104T120000Z\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@uni.example\r\nORGANIZER:mailto:me@gmail.example\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let parsed = parse_invite(reply).expect("parses");
        assert!(!parsed.is_invitation());
        assert!(parse_invite(SAMPLE_ICS).expect("parses").is_invitation());
        assert!(parse_invite(CANCEL_ICS).expect("parses").is_invitation());

        assert!(is_invitation_method(None));
        assert!(is_invitation_method(Some("REQUEST")));
        assert!(is_invitation_method(Some("PUBLISH")));
        assert!(!is_invitation_method(Some("reply")));
        assert!(!is_invitation_method(Some(" COUNTER ")));
        assert!(!is_invitation_method(Some("REFRESH")));
        assert!(!is_invitation_method(Some("DECLINECOUNTER")));
        assert_eq!(
            invitation_method_sql("invites.method"),
            "UPPER(TRIM(COALESCE(invites.method, ''))) NOT IN ('REPLY', 'COUNTER', 'REFRESH', 'DECLINECOUNTER')"
        );
    }

    #[test]
    fn honours_tzid_instead_of_pretending_local_time_is_utc() {
        let parsed = parse_invite(TZ_ICS).expect("parses");
        // 15 March 2026 is still CET (+1), so 14:30 Berlin is 13:30 UTC.
        // Treating the wall-clock time as UTC put every European invitation
        // an hour or two out.
        assert_eq!(parsed.starts_at.as_deref(), Some("2026-03-15T13:30:00Z"));
        assert_eq!(parsed.ends_at.as_deref(), Some("2026-03-15T14:00:00Z"));
    }

    #[test]
    fn applies_the_offset_in_force_on_the_event_date() {
        // Same zone, same wall-clock time, different side of the DST switch
        // (EU changes on 29 March 2026): +1 in March, +2 in July.
        let summer = TZ_ICS.replace("20260315", "20260715");
        assert_eq!(
            parse_invite(&summer).expect("parses").starts_at.as_deref(),
            Some("2026-07-15T12:30:00Z"),
        );

        let winter = TZ_ICS.replace("20260315", "20260115");
        assert_eq!(
            parse_invite(&winter).expect("parses").starts_at.as_deref(),
            Some("2026-01-15T13:30:00Z"),
        );
    }

    #[test]
    fn keeps_explicit_utc_stamps_unchanged() {
        let parsed = parse_invite(SAMPLE_ICS).expect("parses");
        assert_eq!(parsed.starts_at.as_deref(), Some("2026-03-15T14:30:00Z"));
    }

    #[test]
    fn maps_windows_zone_names_from_exchange() {
        let windows = TZ_ICS.replace("Europe/Berlin", "W. Europe Standard Time");
        let parsed = parse_invite(&windows).expect("parses");
        assert_eq!(parsed.starts_at.as_deref(), Some("2026-03-15T13:30:00Z"));
    }

    #[test]
    fn does_not_confuse_dtstamp_with_dtstart() {
        let with_stamp = TZ_ICS.replace(
            "BEGIN:VEVENT\r\n",
            "BEGIN:VEVENT\r\nDTSTAMP:20260101T000000Z\r\n",
        );
        let parsed = parse_invite(&with_stamp).expect("parses");
        assert_eq!(parsed.starts_at.as_deref(), Some("2026-03-15T13:30:00Z"));
    }

    #[test]
    fn ignores_dtstart_lines_inside_vtimezone_rules() {
        // Zoom/Exchange invites ship a VTIMEZONE block before the VEVENT whose
        // DST rules carry DTSTART:1970… lines. Those must never win over the
        // event's own start.
        let ics = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n",
            "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\n",
            "BEGIN:DAYLIGHT\r\nDTSTART:19700329T020000\r\n",
            "TZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nEND:DAYLIGHT\r\n",
            "BEGIN:STANDARD\r\nDTSTART:19701025T030000\r\n",
            "TZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nEND:STANDARD\r\n",
            "END:VTIMEZONE\r\n",
            "BEGIN:VEVENT\r\nUID:tz-2@example.com\r\nSUMMARY:Roadmap\r\n",
            "DTSTART;TZID=Europe/Berlin:20260714T160000\r\n",
            "DTEND;TZID=Europe/Berlin:20260714T170000\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        let parsed = parse_invite(ics).expect("parses");
        assert_eq!(parsed.starts_at.as_deref(), Some("2026-07-14T14:00:00Z"));
        assert_eq!(parsed.ends_at.as_deref(), Some("2026-07-14T15:00:00Z"));
        assert!(!parsed.all_day);
    }

    #[test]
    fn falls_back_to_floating_time_for_an_unknown_zone() {
        let bogus = TZ_ICS.replace("Europe/Berlin", "Mars/Olympus_Mons");
        // Must still produce a time rather than dropping the event.
        assert!(parse_invite(&bogus).expect("parses").starts_at.is_some());
    }

    #[test]
    fn marks_cancellations_instead_of_showing_them_as_invitations() {
        let parsed = parse_invite(CANCEL_ICS).expect("parses");
        assert!(
            parsed.cancelled,
            "METHOD:CANCEL must mark the invite cancelled"
        );
        assert_eq!(parsed.method.as_deref(), Some("CANCEL"));
    }

    #[test]
    fn treats_status_cancelled_as_a_cancellation_too() {
        let ics = SAMPLE_ICS.replace("SEQUENCE:0", "STATUS:CANCELLED\r\nSEQUENCE:0");
        assert!(parse_invite(&ics).expect("parses").cancelled);
    }

    #[test]
    fn a_plain_request_is_not_cancelled() {
        assert!(!parse_invite(SAMPLE_ICS).expect("parses").cancelled);
    }

    #[test]
    fn handles_all_day_events() {
        let ics = SAMPLE_ICS
            .replace("DTSTART:20260315T143000Z", "DTSTART;VALUE=DATE:20260315")
            .replace("DTEND:20260315T153000Z", "DTEND;VALUE=DATE:20260316");
        let parsed = parse_invite(&ics).expect("parses");
        assert!(parsed.all_day);
        assert_eq!(parsed.starts_at.as_deref(), Some("2026-03-15T00:00:00Z"));
    }

    #[test]
    fn expands_a_biweekly_series_at_the_local_wall_clock_time() {
        let recurring = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n",
            "UID:series@example.com\r\nSUMMARY:Regeltermin\r\n",
            "DTSTART;TZID=Europe/Berlin:20250122T143000\r\n",
            "DTEND;TZID=Europe/Berlin:20250122T153000\r\n",
            "RRULE:FREQ=WEEKLY;INTERVAL=2;BYDAY=WE\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        let after = chrono::DateTime::parse_from_rfc3339("2026-08-04T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        let occurrences = upcoming_recurrence_occurrences(recurring, after, 2);

        assert_eq!(occurrences.len(), 2);
        assert_eq!(occurrences[0].starts_at, "2026-08-05T12:30:00Z");
        assert_eq!(occurrences[0].ends_at, "2026-08-05T13:30:00Z");
        assert_eq!(occurrences[1].starts_at, "2026-08-19T12:30:00Z");
    }

    #[test]
    fn respects_count_when_a_series_has_finished() {
        let recurring = concat!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\n",
            "UID:finished@example.com\r\nSUMMARY:Finished\r\n",
            "DTSTART:20260101T090000Z\r\nDTEND:20260101T100000Z\r\n",
            "RRULE:FREQ=WEEKLY;COUNT=2;BYDAY=TH\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        let after = chrono::DateTime::parse_from_rfc3339("2026-08-04T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);

        assert!(upcoming_recurrence_occurrences(recurring, after, 3).is_empty());
    }

    fn after(text: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    #[test]
    fn exdate_removes_occurrences_and_still_counts_towards_count() {
        let recurring = concat!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:daily@example.com\r\n",
            "DTSTART;TZID=Europe/Berlin:20261109T090000\r\n",
            "DTEND;TZID=Europe/Berlin:20261109T093000\r\n",
            "RRULE:FREQ=DAILY;COUNT=4\r\n",
            "EXDATE;TZID=Europe/Berlin:20261110T090000,20261111T090000\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        let starts = upcoming_recurrence_occurrences(recurring, after("2026-11-01T00:00:00Z"), 10)
            .into_iter()
            .map(|occurrence| occurrence.starts_at)
            .collect::<Vec<_>>();
        assert_eq!(starts, vec!["2026-11-09T08:00:00Z", "2026-11-12T08:00:00Z"]);

        let whole_days = concat!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:days@example.com\r\n",
            "DTSTART;VALUE=DATE:20261109\r\nDTEND;VALUE=DATE:20261110\r\n",
            "RRULE:FREQ=DAILY;COUNT=3\r\nEXDATE;VALUE=DATE:20261110\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        assert_eq!(
            upcoming_recurrence_occurrences(whole_days, after("2026-11-01T00:00:00Z"), 10).len(),
            2
        );
    }

    #[test]
    fn a_moved_occurrence_comes_back_at_its_new_time_and_a_cancelled_one_not_at_all() {
        // The overrides come first in the resource, as some servers write them.
        let recurring = concat!(
            "BEGIN:VCALENDAR\r\n",
            "BEGIN:VEVENT\r\nUID:weekly@example.com\r\n",
            "RECURRENCE-ID;TZID=Europe/Berlin:20261116T100000\r\n",
            "DTSTART;TZID=Europe/Berlin:20261117T150000\r\n",
            "DTEND;TZID=Europe/Berlin:20261117T160000\r\n",
            "TRANSP:OPAQUE\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:weekly@example.com\r\n",
            "RECURRENCE-ID;TZID=Europe/Berlin:20261123T100000\r\n",
            "DTSTART;TZID=Europe/Berlin:20261123T100000\r\n",
            "STATUS:CANCELLED\r\nEND:VEVENT\r\n",
            "BEGIN:VEVENT\r\nUID:weekly@example.com\r\n",
            "DTSTART;TZID=Europe/Berlin:20261109T100000\r\n",
            "DURATION:PT45M\r\n",
            "RRULE:FREQ=WEEKLY;COUNT=4\r\n",
            "END:VEVENT\r\nEND:VCALENDAR\r\n",
        );
        let occurrences =
            upcoming_recurrence_occurrences(recurring, after("2026-11-01T00:00:00Z"), 10);
        let spans = occurrences
            .iter()
            .map(|occurrence| {
                (
                    occurrence.starts_at.as_str(),
                    occurrence.ends_at.as_str(),
                    occurrence.override_event.is_some(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            spans,
            vec![
                // DURATION, not an assumed hour.
                ("2026-11-09T09:00:00Z", "2026-11-09T09:45:00Z", false),
                ("2026-11-17T14:00:00Z", "2026-11-17T15:00:00Z", true),
                ("2026-11-30T09:00:00Z", "2026-11-30T09:45:00Z", false),
            ]
        );
        assert!(occurrences[1]
            .override_event
            .as_deref()
            .unwrap()
            .contains("TRANSP:OPAQUE"));
    }

    fn series(rule_and_more: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:s@example.com\r\n\
             DTSTART:20261102T090000Z\r\nDTEND:20261102T100000Z\r\n{rule_and_more}\
             END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn rules_with_parts_the_expander_does_not_follow_are_not_expanded() {
        let after = after("2026-11-01T00:00:00Z");
        for rule in [
            "RRULE:FREQ=YEARLY;BYDAY=MO\r\n",
            // Last weekday of the month: not every weekday.
            "RRULE:FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1\r\n",
            "RRULE:FREQ=WEEKLY;BYMONTH=1,7\r\n",
            "RRULE:FREQ=DAILY;BYWEEKNO=20\r\n",
            "RRULE:FREQ=DAILY;BYYEARDAY=100\r\n",
            "RRULE:FREQ=DAILY;BYHOUR=9,15\r\n",
            "RRULE:FREQ=DAILY;BYMINUTE=30\r\n",
            "RRULE:FREQ=WEEKLY;BYMONTHDAY=1\r\n",
            "RRULE:FREQ=WEEKLY\r\nRDATE:20261104T150000Z\r\n",
            "RRULE:FREQ=WEEKLY\r\nRDATE;VALUE=DATE:20261104\r\n",
        ] {
            assert_eq!(
                recurrence_occurrences(&series(rule), after, 50),
                None,
                "{rule}"
            );
            assert!(
                upcoming_recurrence_occurrences(&series(rule), after, 50).is_empty(),
                "{rule}"
            );
        }
        // No series at all is not "nothing left" either.
        assert_eq!(recurrence_occurrences(&series(""), after, 50), None);
    }

    fn starts(raw: &str, from: &str, limit: usize) -> Vec<String> {
        recurrence_occurrences(raw, after(from), limit)
            .expect("expanded")
            .into_iter()
            .map(|occurrence| occurrence.starts_at[..10].to_string())
            .collect()
    }

    fn series_from(start: &str, rule: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:s@example.com\r\n\
             DTSTART:{start}\r\nDTEND:{start}\r\n{rule}END:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    }

    #[test]
    fn negative_month_days_count_from_the_end_of_the_month() {
        // 2028 is a leap year: February ends on the 29th.
        let last = series_from(
            "20280131T090000Z",
            "RRULE:FREQ=MONTHLY;COUNT=4;BYMONTHDAY=-1\r\n",
        );
        assert_eq!(
            starts(&last, "2028-01-01T00:00:00Z", 10),
            vec!["2028-01-31", "2028-02-29", "2028-03-31", "2028-04-30"]
        );
        let second_last = series_from(
            "20270130T090000Z",
            "RRULE:FREQ=MONTHLY;COUNT=3;BYMONTHDAY=-2\r\n",
        );
        assert_eq!(
            starts(&second_last, "2027-01-01T00:00:00Z", 10),
            vec!["2027-01-30", "2027-02-27", "2027-03-30"]
        );
        let leap_second_last = series_from(
            "20280130T090000Z",
            "RRULE:FREQ=MONTHLY;COUNT=2;BYMONTHDAY=-2\r\n",
        );
        assert_eq!(
            starts(&leap_second_last, "2028-01-01T00:00:00Z", 10),
            vec!["2028-01-30", "2028-02-28"]
        );
        // Out of range or zero is not a month day at all.
        for rule in [
            "BYMONTHDAY=0",
            "BYMONTHDAY=32",
            "BYMONTHDAY=-32",
            "BYMONTHDAY=x",
        ] {
            let raw = series_from(
                "20280131T090000Z",
                &format!("RRULE:FREQ=MONTHLY;{rule}\r\n"),
            );
            assert_eq!(
                recurrence_occurrences(&raw, after("2028-01-01T00:00:00Z"), 5),
                None,
                "{rule}"
            );
        }
    }

    #[test]
    fn every_other_week_counts_weeks_from_the_week_start() {
        // Wednesday 4 November 2026, Monday-based weeks: 4, 6, then the week of 16.
        let monday_weeks = series_from(
            "20261104T090000Z",
            "RRULE:FREQ=WEEKLY;INTERVAL=2;COUNT=6;BYDAY=MO,WE,FR\r\n",
        );
        assert_eq!(
            starts(&monday_weeks, "2026-11-01T00:00:00Z", 10),
            vec![
                "2026-11-04",
                "2026-11-06",
                "2026-11-16",
                "2026-11-18",
                "2026-11-20",
                "2026-11-30"
            ]
        );
        // Sunday-based weeks: Sun 1 Nov – Sat 7 Nov, then Sun 15 – Sat 21.
        let sunday_weeks = series_from(
            "20261104T090000Z",
            "RRULE:FREQ=WEEKLY;INTERVAL=2;COUNT=5;BYDAY=SU,WE,FR;WKST=SU\r\n",
        );
        assert_eq!(
            starts(&sunday_weeks, "2026-11-01T00:00:00Z", 10),
            vec![
                "2026-11-04",
                "2026-11-06",
                "2026-11-15",
                "2026-11-18",
                "2026-11-20"
            ]
        );
        // The same rule with Monday weeks puts that Sunday in the skipped week.
        let same_rule_monday = series_from(
            "20261104T090000Z",
            "RRULE:FREQ=WEEKLY;INTERVAL=2;COUNT=5;BYDAY=SU,WE,FR;WKST=MO\r\n",
        );
        assert_eq!(
            starts(&same_rule_monday, "2026-11-01T00:00:00Z", 10),
            vec![
                "2026-11-04",
                "2026-11-06",
                "2026-11-08",
                "2026-11-18",
                "2026-11-20"
            ]
        );
    }

    #[test]
    fn month_day_and_weekday_together_mean_both() {
        let friday_13th = series_from(
            "20261113T090000Z",
            "RRULE:FREQ=MONTHLY;COUNT=3;BYMONTHDAY=13;BYDAY=FR\r\n",
        );
        assert_eq!(
            starts(&friday_13th, "2026-11-01T00:00:00Z", 10),
            vec!["2026-11-13", "2027-08-13", "2028-10-13"]
        );
    }

    #[test]
    fn until_is_read_strictly_and_a_date_includes_its_day() {
        // A date UNTIL on a 09:00 series still has that day's occurrence.
        let dated = series_from("20261109T090000Z", "RRULE:FREQ=DAILY;UNTIL=20261111\r\n");
        assert_eq!(
            starts(&dated, "2026-11-01T00:00:00Z", 10),
            vec!["2026-11-09", "2026-11-10", "2026-11-11"]
        );
        let instant = series_from(
            "20261109T090000Z",
            "RRULE:FREQ=DAILY;UNTIL=20261111T085959Z\r\n",
        );
        assert_eq!(
            starts(&instant, "2026-11-01T00:00:00Z", 10),
            vec!["2026-11-09", "2026-11-10"]
        );
        for until in [
            "UNTIL=tomorrow",
            "UNTIL=2026-11-11",
            "UNTIL=20261311T090000Z",
        ] {
            let raw = series_from("20261109T090000Z", &format!("RRULE:FREQ=DAILY;{until}\r\n"));
            assert_eq!(
                recurrence_occurrences(&raw, after("2026-11-01T00:00:00Z"), 5),
                None,
                "{until}"
            );
        }
    }

    #[test]
    fn vendor_rule_parts_are_ignored_and_a_bad_week_start_is_not() {
        let vendor = series_from(
            "20261109T090000Z",
            "RRULE:FREQ=DAILY;COUNT=2;X-NAME=whatever\r\n",
        );
        assert_eq!(
            starts(&vendor, "2026-11-01T00:00:00Z", 10),
            vec!["2026-11-09", "2026-11-10"]
        );
        let bad = series_from("20261109T090000Z", "RRULE:FREQ=WEEKLY;WKST=XX\r\n");
        assert_eq!(
            recurrence_occurrences(&bad, after("2026-11-01T00:00:00Z"), 5),
            None
        );
    }

    #[test]
    fn every_weekday_is_daily_narrowed_by_byday() {
        let occurrences = recurrence_occurrences(
            &series("RRULE:FREQ=DAILY;COUNT=7;BYDAY=MO,TU,WE,TH,FR;WKST=MO\r\n"),
            after("2026-11-01T00:00:00Z"),
            50,
        )
        .unwrap();
        let days = occurrences
            .iter()
            .map(|occurrence| &occurrence.starts_at[..10])
            .collect::<Vec<_>>();
        // Monday 2 Nov to Tuesday 10 Nov, the weekend left out.
        assert_eq!(
            days,
            vec![
                "2026-11-02",
                "2026-11-03",
                "2026-11-04",
                "2026-11-05",
                "2026-11-06",
                "2026-11-09",
                "2026-11-10",
            ]
        );
    }

    #[test]
    fn a_series_with_every_occurrence_excluded_has_nothing_left() {
        let excluded =
            series("RRULE:FREQ=DAILY;COUNT=2\r\nEXDATE:20261102T090000Z,20261103T090000Z\r\n");
        assert_eq!(
            recurrence_occurrences(&excluded, after("2026-11-01T00:00:00Z"), 10),
            Some(Vec::new())
        );
    }

    #[test]
    fn durations_cover_weeks_days_times_and_signs() {
        assert_eq!(
            parse_ics_duration("PT1H30M"),
            Some(chrono::Duration::minutes(90))
        );
        assert_eq!(
            parse_ics_duration("P1DT2H"),
            Some(chrono::Duration::hours(26))
        );
        assert_eq!(
            parse_ics_duration("-PT15M"),
            Some(chrono::Duration::minutes(-15))
        );
        assert_eq!(parse_ics_duration("PT5"), None);
    }
}
