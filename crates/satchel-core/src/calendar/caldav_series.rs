//! Editing and deleting occurrences of a series kept in a CalDAV (or local)
//! resource: one occurrence (override or EXDATE), this and the following
//! (the series ends, a new one carries on), or the whole series.
use chrono::{DateTime, Utc};
use sqlx::SqlitePool;

use super::ics_series::{self, OccurrenceFields, Spelling};
use super::{
    build_request_ics, ics, put_resource, shifted, time_text, NewSeries, Plan, Put,
    RecurrenceScope, Row, SaveError,
};
use crate::db::accounts::CalendarAccountConnection;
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

fn guests(event: &CalendarEventRecord) -> Vec<String> {
    let stored: Vec<serde_json::Value> =
        serde_json::from_str(&event.attendees_json).unwrap_or_default();
    let list: Vec<String> = stored
        .iter()
        .filter_map(|value| {
            value
                .as_str()
                .or_else(|| value.get("email").and_then(|email| email.as_str()))
        })
        .map(str::to_string)
        .collect();
    super::normalize_attendees(&list)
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
                },
            )
            .await
        }
        RecurrenceScope::All => {
            let span = plan.ends_at.signed_duration_since(plan.starts_at);
            let start = shifted(first, occurrence, plan.starts_at)?;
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
                },
            )
            .await
        }
        RecurrenceScope::Following => {
            let rrule = ics_series::continued_rule(raw, &event.uid, occurrence)?;
            let zone = match ics_series::spelling_of(raw, &event.uid)? {
                Spelling::Zone(zone, _) => zone,
                _ => plan.zone,
            };
            let uid = format!("{}@satchel.local", uuid::Uuid::new_v4());
            let guests = guests(event);
            let ics = build_request_ics(
                &uid,
                plan.title,
                input.description.as_deref(),
                input.location.as_deref(),
                plan.starts_at,
                plan.ends_at,
                input.all_day,
                &account.email,
                account.display_name.as_deref(),
                &guests,
                &NewSeries {
                    rrule: Some(rrule),
                    zone,
                    reminders: reminders.unwrap_or(&[]),
                },
            );
            let row = Row {
                title: plan.title,
                description: input.description.as_deref(),
                location: input.location.as_deref(),
                starts_at: time_text(plan.starts_at, input.all_day),
                ends_at: time_text(plan.ends_at, input.all_day),
                all_day: input.all_day,
                attendees_json: serde_json::to_string(&guests).unwrap_or_else(|_| "[]".into()),
            };
            // The new series first: a failure then leaves nothing missing.
            let created = put_resource(
                pool,
                queue,
                account,
                Put {
                    id: &format!("cal-{}", uuid::Uuid::new_v4()),
                    uid: &uid,
                    existing: None,
                    ics: &ics,
                    row: &row,
                    invite: None,
                },
            )
            .await?;
            let ended = ics_series::end_series_before(raw, &event.uid, occurrence)?;
            put_resource(
                pool,
                queue,
                account,
                Put {
                    id: &event.id,
                    uid: &event.uid,
                    existing: Some(existing),
                    ics: &ended,
                    row: &Row::of(event),
                    invite: None,
                },
            )
            .await?;
            Ok(created)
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
        RecurrenceScope::This => ics_series::exclude_occurrence(raw, &event.uid, occurrence)?,
        RecurrenceScope::Following => ics_series::end_series_before(raw, &event.uid, occurrence)?,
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
        },
    )
    .await?;
    Ok(true)
}
