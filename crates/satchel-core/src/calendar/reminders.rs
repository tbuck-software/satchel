//! Event reminders: one list of "minutes before the start" that iCalendar
//! (VALARM), Graph and Google each spell their own way.
use chrono::{
    DateTime, Duration, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, Offset, TimeZone,
    Timelike, Utc,
};

use super::content_lines::{split_header_parts, split_header_value, unfold_lines};
use crate::email::calendar::parse_ics_duration;

/// Reminders kept per event; providers cap them as well (Google at five).
pub const MAX_REMINDERS: usize = 5;
/// Four weeks, Google's limit for a popup reminder.
pub const MAX_LEAD_MINUTES: i64 = 40_320;

/// A list the editor sent: in range, sorted, without repeats.
pub fn normalize(minutes: &[i64]) -> Result<Vec<i64>, &'static str> {
    if minutes
        .iter()
        .any(|value| !(0..=MAX_LEAD_MINUTES).contains(value))
    {
        return Err("backend.errors.calendarReminderInvalid");
    }
    let mut list = minutes.to_vec();
    list.sort_unstable();
    list.dedup();
    if list.len() > MAX_REMINDERS {
        return Err("backend.errors.calendarReminderInvalid");
    }
    Ok(list)
}

pub fn to_json(minutes: &[i64]) -> String {
    serde_json::to_string(minutes).unwrap_or_else(|_| "[]".to_string())
}

/// What a stored row holds; `None` for a row no provider reported on yet.
pub fn from_json(stored: Option<&str>) -> Option<Vec<i64>> {
    serde_json::from_str::<Vec<i64>>(stored?).ok()
}

/// The zone a lead's wall clock is read in: the device's.
#[derive(Debug, Clone, Copy)]
pub struct Wall;

#[cfg(test)]
thread_local! {
    static WALL_IN_TESTS: std::cell::Cell<Option<chrono_tz::Tz>> = const { std::cell::Cell::new(None) };
}

/// Read leads in `zone` until the guard drops (this thread's tests only).
#[cfg(test)]
pub(crate) struct WallIn;

#[cfg(test)]
impl Drop for WallIn {
    fn drop(&mut self) {
        WALL_IN_TESTS.with(|zone| zone.set(None));
    }
}

#[cfg(test)]
pub(crate) fn wall_in(zone: chrono_tz::Tz) -> WallIn {
    WALL_IN_TESTS.with(|slot| slot.set(Some(zone)));
    WallIn
}

#[cfg(test)]
fn test_zone() -> Option<chrono_tz::Tz> {
    WALL_IN_TESTS.with(std::cell::Cell::get)
}

#[cfg(not(test))]
fn test_zone() -> Option<chrono_tz::Tz> {
    None
}

impl TimeZone for Wall {
    type Offset = FixedOffset;

    fn from_offset(_: &FixedOffset) -> Self {
        Wall
    }

    fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<FixedOffset> {
        match test_zone() {
            Some(zone) => zone
                .offset_from_local_date(local)
                .map(|offset| offset.fix()),
            None => chrono::Local.offset_from_local_date(local),
        }
    }

    fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<FixedOffset> {
        match test_zone() {
            Some(zone) => zone
                .offset_from_local_datetime(local)
                .map(|offset| offset.fix()),
            None => chrono::Local.offset_from_local_datetime(local),
        }
    }

    fn offset_from_utc_date(&self, utc: &NaiveDate) -> FixedOffset {
        match test_zone() {
            Some(zone) => zone.offset_from_utc_date(utc).fix(),
            None => chrono::Local.offset_from_utc_date(utc),
        }
    }

    fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> FixedOffset {
        match test_zone() {
            Some(zone) => zone.offset_from_utc_datetime(utc).fix(),
            None => chrono::Local.offset_from_utc_datetime(utc),
        }
    }
}

/// A wall-clock time in `zone`; one skipped by a clock change moves an hour on.
fn wall_clock<Z: TimeZone>(local: NaiveDateTime, zone: &Z) -> Option<DateTime<Utc>> {
    zone.from_local_datetime(&local)
        .earliest()
        .or_else(|| {
            zone.from_local_datetime(&(local + Duration::hours(1)))
                .earliest()
        })
        .map(|time| time.with_timezone(&Utc))
}

