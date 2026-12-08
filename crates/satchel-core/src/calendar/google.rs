//! Event writes for Google calendars: Calendar API first, then the mirror.
//!
//! The mirror holds one row per occurrence (`singleEvents=true`), so a change
//! to a series goes to the series' master and the mirror is read again.

use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use chrono_tz::Tz;
use serde_json::Value;
use sqlx::SqlitePool;

use super::{
    normalize_attendees, parse_calendar_time, shifted_wall, Plan, RecurrenceScope, SaveError,
};
use crate::calendar::{reminders, series};
use crate::db::calendar::{
    google_event_write, CalendarError, CalendarEventEditState, CalendarEventRecord,
    CalendarEventSyncState, CalendarRepository,
};
use crate::providers::google_calendar::write::{
    self as api, EventFields, MirroredView, Session, WriteError, WrittenEvent,
};

const CHANGED_REMOTELY: &str = "backend.errors.googleEventChangedRemotely";
const NO_WRITE_ACCESS: &str = "backend.errors.googleCalendarWriteAccessMissing";
const READ_ONLY: &str = "backend.errors.calendarEventReadOnly";
const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
const UNAVAILABLE: &str = "backend.errors.calendarRemoteUnavailable";

async fn resync(pool: &SqlitePool, account_id: &str) {
    if let Err(error) = crate::providers::google_calendar::sync_account(pool, account_id).await {
        tracing::warn!(%error, account_id, "Google calendar resync after a write failed");
    }
}

/// Translate a refused write. When the event changed or vanished, the mirror
/// is read again first, so that reopening the event shows what is there now.
async fn remote_error(pool: &SqlitePool, account_id: &str, error: WriteError) -> SaveError {
    match error {
        WriteError::NotGranted => SaveError::Validation(NO_WRITE_ACCESS),
        WriteError::Forbidden => SaveError::Validation(READ_ONLY),
        WriteError::Changed | WriteError::Gone => {
            resync(pool, account_id).await;
            SaveError::Validation(CHANGED_REMOTELY)
        }
        WriteError::Remote(error) => {
            tracing::warn!(%error, "Google calendar write failed");
            SaveError::Remote(error)
        }
    }
}

async fn connect(pool: &SqlitePool, account_id: &str) -> Result<Session, SaveError> {
    match Session::connect(pool, account_id).await {
        Ok(session) => Ok(session),
        Err(error) => Err(remote_error(pool, account_id, error).await),
    }
}

/// `(event id, calendar id)` of a mirrored row.
fn remote_ids(existing: &CalendarEventEditState) -> Result<(String, String), SaveError> {
    let href = existing
        .remote_href
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or(SaveError::Validation(UNAVAILABLE))?;
    let (event_id, from_href) = href
        .split_once('/')
        .ok_or(SaveError::Validation(UNAVAILABLE))?;
    let calendar_id = existing
        .event
        .collection_href
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(from_href);
    Ok((event_id.to_string(), calendar_id.to_string()))
}

fn fields<'a>(
    plan: &'a Plan<'_>,
    starts_at: DateTime<Utc>,
    ends_at: DateTime<Utc>,
    recurrence: Option<&'a [String]>,
    zone: Tz,
) -> EventFields<'a> {
    EventFields {
        title: plan.title,
        description: plan.input.description.as_deref(),
        location: plan.input.location.as_deref(),
        starts_at,
        ends_at,
        all_day: plan.input.all_day,
        zone,
        attendees: &plan.attendees,
        reminders: plan.reminders.as_deref(),
        recurrence,
    }
}

fn view(event: &CalendarEventRecord) -> MirroredView<'_> {
    MirroredView {
        title: &event.title,
        description: event.description.as_deref(),
        location: event.location.as_deref(),
        starts_at: &event.starts_at,
        ends_at: &event.ends_at,
        all_day: event.all_day == 1,
        rich_description: event.rich_description == 1,
        reminders: reminders::from_json(event.reminders_json.as_deref()),
    }
}

