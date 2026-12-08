//! A split on Google Calendar: the new series is inserted under an id chosen
//! here, which proves it is ours on every retry.
use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sqlx::SqlitePool;

use super::times::{cut_rule, local_day, rule_ends_before, Moved, Shift};
use super::{moved_rule, Failure, Original, READ_ONLY, RICH_DESCRIPTION, WRITE_FAILED};
use crate::calendar::{carried, ics_series, reminders, SaveError, Shown, Values};
use crate::db::calendar::CalendarEventEditState;
use crate::providers::google_calendar::write::{self as api, Session, WriteError};

const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
const TIME_ZONE: &str = "backend.errors.calendarTimeZoneInvalid";
const CHANGED: &str = "backend.errors.googleEventChangedRemotely";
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
    /// The original's etag when the split was planned.
    pub version: Option<String>,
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
    let (master_start, all_day) = time(&master["start"]).ok_or_else(|| invalid(UNSUPPORTED))?;
    let (master_end, _) = time(&master["end"]).ok_or_else(|| invalid(UNSUPPORTED))?;
    if boundary <= master_start {
        return Ok(None);
    }
    let lines: Vec<&str> = master["recurrence"]
        .as_array()
        .map(|lines| lines.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let rule = rrule(&master).ok_or_else(|| invalid(UNSUPPORTED))?;
    // A mirror not read since an earlier cut must not split the series twice.
    if !live(&instance) || rule_ends_before(rule, boundary) {
        return Err(WriteError::Changed.into());
    }
    // Only the organizer's series may be cut in two: the new one is theirs.
    if lines
        .iter()
        .any(|line| line.starts_with("RDATE") || line.starts_with("EXRULE"))
        || master["organizer"]["self"].as_bool() == Some(false)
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
            Some(Next {
                id,
                body: Value::Object(body),
                shift,
                edited,
                excluded: left_out(&lines, boundary),
            })
        }
    };
    Ok(Some(Plan {
        calendar_id: calendar_id.to_string(),
        master_id,
        uid: event.uid.clone(),
        version: master["etag"].as_str().map(str::to_string),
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
    let guests = |event: &Value| {
        let mut guests: Vec<(String, String)> = event["attendees"]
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
    };
    if guests(exception) != guests(master) {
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

pub(crate) struct Remote {
    session: Session,
    pub plan: Plan,
}

impl Remote {
    pub async fn connect(pool: &SqlitePool, account_id: &str, plan: Plan) -> Result<Self, Failure> {
        let session = Session::connect(pool, account_id).await.map_err(failure)?;
        Ok(Self { session, plan })
    }

    /// The event, `None` once it is deleted.
    async fn find(&self, id: &str) -> Result<Option<Value>, Failure> {
        match self.session.get(&self.plan.calendar_id, id).await {
            Ok(event) => Ok(Some(event).filter(live)),
            Err(WriteError::Gone) => Ok(None),
            Err(error) => Err(failure(error)),
        }
    }

    pub async fn original(&mut self) -> Result<Original, Failure> {
        let Some(master) = self.find(&self.plan.master_id).await? else {
            return Ok(Original::Gone);
        };
        if rrule(&master).is_some_and(|rule| rule_ends_before(rule, self.plan.boundary)) {
            return Ok(Original::Cut);
        }
        Ok(if master["etag"].as_str() == self.plan.version.as_deref() {
            Original::Intact
        } else {
            Original::Changed
        })
    }

    pub async fn created(&mut self) -> Result<bool, Failure> {
        match &self.plan.next {
            Some(next) => Ok(self.find(&next.id).await?.is_some()),
            None => Ok(false),
        }
    }

    pub async fn create(&mut self) -> Result<(), Failure> {
        let Some(next) = self.plan.next.clone() else {
            return Ok(());
        };
        let calendar = &self.plan.calendar_id;
        match self.session.get(calendar, &next.id).await {
            Ok(event) if live(&event) => {}
            // Ours, and deleted since: it is not brought back.
            Ok(_) => return Err(Failure::Refused(CHANGED)),
            Err(WriteError::Gone) => {
                let updates = if self.plan.notify { "all" } else { "none" };
                let query = [
                    ("sendUpdates", updates),
                    ("conferenceDataVersion", "1"),
                    ("supportsAttachments", "true"),
                ];
                match self.session.insert(calendar, &next.body, &query).await {
                    Ok(()) => {}
                    Err(WriteError::Remote(error)) if error.ends_with("status 409") => {
                        if self.find(&next.id).await?.is_none() {
                            return Err(Failure::Refused(CHANGED));
                        }
                    }
                    Err(error) => return Err(failure(error)),
                }
            }
            Err(error) => return Err(failure(error)),
        }
        self.carry_exceptions(&next).await
    }

    /// The original's exceptions from the split on.
    async fn tail(&self) -> Result<Vec<(DateTime<Utc>, Value)>, Failure> {
        let events = self
            .session
            .list(
                &self.plan.calendar_id,
                None,
                &[
                    ("iCalUID", &self.plan.uid),
                    ("showDeleted", "true"),
                    ("maxResults", "2500"),
                ],
            )
            .await
            .map_err(failure)?;
        Ok(events
            .into_iter()
            .filter(|event| event["recurringEventId"].as_str() == Some(&self.plan.master_id))
            .filter_map(|event| Some((time(&event["originalStartTime"])?.0, event)))
            .filter(|(at, _)| *at >= self.plan.boundary)
            .collect())
    }

    async fn carry_exceptions(&self, next: &Next) -> Result<(), Failure> {
        let Some(master) = self.find(&self.plan.master_id).await? else {
            return Err(Failure::Refused(CHANGED));
        };
        let mut changes: Vec<(DateTime<Utc>, Option<Map<String, Value>>)> =
            next.excluded.iter().map(|at| (*at, None)).collect();
        for (at, exception) in self.tail().await? {
            let skip: &[String] = if at == self.plan.boundary {
                &next.edited
            } else {
                &[]
            };
            changes.push((
                at,
                live(&exception).then(|| exception_patch(&exception, &master, skip)),
            ));
        }
        let zone = next.shift.zone();
        let calendar = &self.plan.calendar_id;
        for (at, change) in changes {
            if change.as_ref().is_some_and(Map::is_empty) {
                continue;
            }
            let target = next.shift.apply(at);
            let original = if next.shift.all_day {
                local_day(target, true, zone).format("%Y-%m-%d").to_string()
            } else {
                target
                    .with_timezone(&zone)
                    .to_rfc3339_opts(SecondsFormat::Secs, false)
            };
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
                continue;
            };
            let Some(id) = instance["id"].as_str() else {
                continue;
            };
            let written = match change {
                None if live(instance) => {
                    self.session
                        .delete(calendar, id, None, self.plan.notify)
                        .await
                }
                None => Ok(()),
                Some(patch) => {
                    self.session
                        .update(calendar, id, None, &Value::Object(patch), self.plan.notify)
                        .await
                }
            };
            written.map_err(failure)?;
        }
        Ok(())
    }

    pub async fn cut(&mut self) -> Result<(), Failure> {
        self.session
            .update(
                &self.plan.calendar_id,
                &self.plan.master_id,
                self.plan.version.as_deref(),
                &json!({ "recurrence": self.plan.cut }),
                self.plan.notify,
            )
            .await
            .map_err(failure)
    }

    /// Google may keep exceptions past the new end; they go.
    pub async fn finish(&mut self) -> Result<(), Failure> {
        for (_, exception) in self.tail().await? {
            if let Some(id) = exception["id"].as_str().filter(|_| live(&exception)) {
                self.session
                    .delete(&self.plan.calendar_id, id, None, false)
                    .await
                    .map_err(failure)?;
            }
        }
        Ok(())
    }

    pub async fn discard(&mut self) -> Result<(), Failure> {
        let Some(next) = &self.plan.next else {
            return Ok(());
        };
        self.session
            .delete(&self.plan.calendar_id, &next.id, None, self.plan.notify)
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
