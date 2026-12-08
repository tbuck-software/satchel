//! Editing and deleting occurrences of a series kept in a CalDAV (or local)
//! resource: one occurrence (override or EXDATE), this and the following
//! (the series ends, a new one carries on), or the whole series.
use chrono::{DateTime, Utc};
use sqlx::SqlitePool;

use super::ics_series::{self, OccurrenceFields};
use super::{
    ics, mirror_puts, put_resource, remote_put, shifted, shifted_wall, time_text, Plan, Put,
    RecurrenceScope, Row, SaveError,
};
use crate::db::accounts::CalendarAccountConnection;
use crate::db::calendar::CalendarRepository;
use crate::db::calendar::{CalendarEventEditState, CalendarEventRecord};
use crate::sync::queue::SyncQueue;

const NOT_FOUND: &str = "backend.errors.calendarEventNotFound";

fn master_start(event: &CalendarEventRecord) -> Result<DateTime<Utc>, SaveError> {
    super::parse_calendar_time(&event.starts_at, event.all_day == 1)
}

/// A split at the first occurrence is a change of the whole series.
fn effective_scope(
    scope: RecurrenceScope,
    occurrence: DateTime<Utc>,
    first: DateTime<Utc>,
) -> RecurrenceScope {
    match scope {
        RecurrenceScope::Following if occurrence == first => RecurrenceScope::All,
        other => other,
    }
}

/// The identity of the series a split carries on in: derived from what is
/// split, so a retry after a failure finds its own half-made continuation.
fn continuation_identity(uid: &str, at: DateTime<Utc>) -> (String, String) {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{uid}|{}", ics_series::key(at)).as_bytes());
    let hex: String = digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    (format!("{hex}@satchel.local"), format!("cal-{hex}"))
}