pub(crate) fn midnight<Z: TimeZone>(date: NaiveDate, zone: &Z) -> Option<DateTime<Utc>> {
    wall_clock(date.and_hms_opt(0, 0, 0)?, zone)
}

/// An all-day lead counts wall-clock time: 900 is "09:00 the day before",
/// whatever a clock change does to the hours in between.
pub fn all_day_instant<Z: TimeZone>(date: NaiveDate, lead: i64, zone: &Z) -> Option<DateTime<Utc>> {
    let local = date
        .and_hms_opt(0, 0, 0)?
        .checked_sub_signed(Duration::try_minutes(lead)?)?;
    wall_clock(local, zone)
}

/// That lead as a provider counts it: elapsed minutes before the instant its
/// all-day event starts at. `zone` is where the reminder's wall clock lives.
pub fn all_day_to_provider<Z: TimeZone>(
    date: NaiveDate,
    lead: i64,
    start: DateTime<Utc>,
    zone: &Z,
) -> i64 {
    all_day_instant(date, lead, zone)
        .map_or(lead, |fire| (start - fire).num_minutes())
        .clamp(0, MAX_LEAD_MINUTES)
}

/// The reverse of [`all_day_to_provider`].
pub fn all_day_from_provider<Z: TimeZone>(
    date: NaiveDate,
    minutes: i64,
    start: DateTime<Utc>,
    zone: &Z,
) -> i64 {
    let Some(fire) = Duration::try_minutes(minutes).and_then(|lead| start.checked_sub_signed(lead))
    else {
        return minutes;
    };
    lead_of(date, fire, zone)
}

/// The lead that fires at `fire` for an all-day event on `date`.
fn lead_of<Z: TimeZone>(date: NaiveDate, fire: DateTime<Utc>, zone: &Z) -> i64 {
    let local = fire.with_timezone(zone).naive_local();
    ((date - local.date()).num_days() * 1_440
        - i64::from(local.time().num_seconds_from_midnight() / 60))
    .clamp(0, MAX_LEAD_MINUTES)
}

/// Whether moving an all-day event changes what a provider must be told.
pub fn all_day_shifts<Z: TimeZone>(
    from: NaiveDate,
    to: NaiveDate,
    leads: &[i64],
    zone: &Z,
) -> bool {
    let provider =
        |date, lead| midnight(date, zone).map(|start| all_day_to_provider(date, lead, start, zone));
    leads
        .iter()
        .any(|lead| provider(from, *lead) != provider(to, *lead))
}

/// `-PT15M`, `-P1D`, or `PT0S` for the start itself. For an all-day event on
/// `all_day`, a whole number of days is counted on the calendar (`-P1D`: the
/// wall clock of that day) and any other lead as the elapsed time from the
/// day's start in this zone, which is what a reader subtracts exactly: after
/// a clock change that differs from the lead itself.
pub fn trigger_value(minutes: i64, all_day: Option<NaiveDate>) -> String {
    if minutes <= 0 {
        return "PT0S".into();
    }
    if let Some(date) = all_day.filter(|_| minutes % 1_440 != 0) {
        let elapsed = midnight(date, &Wall).map_or(minutes, |start| {
            all_day_to_provider(date, minutes, start, &Wall)
        });
        return if elapsed % 60 == 0 {
            format!("-PT{}H", elapsed / 60)
        } else {
            format!("-PT{elapsed}M")
        };
    }
    if minutes % 10_080 == 0 {
        format!("-P{}W", minutes / 10_080)
    } else if minutes % 1_440 == 0 {
        format!("-P{}D", minutes / 1_440)
    } else if minutes % 60 == 0 {
        format!("-PT{}H", minutes / 60)
    } else {
        format!("-PT{minutes}M")
    }
}

