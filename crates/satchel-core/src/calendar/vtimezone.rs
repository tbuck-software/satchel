//! A VTIMEZONE for a zone from the bundled tz database, so a zoned series
//! reads the same in every client instead of leaning on the TZID alone.
/// Marks a definition derived from the tz database, so a later edit may trust it.
pub(crate) const GENERATED_MARK: &str = "X-SATCHEL-GENERATED";

use chrono::{DateTime, Datelike, Duration, NaiveDate, TimeZone, Utc};
use chrono_tz::{OffsetComponents, OffsetName, Tz};

const DAY_NAMES: [&str; 7] = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];

struct Transition {
    at: DateTime<Utc>,
    from: i32,
    to: i32,
    daylight: bool,
    name: String,
}

fn offset_at(zone: Tz, at: DateTime<Utc>) -> (i32, bool, String) {
    let offset = zone.offset_from_utc_datetime(&at.naive_utc());
    let total = offset.base_utc_offset() + offset.dst_offset();
    (
        total.num_seconds() as i32,
        offset.dst_offset() != Duration::zero(),
        offset.abbreviation().unwrap_or("").to_string(),
    )
}

/// The offset changes of `year`, found day by day and narrowed to the second.
fn transitions(zone: Tz, year: i32) -> Vec<Transition> {
    let Some(first) = NaiveDate::from_ymd_opt(year, 1, 1) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut day = Utc.from_utc_datetime(&first.and_hms_opt(0, 0, 0).expect("midnight exists"));
    let mut previous = offset_at(zone, day);
    while day.year() == year {
        let next = day + Duration::days(1);
        let after = offset_at(zone, next);
        if after.0 != previous.0 || after.1 != previous.1 {
            let (mut low, mut high) = (day, next);
            while high - low > Duration::seconds(1) {
                let middle = low + (high - low) / 2;
                if offset_at(zone, middle).0 == previous.0
                    && offset_at(zone, middle).1 == previous.1
                {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            found.push(Transition {
                at: high,
                from: previous.0,
                to: after.0,
                daylight: after.1,
                name: after.2.clone(),
            });
        }
        day = next;
        previous = after;
    }
    found
}

fn offset_text(seconds: i32) -> String {
    let sign = if seconds < 0 { '-' } else { '+' };
    let seconds = seconds.abs();
    format!("{sign}{:02}{:02}", seconds / 3600, seconds % 3600 / 60)
}

fn days_in_month(date: NaiveDate) -> u32 {
    let (year, month) = (date.year(), date.month());
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    next.and_then(|next| next.pred_opt())
        .map_or(28, |last| last.day())
}

/// "1SU", "-1SU": which weekday of the month the local date is.
fn by_day(date: NaiveDate) -> String {
    let weekday = DAY_NAMES[date.weekday().num_days_from_monday() as usize];
    if date.day() + 7 > days_in_month(date) {
        format!("-1{weekday}")
    } else {
        format!("{}{weekday}", (date.day() - 1) / 7 + 1)
    }
}

/// What makes two years' transitions the same yearly rule.
fn signature(change: &Transition) -> (u32, String, String, i32, i32, bool) {
    let local = (change.at + Duration::seconds(i64::from(change.from))).naive_utc();
    (
        local.month(),
        by_day(local.date()),
        local.format("%H%M%S").to_string(),
        change.from,
        change.to,
        change.daylight,
    )
}

/// Whether every year from `first` to `last` changes offset twice, on the same
/// weekday rule and at the same time: only then is a yearly RRULE true.
fn is_stable(zone: Tz, first: i32, last: i32) -> bool {
    let reference: Vec<_> = transitions(zone, first).iter().map(signature).collect();
    reference.len() == 2
        && (first + 1..=last).all(|year| {
            transitions(zone, year)
                .iter()
                .map(signature)
                .eq(reference.iter().cloned())
        })
}

/// The lines of a VTIMEZONE (BEGIN to END) for `zone` covering `first_year` to
/// `last_year`. A zone with a stable yearly rule gets RRULEs; any other gets its
/// transitions listed one by one, so no rule claims what the zone does not do.
pub(crate) fn vtimezone_lines(
    zone: Tz,
    tzid: &str,
    first_year: i32,
    last_year: i32,
) -> Vec<String> {
    let mut lines = vec![
        "BEGIN:VTIMEZONE".to_string(),
        format!("TZID:{tzid}"),
        format!("{GENERATED_MARK}:1"),
    ];
    let last_year = last_year.max(first_year);
    let component =
        |kind: &str, start: &str, from: i32, to: i32, name: &str, rule: Option<String>| {
            let mut part = vec![
                format!("BEGIN:{kind}"),
                format!("DTSTART:{start}"),
                format!("TZOFFSETFROM:{}", offset_text(from)),
                format!("TZOFFSETTO:{}", offset_text(to)),
            ];
            if !name.is_empty() {
                part.push(format!("TZNAME:{name}"));
            }
            if let Some(rule) = rule {
                part.push(format!("RRULE:{rule}"));
            }
            part.push(format!("END:{kind}"));
            part
        };
    let jan = Utc
        .with_ymd_and_hms(first_year, 1, 1, 0, 0, 0)
        .single()
        .unwrap_or_else(Utc::now);
    let (initial, _, initial_name) = offset_at(zone, jan);
    let changes: Vec<Transition> = (first_year..=last_year)
        .flat_map(|year| transitions(zone, year))
        .collect();
    let stable = !changes.is_empty()
        && is_stable(
            zone,
            first_year,
            last_year.max(first_year + 10).min(2037.max(first_year)),
        );
    if changes.is_empty() || !stable {
        // The offset the zone starts the range with, then each change as listed.
        lines.extend(component(
            "STANDARD",
            "19700101T000000",
            initial,
            initial,
            &initial_name,
            None,
        ));
    }
    let listed: Vec<&Transition> = if stable {
        changes.iter().take(2).collect()
    } else {
        changes.iter().collect()
    };
    for change in listed {
        let local = (change.at + Duration::seconds(i64::from(change.from))).naive_utc();
        let rule = stable.then(|| {
            format!(
                "FREQ=YEARLY;BYMONTH={};BYDAY={}",
                local.month(),
                by_day(local.date())
            )
        });
        lines.extend(component(
            if change.daylight {
                "DAYLIGHT"
            } else {
                "STANDARD"
            },
            &local.format("%Y%m%dT%H%M%S").to_string(),
            change.from,
            change.to,
            &change.name,
            rule,
        ));
    }
    lines.push("END:VTIMEZONE".to_string());
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn components(lines: &[String]) -> Vec<(String, String, String, String, bool)> {
        // (kind, from, to, dtstart, has rrule) per component.
        let text = lines.join("\n");
        text.split("BEGIN:")
            .skip(2)
            .map(|block| {
                let value = |name: &str| {
                    block
                        .lines()
                        .find_map(|line| line.strip_prefix(&format!("{name}:")))
                        .unwrap_or_default()
                        .to_string()
                };
                (
                    block.lines().next().unwrap().to_string(),
                    value("TZOFFSETFROM"),
                    value("TZOFFSETTO"),
                    value("DTSTART"),
                    block.contains("RRULE:"),
                )
            })
            .collect()
    }

    #[test]
    fn berlin_gets_its_two_yearly_rules() {
        let text =
            vtimezone_lines(chrono_tz::Europe::Berlin, "Europe/Berlin", 2026, 2027).join("\n");
        assert!(text.contains("BEGIN:DAYLIGHT\nDTSTART:20260329T020000\nTZOFFSETFROM:+0100\nTZOFFSETTO:+0200\nTZNAME:CEST\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU"));
        assert!(text.contains("BEGIN:STANDARD\nDTSTART:20261025T030000\nTZOFFSETFROM:+0200\nTZOFFSETTO:+0100\nTZNAME:CET\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU"));
    }

    #[test]
    fn a_zone_without_daylight_saving_has_one_standard_component() {
        let text = vtimezone_lines(chrono_tz::Asia::Tokyo, "Asia/Tokyo", 2026, 2027).join("\n");
        assert_eq!(text.matches("BEGIN:STANDARD").count(), 1);
        assert!(!text.contains("DAYLIGHT"));
        assert!(!text.contains("RRULE"));
        assert!(text.contains("TZOFFSETTO:+0900"));
    }

    #[test]
    fn the_us_rules_count_weekdays_from_the_start_of_the_month() {
        let text = vtimezone_lines(chrono_tz::America::New_York, "America/New_York", 2026, 2027)
            .join("\n");
        assert!(text.contains("BYMONTH=3;BYDAY=2SU"));
        assert!(text.contains("BYMONTH=11;BYDAY=1SU"));
    }

    #[test]
    fn a_zone_whose_dates_move_gets_its_transitions_listed_not_a_rule() {
        // Morocco leaves summer time around Ramadan, on dates that change every year.
        let lines = vtimezone_lines(
            chrono_tz::Africa::Casablanca,
            "Africa/Casablanca",
            2026,
            2027,
        );
        let parts = components(&lines);
        assert!(!lines.iter().any(|line| line.starts_with("RRULE")));
        assert!(parts.iter().all(|part| !part.4));
        // The range's starting offset, then every change of both years.
        let expected = transitions(chrono_tz::Africa::Casablanca, 2026).len()
            + transitions(chrono_tz::Africa::Casablanca, 2027).len();
        assert!(expected >= 4, "{expected}");
        assert_eq!(parts.len(), expected + 1);
        // Each component starts where the previous one ended.
        for pair in parts.windows(2) {
            assert_eq!(pair[0].2, pair[1].1, "{parts:?}");
        }
        // The two years do not share their dates.
        let dates: Vec<&String> = parts.iter().skip(1).map(|part| &part.3).collect();
        assert!(dates.iter().any(|date| date.starts_with("2026")));
        assert!(dates.iter().any(|date| date.starts_with("2027")));
    }
}
