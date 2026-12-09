//! A split on Microsoft Graph. Graph assigns the new series' id, so the series
//! carries a marker: a retry adopts only an event that proves it is ours.
use chrono::{DateTime, Datelike, Duration, Months, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::SqlitePool;

use super::times::{local_day, Moved, Selected, Shift};
use super::{Continuation, Failure, Original, READ_ONLY, RICH_DESCRIPTION, WRITE_FAILED};
use crate::calendar::{carried, reminders, SaveError, Shown, Values};
use crate::db::calendar::CalendarEventEditState;
use crate::db::calendar_splits::SeriesSplitRow;
use crate::providers::outlook::calendar::{self as graph, Events, WriteError};

const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
const TIME_ZONE: &str = "backend.errors.calendarTimeZoneInvalid";
const CHANGED: &str = "backend.errors.outlookEventChangedRemotely";
/// Extended property naming the split that made a series.
const MARKER: &str = "String {8f1e2c7a-5b0d-4a2e-9c3f-1d6a7b4e9f10} Name SatchelSeriesSplit";
/// Extended property naming the split that cut a series.
const CUT_MARKER: &str = "String {8f1e2c7a-5b0d-4a2e-9c3f-1d6a7b4e9f10} Name SatchelSeriesCut";
/// A series with its exceptions. Graph returns them only when both selected
/// and expanded.
const SERIES: &str = "id,changeKey,type,recurrence,start,end,originalStart,isAllDay,subject,body,\
location,isReminderOn,reminderMinutesBeforeStart,showAs,sensitivity,categories,importance,\
attendees,cancelledOccurrences,exceptionOccurrences";
/// Days a count may look back before it is not counted at all.
const MAX_SCAN_DAYS: i64 = 200_000;
/// What the new series takes over from the old one as it is.
const COPIED: [&str; 14] = [
    "subject",
    "body",
    "location",
    "locations",
    "isReminderOn",
    "reminderMinutesBeforeStart",
    "showAs",
    "sensitivity",
    "categories",
    "importance",
    "allowNewTimeProposals",
    "responseRequested",
    "hideAttendees",
    "isAllDay",
];
/// What an exception may say for itself.
const OVERRIDABLE: [&str; 9] = [
    "subject",
    "body",
    "location",
    "isReminderOn",
    "reminderMinutesBeforeStart",
    "showAs",
    "sensitivity",
    "categories",
    "importance",
];
const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub calendar_id: String,
    pub master_id: String,
    /// The original's `changeKey` when the split was planned.
    pub version: Option<String>,
    /// Its `@odata.etag` then, the `If-Match` of the cut.
    #[serde(default)]
    pub etag: Option<String>,
    /// First date, in the series' zone, that leaves the original.
    pub boundary_day: NaiveDate,
    pub zone: String,
    pub all_day: bool,
    /// `recurrence` of the original once cut.
    pub cut: Value,
    /// Operation id: marks the new series and, with the cut, the original.
    pub marker: String,
    /// The original's `recurrence` then: unchanged, it still covers the tail.
    pub shape: Value,
    pub next: Option<Next>,
    /// The original's exceptions before the split, noted before the cut.
    #[serde(default)]
    pub head: Option<Changes>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Next {
    pub body: Value,
    pub id: Option<String>,
    pub shift: Shift,
    /// What the user changed on the opened occurrence.
    pub edited: Vec<String>,
    pub selected: Option<Selected>,
    /// The new series as this operation left it.
    #[serde(default)]
    pub owned: Option<String>,
}

/// A series' exceptions by their original date.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Changes {
    pub exceptions: Vec<(NaiveDate, Map<String, Value>)>,
    pub cancelled: Vec<NaiveDate>,
}

#[derive(Debug)]
pub(crate) enum PlanError {
    Remote(WriteError),
    Save(SaveError),
}

impl From<WriteError> for PlanError {
    fn from(error: WriteError) -> Self {
        Self::Remote(error)
    }
}

impl From<SaveError> for PlanError {
    fn from(error: SaveError) -> Self {
        Self::Save(error)
    }
}

fn invalid(key: &'static str) -> PlanError {
    PlanError::Save(SaveError::Validation(key))
}

/// An RFC 3339 instant, or Graph's `{dateTime, timeZone: UTC}`.
fn instant(value: &Value) -> Option<DateTime<Utc>> {
    if let Some(text) = value.as_str() {
        return DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|at| at.with_timezone(&Utc));
    }
    let text = value["dateTime"].as_str()?;
    chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|at| at.and_utc())
}

/// The series date of the instant `at`. An all-day date may arrive as UTC
/// midnight or as the zone's midnight.
fn day_of(at: DateTime<Utc>, all_day: bool, zone: Tz) -> NaiveDate {
    if all_day && at.time() == chrono::NaiveTime::MIN {
        at.date_naive()
    } else {
        local_day(at, false, zone)
    }
}

/// The series date an occurrence stands for.
fn date_of(event: &Value, all_day: bool, zone: Tz) -> Option<NaiveDate> {
    let at = instant(&event["originalStart"]).or_else(|| instant(&event["start"]))?;
    Some(day_of(at, all_day, zone))
}

fn number(value: &Value, or: i64) -> i64 {
    value.as_i64().filter(|number| *number > 0).unwrap_or(or)
}

fn weekday_set(pattern: &Value) -> Vec<usize> {
    pattern["daysOfWeek"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|name| {
            WEEKDAYS
                .iter()
                .position(|day| day.eq_ignore_ascii_case(name))
        })
        .collect()
}

