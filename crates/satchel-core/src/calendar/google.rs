//! Event writes for Google calendars: Calendar API first, then the mirror.
//!
//! The mirror holds one row per occurrence (`singleEvents=true`), so a change
//! to a series goes to the series' master and the mirror is read again.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde_json::Value;
use sqlx::SqlitePool;

use super::split::{self, SplitPlan};
use super::{
    carried, normalize_attendees, parse_calendar_time, provider_scope, rescheduled_master, Plan,
    RecurrenceScope, SaveError, Shown, Values,
};
use crate::calendar::reminders;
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
        WriteError::TooManyReminders => {
            SaveError::Validation("backend.errors.calendarReminderGoogleLimit")
        }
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
        // Until the occurrences are read, the row is the series' master and
        // may only be changed or deleted as a whole.
        let event = CalendarRepository::new(pool)
            .mark_series_master(account_id, &event.id)
            .await
            .map_err(SaveError::RemoteCommittedLocalFailed)?;
        // The mirror holds occurrences; only a read brings them.
        resync(pool, account_id).await;
        if let Ok(first) = CalendarRepository::new(pool)
            .first_occurrence(account_id, "google", &written.event.uid)
            .await
        {
            return Ok(first);
        }
        return Ok(event);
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
    let scope = provider_scope(event.recurrence_instance, Some(plan.input.scope))?;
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

    if scope == RecurrenceScope::Following {
        let planned = split::google::plan(
            &session,
            existing,
            &calendar_id,
            &event_id,
            Some(plan),
            notify,
        )
        .await;
        if let Some(split) = planned_or(pool, account_id, planned).await? {
            let next_uid = split
                .next
                .as_ref()
                .map(|next| format!("{}@google.com", next.id));
            split::run(pool, event, next_uid.clone(), SplitPlan::Google(split)).await?;
            let repository = CalendarRepository::new(pool);
            if let Some(uid) = next_uid {
                if let Ok(first) = repository
                    .first_occurrence(account_id, "google", &uid)
                    .await
                {
                    return Ok(first);
                }
            }
            return Ok(repository
                .get_event(account_id, &event.id)
                .await
                .unwrap_or_else(|_| event.clone()));
        }
    }

    // A change to every occurrence goes to the series' master.
    let series = match master_of(&session, &calendar_id, &event_id, &stored).await {
        Ok(series) => series,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    let mapped = &series.event.event;
    let master_start = parse_calendar_time(&mapped.starts_at, mapped.all_day)?;
    let master_end = parse_calendar_time(&mapped.ends_at, mapped.all_day)?;
    let shown_end = parse_calendar_time(&event.ends_at, event.all_day == 1)?;
    // The master's own zone; none known means no safe time arithmetic.
    let zone = match series.zone {
        Some(zone) => zone,
        // All-day events carry no zone; their dates are plain.
        None if mapped.all_day => chrono_tz::UTC,
        None => {
            return Err(SaveError::Validation(
                "backend.errors.calendarTimeZoneInvalid",
            ))
        }
    };
    let (start, end) = rescheduled_master(
        (master_start, master_end),
        &Shown {
            shown: (own_start, shown_end),
            edited: (plan.starts_at, plan.ends_at),
        },
        Some(zone),
    )?;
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
    // Only what the edit changed against the occurrence goes to the master.
    let kept = carried(
        plan,
        &Values::of(event),
        &Values {
            title: mapped.title.clone(),
            description: mapped.description.clone(),
            location: mapped.location.clone(),
            all_day: mapped.all_day,
            reminders: reminders::from_json(mapped.reminders_json.as_deref()).unwrap_or_default(),
        },
    );
    let fields = EventFields {
        title: &kept.title,
        description: kept.description.as_deref(),
        location: kept.location.as_deref(),
        starts_at: start,
        ends_at: end,
        all_day: kept.all_day,
        zone,
        attendees: &plan.attendees,
        reminders: kept.reminders.as_deref(),
        recurrence: None,
    };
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
    resync(pool, account_id).await;
    Ok(CalendarRepository::new(pool)
        .get_event(account_id, &event.id)
        .await
        .unwrap_or_else(|_| event.clone()))
}

