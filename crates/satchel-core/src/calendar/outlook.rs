//! Event writes for Outlook calendars: Graph first, then the mirror.
//!
//! The mirror holds one row per occurrence (the calendar view), so a change
//! to a series goes to the series' master and the mirror is read again.

use serde_json::{json, Value};
use sqlx::SqlitePool;

use super::{
    normalize_attendees, parse_calendar_time, reminders, shifted_wall, Plan, RecurrenceScope,
    SaveError,
};
use crate::db::calendar::{
    outlook_event_write, CalendarError, CalendarEventEditState, CalendarEventRecord,
    CalendarEventSyncState, CalendarRepository,
};
use crate::providers::outlook::calendar::{
    self as graph, EventFields, MirroredEventView, SeriesMaster, WriteError, WrittenEvent,
};

/// Message key for a write refused because the event moved on in Outlook.
const CHANGED_REMOTELY: &str = "backend.errors.outlookEventChangedRemotely";
const READ_ONLY: &str = "backend.errors.calendarEventReadOnly";
const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";
const UNAVAILABLE: &str = "backend.errors.calendarRemoteUnavailable";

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
        // Graph keeps one reminder; the editor offers one.
        reminder: plan
            .reminders
            .as_ref()
            .map(|minutes| minutes.first().copied()),
        zone: recurrence.is_some().then_some(plan.zone),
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
        Err(_) => mirror(pool, account_id, written, None).await,
    }
}

/// Changes to a mirrored Outlook event. Guests stay as they are: changing them
/// means scheduling messages this form does not offer, as for CalDAV.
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
    let (remote_id, calendar_id) = remote_ids(existing)?;
    if event.recurrence_instance == 1 && plan.input.scope != RecurrenceScope::This {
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

/// The master's recurrence ended on the day before `occurrence_day`.
fn truncated(
    master: &SeriesMaster,
    occurrence_day: chrono::NaiveDate,
    zone: &str,
) -> Result<Value, SaveError> {
    let last = occurrence_day
        .pred_opt()
        .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?;
    let start = master.recurrence["range"]["startDate"]
        .as_str()
        .and_then(|day| chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok())
        .ok_or(SaveError::Validation(UNSUPPORTED))?;
    Ok(ranged(
        &master.recurrence,
        start,
        json!({ "type": "endDate", "endDate": last.format("%Y-%m-%d").to_string() }),
        zone,
    ))
}

/// Stable `transactionId` of the continuation of `master` split at `boundary`.
fn continuation_transaction(master: &str, boundary: chrono::DateTime<chrono::Utc>) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{master}\0{}", boundary.to_rfc3339()).as_bytes());
    crate::utils::hex::lower_hex(&digest)[..32].to_string()
}