/// VALARM blocks as content lines (no line ends) for `minutes`; `all_day` is
/// the date of an all-day event.
pub fn valarm_lines(minutes: &[i64], description: &str, all_day: Option<NaiveDate>) -> Vec<String> {
    let text = description.replace(['\r', '\n'], " ");
    let text = if text.trim().is_empty() {
        "Reminder".to_string()
    } else {
        text.replace('\\', "\\\\")
            .replace(';', "\\;")
            .replace(',', "\\,")
    };
    minutes
        .iter()
        .flat_map(|value| {
            [
                "BEGIN:VALARM".to_string(),
                "ACTION:DISPLAY".to_string(),
                format!("DESCRIPTION:{text}"),
                format!("TRIGGER:{}", trigger_value(*value, all_day)),
                "END:VALARM".to_string(),
            ]
        })
        .collect()
}

/// A TRIGGER's calendar days and the exact minutes after them.
fn split_duration(value: &str) -> Option<(i64, i64)> {
    let rest = value
        .trim()
        .trim_start_matches(['-', '+'])
        .strip_prefix(['P', 'p'])?;
    let (mut days, mut minutes, mut digits, mut time) = (0i64, 0i64, 0i64, false);
    for ch in rest.chars() {
        match ch.to_ascii_uppercase() {
            digit @ '0'..='9' => {
                digits = digits
                    .checked_mul(10)?
                    .checked_add(i64::from(digit as u8 - b'0'))?;
            }
            'T' => time = true,
            'W' if !time => (days, digits) = (days.checked_add(digits.checked_mul(7)?)?, 0),
            'D' if !time => (days, digits) = (days.checked_add(digits)?, 0),
            'H' if time => (minutes, digits) = (minutes.checked_add(digits.checked_mul(60)?)?, 0),
            'M' if time => (minutes, digits) = (minutes.checked_add(digits)?, 0),
            'S' if time => (minutes, digits) = (minutes.checked_add(digits / 60)?, 0),
            _ => return None,
        }
    }
    Some((days, minutes))
}

/// The date an all-day VEVENT starts on: the first one, or with `master`
/// the first that is no override.
pub(crate) fn all_day_date(lines: &[String], master: bool) -> Option<NaiveDate> {
    let (mut in_event, mut in_alarm, mut recurrence) = (false, false, false);
    let mut date = None;
    for line in lines {
        let Some((header, value)) = split_header_value(line) else {
            continue;
        };
        let parts = split_header_parts(header);
        match parts[0].to_ascii_uppercase().as_str() {
            "BEGIN" => match value.trim().to_ascii_uppercase().as_str() {
                "VEVENT" => (in_event, date, recurrence) = (true, None, false),
                "VALARM" => in_alarm = true,
                _ => {}
            },
            "END" => match value.trim().to_ascii_uppercase().as_str() {
                "VEVENT" if !(master && recurrence) => return date,
                "VALARM" => in_alarm = false,
                _ => {}
            },
            "RECURRENCE-ID" if in_event && !in_alarm => recurrence = true,
            "DTSTART" if in_event && !in_alarm => {
                date = parts
                    .iter()
                    .skip(1)
                    .any(|part| part.trim().eq_ignore_ascii_case("VALUE=DATE"))
                    .then(|| NaiveDate::parse_from_str(value.trim().get(..8)?, "%Y%m%d").ok())
                    .flatten();
            }
            _ => {}
        }
    }
    date.filter(|_| in_event && !(master && recurrence))
}

/// The minutes a VALARM's TRIGGER counts back from the start, when this is a
/// display or audio alarm with a relative trigger. On an all-day event
/// (`all_day`: its date) the editor's lead is wall-clock time, so a trigger in
/// exact hours is read as the time of day it lands on.
pub(crate) fn alarm_minutes(lines: &[String], all_day: Option<NaiveDate>) -> Option<i64> {
    let mut action = false;
    let mut minutes = None;
    for line in lines {
        let Some((header, value)) = split_header_value(line) else {
            continue;
        };
        let parts = split_header_parts(header);
        match parts[0].to_ascii_uppercase().as_str() {
            "ACTION" => {
                action = ["DISPLAY", "AUDIO"]
                    .iter()
                    .any(|kind| value.trim().eq_ignore_ascii_case(kind));
            }
            "TRIGGER" => {
                let unsupported = parts.iter().skip(1).any(|part| {
                    let part = part.trim();
                    part.eq_ignore_ascii_case("VALUE=DATE-TIME")
                        || part.eq_ignore_ascii_case("RELATED=END")
                });
                if unsupported {
                    return None;
                }
                let duration = parse_ics_duration(value)?;
                // An alarm after the start is not a reminder.
                if duration > chrono::Duration::zero() {
                    return None;
                }
                let lead = duration.num_minutes().checked_neg()?;
                minutes = Some(
                    all_day
                        .and_then(|date| wall_lead(date, value))
                        .unwrap_or(lead),
                );
            }
            _ => {}
        }
    }
    minutes.filter(|value| action && (0..=MAX_LEAD_MINUTES).contains(value))
}

