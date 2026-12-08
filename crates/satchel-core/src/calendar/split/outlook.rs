//! A split on Microsoft Graph. Graph assigns the new series' id, so the series
//! carries a marker: a retry adopts only an event that proves it is ours.
use chrono::{DateTime, Datelike, Duration, Months, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::SqlitePool;

use super::times::{local_day, Moved, Shift};
use super::{Failure, Original, READ_ONLY, RICH_DESCRIPTION, WRITE_FAILED};
use crate::calendar::{carried, reminders, SaveError, Shown, Values};
use crate::db::calendar::CalendarEventEditState;
use crate::providers::outlook::calendar::{self as graph, Events, WriteError};

const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
const TIME_ZONE: &str = "backend.errors.calendarTimeZoneInvalid";
const CHANGED: &str = "backend.errors.outlookEventChangedRemotely";
/// Extended property naming the split that made a series.
const MARKER: &str = "String {8f1e2c7a-5b0d-4a2e-9c3f-1d6a7b4e9f10} Name SatchelSeriesSplit";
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
    /// First date, in the series' zone, that leaves the original.
    pub boundary_day: NaiveDate,
    pub zone: String,
    pub all_day: bool,
    /// `recurrence` of the original once cut.
    pub cut: Value,
    pub marker: String,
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

/// The series date an occurrence stands for. All-day starts may arrive as the
/// zone's midnight in UTC, so they round to the nearest date.
fn date_of(event: &Value, all_day: bool, zone: Tz) -> Option<NaiveDate> {
    let at = instant(&event["originalStart"]).or_else(|| instant(&event["start"]))?;
    Some(if all_day {
        (at + Duration::hours(12)).date_naive()
    } else {
        local_day(at, false, zone)
    })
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
                (start - original).num_hours().abs() > 12 || span(exception) != span(master)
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

/// The exceptions and cancelled dates of the series `master`.
async fn changes(
    events: &Events,
    master_id: &str,
    all_day: bool,
    zone: Tz,
) -> Result<(Changes, Value), WriteError> {
    let master = events
        .get(
            &["events", master_id],
            &[("$expand", "exceptionOccurrences")],
        )
        .await?;
    let cancelled = events
        .get(
            &["events", master_id],
            &[("$select", "id,cancelledOccurrences")],
        )
        .await?;
    let cancelled = cancelled["cancelledOccurrences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| parse_day(&json!(id.as_str()?.rsplit('.').next()?)))
        .collect();
    let exceptions = master["exceptionOccurrences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|exception| {
            Some((
                date_of(exception, all_day, zone)?,
                exception_patch(exception, &master, all_day, &[]),
            ))
        })
        .collect();
    Ok((
        Changes {
            exceptions,
            cancelled,
        },
        master,
    ))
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
            Some(Next {
                body: Value::Object(body),
                id: None,
                shift,
                edited,
            })
        }
    };
    Ok(Some(Plan {
        calendar_id: event
            .collection_href
            .clone()
            .ok_or_else(|| invalid("backend.errors.calendarRemoteUnavailable"))?,
        master_id,
        version: master["changeKey"].as_str().map(str::to_string),
        boundary_day,
        zone: zone.name().to_string(),
        all_day: mapped.all_day,
        cut,
        marker,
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

    /// The event's version and recurrence, `None` once it is deleted.
    async fn find(&self, id: &str) -> Result<Option<Value>, Failure> {
        match self
            .events
            .get(
                &["events", id],
                &[("$select", "id,changeKey,type,recurrence")],
            )
            .await
        {
            Ok(event) => Ok(Some(event)),
            Err(WriteError::Gone) => Ok(None),
            Err(error) => Err(failure(error)),
        }
    }

    /// The new series, by its id or else by the marker it was created with.
    async fn new_series(&mut self) -> Result<Option<String>, Failure> {
        if let Some(id) = self.plan.next.as_ref().and_then(|next| next.id.clone()) {
            return Ok(self.find(&id).await?.map(|_| id));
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
        let Some(master) = self.find(&self.plan.master_id).await? else {
            return Ok(Original::Gone);
        };
        let cut = ended_before(&master["recurrence"], self.plan.boundary_day);
        Ok(if cut {
            Original::Cut
        } else if master["changeKey"].as_str() == self.plan.version.as_deref() {
            Original::Intact
        } else {
            Original::Changed
        })
    }

    pub async fn created(&mut self) -> Result<bool, Failure> {
        Ok(self.new_series().await?.is_some())
    }

    pub async fn create(&mut self) -> Result<(), Failure> {
        let Some(next) = self.plan.next.clone() else {
            return Ok(());
        };
        let id = match self.new_series().await? {
            Some(id) => id,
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
        self.carry_exceptions(&id, &next).await.map_err(failure)
    }

    async fn carry_exceptions(&self, id: &str, next: &Next) -> Result<(), WriteError> {
        let zone = self.zone();
        let all_day = self.plan.all_day;
        let (changes, master) = changes(&self.events, &self.plan.master_id, all_day, zone).await?;
        let from = self.plan.boundary_day;
        let target = |date: NaiveDate| date + Duration::days(next.shift.days());
        let new_all_day = next.shift.all_day;
        for date in changes.cancelled.iter().filter(|date| **date >= from) {
            apply(&self.events, id, target(*date), None, new_all_day, zone).await?;
        }
        for exception in master["exceptionOccurrences"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let Some(date) = date_of(exception, all_day, zone).filter(|date| *date >= from) else {
                continue;
            };
            let skip: &[String] = if date == from { &next.edited } else { &[] };
            let patch = exception_patch(exception, &master, all_day, skip);
            apply(
                &self.events,
                id,
                target(date),
                Some(&patch),
                new_all_day,
                zone,
            )
            .await?;
        }
        Ok(())
    }

    /// Exchange may reset a series' exceptions when its range changes.
    pub async fn before_cut(&mut self) -> Result<(), Failure> {
        let (mut head, _) = changes(
            &self.events,
            &self.plan.master_id,
            self.plan.all_day,
            self.zone(),
        )
        .await
        .map_err(failure)?;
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
        self.events
            .patch(
                &self.plan.master_id,
                &json!({ "recurrence": self.plan.cut }),
            )
            .await
            .map_err(failure)
    }

    /// Put back what the cut took from the dates before the split.
    pub async fn finish(&mut self) -> Result<(), Failure> {
        let Some(head) = &self.plan.head else {
            return Ok(());
        };
        let (zone, all_day, master_id) = (self.zone(), self.plan.all_day, &self.plan.master_id);
        let (now, _) = changes(&self.events, master_id, all_day, zone)
            .await
            .map_err(failure)?;
        for date in &head.cancelled {
            if !now.cancelled.contains(date) {
                apply(&self.events, master_id, *date, None, all_day, zone)
                    .await
                    .map_err(failure)?;
            }
        }
        for (date, patch) in &head.exceptions {
            if !now.exceptions.iter().any(|(present, _)| present == date) {
                apply(&self.events, master_id, *date, Some(patch), all_day, zone)
                    .await
                    .map_err(failure)?;
            }
        }
        Ok(())
    }

    pub async fn discard(&mut self) -> Result<(), Failure> {
        match self.new_series().await? {
            Some(id) => self.events.delete(&id).await.map_err(failure),
            None => Ok(()),
        }
    }

    pub async fn refresh_mirror(&mut self, pool: &SqlitePool, account_id: &str) {
        if let Err(error) = graph::sync_account(pool, account_id).await {
            tracing::warn!(%error, account_id, "Outlook calendar resync after a split failed");
        }
    }
}