/// A new event in the account's primary calendar.
pub(super) async fn save_new(
    pool: &SqlitePool,
    plan: &Plan<'_>,
) -> Result<CalendarEventRecord, SaveError> {
    let account_id = &plan.input.account_id;
    let session = connect(pool, account_id).await?;
    let (calendar_id, defaults) = match session.primary().await {
        Ok(primary) => primary,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    let recurrence = plan.rrule().map(|rule| vec![format!("RRULE:{rule}")]);
    let invite = plan.input.send_invites;
    let body = api::create_body(
        &fields(
            plan,
            plan.starts_at,
            plan.ends_at,
            recurrence.as_deref(),
            plan.zone,
        ),
        invite,
        &api::new_event_id(),
    );
    let written = match session.create(&calendar_id, &body, invite, &defaults).await {
        Ok(written) => written,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    let event = mirror(pool, account_id, &written, None).await?;
    if recurrence.is_some() {
        // The mirror holds occurrences; only a read brings them.
        resync(pool, account_id).await;
        if let Ok(first) = CalendarRepository::new(pool)
            .first_occurrence(account_id, "google", &written.event.uid)
            .await
        {
            return Ok(first);
        }
    }
    Ok(event)
}

/// Changes to a mirrored Google event or one occurrence of a series.
pub(super) async fn save_edit(
    pool: &SqlitePool,
    plan: &Plan<'_>,
    existing: &CalendarEventEditState,
) -> Result<CalendarEventRecord, SaveError> {
    let event = &existing.event;
    let account_id = &plan.input.account_id;
    if event.read_only == 1 {
        return Err(SaveError::Validation(READ_ONLY));
    }
    let old_attendees: Vec<String> =
        serde_json::from_str(&event.attendees_json).unwrap_or_default();
    if normalize_attendees(&old_attendees) != plan.attendees {
        return Err(SaveError::Validation(UNSUPPORTED));
    }
    let (event_id, calendar_id) = remote_ids(existing)?;
    let session = connect(pool, account_id).await?;
    let stored = reminders::from_json(event.reminders_json.as_deref()).unwrap_or_default();
    let own_start = parse_calendar_time(&event.starts_at, event.all_day == 1)?;
    let notify = plan.input.send_invites;
    let scope = if event.recurrence_instance == 1 {
        plan.input.scope
    } else {
        RecurrenceScope::This
    };
    if scope == RecurrenceScope::This {
        let recurrence = plan.rrule().map(|rule| vec![format!("RRULE:{rule}")]);
        let fields = fields(
            plan,
            plan.starts_at,
            plan.ends_at,
            recurrence.as_deref(),
            plan.zone,
        );
        let view = view(event);
        if api::changes_rich_description(&view, &fields) {
            return Err(SaveError::Validation(
                "backend.errors.calendarRichDescriptionReadOnly",
            ));
        }
        let patch = api::patch_body(&view, &fields);
        if patch.as_object().is_some_and(|fields| fields.is_empty()) {
            return Ok(event.clone());
        }
        let written = match session
            .patch(
                &calendar_id,
                &event_id,
                existing.remote_etag.as_deref(),
                &patch,
                notify,
                &stored,
            )
            .await
        {
            Ok(written) => written,
            Err(error) => return Err(remote_error(pool, account_id, error).await),
        };
        let saved = mirror(pool, account_id, &written, Some(existing)).await?;
        if recurrence.is_some() {
            resync(pool, account_id).await;
        }
        return Ok(saved);
    }

    // A change to more than one occurrence goes to the series' master.
    let series = match master_of(&session, account_id, &calendar_id, &event_id, &stored).await {
        Ok(series) => series,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    let master_start =
        parse_calendar_time(&series.event.event.starts_at, series.event.event.all_day)?;
    // A moved instance still belongs to the rule at the start it replaced;
    // Google names it in the instance id.
    let boundary = original_start(&event_id, series.event.event.all_day).unwrap_or(own_start);
    let scope = match scope {
        RecurrenceScope::Following if boundary <= master_start => RecurrenceScope::All,
        other => other,
    };
    let span = plan.ends_at.signed_duration_since(plan.starts_at);
    let zone = series.zone.unwrap_or(plan.zone);
    match scope {
        RecurrenceScope::All => {
            let start = shifted_wall(master_start, boundary, plan.starts_at, zone)?;
            let end = start
                .checked_add_signed(span)
                .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?;
            let mapped = &series.event.event;
            let master_view = MirroredView {
                title: &mapped.title,
                description: mapped.description.as_deref(),
                location: mapped.location.as_deref(),
                starts_at: &mapped.starts_at,
                ends_at: &mapped.ends_at,
                all_day: mapped.all_day,
                rich_description: mapped.rich_description,
                reminders: reminders::from_json(mapped.reminders_json.as_deref()),
            };
            let fields = fields(plan, start, end, None, zone);
            if api::changes_rich_description(&master_view, &fields) {
                return Err(SaveError::Validation(
                    "backend.errors.calendarRichDescriptionReadOnly",
                ));
            }
            let patch = api::patch_body(&master_view, &fields);
            if !patch.as_object().is_some_and(|fields| fields.is_empty()) {
                if let Err(error) = session
                    .patch(
                        &calendar_id,
                        &series.id,
                        mapped.etag.as_deref(),
                        &patch,
                        notify,
                        &stored,
                    )
                    .await
                {
                    return Err(remote_error(pool, account_id, error).await);
                }
            }
        }
        _ => {
            let own_rule = series
                .recurrence
                .iter()
                .find(|line| line.to_ascii_uppercase().starts_with("RRULE:"))
                .cloned()
                .ok_or(SaveError::Validation(UNSUPPORTED))?;
            let all_day = series.event.event.all_day;
            let until = until_before(boundary, all_day)?;
            // A COUNT carries on with what is left; a new rule replaces it.
            let carried = match (plan.rrule(), series::rrule_count(&own_rule)) {
                (Some(rule), _) => format!("RRULE:{rule}"),
                (None, Some(count)) => {
                    let before = match session
                        .occurrences_before(&calendar_id, &series.id, master_start, boundary)
                        .await
                    {
                        Ok(before) => before,
                        Err(error) => return Err(remote_error(pool, account_id, error).await),
                    };
                    let left = count
                        .checked_sub(before)
                        .filter(|left| *left > 0)
                        .ok_or(SaveError::Validation(UNSUPPORTED))?;
                    series::rrule_with_count(&own_rule, left)
                }
                (None, None) => own_rule.clone(),
            };
            let created_lines = [carried];
            // The same split always creates the same event, so a retry after a
            // half-finished attempt finds it (409) instead of adding a second.
            let next_id = continuation_id(&series.id, boundary);
            let body = api::create_body(
                &fields(
                    plan,
                    plan.starts_at,
                    plan.ends_at,
                    Some(&created_lines),
                    zone,
                ),
                false,
                &next_id,
            );
            if let Err(error) = session.create(&calendar_id, &body, false, &stored).await {
                return Err(remote_error(pool, account_id, error).await);
            }
            let ended = series.ended(&until);
            if let Err(error) = session
                .patch(
                    &calendar_id,
                    &series.id,
                    series.event.event.etag.as_deref(),
                    &serde_json::json!({ "recurrence": ended }),
                    false,
                    &stored,
                )
                .await
            {
                // Two live series must not outlast the failure: take the new one back.
                let _ = session.delete(&calendar_id, &next_id, None, false).await;
                return Err(remote_error(pool, account_id, error).await);
            }
        }
    }
    resync(pool, account_id).await;
    Ok(CalendarRepository::new(pool)
        .get_event(account_id, &event.id)
        .await
        .unwrap_or_else(|_| event.clone()))
}

/// The series an occurrence belongs to.
struct Series {
    id: String,
    /// The recurrence zone the master was written in.
    zone: Option<Tz>,
    event: WrittenEvent,
    recurrence: Vec<String>,
}

impl Series {
    /// The master's recurrence lines, its RRULE ended by `until`.
    fn ended(&self, until: &str) -> Vec<String> {
        self.recurrence
            .iter()
            .map(|line| {
                if line.to_ascii_uppercase().starts_with("RRULE:") {
                    series::rrule_ended(line, until)
                } else {
                    line.clone()
                }
            })
            .collect()
    }
}

async fn master_of(
    session: &Session,
    account_id: &str,
    calendar_id: &str,
    event_id: &str,
    fallback: &[i64],
) -> Result<Series, WriteError> {
    let current = session.get(calendar_id, event_id).await?;
    let id = current["recurringEventId"]
        .as_str()
        .unwrap_or(event_id)
        .to_string();
    let master: Value = if id == event_id {
        current
    } else {
        session.get(calendar_id, &id).await?
    };
    let recurrence = master["recurrence"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .filter_map(|line| line.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let zone = master["start"]["timeZone"]
        .as_str()
        .and_then(crate::calendar::zones::iana);
    let event = api::written(account_id, &master, calendar_id, fallback)?;
    Ok(Series {
        id,
        zone,
        event,
        recurrence,
    })
}

/// The start an instance replaced: Google ends its id in it (`<master>_<UTC start>`).
fn original_start(event_id: &str, all_day: bool) -> Option<DateTime<Utc>> {
    let (_, stamp) = event_id.rsplit_once('_')?;
    if all_day {
        let date = chrono::NaiveDate::parse_from_str(stamp, "%Y%m%d").ok()?;
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc());
    }
    NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ")
        .ok()
        .map(|naive| naive.and_utc())
}

/// Id of the continuation of `master` split at `boundary`. Google accepts
/// lower-case base32hex, which hex is.
fn continuation_id(master: &str, boundary: DateTime<Utc>) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{master}\0{}", boundary.to_rfc3339()).as_bytes());
    crate::utils::hex::lower_hex(&digest)[..32].to_string()
}

/// UNTIL for a series that ends just before `at`: a date for all-day events.
fn until_before(at: DateTime<Utc>, all_day: bool) -> Result<String, SaveError> {
    let invalid = SaveError::Validation("backend.errors.calendarTimeInvalid");
    if all_day {
        return Ok(at
            .date_naive()
            .pred_opt()
            .ok_or(invalid)?
            .format("%Y%m%d")
            .to_string());
    }
    Ok(at
        .checked_sub_signed(Duration::seconds(1))
        .ok_or(invalid)?
        .format("%Y%m%dT%H%M%SZ")
        .to_string())
}

/// Store what Google returned. After Google accepted the write, a local
/// failure asks for a sync rather than a retry that would apply it twice.
async fn mirror(
    pool: &SqlitePool,
    account_id: &str,
    written: &WrittenEvent,
    expected: Option<&CalendarEventEditState>,
) -> Result<CalendarEventRecord, SaveError> {
    let repository = CalendarRepository::new(pool);
    let result: Result<CalendarEventRecord, CalendarError> = async {
        let mut transaction = pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some(expected) = expected {
            repository
                .require_event_version(&mut transaction, expected)
                .await?;
        }
        let row = written.as_row();
        let event = repository
            .upsert_event_in_transaction(&mut transaction, google_event_write(account_id, &row))
            .await?;
        transaction.commit().await?;
        Ok(event)
    }
    .await;
    result.map_err(SaveError::RemoteCommittedLocalFailed)
}

/// Delete in Google first. For one event the mirrored row goes with it; for a
/// series the mirror is read again.
pub(super) async fn delete(
    pool: &SqlitePool,
    remote: &CalendarEventSyncState,
    edit: &CalendarEventEditState,
    scope: RecurrenceScope,
) -> Result<(), SaveError> {
    if remote.read_only == 1 {
        return Err(SaveError::Validation(READ_ONLY));
    }
    let account_id = &remote.account_id;
    let (event_id, calendar_id) = remote_ids(edit)?;
    let session = connect(pool, account_id).await?;
    let notify = serde_json::from_str::<Vec<Value>>(&edit.event.attendees_json)
        .is_ok_and(|guests| !guests.is_empty());
    let scope = if edit.event.recurrence_instance == 1 {
        scope
    } else {
        RecurrenceScope::This
    };
    if scope == RecurrenceScope::This {
        if let Err(error) = session
            .delete(
                &calendar_id,
                &event_id,
                remote.remote_etag.as_deref(),
                notify,
            )
            .await
        {
            return Err(remote_error(pool, account_id, error).await);
        }
        CalendarRepository::new(pool)
            .delete_event(account_id, &edit.event.id)
            .await?;
        return Ok(());
    }
    let stored = reminders::from_json(edit.event.reminders_json.as_deref()).unwrap_or_default();
    let series = match master_of(&session, account_id, &calendar_id, &event_id, &stored).await {
        Ok(series) => series,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    let own_start = parse_calendar_time(&edit.event.starts_at, edit.event.all_day == 1)?;
    let own_start = original_start(&event_id, series.event.event.all_day).unwrap_or(own_start);
    let master_start =
        parse_calendar_time(&series.event.event.starts_at, series.event.event.all_day)?;
    let result = if scope == RecurrenceScope::All || own_start <= master_start {
        session
            .delete(
                &calendar_id,
                &series.id,
                series.event.event.etag.as_deref(),
                notify,
            )
            .await
    } else {
        let until = until_before(own_start, series.event.event.all_day)?;
        session
            .patch(
                &calendar_id,
                &series.id,
                series.event.event.etag.as_deref(),
                &serde_json::json!({ "recurrence": series.ended(&until) }),
                notify,
                &stored,
            )
            .await
            .map(|_| ())
    };
    if let Err(error) = result {
        return Err(remote_error(pool, account_id, error).await);
    }
    resync(pool, account_id).await;
    // A mirror that could not be read again must not keep the event shown.
    match CalendarRepository::new(pool)
        .delete_event(account_id, &edit.event.id)
        .await
    {
        Ok(()) | Err(CalendarError::EventNotFound) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Answer an invitation of the account's Google calendar.
pub(super) async fn respond(
    pool: &SqlitePool,
    edit: &CalendarEventEditState,
    response: &str,
) -> Result<CalendarEventRecord, SaveError> {
    if !matches!(response, "accepted" | "declined" | "tentative") {
        return Err(SaveError::Validation(UNSUPPORTED));
    }
    let account_id = &edit.event.account_id;
    let (event_id, calendar_id) = remote_ids(edit)?;
    let session = connect(pool, account_id).await?;
    let stored = reminders::from_json(edit.event.reminders_json.as_deref()).unwrap_or_default();
    let addresses = super::availability::account_addresses(pool, account_id)
        .await
        .map_err(|error| SaveError::Remote(error.to_string()))?;
    let written = match session
        .respond(&calendar_id, &event_id, response, &addresses, &stored)
        .await
    {
        Ok(written) => written,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    mirror(pool, account_id, &written, Some(edit)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(value)
            .unwrap()
            .with_timezone(&Utc)
    }

    #[test]
    fn an_instance_id_names_the_start_it_replaced() {
        assert_eq!(
            original_start("abc_20260414T140000Z", false),
            Some(at("2026-04-14T14:00:00Z"))
        );
        assert_eq!(
            original_start("abc_20260414", true),
            Some(at("2026-04-14T00:00:00Z"))
        );
        assert_eq!(original_start("abc", false), None);
    }

    #[test]
    fn the_continuation_id_is_stable_and_valid_for_google() {
        let first = continuation_id("master", at("2026-04-14T14:00:00Z"));
        assert_eq!(first, continuation_id("master", at("2026-04-14T14:00:00Z")));
        assert_ne!(first, continuation_id("master", at("2026-04-21T14:00:00Z")));
        assert!(first.len() == 32 && first.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn a_whole_series_shift_keeps_the_wall_clock_across_daylight_saving() {
        let zone: Tz = "Europe/Berlin".parse().unwrap();
        // Master in winter (09:00 local = 08:00Z); the edited occurrence is in
        // summer and moves from 09:00 to 10:00 local (07:00Z to 08:00Z).
        let moved = shifted_wall(
            at("2026-03-03T08:00:00Z"),
            at("2026-04-14T07:00:00Z"),
            at("2026-04-14T08:00:00Z"),
            zone,
        )
        .unwrap();
        // 10:00 local in winter is 09:00Z.
        assert_eq!(moved, at("2026-03-03T09:00:00Z"));
    }
}