/// The wall-clock lead of a trigger counted in exact time on an all-day
/// event; `None` for one in whole days, which already are.
fn wall_lead(date: NaiveDate, trigger: &str) -> Option<i64> {
    let (days, exact) = split_duration(trigger)?;
    if exact == 0 {
        return None;
    }
    let first = date.checked_sub_signed(Duration::try_days(days)?)?;
    let fire = midnight(first, &Wall)?.checked_sub_signed(Duration::try_minutes(exact)?)?;
    Some(lead_of(date, fire, &Wall))
}

/// The lead of an exact-hours trigger that reads differently once the event
/// moves to `to`: it has to be written again there.
pub(crate) fn restated_alarm(lines: &[String], from: NaiveDate, to: NaiveDate) -> Option<i64> {
    let lead = alarm_minutes(lines, Some(from))?;
    let exact = lines.iter().any(|line| {
        split_header_value(line).is_some_and(|(header, value)| {
            split_header_parts(header)[0].eq_ignore_ascii_case("TRIGGER")
                && split_duration(value).is_some_and(|(_, minutes)| minutes > 0)
        })
    });
    (exact && trigger_value(lead, Some(from)) != trigger_value(lead, Some(to))).then_some(lead)
}

/// Line ranges (begin, end inclusive) of the VALARMs of the master VEVENT,
/// over unfolded `lines`.
pub(crate) fn master_alarm_ranges(lines: &[String]) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut depth = Vec::<String>::new();
    let mut event: Vec<(usize, usize)> = Vec::new();
    let mut recurrence_override = false;
    let mut found_master = false;
    let mut alarm_start = None;
    for (index, line) in lines.iter().enumerate() {
        let Some((header, value)) = split_header_value(line) else {
            continue;
        };
        let name = split_header_parts(header)[0].to_ascii_uppercase();
        match name.as_str() {
            "BEGIN" => {
                let kind = value.trim().to_ascii_uppercase();
                if kind == "VEVENT" && depth.last().is_some_and(|top| top == "VCALENDAR") {
                    event.clear();
                    recurrence_override = false;
                }
                if kind == "VALARM" && depth.last().is_some_and(|top| top == "VEVENT") {
                    alarm_start = Some(index);
                }
                depth.push(kind);
            }
            "END" => {
                let kind = value.trim().to_ascii_uppercase();
                depth.pop();
                if kind == "VALARM" {
                    if let Some(start) = alarm_start.take() {
                        event.push((start, index));
                    }
                } else if kind == "VEVENT"
                    && !recurrence_override
                    && !found_master
                    && depth.last().is_some_and(|top| top == "VCALENDAR")
                {
                    found_master = true;
                    ranges = std::mem::take(&mut event);
                }
            }
            "RECURRENCE-ID" if depth.as_slice() == ["VCALENDAR", "VEVENT"] => {
                recurrence_override = true;
            }
            _ => {}
        }
    }
    ranges
}

/// What turning the shown reminders into `wanted` does to a VEVENT whose
/// alarms read as `alarms` (`None`: not a reminder): which to drop, and the
/// leads to add. Everything else keeps its lines.
pub(crate) fn alarm_changes(alarms: &[Option<i64>], wanted: &[i64]) -> (Vec<bool>, Vec<i64>) {
    let mut all: Vec<i64> = alarms.iter().copied().flatten().collect();
    all.sort_unstable();
    all.dedup();
    let shown = &all[..all.len().min(MAX_REMINDERS)];
    let drop = alarms
        .iter()
        .map(|alarm| alarm.is_some_and(|lead| shown.contains(&lead) && !wanted.contains(&lead)))
        .collect();
    let add = wanted
        .iter()
        .copied()
        .filter(|lead| !all.contains(lead))
        .collect();
    (drop, add)
}