pub(super) async fn save_edit(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account: &CalendarAccountConnection,
    plan: &Plan<'_>,
    existing: &CalendarEventEditState,
    raw: &str,
) -> Result<CalendarEventRecord, SaveError> {
    let event = &existing.event;
    let input = plan.input;
    let first = master_start(event)?;
    let occurrence = plan.occurrence.unwrap_or(first);
    // An id without an occurrence names the whole series.
    let scope = match plan.occurrence {
        Some(_) => effective_scope(input.scope, occurrence, first),
        None => RecurrenceScope::All,
    };
    let reminders = plan.reminders.as_deref();
    match scope {
        RecurrenceScope::This => {
            ics_series::require_organizer(raw, &event.uid, &account.email)?;
            ics_series::find_occurrence(raw, occurrence).ok_or(SaveError::Validation(NOT_FOUND))?;
            let fields = OccurrenceFields {
                title: plan.title,
                description: input.description.as_deref(),
                location: input.location.as_deref(),
                starts_at: plan.starts_at,
                ends_at: plan.ends_at,
                all_day: input.all_day,
                reminders,
            };
            let ics = ics_series::override_occurrence(raw, &event.uid, occurrence, &fields)?;
            // The row keeps describing the series; the override shows in its expansion.
            put_resource(
                pool,
                queue,
                account,
                Put {
                    id: &event.id,
                    uid: &event.uid,
                    existing: Some(existing),
                    ics: &ics,
                    row: &Row::of(event),
                    invite: None,
                    collection: None,
                },
            )
            .await
        }
        RecurrenceScope::All => {
            let span = plan.ends_at.signed_duration_since(plan.starts_at);
            // A zoned series keeps its wall clock across a daylight-saving change.
            let start = match ics_series::spelling_of(raw, &event.uid)? {
                ics_series::Spelling::Zone(zone, _) => {
                    shifted_wall(first, occurrence, plan.starts_at, zone)?
                }
                _ => shifted(first, occurrence, plan.starts_at)?,
            };
            let end = start
                .checked_add_signed(span)
                .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?;
            let ics = ics::patch_event(raw, event, input, start, end, &account.email, true)?;
            let row = Row {
                title: plan.title,
                description: input.description.as_deref(),
                location: input.location.as_deref(),
                starts_at: time_text(start, input.all_day),
                ends_at: time_text(end, input.all_day),
                all_day: input.all_day,
                attendees_json: event.attendees_json.clone(),
            };
            put_resource(
                pool,
                queue,
                account,
                Put {
                    id: &event.id,
                    uid: &event.uid,
                    existing: Some(existing),
                    ics: &ics,
                    row: &row,
                    invite: None,
                    collection: None,
                },
            )
            .await
        }
        RecurrenceScope::Following => {
            ics_series::require_organizer(raw, &event.uid, &account.email)?;
            if event.source == "caldav"
                && (existing
                    .remote_href
                    .as_deref()
                    .is_none_or(|v| v.trim().is_empty())
                    || existing
                        .remote_etag
                        .as_deref()
                        .is_none_or(|v| v.trim().is_empty()))
            {
                return Err(SaveError::Validation(
                    "backend.errors.calendarRemoteUnavailable",
                ));
            }
            let (new_uid, new_id) = continuation_identity(&event.uid, occurrence);
            let split = ics_series::split_at(raw, &event.uid, &new_uid, occurrence)?;
            // The edit applies to the continuation; its guests, alarms and
            // exceptions came over with it.
            let all_day = event.all_day == 1;
            let length =
                super::parse_calendar_time(&event.ends_at, all_day)?.signed_duration_since(first);
            let carried = CalendarEventRecord {
                uid: new_uid.clone(),
                starts_at: time_text(occurrence, all_day),
                ends_at: time_text(
                    occurrence
                        .checked_add_signed(length)
                        .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?,
                    all_day,
                ),
                ..event.clone()
            };
            let continuation = ics::patch_event(
                &split.continuation,
                &carried,
                input,
                plan.starts_at,
                plan.ends_at,
                &account.email,
                true,
            )?;
            let row = Row {
                title: plan.title,
                description: input.description.as_deref(),
                location: input.location.as_deref(),
                starts_at: time_text(plan.starts_at, input.all_day),
                ends_at: time_text(plan.ends_at, input.all_day),
                all_day: input.all_day,
                attendees_json: event.attendees_json.clone(),
            };
            let repository = CalendarRepository::new(pool);
            // A continuation from an earlier, half-done split is kept, not made twice.
            let earlier = repository
                .event_edit_state_by_uid(&account.id, &new_uid)
                .await?;
            let created = Put {
                id: &new_id,
                uid: &new_uid,
                existing: None,
                ics: &continuation,
                row: &row,
                invite: None,
                collection: event.collection_href.as_deref(),
            };
            let created_remote = match earlier {
                Some(_) => None,
                None => remote_put(account, &created).await?,
            };
            let ended = Put {
                id: &event.id,
                uid: &event.uid,
                existing: Some(existing),
                ics: &split.ended,
                row: &Row::of(event),
                invite: None,
                collection: None,
            };
            let ended_remote = match remote_put(account, &ended).await {
                Ok(remote) => remote,
                Err(error) => {
                    // No second live series: take the new one back before failing.
                    if let Some(remote) = &created_remote {
                        if let Err(undo) = crate::providers::dav::delete_calendar_event_remote(
                            &account.config,
                            &remote.href,
                            remote.etag.as_deref(),
                        )
                        .await
                        {
                            tracing::warn!(%undo, "could not undo a half-done series split");
                        }
                    }
                    return Err(error);
                }
            };
            let mut writes = vec![(ended, ended_remote)];
            if earlier.is_none() {
                writes.insert(0, (created, created_remote));
            }
            let mut rows = mirror_puts(pool, queue, account, writes).await?;
            match earlier {
                Some(state) => Ok(state.event),
                None => Ok(rows.remove(0)),
            }
        }
    }
}

/// Delete what `scope` reaches. `Ok(false)`: the whole resource goes, which
/// the caller does as it does for any event.
pub(super) async fn delete(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account: &CalendarAccountConnection,
    existing: &CalendarEventEditState,
    raw: &str,
    occurrence: Option<DateTime<Utc>>,
    scope: RecurrenceScope,
) -> Result<bool, SaveError> {
    let event = &existing.event;
    let first = master_start(event)?;
    let Some(occurrence) = occurrence else {
        return Ok(false);
    };
    let ics = match effective_scope(scope, occurrence, first) {
        RecurrenceScope::All => return Ok(false),
        RecurrenceScope::This => {
            ics_series::require_organizer(raw, &event.uid, &account.email)?;
            ics_series::exclude_occurrence(raw, &event.uid, occurrence)?
        }
        RecurrenceScope::Following => {
            ics_series::require_organizer(raw, &event.uid, &account.email)?;
            ics_series::split_at(raw, &event.uid, "dropped", occurrence)?.ended
        }
    };
    put_resource(
        pool,
        queue,
        account,
        Put {
            id: &event.id,
            uid: &event.uid,
            existing: Some(existing),
            ics: &ics,
            row: &Row::of(event),
            invite: None,
            collection: None,
        },
    )
    .await?;
    Ok(true)
}