fn month_days(date: NaiveDate) -> u32 {
    date.with_day(1)
        .and_then(|first| first.checked_add_months(Months::new(1)))
        .and_then(|next| next.pred_opt())
        .map_or(31, |last| last.day())
}

/// Whether Graph's `pattern`, starting at `start`, has an occurrence on `date`.
pub(crate) fn occurs(pattern: &Value, start: NaiveDate, date: NaiveDate) -> bool {
    let interval = number(&pattern["interval"], 1);
    let days = date.signed_duration_since(start).num_days();
    let months = i64::from(date.year() - start.year()) * 12 + i64::from(date.month())
        - i64::from(start.month());
    let years = i64::from(date.year() - start.year());
    let on_day = || {
        let wanted = number(&pattern["dayOfMonth"], i64::from(start.day()));
        i64::from(date.day()) == wanted.min(i64::from(month_days(date)))
    };
    let on_relative = || {
        let set = weekday_set(pattern);
        let matching: Vec<u32> = (1..=month_days(date))
            .filter(|day| {
                date.with_day(*day).is_some_and(|date| {
                    set.contains(&(date.weekday().num_days_from_monday() as usize))
                })
            })
            .collect();
        let day = match pattern["index"].as_str().unwrap_or("first") {
            "last" => matching.last(),
            "second" => matching.get(1),
            "third" => matching.get(2),
            "fourth" => matching.get(3),
            _ => matching.first(),
        };
        day == Some(&date.day())
    };
    let in_month =
        || i64::from(date.month()) == number(&pattern["month"], i64::from(start.month()));
    days >= 0
        && match pattern["type"].as_str().unwrap_or_default() {
            "daily" => days % interval == 0,
            "weekly" => {
                let first = pattern["firstDayOfWeek"]
                    .as_str()
                    .and_then(|name| {
                        WEEKDAYS
                            .iter()
                            .position(|day| day.eq_ignore_ascii_case(name))
                    })
                    .unwrap_or(6) as i64;
                let week_start = |date: NaiveDate| {
                    let into =
                        (i64::from(date.weekday().num_days_from_monday()) - first).rem_euclid(7);
                    date - Duration::days(into)
                };
                weekday_set(pattern).contains(&(date.weekday().num_days_from_monday() as usize))
                    && (week_start(date) - week_start(start)).num_days() / 7 % interval == 0
            }
            "absoluteMonthly" => months % interval == 0 && on_day(),
            "relativeMonthly" => months % interval == 0 && on_relative(),
            "absoluteYearly" => years % interval == 0 && in_month() && on_day(),
            "relativeYearly" => years % interval == 0 && in_month() && on_relative(),
            _ => false,
        }
}

/// `pattern` after the series' first date moved from `from` to `to`; `None`
/// when it cannot say the moved dates.
pub(crate) fn moved_pattern(pattern: &Value, from: NaiveDate, to: NaiveDate) -> Option<Value> {
    let days = to.signed_duration_since(from).num_days();
    let mut moved = pattern.clone();
    if days == 0 {
        return Some(moved);
    }
    match pattern["type"].as_str()? {
        "daily" => {}
        "weekly" => {
            let set = weekday_set(pattern);
            let next: Vec<usize> = if set.len() == 1 {
                vec![to.weekday().num_days_from_monday() as usize]
            } else if number(&pattern["interval"], 1) == 1 {
                let mut next: Vec<usize> = set
                    .iter()
                    .map(|day| (*day as i64 + days).rem_euclid(7) as usize)
                    .collect();
                next.sort_unstable();
                next
            } else {
                return None;
            };
            moved["daysOfWeek"] = json!(next.iter().map(|day| WEEKDAYS[*day]).collect::<Vec<_>>());
        }
        "absoluteMonthly" => moved["dayOfMonth"] = json!(to.day()),
        "absoluteYearly" => {
            moved["dayOfMonth"] = json!(to.day());
            moved["month"] = json!(to.month());
        }
        _ => return None,
    }
    Some(moved)
}

fn day_text(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

fn parse_day(value: &Value) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(value.as_str()?, "%Y-%m-%d").ok()
}

fn ended_before(recurrence: &Value, day: NaiveDate) -> bool {
    let range = &recurrence["range"];
    range["type"] == "endDate" && parse_day(&range["endDate"]).is_some_and(|end| end < day)
}

/// The new series' range: what is left of the old one from `boundary_day` on.
fn continued_range(
    recurrence: &Value,
    boundary_day: NaiveDate,
    first: NaiveDate,
    zone: &str,
) -> Option<Value> {
    let range = &recurrence["range"];
    let start = parse_day(&range["startDate"])?;
    if boundary_day.signed_duration_since(start).num_days() > MAX_SCAN_DAYS {
        return None;
    }
    let mut next = json!({
        "type": range["type"].clone(),
        "startDate": day_text(first),
        "recurrenceTimeZone": range["recurrenceTimeZone"].as_str().unwrap_or(zone),
    });
    match range["type"].as_str()? {
        "numbered" => {
            let used = start
                .iter_days()
                .take_while(|day| *day < boundary_day)
                .filter(|day| occurs(&recurrence["pattern"], start, *day))
                .count() as i64;
            let left = range["numberOfOccurrences"].as_i64()? - used;
            next["numberOfOccurrences"] = json!((left > 0).then_some(left)?);
        }
        "endDate" => {
            let end = parse_day(&range["endDate"])?;
            let moved = end.checked_add_signed(first.signed_duration_since(boundary_day))?;
            next["endDate"] = json!(day_text(moved));
        }
        _ => {}
    }
    Some(next)
}