/// The alarms inside one VEVENT block (an override, say), ascending.
pub fn parse_event_alarms(block: &str) -> Vec<i64> {
    let lines = unfold_lines(block);
    let date = all_day_date(&lines, false);
    let mut minutes = Vec::new();
    let mut alarm: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let upper = line.trim().to_ascii_uppercase();
        if upper == "BEGIN:VALARM" {
            alarm = Some(index);
        } else if upper == "END:VALARM" {
            if let Some(start) = alarm.take() {
                minutes.extend(alarm_minutes(&lines[start..=index], date));
            }
        }
    }
    minutes.sort_unstable();
    minutes.dedup();
    minutes.truncate(MAX_REMINDERS);
    minutes
}

/// The reminders of the master VEVENT, ascending and without repeats.
pub fn parse_valarms(raw_ics: &str) -> Vec<i64> {
    let lines = unfold_lines(raw_ics);
    let date = all_day_date(&lines, true);
    let mut minutes = master_alarm_ranges(&lines)
        .into_iter()
        .filter_map(|(start, end)| alarm_minutes(&lines[start..=end], date))
        .collect::<Vec<_>>();
    minutes.sort_unstable();
    minutes.dedup();
    minutes.truncate(MAX_REMINDERS);
    minutes
}

/// Google's `reminders` object for `minutes`: popups only.
pub fn google_reminders(minutes: &[i64]) -> serde_json::Value {
    serde_json::json!({
        "useDefault": false,
        "overrides": minutes
            .iter()
            .map(|value| serde_json::json!({ "method": "popup", "minutes": value }))
            .collect::<Vec<_>>(),
    })
}

