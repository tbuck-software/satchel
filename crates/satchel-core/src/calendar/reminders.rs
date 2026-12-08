//! Event reminders: one list of "minutes before the start" that iCalendar
//! (VALARM), Graph and Google each spell their own way.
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

/// `-PT15M`, `-P1D`, or `PT0S` for the start itself.
pub fn trigger_value(minutes: i64) -> String {
    if minutes <= 0 {
        return "PT0S".into();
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

/// VALARM blocks as content lines (no line ends) for `minutes`.
pub fn valarm_lines(minutes: &[i64], description: &str) -> Vec<String> {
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
                format!("TRIGGER:{}", trigger_value(*value)),
                "END:VALARM".to_string(),
            ]
        })
        .collect()
}

/// The minutes a VALARM's TRIGGER counts back from the start, when this is a
/// display or audio alarm with a relative trigger.
pub(crate) fn alarm_minutes(lines: &[String]) -> Option<i64> {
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
                minutes = Some(duration.num_minutes().checked_neg()?);
            }
            _ => {}
        }
    }
    minutes.filter(|value| action && (0..=MAX_LEAD_MINUTES).contains(value))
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

/// The alarms inside one VEVENT block (an override, say), ascending.
pub fn parse_event_alarms(block: &str) -> Vec<i64> {
    let lines = unfold_lines(block);
    let mut minutes = Vec::new();
    let mut alarm: Option<usize> = None;
    for (index, line) in lines.iter().enumerate() {
        let upper = line.trim().to_ascii_uppercase();
        if upper == "BEGIN:VALARM" {
            alarm = Some(index);
        } else if upper == "END:VALARM" {
            if let Some(start) = alarm.take() {
                minutes.extend(alarm_minutes(&lines[start..=index]));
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
    let mut minutes = master_alarm_ranges(&lines)
        .into_iter()
        .filter_map(|(start, end)| alarm_minutes(&lines[start..=end]))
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
        assert_eq!(trigger_value(0), "PT0S");
        assert_eq!(trigger_value(5), "-PT5M");
        assert_eq!(trigger_value(90), "-PT90M");
        assert_eq!(trigger_value(120), "-PT2H");
        assert_eq!(trigger_value(1_440), "-P1D");
        assert_eq!(trigger_value(20_160), "-P2W");
    }

    #[test]
    fn written_alarms_read_back() {
        let lines = valarm_lines(&[0, 10, 60, 1_440], "Lunch, with; Bob");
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
