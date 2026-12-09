//! Event writes for Outlook calendars: Graph first, then the mirror.
//!
//! The mirror holds one row per occurrence (the calendar view), so a change
//! to a series goes to the series' master and the mirror is read again.

use serde_json::{json, Value};
use sqlx::SqlitePool;

use super::split::{self, SplitPlan};
use super::{
    carried, normalize_attendees, parse_calendar_time, provider_scope, reminders,
    rescheduled_master, Plan, RecurrenceScope, SaveError, Shown, Values,
};
use crate::db::calendar::{
    outlook_event_write, CalendarError, CalendarEventEditState, CalendarEventRecord,
    CalendarEventSyncState, CalendarRepository,
};
use crate::providers::outlook::calendar::{
    self as graph, EventFields, Events, MirroredEventView, SeriesMaster, WriteError, WrittenEvent,
};

/// Message key for a write refused because the event moved on in Outlook.
const CHANGED_REMOTELY: &str = "backend.errors.outlookEventChangedRemotely";
const READ_ONLY: &str = "backend.errors.calendarEventReadOnly";
const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
const UNAVAILABLE: &str = "backend.errors.calendarRemoteUnavailable";
const ONE_REMINDER: &str = "backend.errors.calendarReminderOutlookLimit";

/// Graph keeps one reminder; refuse more before anything is sent.
fn require_one_reminder(plan: &Plan<'_>) -> Result<(), SaveError> {
    match &plan.reminders {
        Some(list) if list.len() > 1 => Err(SaveError::Validation(ONE_REMINDER)),
        _ => Ok(()),
    }
}
async fn resync(pool: &SqlitePool, account_id: &str) {
    if let Err(error) = graph::sync_account(pool, account_id).await {
        tracing::warn!(%error, account_id, "Outlook calendar resync after a write failed");
    }
}

/// Translate a refused write. When the event changed or vanished in Outlook,
/// the account's calendar is synced before answering, so that reopening the
/// event shows what is there now and a retry has a current version to guard.
async fn remote_error(pool: &SqlitePool, account_id: &str, error: WriteError) -> SaveError {
    match error {
        WriteError::NotGranted => {
            SaveError::Validation("backend.errors.outlookCalendarAccessMissing")
        }
        WriteError::Forbidden => SaveError::Validation(READ_ONLY),
        WriteError::Changed | WriteError::Gone => {
            resync(pool, account_id).await;
            SaveError::Validation(CHANGED_REMOTELY)
        }
        WriteError::Remote(error) => {
            tracing::warn!(%error, "Outlook calendar write failed");
            SaveError::Remote(error.to_string())
        }
    }
}

fn fields<'a>(
    plan: &'a Plan<'_>,
    starts_at: chrono::DateTime<chrono::Utc>,
    ends_at: chrono::DateTime<chrono::Utc>,
    recurrence: Option<Value>,
) -> EventFields<'a> {
    EventFields {
        title: plan.title,
        description: plan.input.description.as_deref(),
        location: plan.input.location.as_deref(),
        starts_at,
        ends_at,
        all_day: plan.input.all_day,
        reminder: plan
            .reminders
            .as_ref()
            .map(|minutes| minutes.first().copied()),
        // An all-day event begins at midnight where its author is.
        zone: (recurrence.is_some() || plan.input.all_day).then_some(plan.zone),
        recurrence,
    }
}

fn graph_rule(plan: &Plan<'_>) -> Option<Value> {
    plan.rule
        .as_ref()
        .map(|rule| rule.graph(plan.start_date(), plan.zone.name()))
}

fn view_of(event: &CalendarEventRecord) -> MirroredEventView<'_> {
    MirroredEventView {
        title: &event.title,
        description: event.description.as_deref(),
        location: event.location.as_deref(),
        starts_at: &event.starts_at,
        ends_at: &event.ends_at,
        all_day: event.all_day == 1,
        rich_description: event.rich_description == 1,
        reminder: reminders::from_json(event.reminders_json.as_deref())
            .and_then(|minutes| minutes.first().copied()),
    }
}