/// `None`: the split is at the first occurrence, so the whole series is meant.
async fn planned_or(
    pool: &SqlitePool,
    account_id: &str,
    planned: Result<Option<split::google::Plan>, split::google::PlanError>,
) -> Result<Option<split::google::Plan>, SaveError> {
    match planned {
        Ok(plan) => Ok(plan),
        Err(split::google::PlanError::Save(error)) => Err(error),
        Err(split::google::PlanError::Remote(error)) => {
            Err(remote_error(pool, account_id, error).await)
        }
    }
}

/// The series an occurrence belongs to.
struct Series {
    id: String,
    /// The recurrence zone the master was written in.
    zone: Option<Tz>,
    event: WrittenEvent,
}

async fn master_of(
    session: &Session,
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
    let zone = master["start"]["timeZone"]
        .as_str()
        .and_then(crate::calendar::zones::iana);
    let event = session.mapped(&master, calendar_id, fallback).await?;
    Ok(Series { id, zone, event })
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
    scope: Option<RecurrenceScope>,
) -> Result<(), SaveError> {
    if remote.read_only == 1 {
        return Err(SaveError::Validation(READ_ONLY));
    }
    let account_id = &remote.account_id;
    let scope = provider_scope(edit.event.recurrence_instance, scope)?;
    let (event_id, calendar_id) = remote_ids(edit)?;
    let session = connect(pool, account_id).await?;
    let notify = serde_json::from_str::<Vec<Value>>(&edit.event.attendees_json)
        .is_ok_and(|guests| !guests.is_empty());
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
    if scope == RecurrenceScope::Following {
        let planned =
            split::google::plan(&session, edit, &calendar_id, &event_id, None, notify).await;
        if let Some(split) = planned_or(pool, account_id, planned).await? {
            return split::run(pool, &edit.event, None, SplitPlan::Google(split)).await;
        }
    }
    let stored = reminders::from_json(edit.event.reminders_json.as_deref()).unwrap_or_default();
    let series = match master_of(&session, &calendar_id, &event_id, &stored).await {
        Ok(series) => series,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    let result = session
        .delete(
            &calendar_id,
            &series.id,
            series.event.event.etag.as_deref(),
            notify,
        )
        .await;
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

    fn shown(start: &str, end: &str, edited_start: &str, edited_end: &str) -> Shown {
        Shown {
            shown: (at(start), at(end)),
            edited: (at(edited_start), at(edited_end)),
        }
    }

    #[test]
    fn a_whole_series_shift_keeps_the_wall_clock_across_daylight_saving() {
        let zone: Tz = "Europe/Berlin".parse().unwrap();
        // Master in winter (09:00 local = 08:00Z); the edited occurrence is in
        // summer and moves from 09:00 to 10:00 local (07:00Z to 08:00Z).
        let (start, end) = rescheduled_master(
            (at("2026-03-03T08:00:00Z"), at("2026-03-03T08:30:00Z")),
            &shown(
                "2026-04-14T07:00:00Z",
                "2026-04-14T07:30:00Z",
                "2026-04-14T08:00:00Z",
                "2026-04-14T08:30:00Z",
            ),
            Some(zone),
        )
        .unwrap();
        // 10:00 local in winter is 09:00Z.
        assert_eq!(start, at("2026-03-03T09:00:00Z"));
        assert_eq!(end, at("2026-03-03T09:30:00Z"));
    }

    #[test]
    fn renaming_a_moved_occurrence_keeps_the_master_where_it_is() {
        let zone: Tz = "Europe/Berlin".parse().unwrap();
        // The occurrence was moved two hours later; the edit changes nothing about time.
        let (start, end) = rescheduled_master(
            (at("2026-03-03T08:00:00Z"), at("2026-03-03T09:00:00Z")),
            &shown(
                "2026-03-10T10:00:00Z",
                "2026-03-10T10:45:00Z",
                "2026-03-10T10:00:00Z",
                "2026-03-10T10:45:00Z",
            ),
            Some(zone),
        )
        .unwrap();
        assert_eq!(
            (start, end),
            (at("2026-03-03T08:00:00Z"), at("2026-03-03T09:00:00Z"))
        );
    }
}