/// The reminders Google reports for an event; `defaults` are the calendar's
/// own, used when the event follows them.
pub fn from_google(reminders: Option<&serde_json::Value>, defaults: &[i64]) -> Vec<i64> {
    let Some(reminders) = reminders else {
        return Vec::new();
    };
    let list: Vec<i64> = if reminders["useDefault"].as_bool() == Some(true) {
        defaults.to_vec()
    } else {
        reminders["overrides"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter(|item| item["method"].as_str() != Some("email"))
                    .filter_map(|item| item["minutes"].as_i64())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut list: Vec<i64> = list
        .into_iter()
        .filter(|value| (0..=MAX_LEAD_MINUTES).contains(value))
        .collect();
    list.sort_unstable();
    list.dedup();
    list.truncate(MAX_REMINDERS);
    list
}

/// Graph keeps a single reminder per event.
pub fn from_graph(is_on: Option<bool>, minutes: Option<i64>) -> Vec<i64> {
    match (is_on, minutes) {
        (Some(true), Some(value)) if (0..=MAX_LEAD_MINUTES).contains(&value) => vec![value],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ics(body: &str) -> String {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20260401T090000Z\r\n{body}END:VEVENT\r\nEND:VCALENDAR\r\n")
    }

    #[test]
    fn display_and_audio_alarms_with_relative_triggers_become_minutes() {
        let raw = ics(
            "BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-P1D\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:PT0S\r\nEND:VALARM\r\n",
        );
        assert_eq!(parse_valarms(&raw), [0, 15, 1_440]);
    }

    #[test]
    fn unsupported_alarms_are_skipped_not_guessed_at() {
        let raw = ics(
            "BEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;RELATED=END:-PT5M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:20260401T080000Z\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:PT10M\r\nEND:VALARM\r\n\
             BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:garbage\r\nEND:VALARM\r\n",
        );
        assert_eq!(parse_valarms(&raw), Vec::<i64>::new());
    }

    #[test]
    fn only_the_master_event_counts_and_folded_lines_are_joined() {
        let raw = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nRECURRENCE-ID:20260402T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20260401T090000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT\r\n 30M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert_eq!(parse_valarms(raw), [30]);
    }

    #[test]
    fn triggers_use_the_largest_exact_unit() {
        assert_eq!(trigger_value(0, None), "PT0S");
        assert_eq!(trigger_value(5, None), "-PT5M");
        assert_eq!(trigger_value(90, None), "-PT90M");
        assert_eq!(trigger_value(120, None), "-PT2H");
        assert_eq!(trigger_value(1_440, None), "-P1D");
        assert_eq!(trigger_value(20_160, None), "-P2W");
        assert_eq!(trigger_value(2_340, None), "-PT39H");
    }

    /// What a reader of the VALARM makes of it, per RFC 5545: days count on
    /// the calendar, hours and minutes are exact. `date` is the all-day
    /// start, midnight in `zone`.
    fn reader_instant(trigger: &str, date: NaiveDate, zone: &chrono_tz::Tz) -> DateTime<Utc> {
        let (days, minutes) = split_duration(trigger).unwrap();
        assert!(trigger.starts_with('-'));
        let first = date - Duration::days(days);
        midnight(first, zone).unwrap() - Duration::minutes(minutes)
    }

    fn all_day_ics(date: &str, alarms: &str) -> String {
        format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART;VALUE=DATE:{}\r\n{alarms}END:VEVENT\r\nEND:VCALENDAR\r\n",
            date.replace('-', "")
        )
    }

    /// The VALARMs written for an all-day event land a reader on the instant
    /// the editor meant, on both of Berlin's clock-change weekends, and read
    /// back as the same wall-clock lead.
    #[test]
    fn all_day_alarms_land_a_reader_on_the_wall_clock_time_across_clock_changes() {
        let berlin = chrono_tz::Europe::Berlin;
        let _wall = wall_in(berlin);
        // (event day, lead, the wall-clock instant meant)
        let cases = [
            // Mar 29 01:00 CET, an hour before the clocks go forward.
            ("2026-03-30", 1_380, "2026-03-29T00:00:00Z"),
            // 09:00 two days before, and the day before.
            ("2026-03-30", 2_340, "2026-03-28T08:00:00Z"),
            ("2026-03-30", 900, "2026-03-29T07:00:00Z"),
            // Whole days stay on the calendar: midnight the day before.
            ("2026-03-30", 1_440, "2026-03-28T23:00:00Z"),
            // Oct 25 01:00 CEST, before the clocks go back.
            ("2026-10-26", 1_380, "2026-10-24T23:00:00Z"),
            ("2026-10-26", 900, "2026-10-25T08:00:00Z"),
            ("2026-10-26", 2_340, "2026-10-24T07:00:00Z"),
            // An ordinary week.
            ("2026-05-13", 900, "2026-05-12T07:00:00Z"),
        ];
        for (event, lead, meant) in cases {
            let date = day(event);
            let lines = valarm_lines(&[lead], "Offsite", Some(date));
            let trigger = lines
                .iter()
                .find_map(|line| line.strip_prefix("TRIGGER:"))
                .unwrap();
            assert_eq!(
                reader_instant(trigger, date, &berlin),
                utc(meant),
                "{event} with a lead of {lead} wrote {trigger}"
            );
            let raw = all_day_ics(event, &format!("{}\r\n", lines.join("\r\n")));
            assert_eq!(parse_valarms(&raw), [lead], "{event} {trigger}");
        }
    }

    #[test]
    fn a_moved_all_day_event_writes_its_exact_alarms_again() {
        let _wall = wall_in(chrono_tz::Europe::Berlin);
        let lines = valarm_lines(&[1_380], "x", Some(day("2026-03-16")));
        assert_eq!(
            restated_alarm(&lines, day("2026-03-16"), day("2026-03-30")),
            Some(1_380)
        );
        assert_eq!(
            restated_alarm(&lines, day("2026-03-16"), day("2026-03-20")),
            None
        );
        // Whole days read the same everywhere.
        let whole = valarm_lines(&[1_440], "x", Some(day("2026-03-16")));
        assert_eq!(
            restated_alarm(&whole, day("2026-03-16"), day("2026-03-30")),
            None
        );
    }

    fn day(text: &str) -> NaiveDate {
        text.parse().unwrap()
    }

    fn utc(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    /// 09:00 two days before (2340) and 09:00 the day before (900), across
    /// both of Berlin's clock changes in 2026.
    #[test]
    fn all_day_leads_keep_their_wall_clock_across_clock_changes() {
        let berlin = chrono_tz::Europe::Berlin;
        for (date, lead, fire, start, elapsed) in [
            (
                "2026-03-30",
                2_340,
                "2026-03-28T08:00:00Z",
                "2026-03-29T22:00:00Z",
                2_280,
            ),
            (
                "2026-03-30",
                900,
                "2026-03-29T07:00:00Z",
                "2026-03-29T22:00:00Z",
                900,
            ),
            (
                "2026-03-29",
                900,
                "2026-03-28T08:00:00Z",
                "2026-03-28T23:00:00Z",
                900,
            ),
            (
                "2026-10-26",
                2_340,
                "2026-10-24T07:00:00Z",
                "2026-10-25T23:00:00Z",
                2_400,
            ),
            (
                "2026-10-25",
                900,
                "2026-10-24T07:00:00Z",
                "2026-10-24T22:00:00Z",
                900,
            ),
        ] {
            let date = day(date);
            assert_eq!(all_day_instant(date, lead, &berlin), Some(utc(fire)));
            assert_eq!(midnight(date, &berlin), Some(utc(start)));
            assert_eq!(
                all_day_to_provider(date, lead, utc(start), &berlin),
                elapsed,
                "{date} {lead}"
            );
            assert_eq!(
                all_day_from_provider(date, elapsed, utc(start), &berlin),
                lead
            );
        }
        assert!(all_day_shifts(
            day("2026-03-16"),
            day("2026-03-30"),
            &[2_340],
            &berlin
        ));
        assert!(!all_day_shifts(
            day("2026-03-16"),
            day("2026-03-23"),
            &[2_340],
            &berlin
        ));
    }

    #[test]
    fn only_the_reminders_the_user_changed_are_touched() {
        let alarms = [
            Some(5),
            None,
            Some(15),
            Some(30),
            Some(60),
            Some(90),
            Some(120),
        ];
        // Shown: 5, 15, 30, 60, 90. Unchanged, so nothing moves.
        let (drop, add) = alarm_changes(&alarms, &[5, 15, 30, 60, 90]);
        assert!(!drop.contains(&true) && add.is_empty());
        // 15 becomes 10: the sixth alarm (120) and the foreign one stay.
        let (drop, add) = alarm_changes(&alarms, &[5, 10, 30, 60, 90]);
        assert_eq!(drop, [false, false, true, false, false, false, false]);
        assert_eq!(add, [10]);
    }

    #[test]
    fn written_alarms_read_back() {
        let lines = valarm_lines(&[0, 10, 60, 1_440], "Lunch, with; Bob", None);
        let raw = ics(&format!("{}\r\n", lines.join("\r\n")));
        assert_eq!(parse_valarms(&raw), [0, 10, 60, 1_440]);
        assert!(lines
            .iter()
            .any(|line| line == "DESCRIPTION:Lunch\\, with\\; Bob"));
    }

    #[test]
    fn the_editor_list_is_validated() {
        assert_eq!(normalize(&[15, 5, 15]), Ok(vec![5, 15]));
        assert!(normalize(&[-1]).is_err());
        assert!(normalize(&[MAX_LEAD_MINUTES + 1]).is_err());
        assert!(normalize(&[1, 2, 3, 4, 5, 6]).is_err());
        assert_eq!(normalize(&[]), Ok(vec![]));
    }

    #[test]
    fn google_reminders_follow_the_calendar_default_or_the_overrides() {
        let own = serde_json::json!({"useDefault": false, "overrides": [
            {"method": "popup", "minutes": 30}, {"method": "email", "minutes": 60}]});
        assert_eq!(from_google(Some(&own), &[10]), [30]);
        let default = serde_json::json!({"useDefault": true});
        assert_eq!(from_google(Some(&default), &[10, 1_440]), [10, 1_440]);
        assert_eq!(from_google(None, &[10]), Vec::<i64>::new());
        assert_eq!(
            google_reminders(&[5]),
            serde_json::json!({"useDefault": false, "overrides": [{"method": "popup", "minutes": 5}]})
        );
    }

    #[test]
    fn graph_reports_one_reminder() {
        assert_eq!(from_graph(Some(true), Some(15)), [15]);
        assert_eq!(from_graph(Some(false), Some(15)), Vec::<i64>::new());
        assert_eq!(from_graph(None, None), Vec::<i64>::new());
    }
}