fn guests(event: &Value) -> Vec<Value> {
    event["attendees"]
        .as_array()
        .into_iter()
        .flatten()
        .cloned()
        .map(|mut guest| {
            if let Some(guest) = guest.as_object_mut() {
                guest.remove("status");
            }
            guest
        })
        .collect()
}

/// What `exception` says differently from its series' `master`.
fn exception_patch(
    exception: &Value,
    master: &Value,
    all_day: bool,
    zone: Tz,
    skip: &[String],
) -> Map<String, Value> {
    let skipped = |key: &str| skip.iter().any(|own| own == key);
    let shown = |event: &Value, key: &str| match key {
        "body" => event["body"]["content"].clone(),
        "location" => event["location"]["displayName"].clone(),
        key => event[key].clone(),
    };
    let mut patch = Map::new();
    for key in OVERRIDABLE {
        if !skipped(key) && !exception[key].is_null() && shown(exception, key) != shown(master, key)
        {
            patch.insert(key.into(), exception[key].clone());
        }
    }
    if !exception["attendees"].is_null() && guests(exception) != guests(master) {
        patch.insert("attendees".into(), Value::Array(guests(exception)));
    }
    let span = |event: &Value| Some(instant(&event["end"])? - instant(&event["start"])?);
    let moved = match (
        instant(&exception["start"]),
        instant(&exception["originalStart"]),
    ) {
        (Some(start), Some(original)) => {
            if all_day {
                day_of(start, true, zone) != day_of(original, true, zone)
                    || span(exception) != span(master)
            } else {
                start != original || span(exception) != span(master)
            }
        }
        _ => false,
    };
    if moved && !skipped("time") {
        patch.insert("start".into(), exception["start"].clone());
        patch.insert("end".into(), exception["end"].clone());
    }
    patch
}

#[derive(Debug)]
pub(crate) enum ReadError {
    Remote(WriteError),
    /// Graph left out what a cut could destroy.
    Incomplete,
}

impl From<WriteError> for ReadError {
    fn from(error: WriteError) -> Self {
        Self::Remote(error)
    }
}

/// The series `master_id` with its exceptions and cancelled dates.
async fn series(events: &Events, master_id: &str) -> Result<Value, ReadError> {
    let master = events
        .get(
            &["events", master_id],
            &[("$select", SERIES), ("$expand", "exceptionOccurrences")],
        )
        .await?;
    let complete = |exception: &Value| {
        instant(&exception["originalStart"]).is_some()
            && instant(&exception["start"]).is_some()
            && instant(&exception["end"]).is_some()
            && exception["subject"].is_string()
    };
    let whole = master["cancelledOccurrences"].is_array()
        && master["exceptionOccurrences@odata.nextLink"].is_null()
        && master["exceptionOccurrences"]
            .as_array()
            .is_some_and(|exceptions| exceptions.iter().all(complete));
    if !whole {
        return Err(ReadError::Incomplete);
    }
    Ok(master)
}