/// A new event in the account's default Outlook calendar. Exchange mails the
/// invitations itself, so attendees go along only when invitations are wanted.
pub(super) async fn save_new(
    pool: &SqlitePool,
    plan: &Plan<'_>,
) -> Result<CalendarEventRecord, SaveError> {
    require_one_reminder(plan)?;
    let account_id = &plan.input.account_id;
    let invite = if plan.input.send_invites {
        &plan.attendees[..]
    } else {
        &[]
    };
    let recurrence = graph_rule(plan);
    let series = recurrence.is_some();
    let written = match graph::create_event(
        pool,
        account_id,
        &fields(plan, plan.starts_at, plan.ends_at, recurrence),
        invite,
    )
    .await
    {
        Ok(written) => written,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    if series {
        return series_written(pool, account_id, &written).await;
    }
    mirror(pool, account_id, &written, None).await
}

/// A new series is mirrored by its occurrences, which only a read brings;
/// the master itself never shows in the calendar view.
async fn series_written(
    pool: &SqlitePool,
    account_id: &str,
    written: &WrittenEvent,
) -> Result<CalendarEventRecord, SaveError> {
    resync(pool, account_id).await;
    match CalendarRepository::new(pool)
        .first_occurrence(account_id, "outlook", &written.event.uid)
        .await
    {
        Ok(first) => Ok(first),
        // Not read yet: show the master until the next sync replaces it.
        Err(_) => {
            let master = mirror(pool, account_id, written, None).await?;
            // Only a series' master may stand in for its occurrences.
            CalendarRepository::new(pool)
                .mark_series_master(account_id, &master.id)
                .await
                .map_err(SaveError::RemoteCommittedLocalFailed)
        }
    }
}

/// Changes to a mirrored Outlook event. Guests stay as they are: changing them
/// means scheduling messages this form does not offer, as for CalDAV.
pub(super) async fn save_edit(
    pool: &SqlitePool,
    plan: &Plan<'_>,
    existing: &CalendarEventEditState,
) -> Result<CalendarEventRecord, SaveError> {
    require_one_reminder(plan)?;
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
    let (remote_id, calendar_id) = remote_ids(existing)?;
    let scope = provider_scope(event.recurrence_instance, Some(plan.input.scope))?;
    if scope == RecurrenceScope::Following {
        if let Some(split) = split_plan(pool, existing, remote_id, Some(plan)).await? {
            split::run(pool, event, None, SplitPlan::Outlook(split)).await?;
            return Ok(CalendarRepository::new(pool)
                .get_event(account_id, &event.id)
                .await
                .unwrap_or_else(|_| event.clone()));
        }
    }
    if event.recurrence_instance >= 1 && scope != RecurrenceScope::This {
        if let Some(master) = master_of(pool, account_id, remote_id).await? {
            return save_series(pool, plan, existing, &master, calendar_id).await;
        }
    }
    let recurrence = graph_rule(plan);
    let view = view_of(event);
    let fields = fields(plan, plan.starts_at, plan.ends_at, recurrence);
    if graph::changes_rich_description(&view, &fields) {
        return Err(SaveError::Validation(
            "backend.errors.calendarRichDescriptionReadOnly",
        ));
    }
    let patch = graph::patch_body(&view, &fields);
    if patch.as_object().is_some_and(|fields| fields.is_empty()) {
        return Ok(event.clone());
    }
    let written = match graph::update_event(
        pool,
        account_id,
        calendar_id,
        remote_id,
        existing.remote_etag.as_deref(),
        &patch,
    )
    .await
    {
        Ok(written) => written,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    if fields.recurrence.is_some() {
        return series_written(pool, account_id, &written).await;
    }
    mirror(pool, account_id, &written, Some(existing)).await
}

fn remote_ids(existing: &CalendarEventEditState) -> Result<(&str, &str), SaveError> {
    let remote_id = existing
        .remote_href
        .as_deref()
        .filter(|value| !value.trim().is_empty());
    let calendar_id = existing
        .event
        .collection_href
        .as_deref()
        .filter(|value| !value.trim().is_empty());
    match (remote_id, calendar_id) {
        (Some(remote_id), Some(calendar_id)) => Ok((remote_id, calendar_id)),
        _ => Err(SaveError::Validation(UNAVAILABLE)),
    }
}

async fn master_of(
    pool: &SqlitePool,
    account_id: &str,
    remote_id: &str,
) -> Result<Option<SeriesMaster>, SaveError> {
    match graph::series_master(pool, account_id, remote_id).await {
        Ok(master) => Ok(master),
        Err(error) => Err(remote_error(pool, account_id, error).await),
    }
}

/// `None`: the split is at the first occurrence, so the whole series is meant.
async fn split_plan(
    pool: &SqlitePool,
    existing: &CalendarEventEditState,
    remote_id: &str,
    edit: Option<&Plan<'_>>,
) -> Result<Option<split::outlook::Plan>, SaveError> {
    let account_id = &existing.event.account_id;
    let events = match Events::connect(pool, account_id).await {
        Ok(events) => events,
        Err(error) => return Err(remote_error(pool, account_id, error).await),
    };
    match split::outlook::plan(&events, existing, remote_id, edit).await {
        Ok(plan) => Ok(plan),
        Err(split::outlook::PlanError::Save(error)) => Err(error),
        Err(split::outlook::PlanError::Remote(error)) => {
            Err(remote_error(pool, account_id, error).await)
        }
    }
}

/// `recurrence` with its range starting on `start` and ending as `end` says.
fn ranged(recurrence: &Value, start: chrono::NaiveDate, end: Value, zone: &str) -> Value {
    let mut range = end;
    range["startDate"] = json!(start.format("%Y-%m-%d").to_string());
    if range["type"] != "noEnd" {
        range["recurrenceTimeZone"] = recurrence["range"]["recurrenceTimeZone"]
            .as_str()
            .map_or(json!(zone), |name| json!(name));
    }
    json!({ "pattern": recurrence["pattern"].clone(), "range": range })
}

/// A change to every occurrence: it goes to the series' master.
async fn save_series(
    pool: &SqlitePool,
    plan: &Plan<'_>,
    existing: &CalendarEventEditState,
    master: &SeriesMaster,
    calendar_id: &str,
) -> Result<CalendarEventRecord, SaveError> {
    let event = &existing.event;
    let account_id = &plan.input.account_id;
    let mapped = &master.event;
    if mapped.flags.read_only {
        return Err(SaveError::Validation(READ_ONLY));
    }
    let own_start = parse_calendar_time(&event.starts_at, event.all_day == 1)?;
    let own_end = parse_calendar_time(&event.ends_at, event.all_day == 1)?;
    let master_start = parse_calendar_time(&mapped.starts_at, mapped.all_day)?;
    let master_end = parse_calendar_time(&mapped.ends_at, mapped.all_day)?;
    // Resolved before any time arithmetic: no fallback to UTC or the editor's zone.
    let series_zone = match master.zone() {
        Some(zone) => zone,
        // All-day events carry plain dates.
        None if mapped.all_day => chrono_tz::UTC,
        None => {
            return Err(SaveError::Validation(
                "backend.errors.calendarTimeZoneInvalid",
            ))
        }
    };
    let zone = series_zone.name();
    // The edit is measured against the occurrence as shown, which may have
    // been moved; the master's own start and length carry over otherwise.
    let (start, end) = rescheduled_master(
        (master_start, master_end),
        &Shown {
            shown: (own_start, own_end),
            edited: (plan.starts_at, plan.ends_at),
        },
        Some(series_zone),
    )?;
    let local_day = |time: chrono::DateTime<chrono::Utc>| {
        if plan.input.all_day {
            time.date_naive()
        } else {
            time.with_timezone(&series_zone).date_naive()
        }
    };
    // Moving the first day moves the range with it.
    let recurrence = (local_day(start) != local_day(master_start)).then(|| {
        ranged(
            &master.recurrence,
            local_day(start),
            master.recurrence["range"].clone(),
            zone,
        )
    });
    let view = MirroredEventView {
        title: &mapped.title,
        description: mapped.description.as_deref(),
        location: mapped.location.as_deref(),
        starts_at: &mapped.starts_at,
        ends_at: &mapped.ends_at,
        all_day: mapped.all_day,
        rich_description: mapped.flags.rich_description,
        reminder: reminders::from_json(mapped.reminders_json.as_deref())
            .and_then(|minutes| minutes.first().copied()),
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
    let mut fields = fields(plan, start, end, recurrence);
    fields.title = &kept.title;
    fields.description = kept.description.as_deref();
    fields.location = kept.location.as_deref();
    fields.all_day = kept.all_day;
    fields.reminder = kept
        .reminders
        .as_ref()
        .map(|minutes| minutes.first().copied());
    fields.zone = Some(series_zone);
    if graph::changes_rich_description(&view, &fields) {
        return Err(SaveError::Validation(
            "backend.errors.calendarRichDescriptionReadOnly",
        ));
    }
    let patch = graph::patch_body(&view, &fields);
    if !patch.as_object().is_some_and(|fields| fields.is_empty()) {
        if let Err(error) = graph::update_event(
            pool,
            account_id,
            calendar_id,
            &mapped.remote_id,
            mapped.change_key.as_deref(),
            &patch,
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

/// Store what Graph returned. After Graph accepted the write, a local failure
/// asks for a sync rather than a retry that would apply it twice.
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
        let row = written.event.as_row();
        let event = repository
            .upsert_event_in_transaction(
                &mut transaction,
                outlook_event_write(account_id, &written.calendar_id, &row),
            )
            .await?;
        transaction.commit().await?;
        Ok(event)
    }
    .await;
    result.map_err(SaveError::RemoteCommittedLocalFailed)
}

/// Delete in Outlook, then drop the mirrored row. For a series the mirror is
/// read again, which removes the occurrences that went with it.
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
    let (remote_id, _) = remote_ids(edit)?;
    if scope == RecurrenceScope::Following {
        if let Some(split) = split_plan(pool, edit, remote_id, None).await? {
            return split::run(pool, &edit.event, None, SplitPlan::Outlook(split)).await;
        }
    }
    let result = if scope == RecurrenceScope::This {
        graph::delete_event(pool, account_id, remote_id, remote.remote_etag.as_deref()).await
    } else {
        match master_of(pool, account_id, remote_id).await? {
            None => {
                graph::delete_event(pool, account_id, remote_id, remote.remote_etag.as_deref())
                    .await
            }
            Some(master) => {
                graph::delete_event(
                    pool,
                    account_id,
                    &master.event.remote_id,
                    master.event.change_key.as_deref(),
                )
                .await
            }
        }
    };
    if let Err(error) = result {
        return Err(remote_error(pool, account_id, error).await);
    }
    if scope != RecurrenceScope::This {
        resync(pool, account_id).await;
    }
    match CalendarRepository::new(pool)
        .delete_event(account_id, &edit.event.id)
        .await
    {
        Ok(()) | Err(CalendarError::EventNotFound) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
