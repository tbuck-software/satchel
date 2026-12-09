//! A split on Google Calendar: the new series is inserted under an id chosen
//! here, and the cut original is marked with the operation id.
use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::SqlitePool;

use super::times::{
    cut_rule, ends_just_before, local_day, rule_ends_before, Moved, Selected, Shift,
};
use super::{
    moved_rule, Continuation, Failure, Original, READ_ONLY, RICH_DESCRIPTION, WRITE_FAILED,
};
use crate::calendar::{carried, ics_series, reminders, SaveError, Shown, Values};
use crate::db::calendar::CalendarEventEditState;
use crate::providers::google_calendar::write::{self as api, Session, WriteError};

const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
const TIME_ZONE: &str = "backend.errors.calendarTimeZoneInvalid";
const CHANGED: &str = "backend.errors.googleEventChangedRemotely";
/// Private extended property naming the operation that cut a series.
const MARKER: &str = "satchelSplit";
/// What the new series takes over from the old one as it is.
const COPIED: [&str; 16] = [
    "summary",
    "description",
    "location",
    "colorId",
    "visibility",
    "transparency",
    "attendees",
    "reminders",
    "guestsCanInviteOthers",
    "guestsCanModify",
    "guestsCanSeeOtherGuests",
    "anyoneCanAddSelf",
    "attachments",
    "conferenceData",
    "extendedProperties",
    "source",
];
/// What an occurrence of the new series is held to: the overridable fields,
/// guests and times.
const MANAGED: [&str; 10] = [
    "summary",
    "description",
    "location",
    "colorId",
    "transparency",
    "visibility",
    "reminders",
    "attendees",
    "start",
    "end",
];
/// What an exception may say for itself.
const OVERRIDABLE: [&str; 7] = [
    "summary",
    "description",
    "location",
    "colorId",
    "transparency",
    "visibility",
    "reminders",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub calendar_id: String,
    pub master_id: String,
    pub uid: String,
    /// Operation id, written onto the original with the cut.
    pub op: String,
    /// The original's etag when the split was planned.
    pub version: Option<String>,
    /// The original's dates then: unchanged, it still covers the tail.
    pub shape: Value,
    /// Exceptions carried to the new series, by id, in the version carried.
    #[serde(default)]
    pub copied: BTreeMap<String, String>,
    pub boundary: DateTime<Utc>,
    pub notify: bool,
    /// `recurrence` of the original once cut.
    pub cut: Vec<String>,
    pub next: Option<Next>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Next {
    pub id: String,
    pub body: Value,
    pub shift: Shift,
    /// What the user changed on the opened occurrence; its own exception does
    /// not take these back.
    pub edited: Vec<String>,
    /// Left-out dates of the original from the split on.
    pub excluded: Vec<DateTime<Utc>>,
    pub selected: Option<Selected>,
    /// The new series as this operation left it.
    #[serde(default)]
    pub owned: Option<String>,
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

/// `start`, `end` or `originalStartTime`: the instant and whether it is a date.
fn time(value: &Value) -> Option<(DateTime<Utc>, bool)> {
    if let Some(date) = value["date"].as_str() {
        let date = NaiveDate::parse_from_str(date, "%Y-%m-%d").ok()?;
        return Some((date.and_hms_opt(0, 0, 0)?.and_utc(), true));
    }
    let at = DateTime::parse_from_rfc3339(value["dateTime"].as_str()?).ok()?;
    Some((at.with_timezone(&Utc), false))
}

fn rrule(event: &Value) -> Option<&str> {
    event["recurrence"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find_map(|line| line.strip_prefix("RRULE:"))
}

fn live(event: &Value) -> bool {
    event["status"].as_str() != Some("cancelled")
}

fn left_out(lines: &[&str], boundary: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    lines
        .iter()
        .filter(|line| line.starts_with("EXDATE"))
        .filter_map(|line| line.split_once(':'))
        .flat_map(|(header, values)| {
            let tzid = header
                .split(';')
                .find_map(|part| part.strip_prefix("TZID="))
                .map(str::to_string);
            values.split(',').filter_map(move |value| {
                let value = value.trim();
                let text = crate::email::calendar::normalize_ics_dt(
                    value,
                    tzid.as_deref(),
                    value.len() == 8,
                )?;
                DateTime::parse_from_rfc3339(&text)
                    .ok()
                    .map(|at| at.with_timezone(&Utc))
            })
        })
        .filter(|at| *at >= boundary)
        .collect()
}

/// What one split at the occurrence `event_id` has to do; `None` when that is
/// the series' first occurrence. `edit` is `None` for a deletion.
#[allow(clippy::too_many_lines)]
pub(crate) async fn plan(
    session: &Session,
    existing: &CalendarEventEditState,
    calendar_id: &str,
    event_id: &str,
    edit: Option<&crate::calendar::Plan<'_>>,
    notify: bool,
) -> Result<Option<Plan>, PlanError> {
    let event = &existing.event;
    let instance = session.get(calendar_id, event_id).await?;
    if existing
        .remote_etag
        .as_deref()
        .is_some_and(|etag| instance["etag"].as_str() != Some(etag))
    {
        return Err(WriteError::Changed.into());
    }
    let master_id = instance["recurringEventId"]
        .as_str()
        .ok_or_else(|| invalid(UNSUPPORTED))?
        .to_string();
    let (boundary, _) = time(&instance["originalStartTime"]).ok_or_else(|| invalid(UNSUPPORTED))?;
    let master = session.get(calendar_id, &master_id).await?;
    // Only the organizer's series may be cut: Google omits `self` when false.
    if master["organizer"]["self"].as_bool() != Some(true) {
        return Err(invalid(UNSUPPORTED));
    }
    let (master_start, all_day) = time(&master["start"]).ok_or_else(|| invalid(UNSUPPORTED))?;
    let (master_end, _) = time(&master["end"]).ok_or_else(|| invalid(UNSUPPORTED))?;
    if boundary <= master_start {
        return Ok(None);
    }
    // Every guarded write names a version: without one nothing is cut.
    let version = versioned(&master)
        .map(str::to_string)
        .ok_or_else(|| invalid(UNSUPPORTED))?;
    let lines: Vec<&str> = master["recurrence"]
        .as_array()
        .map(|lines| lines.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let rule = rrule(&master).ok_or_else(|| invalid(UNSUPPORTED))?;
    // A mirror not read since an earlier cut must not split the series twice.
    if !live(&instance) || rule_ends_before(rule, boundary) {
        return Err(WriteError::Changed.into());
    }
    if lines
        .iter()
        .any(|line| line.starts_with("RDATE") || line.starts_with("EXRULE"))
    {
        return Err(invalid(UNSUPPORTED));
    }
    let cut_line = cut_rule(&format!("RRULE:{rule}"), boundary, all_day)
        .ok_or_else(|| invalid(UNSUPPORTED))?;
    let cut = lines
        .iter()
        .map(|line| {
            if line.starts_with("RRULE:") {
                cut_line.clone()
            } else {
                (*line).to_string()
            }
        })
        .collect();
    let next = match edit {
        None => None,
        Some(edit) => {
            let zone = match master["start"]["timeZone"]
                .as_str()
                .and_then(crate::calendar::zones::iana)
            {
                Some(zone) => zone,
                None if all_day => chrono_tz::UTC,
                None => return Err(invalid(TIME_ZONE)),
            };
            let stored = reminders::from_json(event.reminders_json.as_deref()).unwrap_or_default();
            let mapped = api::written(
                &event.account_id,
                &master,
                calendar_id,
                &stored,
                session.own(),
            )?
            .event;
            let day = event.all_day == 1;
            let shown = (
                crate::calendar::parse_calendar_time(&event.starts_at, day)?,
                crate::calendar::parse_calendar_time(&event.ends_at, day)?,
            );
            let shift = Shift::of(
                boundary,
                master_end - master_start,
                all_day,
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
                if let Some(value) = master.get(key) {
                    body.insert(key.into(), value.clone());
                }
            }
            // An earlier cut's mark does not belong to the new series.
            if let Some(private) = body
                .get_mut("extendedProperties")
                .and_then(|properties| properties["private"].as_object_mut())
            {
                private.remove(MARKER);
            }
            if kept.title != mapped.title {
                body.insert("summary".into(), json!(kept.title));
            }
            if text(&kept.description) != text(&mapped.description) {
                if mapped.rich_description {
                    return Err(invalid(RICH_DESCRIPTION));
                }
                body.insert("description".into(), json!(text(&kept.description)));
            }
            if text(&kept.location) != text(&mapped.location) {
                body.insert("location".into(), json!(text(&kept.location)));
            }
            if let Some(minutes) = kept.reminders.as_deref() {
                body.insert("reminders".into(), reminders::google_reminders(minutes));
            }
            let continued = match edit.rrule() {
                Some(rule) => rule,
                None => {
                    // A COUNT carries on with what is left.
                    let spelling = if all_day {
                        ics_series::Spelling::Date
                    } else {
                        ics_series::Spelling::Zone(zone, zone.name().to_string())
                    };
                    let bare = format!(
                        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:count\r\n{}\r\nRRULE:{rule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
                        spelling.line("DTSTART", master_start)
                    );
                    let left = ics_series::continued_rule(&bare, "count", boundary)?;
                    moved_rule(&left, &shift).ok_or_else(|| invalid(UNSUPPORTED))?
                }
            };
            let id = api::new_event_id();
            body.insert("id".into(), json!(id));
            body.insert(
                "start".into(),
                api::time_json(shift.start, shift.all_day, zone),
            );
            body.insert("end".into(), api::time_json(shift.end, shift.all_day, zone));
            body.insert("recurrence".into(), json!([format!("RRULE:{continued}")]));
            let mut edited = Vec::new();
            let mut note = |changed: bool, key: &str| {
                if changed {
                    edited.push(key.to_string());
                }
            };
            note(edit.title != own.title, "summary");
            note(
                text(&edit.input.description) != text(&own.description),
                "description",
            );
            note(
                text(&edit.input.location) != text(&own.location),
                "location",
            );
            note(kept.reminders.is_some(), "reminders");
            note(
                (edit.starts_at, edit.ends_at) != shown || edit.input.all_day != day,
                "time",
            );
            let selected = edited
                .iter()
                .any(|key| key == "time")
                .then(|| Selected::of((edit.starts_at, edit.ends_at), edit.input.all_day, &shift))
                .flatten();
            Some(Next {
                id,
                body: Value::Object(body),
                shift,
                edited,
                excluded: left_out(&lines, boundary),
                selected,
                owned: None,
            })
        }
    };
    Ok(Some(Plan {
        calendar_id: calendar_id.to_string(),
        master_id,
        uid: event.uid.clone(),
        op: uuid::Uuid::new_v4().to_string(),
        version: Some(version),
        shape: shape(&master),
        copied: BTreeMap::new(),
        boundary,
        notify,
        cut,
        next,
    }))
}

fn failure(error: WriteError) -> Failure {
    match error {
        // Reconnecting the account lets it go on.
        WriteError::NotGranted => Failure::Later("write access missing".into()),
        WriteError::Changed | WriteError::Gone => Failure::Refused(CHANGED),
        WriteError::Forbidden => Failure::Refused(READ_ONLY),
        WriteError::Remote(error) => {
            let refused = error
                .rsplit_once("status ")
                .and_then(|(_, status)| status.trim().parse::<u16>().ok())
                .is_some_and(|status| {
                    (400..500).contains(&status) && ![408, 429].contains(&status)
                });
            if refused {
                tracing::warn!(%error, "google refused a series split");
                Failure::Refused(WRITE_FAILED)
            } else {
                Failure::Later(error)
            }
        }
    }
}

/// What an exception of the old series changes on the new series' occurrence.
fn exception_patch(exception: &Value, master: &Value, skip: &[String]) -> Map<String, Value> {
    let skipped = |key: &str| skip.iter().any(|own| own == key);
    let mut patch = Map::new();
    for key in OVERRIDABLE {
        if !skipped(key) && exception.get(key) != master.get(key) {
            patch.insert(
                key.into(),
                exception.get(key).cloned().unwrap_or(Value::Null),
            );
        }
    }
    if guests_of(&exception["attendees"]) != guests_of(&master["attendees"]) {
        patch.insert("attendees".into(), exception["attendees"].clone());
    }
    let span = |event: &Value| Some(time(&event["end"])?.0 - time(&event["start"])?.0);
    let moved = time(&exception["start"]) != time(&exception["originalStartTime"])
        || span(exception) != span(master);
    if moved && !skipped("time") {
        patch.insert("start".into(), exception["start"].clone());
        patch.insert("end".into(), exception["end"].clone());
    }
    patch
}

/// What makes a series reach the dates it reaches.
fn shape(master: &Value) -> Value {
    json!([master["recurrence"], master["start"]])
}

/// A version a conditional write can name.
fn versioned(event: &Value) -> Option<&str> {
    event["etag"].as_str().filter(|etag| !etag.is_empty())
}

fn guests_of(attendees: &Value) -> Vec<(String, String)> {
    let mut guests: Vec<(String, String)> = attendees
        .as_array()
        .into_iter()
        .flatten()
        .map(|guest| {
            (
                guest["email"]
                    .as_str()
                    .unwrap_or_default()
                    .to_ascii_lowercase(),
                guest["responseStatus"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            )
        })
        .collect();
    guests.sort();
    guests
}

fn reminders_of(reminders: &Value) -> (bool, Vec<(String, i64)>) {
    let mut overrides: Vec<(String, i64)> = reminders["overrides"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|own| {
            (
                own["method"].as_str().unwrap_or_default().to_string(),
                own["minutes"].as_i64().unwrap_or_default(),
            )
        })
        .collect();
    overrides.sort();
    (
        reminders["useDefault"].as_bool().unwrap_or(false),
        overrides,
    )
}

/// Whether two values of the field `key` say the same; absent is empty.
fn same_field(key: &str, a: &Value, b: &Value) -> bool {
    match key {
        "start" | "end" => time(a) == time(b),
        "attendees" => guests_of(a) == guests_of(b),
        "reminders" => reminders_of(a) == reminders_of(b),
        "recurrence" => a == b,
        _ => a.as_str().unwrap_or_default().trim() == b.as_str().unwrap_or_default().trim(),
    }
}

/// Whether `event` still says what was sent: proof for an unanswered insert.
/// Every field a person can edit is compared, not only the headline.
fn same_content(event: &Value, body: &Value) -> bool {
    const FLAGS: [&str; 7] = [
        "colorId",
        "visibility",
        "transparency",
        "guestsCanInviteOthers",
        "guestsCanModify",
        "guestsCanSeeOtherGuests",
        "anyoneCanAddSelf",
    ];
    [
        "summary",
        "description",
        "location",
        "attendees",
        "start",
        "end",
        "recurrence",
    ]
    .iter()
    .all(|key| same_field(key, &event[*key], &body[*key]))
        && FLAGS.iter().all(|key| match body.get(*key) {
            Some(sent) => event.get(*key) == Some(sent),
            // Left out: the server's own default is all that may stand there.
            None => event.get(*key).is_none_or(|own| own == &default_of(key)),
        })
        && match body.get("reminders") {
            Some(sent) => same_field("reminders", &event["reminders"], sent),
            None => {
                event["reminders"].is_null()
                    || same_field(
                        "reminders",
                        &event["reminders"],
                        &json!({ "useDefault": true }),
                    )
            }
        }
}

/// What Google fills in for a flag nobody set.
fn default_of(key: &str) -> Value {
    match key {
        "visibility" => json!("default"),
        "transparency" => json!("opaque"),
        "guestsCanInviteOthers" | "guestsCanSeeOtherGuests" => json!(true),
        "guestsCanModify" | "anyoneCanAddSelf" => json!(false),
        _ => Value::Null,
    }
}

/// How an occurrence of the new series should read: the patch where it has
/// one, else what the new series says. `None` for a field it cannot name.
fn desired(
    instance: &Value,
    patch: &Map<String, Value>,
    master: &Value,
    zone: chrono_tz::Tz,
) -> Map<String, Value> {
    let mut want = Map::new();
    for key in MANAGED {
        let value = match patch.get(key) {
            Some(value) => Some(value.clone()),
            None => match key {
                "start" => Some(instance["originalStartTime"].clone()),
                "end" => time(&instance["originalStartTime"])
                    .zip(time(&master["start"]).zip(time(&master["end"])))
                    .map(|((at, all_day), ((from, _), (to, _)))| {
                        api::time_json(at + (to - from), all_day, zone)
                    }),
                key => Some(master.get(key).cloned().unwrap_or(Value::Null)),
            },
        };
        if let Some(value) = value {
            want.insert(key.into(), value);
        }
    }
    want
}

/// Whether `instance` says what `want` says in every managed field.
fn says(instance: &Value, want: &Map<String, Value>) -> bool {
    want.iter()
        .all(|(key, value)| same_field(key, &instance[key.as_str()], value))
}

/// What the new series' occurrence at `at` takes over; `None` cancels it.
fn change_for(
    at: DateTime<Utc>,
    exception: Option<&Value>,
    master: &Value,
    next: &Next,
    boundary: DateTime<Utc>,
) -> Option<Map<String, Value>> {
    if exception.is_some_and(|exception| !live(exception)) {
        return None;
    }
    let skip: &[String] = if at == boundary { &next.edited } else { &[] };
    let mut patch = exception
        .map(|exception| exception_patch(exception, master, skip))
        .unwrap_or_default();
    if let Some(selected) = next.selected.as_ref().filter(|_| at == boundary) {
        let zone = next.shift.zone();
        patch.insert(
            "start".into(),
            api::time_json(selected.start, selected.all_day, zone),
        );
        patch.insert(
            "end".into(),
            api::time_json(selected.end, selected.all_day, zone),
        );
    }
    Some(patch)
}

fn version_of(event: &Value) -> (String, String) {
    let text = |key: &str| event[key].as_str().unwrap_or_default().to_string();
    (text("id"), text("etag"))
}

/// A failed write to one occurrence: it is read again and retried.
fn occurrence_failure(error: WriteError) -> Failure {
    match error {
        WriteError::Changed => Failure::Later("an occurrence changed meanwhile".into()),
        error => failure(error),
    }
}

pub(crate) struct Remote {
    session: Session,
    pub plan: Plan,
}

const UNVERSIONED: &str = "the server names no version";

impl Remote {
    pub async fn connect(pool: &SqlitePool, account_id: &str, plan: Plan) -> Result<Self, Failure> {
        let session = Session::connect(pool, account_id).await.map_err(failure)?;
        Ok(Self { session, plan })
    }

    /// The event, `None` once it is deleted.
    async fn find(&self, id: &str) -> Result<Option<Value>, Failure> {
        Ok(self.fetch(id).await?.filter(live))
    }

    /// The event, cancelled ones included; `None` once it is gone.
    async fn fetch(&self, id: &str) -> Result<Option<Value>, Failure> {
        match self.session.get(&self.plan.calendar_id, id).await {
            Ok(event) => Ok(Some(event)),
            Err(WriteError::Gone) => Ok(None),
            Err(error) => Err(failure(error)),
        }
    }

    pub async fn original(&mut self) -> Result<Original, Failure> {
        let Some(master) = self.find(&self.plan.master_id).await? else {
            return Ok(Original::Gone);
        };
        if rrule(&master).is_some_and(|rule| rule_ends_before(rule, self.plan.boundary)) {
            let marked = master["extendedProperties"]["private"][MARKER].as_str();
            let as_planned = rrule(&master)
                .is_some_and(|rule| ends_just_before(rule, self.plan.boundary))
                && master["recurrence"] == json!(self.plan.cut);
            return Ok(if marked == Some(self.plan.op.as_str()) && as_planned {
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
        Ok(if planned.is_some() && versioned(&master) == planned {
            Original::Intact
        } else {
            Original::Changed {
                covers: shape(&master) == self.plan.shape,
            }
        })
    }

    /// The exceptions of the series `series_id`, deleted ones included.
    async fn exceptions(&self, uid: &str, series_id: &str) -> Result<Vec<Value>, Failure> {
        let events = self
            .session
            .list(
                &self.plan.calendar_id,
                None,
                &[
                    ("iCalUID", uid),
                    ("showDeleted", "true"),
                    ("maxResults", "2500"),
                ],
            )
            .await
            .map_err(failure)?;
        Ok(events
            .into_iter()
            .filter(|event| event["recurringEventId"].as_str() == Some(series_id))
            .collect())
    }

    /// The new series' etag and its whole state, `None` while it is not there.
    async fn snapshot(&self, id: &str) -> Result<Option<(Option<String>, String)>, Failure> {
        let Some(master) = self.find(id).await? else {
            return Ok(None);
        };
        let mut parts: Vec<String> = self
            .exceptions(&uid_of(&master, id), id)
            .await?
            .iter()
            .map(|event| {
                let (id, etag) = version_of(event);
                format!("{id} {etag}")
            })
            .collect();
        parts.sort();
        let etag = versioned(&master).map(str::to_string);
        parts.insert(0, etag.clone().unwrap_or_default());
        Ok(Some((etag, parts.join("\n"))))
    }

    pub async fn continuation(&mut self) -> Result<Continuation, Failure> {
        let Some(next) = &self.plan.next else {
            return Ok(Continuation::Absent);
        };
        Ok(match self.snapshot(&next.id).await? {
            None => Continuation::Absent,
            Some((_, state)) if next.owned.as_ref() == Some(&state) => Continuation::Ours,
            Some(_) => Continuation::Changed,
        })
    }

    /// Note the new series as it is right after writing to it.
    async fn own(&mut self) -> Result<(), Failure> {
        let Some(id) = self.plan.next.as_ref().map(|next| next.id.clone()) else {
            return Ok(());
        };
        let state = self.snapshot(&id).await?.map(|(_, state)| state);
        if let Some(next) = self.plan.next.as_mut() {
            next.owned = state;
        }
        Ok(())
    }

    /// Whether a series found under the new id is the one this operation sent:
    /// every field a person can edit, and every exception it already has, must
    /// be what the plan would have written.
    async fn adoptable(&self, event: &Value, next: &Next) -> Result<bool, Failure> {
        if !same_content(event, &next.body) {
            return Ok(false);
        }
        let master = self.master().await?;
        let wanted = self.intended(next, &master).await?;
        for exception in self.exceptions(&uid_of(event, &next.id), &next.id).await? {
            let Some((at, _)) = time(&exception["originalStartTime"]) else {
                return Ok(false);
            };
            let Some((_, change)) = wanted.iter().find(|(own, _)| same_date(next, *own, at)) else {
                return Ok(false);
            };
            let matches = match change {
                None => !live(&exception),
                Some(patch) => {
                    live(&exception)
                        && says(
                            &exception,
                            &desired(&exception, patch, event, next.shift.zone()),
                        )
                }
            };
            if !matches {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub async fn create(&mut self) -> Result<(), Failure> {
        let Some(next) = self.plan.next.clone() else {
            return Ok(());
        };
        let calendar = self.plan.calendar_id.clone();
        let found = match self.session.get(&calendar, &next.id).await {
            Ok(event) if live(&event) => Some(event),
            // Ours, and deleted since: it is not brought back.
            Ok(_) => return Err(Failure::Refused(CHANGED)),
            Err(WriteError::Gone) => None,
            Err(error) => return Err(failure(error)),
        };
        match found {
            Some(event) => {
                let known = match &next.owned {
                    Some(owned) => self
                        .snapshot(&next.id)
                        .await?
                        .is_some_and(|(_, state)| state == *owned),
                    None => self.adoptable(&event, &next).await?,
                };
                if !known {
                    return Err(Failure::Unproven("the new series was changed"));
                }
            }
            None => {
                let updates = if self.plan.notify { "all" } else { "none" };
                let query = [
                    ("sendUpdates", updates),
                    ("conferenceDataVersion", "1"),
                    ("supportsAttachments", "true"),
                ];
                match self.session.insert(&calendar, &next.body, &query).await {
                    Ok(()) => {}
                    Err(WriteError::Remote(error)) if error.ends_with("status 409") => {
                        let taken = self.find(&next.id).await?;
                        let ours = match &taken {
                            Some(event) => self.adoptable(event, &next).await?,
                            None => false,
                        };
                        if !ours {
                            return Err(Failure::Unproven("the new series' id is taken"));
                        }
                    }
                    Err(error) => return Err(failure(error)),
                }
            }
        }
        if let Some(next) = self.plan.next.as_mut() {
            next.owned = None;
        }
        let carried = self.carry_exceptions(&next).await;
        let owned = self.own().await;
        carried.and(owned)
    }

    /// The original's exceptions from the split on.
    async fn tail(&self) -> Result<Vec<(DateTime<Utc>, Value)>, Failure> {
        Ok(self
            .exceptions(&self.plan.uid, &self.plan.master_id)
            .await?
            .into_iter()
            .filter_map(|event| Some((time(&event["originalStartTime"])?.0, event)))
            .filter(|(at, _)| *at >= self.plan.boundary)
            .collect())
    }

    async fn master(&self) -> Result<Value, Failure> {
        self.find(&self.plan.master_id)
            .await?
            .ok_or(Failure::Refused(CHANGED))
    }

    /// What every date of the original that concerns the new series has to
    /// become there: left out, or the changes it carries.
    async fn intended(
        &self,
        next: &Next,
        master: &Value,
    ) -> Result<Vec<(DateTime<Utc>, Option<Map<String, Value>>)>, Failure> {
        let boundary = self.plan.boundary;
        let mut wanted: Vec<(DateTime<Utc>, Option<Map<String, Value>>)> =
            next.excluded.iter().map(|at| (*at, None)).collect();
        let tail = self.tail().await?;
        if next.selected.is_some() && !tail.iter().any(|(at, _)| *at == boundary) {
            wanted.push((boundary, change_for(boundary, None, master, next, boundary)));
        }
        for (at, exception) in tail {
            wanted.push((at, change_for(at, Some(&exception), master, next, boundary)));
        }
        Ok(wanted)
    }

    /// Bring the new series' counterpart of the date `at` to what `change`
    /// says, then read it back: `None` cancels it, a patch overrides what it
    /// names and every other managed field falls back to the series.
    async fn carry(
        &self,
        next: &Next,
        series: &Value,
        at: DateTime<Utc>,
        change: Option<&Map<String, Value>>,
    ) -> Result<(), Failure> {
        let zone = next.shift.zone();
        let target = next.shift.apply(at);
        let original = if next.shift.all_day {
            local_day(target, true, zone).format("%Y-%m-%d").to_string()
        } else {
            target
                .with_timezone(&zone)
                .to_rfc3339_opts(SecondsFormat::Secs, false)
        };
        let calendar = &self.plan.calendar_id;
        let found = self
            .session
            .list(
                calendar,
                Some(&next.id),
                &[("originalStart", &original), ("showDeleted", "true")],
            )
            .await
            .map_err(failure)?;
        // A date past the new series' end has nothing to change.
        let Some(instance) = found.first() else {
            return Ok(());
        };
        let Some(id) = instance["id"].as_str() else {
            return Ok(());
        };
        let Some(patch) = change else {
            if !live(instance) {
                return Ok(());
            }
            let etag = versioned(instance).ok_or(Failure::Unproven(UNVERSIONED))?;
            self.session
                .delete(calendar, id, Some(etag), self.plan.notify)
                .await
                .map_err(occurrence_failure)?;
            return match self.fetch(id).await? {
                Some(after) if live(&after) => {
                    Err(Failure::Unproven("the occurrence is still there"))
                }
                _ => Ok(()),
            };
        };
        if !live(instance) {
            return Err(Failure::Unproven(
                "the occurrence is cancelled in the new series",
            ));
        }
        let want = desired(instance, patch, series, zone);
        let differing: Map<String, Value> = want
            .iter()
            .filter(|(key, value)| !same_field(key, &instance[key.as_str()], value))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if differing.is_empty() {
            return Ok(());
        }
        let etag = versioned(instance).ok_or(Failure::Unproven(UNVERSIONED))?;
        self.session
            .update(
                calendar,
                id,
                Some(etag),
                &Value::Object(differing),
                self.plan.notify,
            )
            .await
            .map_err(occurrence_failure)?;
        match self.find(id).await? {
            Some(after) if says(&after, &want) => Ok(()),
            _ => Err(Failure::Unproven(
                "the occurrence does not say what was written",
            )),
        }
    }

    async fn new_series(&self, next: &Next) -> Result<Value, Failure> {
        self.find(&next.id)
            .await?
            .ok_or(Failure::Unproven("the new series is gone"))
    }

    async fn carry_exceptions(&mut self, next: &Next) -> Result<(), Failure> {
        let master = self.master().await?;
        let series = self.new_series(next).await?;
        let boundary = self.plan.boundary;
        for at in &next.excluded {
            self.carry(next, &series, *at, None).await?;
        }
        let tail = self.tail().await?;
        if next.selected.is_some() && !tail.iter().any(|(at, _)| *at == boundary) {
            let change = change_for(boundary, None, &master, next, boundary);
            self.carry(next, &series, boundary, change.as_ref()).await?;
        }
        for (at, exception) in tail {
            let change = change_for(at, Some(&exception), &master, next, boundary);
            self.carry(next, &series, at, change.as_ref()).await?;
            // Only what was read back as matching counts as copied.
            let (id, etag) = version_of(&exception);
            self.plan.copied.insert(id, etag);
        }
        Ok(())
    }

    /// Carry again what changed on the original since it was copied.
    pub async fn before_cut(&mut self) -> Result<(), Failure> {
        let Some(next) = self.plan.next.clone() else {
            return Ok(());
        };
        let stale: Vec<_> = self
            .tail()
            .await?
            .into_iter()
            .filter(|(_, exception)| {
                let (id, etag) = version_of(exception);
                self.plan.copied.get(&id) != Some(&etag)
            })
            .collect();
        if stale.is_empty() {
            return Ok(());
        }
        let master = self.master().await?;
        let series = self.new_series(&next).await?;
        let mut carried = Ok(());
        for (at, exception) in stale {
            let change = change_for(at, Some(&exception), &master, &next, self.plan.boundary);
            carried = self.carry(&next, &series, at, change.as_ref()).await;
            if carried.is_err() {
                break;
            }
            let (id, etag) = version_of(&exception);
            self.plan.copied.insert(id, etag);
        }
        let owned = self.own().await;
        carried.and(owned)
    }

    pub async fn cut(&mut self) -> Result<(), Failure> {
        let version = self
            .plan
            .version
            .as_deref()
            .filter(|version| !version.is_empty())
            .ok_or(Failure::Unproven(UNVERSIONED))?;
        self.session
            .update(
                &self.plan.calendar_id,
                &self.plan.master_id,
                Some(version),
                &json!({
                    "recurrence": self.plan.cut,
                    "extendedProperties": { "private": { MARKER: self.plan.op } },
                }),
                self.plan.notify,
            )
            .await
            .map_err(failure)
    }

    /// Google may keep exceptions past the new end; they go, once the new
    /// series has their latest version. The caller has read the original as
    /// cut by this operation.
    pub async fn finish(&mut self) -> Result<(), Failure> {
        let next = self.plan.next.clone();
        for (at, exception) in self.tail().await? {
            if !live(&exception) {
                continue;
            }
            let (id, etag) = version_of(&exception);
            if let Some(next) = &next {
                if self.plan.copied.get(&id) != Some(&etag) {
                    let master = self.master().await?;
                    let series = self.new_series(next).await?;
                    let change =
                        change_for(at, Some(&exception), &master, next, self.plan.boundary);
                    self.carry(next, &series, at, change.as_ref()).await?;
                    self.plan.copied.insert(id.clone(), etag.clone());
                }
            }
            let version = versioned(&exception).ok_or(Failure::Unproven(UNVERSIONED))?;
            self.session
                .delete(&self.plan.calendar_id, &id, Some(version), false)
                .await
                .map_err(occurrence_failure)?;
        }
        if self.tail().await?.iter().any(|(_, left)| live(left)) {
            return Err(Failure::Unproven("exceptions remain past the cut"));
        }
        Ok(())
    }

    pub async fn discard(&mut self) -> Result<(), Failure> {
        let Some(next) = &self.plan.next else {
            return Ok(());
        };
        let Some((etag, state)) = self.snapshot(&next.id).await? else {
            return Ok(());
        };
        if next.owned.as_ref() != Some(&state) {
            return Err(Failure::Unproven("the new series was changed"));
        }
        let etag = etag
            .filter(|etag| !etag.is_empty())
            .ok_or(Failure::Unproven(UNVERSIONED))?;
        self.session
            .delete(
                &self.plan.calendar_id,
                &next.id,
                Some(&etag),
                self.plan.notify,
            )
            .await
            .map_err(failure)
    }

    pub async fn refresh_mirror(&mut self, pool: &SqlitePool, account_id: &str) {
        if let Err(error) = crate::providers::google_calendar::sync_account(pool, account_id).await
        {
            tracing::warn!(%error, account_id, "Google calendar resync after a split failed");
        }
    }
}

/// The iCalUID Google gave the series `id`.
fn uid_of(series: &Value, id: &str) -> String {
    series["iCalUID"]
        .as_str()
        .map_or_else(|| format!("{id}@google.com"), str::to_string)
}

/// Whether the instants `a` and `b` stand for the same occurrence date.
fn same_date(next: &Next, original: DateTime<Utc>, shown: DateTime<Utc>) -> bool {
    let target = next.shift.apply(original);
    if next.shift.all_day {
        let zone = next.shift.zone();
        local_day(target, true, zone) == local_day(shown, true, zone)
    } else {
        target == shown
    }
}
