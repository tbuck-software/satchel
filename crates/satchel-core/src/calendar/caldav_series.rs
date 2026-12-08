//! Editing and deleting occurrences of a series kept in a CalDAV (or local)
//! resource: one occurrence (override or EXDATE) or the whole series. "This and
//! following" exists for local calendars only: a remote split needs a
//! persisted two-phase operation (docs/adr/0027-serie-ab-hier-nur-lokal.md).
use chrono::{DateTime, Utc};
use sqlx::SqlitePool;

use super::ics_series::{self, OccurrenceFields};
use super::{
    carried, ics, mirror_puts, put_resource, rescheduled_master, shown_occurrence, time_text, Plan,
    Put, RecurrenceScope, Row, SaveError, Shown, Values,
};
use crate::db::accounts::CalendarAccountConnection;
use crate::db::calendar::{CalendarEventEditState, CalendarEventRecord};
use crate::sync::queue::SyncQueue;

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

const FOLLOWING_REMOTE: &str = "backend.errors.calendarFollowingRemoteUnsupported";
const OCCURRENCE_INVALID: &str = "backend.errors.calendarOccurrenceInvalid";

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
    if input.scope == RecurrenceScope::Following && event.source != "local" {
        return Err(SaveError::Validation(FOLLOWING_REMOTE));
    }
    // A bare master id names the whole series and needs an explicit All; a
    // narrower scope without an occurrence is an error, never All.
    let occurrence = match (plan.occurrence, input.scope) {
        (Some(at), _) => at,
        (None, RecurrenceScope::All) => first,
        (None, _) => return Err(SaveError::Validation(OCCURRENCE_INVALID)),
    };
    let scope = match plan.occurrence {
        Some(_) => effective_scope(input.scope, occurrence, first),
        None => RecurrenceScope::All,
    };
    let displayed = ics_series::find_occurrence(raw, occurrence);
    // The occurrence must still be in the resource (generated or overridden):
    // a stale id never reaches an override or an EXDATE.
    if plan.occurrence.is_some() && displayed.is_none() && scope != RecurrenceScope::All {
        return Err(SaveError::Validation(OCCURRENCE_INVALID));
    }
    let reminders = plan.reminders.as_deref();
    match scope {
        RecurrenceScope::This => {
            ics_series::require_organizer(raw, &event.uid, &account.email)?;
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
            // The edit is measured against the occurrence as shown, which may
            // have been moved; its original start only identifies it.
            let shown_row = displayed
                .as_ref()
                .map(|shown| shown_occurrence(event, shown));
            let master_all_day = event.all_day == 1;
            let master_end = super::parse_calendar_time(&event.ends_at, master_all_day)?;
            let (shown_start, shown_end) = match &shown_row {
                Some(shown) => {
                    let day = shown.all_day == 1;
                    (
                        super::parse_calendar_time(&shown.starts_at, day)?,
                        super::parse_calendar_time(&shown.ends_at, day)?,
                    )
                }
                None => (first, master_end),
            };
            let zone = match ics_series::spelling_of(raw, &event.uid)? {
                ics_series::Spelling::Zone(zone, _) => Some(zone),
                _ => None,
            };
            let (start, end) = rescheduled_master(
                (first, master_end),
                &Shown {
                    shown: (shown_start, shown_end),
                    edited: (plan.starts_at, plan.ends_at),
                },
                zone,
            )?;
            // Only what the edit changed against the occurrence goes to the master.
            let master_values = Values::of(event);
            let shown_values = shown_row
                .as_ref()
                .map_or_else(|| Values::of(event), Values::of);
            let kept = carried(plan, &shown_values, &master_values);
            let mut master_input = input.clone();
            master_input.title.clone_from(&kept.title);
            master_input.description.clone_from(&kept.description);
            master_input.location.clone_from(&kept.location);
            master_input.all_day = kept.all_day;
            master_input.reminders = kept.reminders.clone();
            let ics =
                ics::patch_event(raw, event, &master_input, start, end, &account.email, true)?;
            let row = Row {
                title: &kept.title,
                description: kept.description.as_deref(),
                location: kept.location.as_deref(),
                starts_at: time_text(start, kept.all_day),
                ends_at: time_text(end, kept.all_day),
                all_day: kept.all_day,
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
            let suffix = uuid::Uuid::new_v4();
            let (new_uid, new_id) = (format!("{suffix}@satchel.local"), format!("cal-{suffix}"));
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
            // Both halves commit in one SQLite transaction.
            let created = Put {
                id: &new_id,
                uid: &new_uid,
                existing: None,
                ics: &continuation,
                row: &row,
                invite: None,
                collection: None,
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
            let mut rows =
                mirror_puts(pool, queue, account, vec![(created, None), (ended, None)]).await?;
            Ok(rows.remove(0))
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
    if scope == RecurrenceScope::Following && event.source != "local" {
        return Err(SaveError::Validation(FOLLOWING_REMOTE));
    }
    let Some(occurrence) = occurrence else {
        // Only an explicit All takes the master away.
        return match scope {
            RecurrenceScope::All => Ok(false),
            _ => Err(SaveError::Validation(OCCURRENCE_INVALID)),
        };
    };
    let effective = effective_scope(scope, occurrence, first);
    // A stale occurrence id never becomes an EXDATE or a split.
    if effective != RecurrenceScope::All && ics_series::find_occurrence(raw, occurrence).is_none() {
        return Err(SaveError::Validation(OCCURRENCE_INVALID));
    }
    let ics = match effective {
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
