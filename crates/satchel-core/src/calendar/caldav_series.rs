//! Editing and deleting occurrences of a series kept in a CalDAV (or local)
//! resource: one occurrence (override or EXDATE), the whole series, or "this and
//! following", which on a server is a journalled split (ADR 0028).
use chrono::{DateTime, Utc};
use sqlx::SqlitePool;

use super::ics_series::{self, OccurrenceFields};
use super::split::{self, Moved, Shift, SplitPlan};
use super::{
    carried, ics, mirror_puts, put_resource, rescheduled_master, shown_occurrence, time_text, Plan,
    Put, RecurrenceScope, Row, SaveError, Shown, Values,
};
use crate::db::accounts::CalendarAccountConnection;
use crate::db::calendar::{CalendarEventEditState, CalendarEventRecord, CalendarRepository};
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
            let new_uid = format!("{suffix}@satchel.local");
            let halves = halves(plan, existing, raw, occurrence, &new_uid, &account.email)?;
            if event.source != "local" {
                let remote = split::caldav::Plan::new(
                    account,
                    existing,
                    raw,
                    halves.ended,
                    Some((new_uid.clone(), halves.continuation)),
                )?;
                let new_id = remote.next.as_ref().map(|next| next.row_id.clone());
                split::run(pool, event, Some(new_uid), SplitPlan::Caldav(remote)).await?;
                return CalendarRepository::new(pool)
                    .get_event(&account.id, new_id.as_deref().unwrap_or(&event.id))
                    .await
                    .map_err(SaveError::RemoteCommittedLocalFailed);
            }
            let new_id = format!("cal-{suffix}");
            let row = Row {
                title: &halves.values.title,
                description: halves.values.description.as_deref(),
                location: halves.values.location.as_deref(),
                starts_at: time_text(halves.shift.start, halves.shift.all_day),
                ends_at: time_text(halves.shift.end, halves.shift.all_day),
                all_day: halves.shift.all_day,
                attendees_json: event.attendees_json.clone(),
            };
            // Both halves commit in one SQLite transaction.
            let created = Put {
                id: &new_id,
                uid: &new_uid,
                existing: None,
                ics: &halves.continuation,
                row: &row,
                invite: None,
                collection: None,
            };
            let ended = Put {
                id: &event.id,
                uid: &event.uid,
                existing: Some(existing),
                ics: &halves.ended,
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

/// A series cut in two, with the edit applied to the second half.
struct Halves {
    ended: String,
    continuation: String,
    /// What the new series' master says.
    values: super::Carried,
    shift: Shift,
}

fn halves(
    plan: &Plan<'_>,
    existing: &CalendarEventEditState,
    raw: &str,
    occurrence: DateTime<Utc>,
    new_uid: &str,
    email: &str,
) -> Result<Halves, SaveError> {
    let event = &existing.event;
    let input = plan.input;
    let split = ics_series::split_at(raw, &event.uid, new_uid, occurrence)?;
    let all_day = event.all_day == 1;
    let length = super::parse_calendar_time(&event.ends_at, all_day)?
        .signed_duration_since(master_start(event)?);
    let end = occurrence
        .checked_add_signed(length)
        .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?;
    let displayed = ics_series::find_occurrence(raw, occurrence)
        .ok_or(SaveError::Validation(OCCURRENCE_INVALID))?;
    let shown = shown_occurrence(event, &displayed);
    let shown_all_day = shown.all_day == 1;
    // Only what the edit changed against the occurrence goes to the new master.
    let mut values = carried(plan, &Values::of(&shown), &Values::of(event));
    let mut master_input = input.clone();
    master_input.title.clone_from(&values.title);
    master_input.description.clone_from(&values.description);
    master_input.location.clone_from(&values.location);
    master_input.all_day = all_day;
    master_input.reminders = values.reminders.clone();
    let record = CalendarEventRecord {
        uid: new_uid.to_string(),
        starts_at: time_text(occurrence, all_day),
        ends_at: time_text(end, all_day),
        ..event.clone()
    };
    // The text goes in first, at the old times; moving them is its own step.
    let mut continuation = ics::patch_event(
        &split.continuation,
        &record,
        &master_input,
        occurrence,
        end,
        email,
        true,
    )?;
    let zone = match ics_series::spelling_of(raw, &event.uid)? {
        ics_series::Spelling::Zone(zone, _) => zone,
        _ => chrono_tz::UTC,
    };
    let shift = Shift::of(
        occurrence,
        length,
        all_day,
        zone,
        &Moved {
            edit: &Shown {
                shown: (
                    super::parse_calendar_time(&shown.starts_at, shown_all_day)?,
                    super::parse_calendar_time(&shown.ends_at, shown_all_day)?,
                ),
                edited: (plan.starts_at, plan.ends_at),
            },
            shown_all_day,
            edited_all_day: input.all_day,
        },
    )?;
    if !shift.keeps_starts() || shift.end - shift.start != length {
        continuation = ics_series::reschedule(&continuation, new_uid, &shift)?;
    }
    // The opened occurrence was an exception: it takes the form's values too.
    if displayed.override_event.is_some() {
        let fields = OccurrenceFields {
            title: plan.title,
            description: input.description.as_deref(),
            location: input.location.as_deref(),
            starts_at: plan.starts_at,
            ends_at: plan.ends_at,
            all_day: input.all_day,
            reminders: plan.reminders.as_deref(),
        };
        continuation =
            ics_series::override_occurrence(&continuation, new_uid, shift.start, &fields)?;
    }
    if let Some(rrule) = plan.rrule() {
        continuation = ics_series::with_rrule(&continuation, new_uid, &rrule)?;
    }
    values.all_day = shift.all_day;
    Ok(Halves {
        ended: split.ended,
        continuation,
        values,
        shift,
    })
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
            let ended = ics_series::split_at(raw, &event.uid, "dropped", occurrence)?.ended;
            if event.source != "local" {
                let remote = split::caldav::Plan::new(account, existing, raw, ended, None)?;
                split::run(pool, event, None, SplitPlan::Caldav(remote)).await?;
                return Ok(true);
            }
            ended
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