/// A change that reaches the series: all of it, or from this occurrence on.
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
    let own_start = parse_calendar_time(&event.starts_at, event.all_day == 1)?;
    let master_start = parse_calendar_time(&mapped.starts_at, mapped.all_day)?;
    // A moved instance still belongs to the rule at the start it replaced.
    let boundary = master.original_start.unwrap_or(own_start);
    let scope = match plan.input.scope {
        RecurrenceScope::Following if boundary <= master_start => RecurrenceScope::All,
        other => other,
    };
    let span = plan.ends_at.signed_duration_since(plan.starts_at);
    // The series keeps the zone it was written in (Windows names mapped).
    let series_zone = master.recurrence["range"]["recurrenceTimeZone"]
        .as_str()
        .and_then(crate::calendar::zones::iana)
        .unwrap_or(plan.zone);
    let zone = series_zone.name();
    if scope == RecurrenceScope::All {
        if mapped.flags.read_only {
            return Err(SaveError::Validation(READ_ONLY));
        }
        let start = shifted_wall(master_start, boundary, plan.starts_at, series_zone)?;
        let end = start
            .checked_add_signed(span)
            .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?;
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
        let mut fields = fields(plan, start, end, recurrence);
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
    } else {
        let day = if plan.input.all_day {
            boundary.date_naive()
        } else {
            boundary.with_timezone(&series_zone).date_naive()
        };
        let carried = match plan.rule.as_ref() {
            Some(_) => graph_rule(plan).ok_or(SaveError::Validation(UNSUPPORTED))?,
            None => {
                let range = &master.recurrence["range"];
                let end = match range["type"].as_str() {
                    Some("numbered") => {
                        let count = range["numberOfOccurrences"]
                            .as_u64()
                            .ok_or(SaveError::Validation(UNSUPPORTED))?;
                        let before = match graph::occurrences_before(
                            pool,
                            account_id,
                            &mapped.remote_id,
                            master_start,
                            boundary,
                        )
                        .await
                        {
                            Ok(before) => before as u64,
                            Err(error) => return Err(remote_error(pool, account_id, error).await),
                        };
                        let left = count
                            .checked_sub(before)
                            .filter(|left| *left > 0)
                            .ok_or(SaveError::Validation(UNSUPPORTED))?;
                        json!({ "type": "numbered", "numberOfOccurrences": left })
                    }
                    Some("endDate") => {
                        json!({ "type": "endDate", "endDate": range["endDate"].clone() })
                    }
                    _ => json!({ "type": "noEnd" }),
                };
                ranged(&master.recurrence, day, end, zone)
            }
        };
        // The same split always carries the same transaction id, so a retry
        // gets the continuation back instead of a second one.
        let invite: &[String] = &[];
        let transaction = continuation_transaction(&mapped.remote_id, boundary);
        let mut next_fields = fields(plan, plan.starts_at, plan.ends_at, Some(carried));
        next_fields.zone = Some(series_zone);
        let created = match graph::create_event_with(
            pool,
            account_id,
            Some(calendar_id),
            &next_fields,
            invite,
            &transaction,
        )
        .await
        {
            Ok(created) => created,
            Err(error) => return Err(remote_error(pool, account_id, error).await),
        };
        let patch = json!({ "recurrence": truncated(master, day, zone)? });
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
            // Two live series must not outlast the failure: take the new one back.
            let _ = graph::delete_event(
                pool,
                account_id,
                &created.event.remote_id,
                created.event.change_key.as_deref(),
            )
            .await;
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
    scope: RecurrenceScope,
) -> Result<(), SaveError> {
    if remote.read_only == 1 {
        return Err(SaveError::Validation(READ_ONLY));
    }
    let account_id = &remote.account_id;
    let (remote_id, _) = remote_ids(edit)?;
    let scope = if edit.event.recurrence_instance == 1 {
        scope
    } else {
        RecurrenceScope::This
    };
    let result = if scope == RecurrenceScope::This {
        graph::delete_event(pool, account_id, remote_id, remote.remote_etag.as_deref()).await
    } else {
        match master_of(pool, account_id, remote_id).await? {
            None => {
                graph::delete_event(pool, account_id, remote_id, remote.remote_etag.as_deref())
                    .await
            }
            Some(master) => {
                let own_start =
                    parse_calendar_time(&edit.event.starts_at, edit.event.all_day == 1)?;
                let own_start = master.original_start.unwrap_or(own_start);
                let master_start =
                    parse_calendar_time(&master.event.starts_at, master.event.all_day)?;
                if scope == RecurrenceScope::All || own_start <= master_start {
                    graph::delete_event(
                        pool,
                        account_id,
                        &master.event.remote_id,
                        master.event.change_key.as_deref(),
                    )
                    .await
                } else {
                    let zone = master.recurrence["range"]["recurrenceTimeZone"]
                        .as_str()
                        .and_then(crate::calendar::zones::iana)
                        .unwrap_or(chrono_tz::UTC);
                    let day = if edit.event.all_day == 1 {
                        own_start.date_naive()
                    } else {
                        own_start.with_timezone(&zone).date_naive()
                    };
                    let patch = json!({ "recurrence": truncated(&master, day, zone.name())? });
                    graph::update_event(
                        pool,
                        account_id,
                        edit.event.collection_href.as_deref().unwrap_or_default(),
                        &master.event.remote_id,
                        master.event.change_key.as_deref(),
                        &patch,
                    )
                    .await
                    .map(|_| ())
                }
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