fn cancelled_dates(master: &Value) -> Vec<NaiveDate> {
    master["cancelledOccurrences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| parse_day(&json!(id.as_str()?.rsplit('.').next()?)))
        .collect()
}

fn exceptions_of(master: &Value) -> impl Iterator<Item = &Value> {
    master["exceptionOccurrences"]
        .as_array()
        .into_iter()
        .flatten()
}

fn changes(master: &Value, all_day: bool, zone: Tz) -> Changes {
    Changes {
        exceptions: exceptions_of(master)
            .filter_map(|exception| {
                Some((
                    date_of(exception, all_day, zone)?,
                    exception_patch(exception, master, all_day, zone, &[]),
                ))
            })
            .collect(),
        cancelled: cancelled_dates(master),
    }
}

/// The whole state of a series, for telling whether it was touched.
fn state(master: &Value) -> String {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    let mut parts: Vec<String> = exceptions_of(master)
        .map(|exception| {
            format!(
                "{} {}",
                text(&exception["originalStart"]),
                text(&exception["changeKey"])
            )
        })
        .chain(cancelled_dates(master).into_iter().map(day_text))
        .collect();
    parts.sort();
    parts.insert(0, text(&master["changeKey"]));
    parts.join("\n")
}

/// Delete or patch the occurrence of `series_id` standing for `date`.
async fn apply(
    events: &Events,
    series_id: &str,
    date: NaiveDate,
    patch: Option<&Map<String, Value>>,
    all_day: bool,
    zone: Tz,
) -> Result<(), WriteError> {
    if patch.is_some_and(Map::is_empty) {
        return Ok(());
    }
    let from = format!("{}T00:00:00Z", day_text(date - Duration::days(1)));
    let to = format!("{}T00:00:00Z", day_text(date + Duration::days(2)));
    let instances = events
        .list(
            &["events", series_id, "instances"],
            &[
                ("startDateTime", &from),
                ("endDateTime", &to),
                ("$select", "id,type,start,originalStart"),
            ],
        )
        .await?;
    // A date past the series' end, or cancelled already, has nothing to change.
    let Some(id) = instances
        .iter()
        .find(|instance| date_of(instance, all_day, zone) == Some(date))
        .and_then(|instance| instance["id"].as_str())
    else {
        return Ok(());
    };
    match patch {
        None => events.delete(id).await,
        Some(patch) => events.patch(id, &Value::Object(patch.clone())).await,
    }
}

/// What one split at the occurrence `remote_id` has to do; `None` when that is
/// the series' first date. `edit` is `None` for a deletion.
#[allow(clippy::too_many_lines)]
pub(crate) async fn plan(
    events: &Events,
    existing: &CalendarEventEditState,
    remote_id: &str,
    edit: Option<&crate::calendar::Plan<'_>>,
) -> Result<Option<Plan>, PlanError> {
    let event = &existing.event;
    let occurrence = events
        .get(
            &["events", remote_id],
            &[(
                "$select",
                "id,type,seriesMasterId,originalStart,start,changeKey",
            )],
        )
        .await?;
    // A mirror row without a change key cannot prove it is current.
    if existing.remote_etag.is_none()
        || occurrence["changeKey"].as_str() != existing.remote_etag.as_deref()
    {
        return Err(WriteError::Changed.into());
    }
    let master_id = occurrence["seriesMasterId"]
        .as_str()
        .ok_or_else(|| invalid(UNSUPPORTED))?
        .to_string();
    let master = events.get(&["events", &master_id], &[]).await?;
    let mapped =
        graph::mapped(&event.account_id, master.clone()).ok_or_else(|| invalid(UNSUPPORTED))?;
    if mapped.flags.read_only {
        return Err(invalid(READ_ONLY));
    }
    let recurrence = &master["recurrence"];
    let zone = match recurrence["range"]["recurrenceTimeZone"]
        .as_str()
        .or_else(|| master["originalStartTimeZone"].as_str())
        .and_then(crate::calendar::zones::iana)
    {
        Some(zone) => zone,
        None if mapped.all_day => chrono_tz::UTC,
        None => return Err(invalid(TIME_ZONE)),
    };
    let boundary_day =
        date_of(&occurrence, mapped.all_day, zone).ok_or_else(|| invalid(UNSUPPORTED))?;
    let range_start =
        parse_day(&recurrence["range"]["startDate"]).ok_or_else(|| invalid(UNSUPPORTED))?;
    // A mirror not read since an earlier cut must not split the series twice.
    if ended_before(recurrence, boundary_day) {
        return Err(WriteError::Changed.into());
    }
    if boundary_day.signed_duration_since(range_start).num_days() > MAX_SCAN_DAYS {
        return Err(invalid(UNSUPPORTED));
    }
    let first_date = range_start
        .iter_days()
        .take_while(|day| *day < boundary_day)
        .find(|day| occurs(&recurrence["pattern"], range_start, *day));
    if first_date.is_none() {
        return Ok(None);
    }
    let last_kept = boundary_day
        .pred_opt()
        .ok_or_else(|| invalid(UNSUPPORTED))?;
    let cut = json!({
        "pattern": recurrence["pattern"].clone(),
        "range": {
            "type": "endDate",
            "startDate": day_text(range_start),
            "endDate": day_text(last_kept),
            "recurrenceTimeZone": recurrence["range"]["recurrenceTimeZone"]
                .as_str()
                .unwrap_or(zone.name()),
        },
    });
    // A series whose exceptions cannot be read is not touched at all.
    series(events, &master_id)
        .await
        .map_err(|error| match error {
            ReadError::Remote(error) => PlanError::Remote(error),
            ReadError::Incomplete => invalid(UNSUPPORTED),
        })?;
    // Every guarded write names a version: without one nothing is cut.
    let present = |key: &str| {
        master[key]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (version, etag) = present("changeKey")
        .zip(present("@odata.etag"))
        .ok_or_else(|| invalid(UNSUPPORTED))?;
    let marker = uuid::Uuid::new_v4().to_string();
    let next = match edit {
        None => None,
        Some(edit) => {
            let day = event.all_day == 1;
            let shown = (
                crate::calendar::parse_calendar_time(&event.starts_at, day)?,
                crate::calendar::parse_calendar_time(&event.ends_at, day)?,
            );
            let master_start =
                crate::calendar::parse_calendar_time(&mapped.starts_at, mapped.all_day)?;
            let master_end = crate::calendar::parse_calendar_time(&mapped.ends_at, mapped.all_day)?;
            let boundary = if mapped.all_day {
                boundary_day.and_hms_opt(0, 0, 0).map(|at| at.and_utc())
            } else {
                instant(&occurrence["originalStart"]).or_else(|| instant(&occurrence["start"]))
            }
            .ok_or_else(|| invalid(UNSUPPORTED))?;
            let shift = Shift::of(
                boundary,
                master_end - master_start,
                mapped.all_day,
                zone,
                &Moved {
                    edit: &Shown {
                        shown,
                        edited: (edit.starts_at, edit.ends_at),
                    },
                    shown_all_day: day,
                    edited_all_day: edit.input.all_day,
                },
            )?;
            let own = Values::of(event);
            let kept = carried(
                edit,
                &own,
                &Values {
                    title: mapped.title.clone(),
                    description: mapped.description.clone(),
                    location: mapped.location.clone(),
                    all_day: mapped.all_day,
                    reminders: reminders::from_json(mapped.reminders_json.as_deref())
                        .unwrap_or_default(),
                },
            );
            let text = |value: &Option<String>| {
                value
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_string()
            };
            let mut body = Map::new();
            for key in COPIED {
                if let Some(value) = master.get(key).filter(|value| !value.is_null()) {
                    body.insert(key.into(), value.clone());
                }
            }
            if !guests(&master).is_empty() {
                body.insert("attendees".into(), Value::Array(guests(&master)));
            }
            if kept.title != mapped.title {
                body.insert("subject".into(), json!(kept.title));
            }
            if text(&kept.description) != text(&mapped.description) {
                if mapped.flags.rich_description {
                    return Err(invalid(RICH_DESCRIPTION));
                }
                body.insert("body".into(), graph::text_body(kept.description.as_deref()));
            }
            if text(&kept.location) != text(&mapped.location) {
                body.remove("locations");
                body.insert(
                    "location".into(),
                    graph::location_json(kept.location.as_deref()),
                );
            }
            if let Some(minutes) = kept.reminders.as_deref() {
                if let Some(fields) = graph::reminder_json(minutes.first().copied()).as_object() {
                    body.extend(fields.clone());
                }
            }
            let zone_option = Some(zone);
            body.insert(
                "start".into(),
                graph::time_json(shift.start, shift.all_day, zone_option),
            );
            body.insert(
                "end".into(),
                graph::time_json(shift.end, shift.all_day, zone_option),
            );
            body.insert("isAllDay".into(), json!(shift.all_day));
            let first = local_day(shift.start, shift.all_day, zone);
            let continued = match edit.rule.as_ref() {
                Some(rule) => rule.graph(first, zone.name()),
                None => json!({
                    "pattern": moved_pattern(&recurrence["pattern"], boundary_day, first)
                        .ok_or_else(|| invalid(UNSUPPORTED))?,
                    "range": continued_range(recurrence, boundary_day, first, zone.name())
                        .ok_or_else(|| invalid(UNSUPPORTED))?,
                }),
            };
            body.insert("recurrence".into(), continued);
            body.insert("transactionId".into(), json!(marker));
            body.insert(
                "singleValueExtendedProperties".into(),
                json!([{ "id": MARKER, "value": marker }]),
            );
            let mut edited = Vec::new();
            let mut note = |changed: bool, keys: &[&str]| {
                if changed {
                    edited.extend(keys.iter().map(|key| (*key).to_string()));
                }
            };
            note(edit.title != own.title, &["subject"]);
            note(
                text(&edit.input.description) != text(&own.description),
                &["body"],
            );
            note(
                text(&edit.input.location) != text(&own.location),
                &["location"],
            );
            note(
                kept.reminders.is_some(),
                &["isReminderOn", "reminderMinutesBeforeStart"],
            );
            note(
                (edit.starts_at, edit.ends_at) != shown || edit.input.all_day != day,
                &["time"],
            );
            let selected = edited
                .iter()
                .any(|key| key == "time")
                .then(|| Selected::of((edit.starts_at, edit.ends_at), edit.input.all_day, &shift))
                .flatten();
            Some(Next {
                body: Value::Object(body),
                id: None,
                shift,
                edited,
                selected,
                owned: None,
            })
        }
    };
    Ok(Some(Plan {
        calendar_id: event
            .collection_href
            .clone()
            .ok_or_else(|| invalid("backend.errors.calendarRemoteUnavailable"))?,
        master_id,
        version: Some(version),
        etag: Some(etag),
        boundary_day,
        zone: zone.name().to_string(),
        all_day: mapped.all_day,
        cut,
        marker,
        shape: recurrence.clone(),
        next,
        head: None,
    }))
}

fn failure(error: WriteError) -> Failure {
    match error {
        WriteError::NotGranted => Failure::Later("calendar access missing".into()),
        WriteError::Changed | WriteError::Gone => Failure::Refused(CHANGED),
        WriteError::Forbidden => Failure::Refused(READ_ONLY),
        WriteError::Remote(error) if error.is_permanent() => {
            tracing::warn!(%error, "Graph refused a series split");
            Failure::Refused(WRITE_FAILED)
        }
        WriteError::Remote(error) => Failure::Later(error.to_string()),
    }
}

fn read_failure(error: ReadError) -> Failure {
    match error {
        ReadError::Remote(error) => failure(error),
        ReadError::Incomplete => Failure::Refused(WRITE_FAILED),
    }
}

fn marked(event: &Value, value: &str) -> bool {
    event["singleValueExtendedProperties"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|property| property["value"].as_str() == Some(value))
}

fn expanded(property: &str) -> String {
    format!("singleValueExtendedProperties($filter=id eq '{property}')")
}

fn text_of(value: &Value) -> &str {
    value.as_str().unwrap_or_default().trim()
}

/// A Graph date-time object as an instant; no zone means UTC.
fn moment(value: &Value) -> Option<DateTime<Utc>> {
    let naive =
        chrono::NaiveDateTime::parse_from_str(value["dateTime"].as_str()?, "%Y-%m-%dT%H:%M:%S%.f")
            .ok()?;
    match value["timeZone"]
        .as_str()
        .filter(|zone| !matches!(*zone, "UTC" | "Etc/UTC"))
    {
        None => Some(naive.and_utc()),
        Some(zone) => crate::calendar::zones::iana(zone)?
            .from_local_datetime(&naive)
            .earliest()
            .map(|at| at.with_timezone(&Utc)),
    }
}

fn addresses(attendees: &Value) -> Vec<String> {
    let mut found: Vec<String> = attendees
        .as_array()
        .into_iter()
        .flatten()
        .map(|guest| {
            guest["emailAddress"]["address"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase()
        })
        .collect();
    found.sort();
    found
}

/// Whether two values of the field `key` say the same; absent is empty.
fn same_value(key: &str, a: &Value, b: &Value) -> bool {
    match key {
        "start" | "end" => moment(a) == moment(b),
        "body" => text_of(&a["content"]) == text_of(&b["content"]),
        "location" => text_of(&a["displayName"]) == text_of(&b["displayName"]),
        "attendees" => addresses(a) == addresses(b),
        "categories" => {
            let sorted = |value: &Value| {
                let mut found: Vec<&str> = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                found.sort_unstable();
                found.into_iter().map(str::to_string).collect::<Vec<_>>()
            };
            sorted(a) == sorted(b)
        }
        "isReminderOn" | "isAllDay" => a.as_bool().unwrap_or(false) == b.as_bool().unwrap_or(false),
        "reminderMinutesBeforeStart" => a.as_i64() == b.as_i64(),
        _ => text_of(a) == text_of(b),
    }
}

/// Whether `event` still says what was sent: proof for an unanswered create.
/// Every field a person can edit is compared, not only the headline.
fn same_content(event: &Value, body: &Value) -> bool {
    const SENT: [&str; 4] = [
        "isReminderOn",
        "reminderMinutesBeforeStart",
        "showAs",
        "sensitivity",
    ];
    let range = |value: &Value, key: &str| value["recurrence"]["range"][key].clone();
    let pattern = |value: &Value, key: &str| value["recurrence"]["pattern"][key].clone();
    [
        "subject",
        "body",
        "location",
        "attendees",
        "start",
        "end",
        "isAllDay",
    ]
    .iter()
    .all(|key| same_value(key, &event[*key], &body[*key]))
        && ["categories", "importance"]
            .iter()
            .chain(SENT.iter())
            .all(|key| body[*key].is_null() || same_value(key, &event[*key], &body[*key]))
        && ["type", "startDate", "endDate", "numberOfOccurrences"]
            .iter()
            .all(|key| {
                body["recurrence"]["range"][key].is_null() || range(event, key) == range(body, key)
            })
        && ["type", "interval", "daysOfWeek", "dayOfMonth", "month"]
            .iter()
            .all(|key| {
                body["recurrence"]["pattern"][key].is_null()
                    || pattern(event, key) == pattern(body, key)
            })
}

/// Whether the recurrence ends the way this operation's cut writes it.
fn cut_as_planned(recurrence: &Value, plan: &Plan) -> bool {
    let range = &recurrence["range"];
    range["type"] == "endDate"
        && parse_day(&range["endDate"]) == plan.boundary_day.pred_opt()
        && range["startDate"] == plan.shape["range"]["startDate"]
        && recurrence["pattern"] == plan.shape["pattern"]
}

/// The split owning the series `remote_id` belongs to, among `rows`.
pub(super) async fn locking_split(
    pool: &SqlitePool,
    account_id: &str,
    remote_id: &str,
    rows: &[SeriesSplitRow],
) -> Result<Option<String>, WriteError> {
    let events = Events::connect(pool, account_id).await?;
    let event = match events
        .get(
            &["events", remote_id],
            &[("$select", "id,type,seriesMasterId")],
        )
        .await
    {
        Ok(event) => event,
        // The write that follows says so itself.
        Err(WriteError::Gone) => return Ok(None),
        Err(error) => return Err(error),
    };
    let master = event["seriesMasterId"].as_str().unwrap_or(remote_id);
    if let Some(row) = rows
        .iter()
        .find(|row| row.master_ref == master || row.next_ref.as_deref() == Some(master))
    {
        return Ok(Some(row.id.clone()));
    }
    // A new series whose id was never answered is known by its mark.
    let unnamed: Vec<_> = rows
        .iter()
        .filter(|row| row.next_ref.is_none() && row.next_seen != "none")
        .collect();
    if unnamed.is_empty() {
        return Ok(None);
    }
    let series = events
        .get(
            &["events", master],
            &[("$select", "id"), ("$expand", &expanded(MARKER))],
        )
        .await?;
    Ok(unnamed
        .iter()
        .find(|row| marked(&series, &row.id))
        .map(|row| row.id.clone()))
}

pub(crate) struct Remote {
    events: Events,
    pub plan: Plan,
}

impl Remote {
    pub async fn connect(pool: &SqlitePool, account_id: &str, plan: Plan) -> Result<Self, Failure> {
        let events = Events::connect(pool, account_id).await.map_err(failure)?;
        Ok(Self { events, plan })
    }

    fn zone(&self) -> Tz {
        self.plan.zone.parse().unwrap_or(chrono_tz::UTC)
    }

    /// The event, `None` once it is deleted.
    async fn find(&self, id: &str, query: &[(&str, &str)]) -> Result<Option<Value>, Failure> {
        match self.events.get(&["events", id], query).await {
            Ok(event) => Ok(Some(event)),
            Err(WriteError::Gone) => Ok(None),
            Err(error) => Err(failure(error)),
        }
    }

    /// The new series, by its id or else by the marker it was created with.
    async fn new_series(&mut self) -> Result<Option<String>, Failure> {
        if let Some(id) = self.plan.next.as_ref().and_then(|next| next.id.clone()) {
            let found = self.find(&id, &[("$select", "id")]).await?;
            return Ok(found.map(|_| id));
        }
        let filter = format!(
            "singleValueExtendedProperties/Any(ep: ep/id eq '{MARKER}' and ep/value eq '{}')",
            self.plan.marker
        );
        let found = self
            .events
            .list(
                &["calendars", &self.plan.calendar_id, "events"],
                &[("$filter", &filter), ("$select", "id")],
            )
            .await
            .map_err(failure)?;
        let id = found
            .first()
            .and_then(|event| event["id"].as_str())
            .map(str::to_string);
        if let Some(next) = self.plan.next.as_mut() {
            next.id.clone_from(&id);
        }
        Ok(id)
    }

    pub async fn original(&mut self) -> Result<Original, Failure> {
        let query = [
            ("$select", "id,changeKey,type,recurrence"),
            ("$expand", &expanded(CUT_MARKER)),
        ];
        let Some(master) = self.find(&self.plan.master_id, &query).await? else {
            return Ok(Original::Gone);
        };
        if ended_before(&master["recurrence"], self.plan.boundary_day) {
            let ours = marked(&master, &self.plan.marker)
                && cut_as_planned(&master["recurrence"], &self.plan);
            return Ok(if ours {
                Original::Cut
            } else {
                Original::CutElsewhere
            });
        }
        let planned = self
            .plan
            .version
            .as_deref()
            .filter(|version| !version.is_empty());
        let current = master["changeKey"].as_str().filter(|key| !key.is_empty());
        Ok(if planned.is_some() && current == planned {
            Original::Intact
        } else {
            Original::Changed {
                covers: master["recurrence"] == self.plan.shape,
            }
        })
    }

    async fn snapshot(&self, id: &str) -> Result<String, Failure> {
        series(&self.events, id)
            .await
            .map(|master| state(&master))
            .map_err(read_failure)
    }

    pub async fn continuation(&mut self) -> Result<Continuation, Failure> {
        let Some(id) = self.new_series().await? else {
            return Ok(Continuation::Absent);
        };
        let owned = self.plan.next.as_ref().and_then(|next| next.owned.clone());
        let Some(owned) = owned else {
            return Ok(Continuation::Changed);
        };
        Ok(if self.snapshot(&id).await? == owned {
            Continuation::Ours
        } else {
            Continuation::Changed
        })
    }

    pub async fn create(&mut self) -> Result<(), Failure> {
        let Some(next) = self.plan.next.clone() else {
            return Ok(());
        };
        let id = match self.new_series().await? {
            Some(id) => {
                let known = match &next.owned {
                    Some(owned) => self.snapshot(&id).await? == *owned,
                    None => self.adoptable(&id, &next).await?,
                };
                if !known {
                    return Err(Failure::Unproven("the new series was changed"));
                }
                id
            }
            // Ours, and deleted since: it is not brought back.
            None if next.id.is_some() => return Err(Failure::Refused(CHANGED)),
            None => {
                let created = self
                    .events
                    .post(&["calendars", &self.plan.calendar_id, "events"], &next.body)
                    .await
                    .map_err(failure)?;
                let id = created["id"]
                    .as_str()
                    .ok_or_else(|| Failure::Later("Graph returned no event id".into()))?
                    .to_string();
                if let Some(next) = self.plan.next.as_mut() {
                    next.id = Some(id.clone());
                }
                id
            }
        };
        if let Some(next) = self.plan.next.as_mut() {
            next.owned = None;
        }
        let carried = self.carry_exceptions(&id, &next).await;
        let owned = self.snapshot(&id).await.map(|state| {
            if let Some(next) = self.plan.next.as_mut() {
                next.owned = Some(state);
            }
        });
        carried.and(owned)
    }

    /// What every date of the original that concerns the new series has to
    /// become there, named by the new series' dates: cancelled, or changed.
    fn intended(
        &self,
        next: &Next,
        master: &Value,
    ) -> (Vec<NaiveDate>, Vec<(NaiveDate, Map<String, Value>)>) {
        let (zone, all_day) = (self.zone(), self.plan.all_day);
        let from = self.plan.boundary_day;
        let target = |date: NaiveDate| date + Duration::days(next.shift.days());
        let cancelled = cancelled_dates(master)
            .into_iter()
            .filter(|date| *date >= from)
            .map(target)
            .collect();
        let mut patches: Vec<(NaiveDate, Map<String, Value>)> = exceptions_of(master)
            .filter_map(|exception| {
                let date = date_of(exception, all_day, zone).filter(|date| *date >= from)?;
                let skip: &[String] = if date == from { &next.edited } else { &[] };
                Some((
                    date,
                    exception_patch(exception, master, all_day, zone, skip),
                ))
            })
            .collect();
        if let Some(selected) = &next.selected {
            if !patches.iter().any(|(date, _)| *date == from) {
                patches.push((from, Map::new()));
            }
            for (date, patch) in &mut patches {
                if *date == from {
                    let at = |at| graph::time_json(at, selected.all_day, Some(zone));
                    patch.insert("start".into(), at(selected.start));
                    patch.insert("end".into(), at(selected.end));
                }
            }
        }
        (
            cancelled,
            patches
                .into_iter()
                .map(|(date, patch)| (target(date), patch))
                .collect(),
        )
    }

    /// Whether a series found under the marker is the one this operation
    /// sent: every field a person can edit, and every exception it already
    /// has, must be what the plan would have written.
    async fn adoptable(&self, id: &str, next: &Next) -> Result<bool, Failure> {
        let Some(event) = self.find(id, &[("$select", SERIES)]).await? else {
            return Ok(false);
        };
        if !same_content(&event, &next.body) {
            return Ok(false);
        }
        let master = series(&self.events, &self.plan.master_id)
            .await
            .map_err(read_failure)?;
        let mine = series(&self.events, id).await.map_err(read_failure)?;
        let (cancelled, patches) = self.intended(next, &master);
        let (zone, all_day) = (self.zone(), next.shift.all_day);
        if cancelled_dates(&mine)
            .iter()
            .any(|date| !cancelled.contains(date))
        {
            return Ok(false);
        }
        let matching = exceptions_of(&mine).all(|exception| {
            date_of(exception, all_day, zone)
                .and_then(|date| patches.iter().find(|(own, _)| *own == date))
                .is_some_and(|(_, patch)| {
                    patch
                        .iter()
                        .all(|(key, value)| same_value(key, &exception[key.as_str()], value))
                })
        });
        Ok(matching)
    }

    async fn carry_exceptions(&self, id: &str, next: &Next) -> Result<(), Failure> {
        let zone = self.zone();
        let master = series(&self.events, &self.plan.master_id)
            .await
            .map_err(read_failure)?;
        let new_all_day = next.shift.all_day;
        let (cancelled, patches) = self.intended(next, &master);
        for date in cancelled {
            apply(&self.events, id, date, None, new_all_day, zone)
                .await
                .map_err(failure)?;
        }
        for (date, patch) in patches {
            apply(&self.events, id, date, Some(&patch), new_all_day, zone)
                .await
                .map_err(failure)?;
        }
        Ok(())
    }

    /// Exchange may reset a series' exceptions when its range changes.
    pub async fn before_cut(&mut self) -> Result<(), Failure> {
        let master = series(&self.events, &self.plan.master_id)
            .await
            .map_err(read_failure)?;
        let mut head = changes(&master, self.plan.all_day, self.zone());
        let until = self.plan.boundary_day;
        head.cancelled.retain(|date| *date < until);
        head.exceptions.retain(|(date, _)| *date < until);
        self.plan.head = Some(head);
        Ok(())
    }

    pub async fn cut(&mut self) -> Result<(), Failure> {
        if self.original().await? != Original::Intact {
            return Err(Failure::Refused(CHANGED));
        }
        let etag = self
            .plan
            .etag
            .as_deref()
            .filter(|etag| !etag.is_empty())
            .ok_or(Failure::Unproven("the server names no version"))?;
        self.events
            .patch_matching(
                &self.plan.master_id,
                etag,
                &json!({
                    "recurrence": self.plan.cut,
                    "singleValueExtendedProperties": [
                        { "id": CUT_MARKER, "value": self.plan.marker },
                    ],
                }),
            )
            .await
            .map_err(|error| match error {
                // Whether Graph enforces If-Match on events is not verified:
                // a refusal is shown, not read as "somebody else was first".
                WriteError::Changed => Failure::Unproven("the original changed under the cut"),
                error => failure(error),
            })
    }

    async fn head_now(&self) -> Result<Changes, Failure> {
        series(&self.events, &self.plan.master_id)
            .await
            .map(|master| changes(&master, self.plan.all_day, self.zone()))
            .map_err(read_failure)
    }

    /// Put back what the cut took from the dates before the split.
    pub async fn finish(&mut self) -> Result<(), Failure> {
        let Some(head) = &self.plan.head else {
            return Ok(());
        };
        let (zone, all_day, master_id) = (self.zone(), self.plan.all_day, &self.plan.master_id);
        // Deleted elsewhere after the cut: nothing left to put back.
        if self.find(master_id, &[("$select", "id")]).await?.is_none() {
            return Ok(());
        }
        let now = self.head_now().await?;
        for date in &head.cancelled {
            if !now.cancelled.contains(date) {
                apply(&self.events, master_id, *date, None, all_day, zone)
                    .await
                    .map_err(failure)?;
            }
        }
        let present = |changes: &Changes, date: &NaiveDate| {
            changes.exceptions.iter().any(|(own, _)| own == date)
        };
        for (date, patch) in &head.exceptions {
            if !present(&now, date) {
                apply(&self.events, master_id, *date, Some(patch), all_day, zone)
                    .await
                    .map_err(failure)?;
            }
        }
        let after = self.head_now().await?;
        // Each restored exception is read back and must say what was saved.
        let said = |date: &NaiveDate, patch: &Map<String, Value>| {
            after
                .exceptions
                .iter()
                .find(|(own, _)| own == date)
                .is_some_and(|(_, found)| {
                    patch.iter().all(|(key, value)| {
                        found
                            .get(key)
                            .is_some_and(|got| same_value(key, got, value))
                    }) && found.len() == patch.len()
                })
        };
        let restored = head
            .cancelled
            .iter()
            .all(|date| after.cancelled.contains(date))
            && head
                .exceptions
                .iter()
                .all(|(date, patch)| patch.is_empty() || said(date, patch));
        if !restored {
            return Err(Failure::Unproven("earlier exceptions were not restored"));
        }
        Ok(())
    }

    pub async fn discard(&mut self) -> Result<(), Failure> {
        match self.continuation().await? {
            Continuation::Absent => Ok(()),
            Continuation::Changed => Err(Failure::Unproven("the new series was changed")),
            Continuation::Ours => match self.new_series().await? {
                Some(id) => {
                    let mine = series(&self.events, &id).await.map_err(read_failure)?;
                    let etag = mine["@odata.etag"]
                        .as_str()
                        .filter(|etag| !etag.is_empty())
                        .ok_or(Failure::Unproven("the server names no version"))?;
                    match self.events.delete_matching(&id, etag).await {
                        Ok(()) | Err(WriteError::Gone) => Ok(()),
                        Err(WriteError::Changed) => Err(Failure::Unproven(
                            "the new series changed under the removal",
                        )),
                        Err(error) => Err(failure(error)),
                    }
                }
                None => Ok(()),
            },
        }
    }

    pub async fn refresh_mirror(&mut self, pool: &SqlitePool, account_id: &str) {
        if let Err(error) = graph::sync_account(pool, account_id).await {
            tracing::warn!(%error, account_id, "Outlook calendar resync after a split failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_count_is_not_scanned_past_the_cap() {
        let recurrence = json!({
            "pattern": { "type": "daily", "interval": 1 },
            "range": { "type": "numbered", "startDate": "1400-01-01", "numberOfOccurrences": 900_000 },
        });
        let day = |text: &str| NaiveDate::parse_from_str(text, "%Y-%m-%d").unwrap();
        assert!(
            continued_range(&recurrence, day("2026-01-01"), day("2026-01-01"), "UTC").is_none()
        );
        let near = json!({
            "pattern": { "type": "daily", "interval": 1 },
            "range": { "type": "numbered", "startDate": "2026-01-01", "numberOfOccurrences": 20 },
        });
        let range = continued_range(&near, day("2026-01-11"), day("2026-01-11"), "UTC").unwrap();
        assert_eq!(range["numberOfOccurrences"], 10);
    }
}
