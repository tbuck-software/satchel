//! Calendar event application service. No window or mail-worker dependencies.
use crate::db::accounts::{AccountError, AccountRepository, CalendarAccountConnection};
use crate::db::calendar::{
    CalendarError, CalendarEventEditState, CalendarEventRecord, CalendarEventWrite,
    CalendarRepository,
};
use crate::drafts::outgoing::{OutgoingAttachmentInput, OutgoingMessageInput};
use crate::drafts::send_queue::{build_send_action, SendActionPayload};
use crate::sync::queue::{QueuedAction, SyncQueue};
use chrono::{DateTime, Duration, LocalResult, TimeZone, Utc};
use chrono_tz::Tz;
use sqlx::SqlitePool;

pub mod availability;
mod caldav_series;
pub(crate) mod content_lines;
pub mod due;
pub mod free_busy;
mod google;
mod ics;
mod ics_series;
mod outlook;
pub mod reminders;
pub mod schedule;
pub mod series;
pub(crate) mod vtimezone;
pub(crate) mod zones;

pub use series::{RecurrenceInput, RecurrenceScope};

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("{0}")]
    Validation(&'static str),
    #[error(transparent)]
    Account(#[from] AccountError),
    #[error(transparent)]
    Calendar(#[from] CalendarError),
    #[error("CalDAV write failed: {0}")]
    Remote(String),
    #[error("remote event saved but local mirror failed: {0}")]
    RemoteCommittedLocalFailed(#[source] CalendarError),
    #[error("calendar invitation could not be queued: {0}")]
    Invitation(String),
}

#[derive(Debug, Clone, Default)]
pub struct EventInput {
    /// A row id, or `<row id>#occ:<original start>` for one occurrence of a series.
    pub id: Option<String>,
    /// The editor's original revision. Legacy callers may omit this precondition.
    pub expected_updated_at: Option<String>,
    pub account_id: String,
    pub title: String,
    pub description: Option<String>,
    pub location: Option<String>,
    /// YYYY-MM-DD for all-day events; RFC3339 for timed events.
    pub starts_at: String,
    /// Exclusive end in the same representation as starts_at.
    pub ends_at: String,
    pub all_day: bool,
    pub attendees: Vec<String>,
    pub send_invites: bool,
    /// Which occurrences of a series the change reaches.
    pub scope: RecurrenceScope,
    /// Minutes before the start; `None` leaves the event's reminders alone.
    pub reminders: Option<Vec<i64>>,
    /// Repeats a new event, or makes a single one repeat.
    pub recurrence: Option<RecurrenceInput>,
    /// IANA zone the editor works in; recurring events are written in it.
    pub time_zone: Option<String>,
}

/// Where a new event of an account is written.
enum NewEventTarget {
    Outlook,
    Google,
    GoogleReadOnly,
    Local,
}

async fn new_event_target(pool: &SqlitePool, account_id: &str, config: &str) -> NewEventTarget {
    use crate::providers::google_calendar::write;
    if crate::providers::outlook::calendar::calendar_granted(config) {
        NewEventTarget::Outlook
    } else if write::write_granted(config) {
        NewEventTarget::Google
    } else if write::calendar_connected(config)
        || write::legacy_mirror(pool, account_id, config).await
    {
        NewEventTarget::GoogleReadOnly
    } else {
        NewEventTarget::Local
    }
}

/// Reminders a new event of this account can carry, by where it will be saved.
pub async fn new_event_reminder_limit(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<u32, SaveError> {
    let account = AccountRepository::new(pool)
        .calendar_connection(account_id)
        .await?;
    Ok(
        match new_event_target(pool, account_id, &account.config).await {
            NewEventTarget::Outlook => 1,
            _ => reminders::MAX_REMINDERS as u32,
        },
    )
}

/// An input checked once, for every provider alike.
pub(crate) struct Plan<'a> {
    pub input: &'a EventInput,
    pub title: &'a str,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub attendees: Vec<String>,
    pub reminders: Option<Vec<i64>>,
    pub zone: chrono_tz::Tz,
    pub rule: Option<series::RecurrenceRule>,
    /// Original start of the occurrence being edited.
    pub occurrence: Option<DateTime<Utc>>,
    pub row_id: String,
}

impl Plan<'_> {
    /// The local calendar day the first (or only) occurrence starts on.
    pub fn start_date(&self) -> chrono::NaiveDate {
        if self.input.all_day {
            self.starts_at.date_naive()
        } else {
            self.starts_at.with_timezone(&self.zone).date_naive()
        }
    }

    /// RRULE of a new series, when the editor asked for one.
    pub fn rrule(&self) -> Option<String> {
        self.rule
            .as_ref()
            .map(|rule| rule.rrule(self.start_date(), self.input.all_day, self.zone))
    }
}

struct Invitation {
    pub account_id: String,
    pub attendees: Vec<String>,
    pub title: String,
    pub description: Option<String>,
    pub ics: String,
}

/// The row fields a written resource is mirrored with.
pub(crate) struct Row<'a> {
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub starts_at: String,
    pub ends_at: String,
    pub all_day: bool,
    pub attendees_json: String,
}

impl<'a> Row<'a> {
    /// The row as the stored event already has it.
    pub fn of(event: &'a CalendarEventRecord) -> Self {
        Self {
            title: &event.title,
            description: event.description.as_deref(),
            location: event.location.as_deref(),
            starts_at: event.starts_at.clone(),
            ends_at: event.ends_at.clone(),
            all_day: event.all_day == 1,
            attendees_json: event.attendees_json.clone(),
        }
    }
}

pub(crate) fn time_text(time: DateTime<Utc>, all_day: bool) -> String {
    if all_day {
        time.format("%Y-%m-%d").to_string()
    } else {
        time.to_rfc3339()
    }
}

/// Remote writes precede the mirror. A remote error leaves local state alone;
/// after remote success a mirror failure requires a sync before retrying.
/// Local events and their invitation queue entries commit atomically. The
/// existing mail worker owns delivery and retry after the transaction commits.
pub async fn save_event(
    pool: &SqlitePool,
    queue: &SyncQueue,
    mut input: EventInput,
) -> Result<CalendarEventRecord, SaveError> {
    let reminders = input
        .reminders
        .as_deref()
        .map(reminders::normalize)
        .transpose()
        .map_err(SaveError::Validation)?;
    input.reminders.clone_from(&reminders);
    let starts_at = parse_calendar_time(&input.starts_at, input.all_day)?;
    let ends_at = parse_calendar_time(&input.ends_at, input.all_day)?;
    if ends_at <= starts_at {
        return Err(SaveError::Validation(
            "backend.errors.calendarEventEndInvalid",
        ));
    }
    let title = input.title.trim();
    if title.is_empty() {
        return Err(SaveError::Validation(
            "backend.errors.calendarTitleRequired",
        ));
    }
    let zone = series::parse_zone(input.time_zone.as_deref()).map_err(SaveError::Validation)?;
    let rule = input
        .recurrence
        .as_ref()
        .map(series::RecurrenceRule::parse)
        .transpose()
        .map_err(SaveError::Validation)?;

    let account = AccountRepository::new(pool)
        .calendar_connection(&input.account_id)
        .await?;

    let (row_id, occurrence) = match input.id.as_deref() {
        Some(id) => {
            let (row, at) = series::split_occurrence_id(id).map_err(SaveError::Validation)?;
            (row.to_string(), at)
        }
        None => (format!("cal-{}", uuid::Uuid::new_v4()), None),
    };
    let plan = Plan {
        input: &input,
        title,
        starts_at,
        ends_at,
        attendees: normalize_attendees(&input.attendees),
        reminders,
        zone,
        rule,
        occurrence,
        row_id,
    };
    if let Some(rule) = &plan.rule {
        if rule.ends_before(plan.start_date()) {
            return Err(SaveError::Validation(
                "backend.errors.calendarRecurrenceInvalid",
            ));
        }
    }
    let repository = CalendarRepository::new(pool);
    let existing = repository
        .event_edit_state(&input.account_id, &plan.row_id)
        .await?;
    if input.id.is_some() && existing.is_none() {
        return Err(CalendarError::EventNotFound.into());
    }
    if let Some(existing) = &existing {
        if input
            .expected_updated_at
            .as_deref()
            .is_some_and(|version| version != existing.event.updated_at.as_str())
        {
            return Err(CalendarError::EventChanged.into());
        }
        if input.scope == RecurrenceScope::Following && existing.event.source != "local" {
            return Err(SaveError::Validation(
                "backend.errors.calendarFollowingRemoteUnsupported",
            ));
        }
        match existing.event.source.as_str() {
            "outlook" => return outlook::save_edit(pool, &plan, existing).await,
            "google" => return google::save_edit(pool, &plan, existing).await,
            "local" | "caldav" => {}
            _ => {
                return Err(SaveError::Validation(
                    "backend.errors.calendarEditUnsupported",
                ))
            }
        }
    } else {
        match new_event_target(pool, &input.account_id, &account.config).await {
            NewEventTarget::Outlook => return outlook::save_new(pool, &plan).await,
            NewEventTarget::Google => return google::save_new(pool, &plan).await,
            // Saving to the local calendar instead would hide the event from
            // the user's Google calendar without a word.
            NewEventTarget::GoogleReadOnly => {
                return Err(SaveError::Validation(
                    "backend.errors.googleCalendarWriteAccessMissing",
                ))
            }
            NewEventTarget::Local => {}
        }
    }

    let id = plan.row_id.clone();
    let uid = existing
        .as_ref()
        .map(|row| row.event.uid.clone())
        .unwrap_or_else(|| format!("{}@satchel.local", uuid::Uuid::new_v4()));
    let attendees = &plan.attendees;
    let ics = if let Some(existing) = &existing {
        let original = existing.raw_ics.as_deref().ok_or(SaveError::Validation(
            "backend.errors.calendarEditUnsupported",
        ))?;
        if ics_series::is_series(original, &existing.event.uid)? {
            return caldav_series::save_edit(pool, queue, &account, &plan, existing, original)
                .await;
        }
        if plan.occurrence.is_some() {
            // An occurrence id of something that does not repeat.
            return Err(SaveError::Validation(
                "backend.errors.calendarOccurrenceInvalid",
            ));
        }
        let mut patched = ics::patch_event(
            original,
            &existing.event,
            &input,
            starts_at,
            ends_at,
            &account.email,
            false,
        )?;
        if let Some(rrule) = plan.rrule() {
            patched = ics_series::with_rrule(&patched, &existing.event.uid, &rrule)?;
        }
        patched
    } else {
        build_request_ics(
            &uid,
            title,
            input.description.as_deref(),
            input.location.as_deref(),
            starts_at,
            ends_at,
            input.all_day,
            &account.email,
            account.display_name.as_deref(),
            attendees,
            &NewSeries {
                rrule: plan.rrule(),
                zone,
                reminders: plan.reminders.as_deref().unwrap_or(&[]),
            },
        )
    };
    let attendees_json = existing
        .as_ref()
        .map(|row| row.event.attendees_json.clone())
        .unwrap_or_else(|| serde_json::to_string(attendees).expect("string list serializes"));
    let row = Row {
        title,
        description: input.description.as_deref(),
        location: input.location.as_deref(),
        starts_at: time_text(starts_at, input.all_day),
        ends_at: time_text(ends_at, input.all_day),
        all_day: input.all_day,
        attendees_json,
    };
    put_resource(
        pool,
        queue,
        &account,
        Put {
            id: &id,
            uid: &uid,
            existing: existing.as_ref(),
            ics: &ics,
            row: &row,
            invite: (input.send_invites && !attendees.is_empty()).then_some(Invite {
                attendees: attendees.clone(),
                title: title.to_string(),
                description: input.description.clone(),
            }),
            collection: None,
        },
    )
    .await
}

pub(crate) struct Invite {
    pub attendees: Vec<String>,
    pub title: String,
    pub description: Option<String>,
}

pub(crate) struct Put<'a> {
    pub id: &'a str,
    pub uid: &'a str,
    pub existing: Option<&'a CalendarEventEditState>,
    pub ics: &'a str,
    pub row: &'a Row<'a>,
    /// Mailed only when the resource stays local: a CalDAV server schedules itself.
    pub invite: Option<Invite>,
    /// A new resource goes into this collection; `None` picks the first one.
    pub collection: Option<&'a str>,
}

/// The CalDAV write of one resource; `None` when the account has no CalDAV
/// service and the resource stays local.
pub(crate) async fn remote_put(
    account: &CalendarAccountConnection,
    put: &Put<'_>,
) -> Result<Option<crate::providers::dav::RemoteCalendarWrite>, SaveError> {
    let existing_remote = put.existing.filter(|row| row.event.source == "caldav");
    if existing_remote.is_some_and(|row| {
        row.remote_href
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
            || row
                .remote_etag
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
    }) {
        return Err(SaveError::Validation(
            "backend.errors.calendarRemoteUnavailable",
        ));
    }
    let remote = crate::providers::dav::put_calendar_event(
        &account.config,
        put.uid,
        put.ics,
        existing_remote.and_then(|row| row.remote_href.as_deref()),
        existing_remote.and_then(|row| row.remote_etag.as_deref()),
        put.collection,
    )
    .await
    .map_err(|error| {
        tracing::warn!(%error, account_id = %account.id, "CalDAV event write failed");
        SaveError::Remote(error)
    })?;
    if existing_remote.is_some() && remote.is_none() {
        return Err(SaveError::Validation(
            "backend.errors.calendarRemoteUnavailable",
        ));
    }
    Ok(remote)
}

/// Write a resource to the account's CalDAV server (or keep it local), then
/// mirror it. The remote write comes first; see [`save_event`].
pub(crate) async fn put_resource(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account: &CalendarAccountConnection,
    put: Put<'_>,
) -> Result<CalendarEventRecord, SaveError> {
    let remote = remote_put(account, &put).await?;
    let mut rows = mirror_puts(pool, queue, account, vec![(put, remote)]).await?;
    Ok(rows.remove(0))
}

/// Mirror already-written resources in one transaction: a split of a local
/// series never leaves one half behind.
pub(crate) async fn mirror_puts(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account: &CalendarAccountConnection,
    writes: Vec<(Put<'_>, Option<crate::providers::dav::RemoteCalendarWrite>)>,
) -> Result<Vec<CalendarEventRecord>, SaveError> {
    let repository = CalendarRepository::new(pool);
    let committed_remote = writes.iter().any(|(_, remote)| remote.is_some());
    let mut prepared = Vec::new();
    for (put, remote) in writes {
        let invitation = match put.invite.as_ref().filter(|_| remote.is_none()) {
            Some(invite) => Some(
                build_invitation(Invitation {
                    account_id: account.id.clone(),
                    attendees: invite.attendees.clone(),
                    title: invite.title.clone(),
                    description: invite.description.clone(),
                    ics: invitation_ics(put.ics),
                })
                .map_err(SaveError::Invitation)?,
            ),
            None => None,
        };
        prepared.push((put, remote, invitation));
    }
    let local_error = |error: CalendarError| {
        if committed_remote {
            SaveError::RemoteCommittedLocalFailed(error)
        } else {
            SaveError::Calendar(error)
        }
    };
    let mut transaction = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| local_error(error.into()))?;
    let result: Result<Vec<CalendarEventRecord>, CalendarError> = async {
        let mut events = Vec::new();
        for (put, remote, invitation) in &prepared {
            if let Some(existing) = put.existing {
                repository
                    .require_event_version(&mut transaction, existing)
                    .await?;
            }
            let reminders_json = reminders::to_json(&reminders::parse_valarms(put.ics));
            let source = if remote.is_some() { "caldav" } else { "local" };
            let event = repository
                .upsert_event_in_transaction(
                    &mut transaction,
                    CalendarEventWrite {
                        id: put.id,
                        account_id: &account.id,
                        uid: put.uid,
                        title: put.row.title,
                        description: put.row.description,
                        location: put.row.location,
                        starts_at: &put.row.starts_at,
                        ends_at: &put.row.ends_at,
                        all_day: put.row.all_day,
                        attendees_json: &put.row.attendees_json,
                        source,
                        remote_href: remote.as_ref().map(|value| value.href.as_str()),
                        remote_etag: remote.as_ref().and_then(|value| value.etag.as_deref()),
                        collection_href: remote
                            .as_ref()
                            .map(|value| value.collection_href.as_str()),
                        raw_ics: Some(put.ics),
                        flags: crate::db::calendar::EventFlags {
                            transparent: availability::ics_transparent(put.ics),
                            ..Default::default()
                        },
                        reminders_json: Some(&reminders_json),
                        response_status: None,
                    },
                )
                .await?;
            if let Some(action) = invitation.as_ref() {
                queue
                    .enqueue_in_transaction(&mut transaction, action)
                    .await
                    .map_err(|error| CalendarError::Persistence(sqlx::Error::Protocol(error)))?;
            }
            events.push(event);
        }
        Ok(events)
    }
    .await;
    let events = result.map_err(local_error)?;
    transaction
        .commit()
        .await
        .map_err(|error| local_error(error.into()))?;
    if prepared
        .iter()
        .any(|(_, _, invitation)| invitation.is_some())
    {
        queue.wake_worker();
    }
    Ok(events)
}

/// Delete remotely first; a failed DAV precondition leaves the local event intact.
/// `scope` picks what of a recurring series goes; `id` may name one occurrence.
pub async fn delete_event(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
    scope: Option<RecurrenceScope>,
) -> Result<(), SaveError> {
    let (row_id, occurrence) = series::split_occurrence_id(id).map_err(SaveError::Validation)?;
    let repository = CalendarRepository::new(pool);
    let remote = repository
        .event_sync_state_by_id(row_id)
        .await?
        .ok_or(CalendarError::EventNotFound)?;
    let edit = repository
        .event_edit_state(&remote.account_id, row_id)
        .await?
        .ok_or(CalendarError::EventNotFound)?;
    if scope == Some(RecurrenceScope::Following) && remote.source != "local" {
        return Err(SaveError::Validation(
            "backend.errors.calendarFollowingRemoteUnsupported",
        ));
    }
    match remote.source.as_str() {
        // An omitted scope stays on one occurrence; a series master needs an explicit All.
        "outlook" => return outlook::delete(pool, &remote, &edit, scope).await,
        "google" => return google::delete(pool, &remote, &edit, scope).await,
        _ => {}
    }
    if remote.source == "caldav" || remote.source == "local" {
        let series = match edit.raw_ics.as_deref() {
            Some(raw) => ics_series::is_series(raw, &edit.event.uid)?,
            None => false,
        };
        // An occurrence id of something that no longer repeats never deletes the resource.
        if occurrence.is_some() && !series {
            return Err(SaveError::Validation(
                "backend.errors.calendarOccurrenceInvalid",
            ));
        }
        if let Some(raw) = edit.raw_ics.as_deref() {
            if series {
                let account = AccountRepository::new(pool)
                    .calendar_connection(&remote.account_id)
                    .await?;
                // Deleting a master takes an explicit All; legacy calls stay on one occurrence.
                let scope = match (scope, occurrence) {
                    (Some(scope), _) => scope,
                    (None, Some(_)) => RecurrenceScope::This,
                    (None, None) => {
                        return Err(SaveError::Validation(
                            "backend.errors.calendarScopeRequired",
                        ))
                    }
                };
                let done =
                    caldav_series::delete(pool, queue, &account, &edit, raw, occurrence, scope)
                        .await?;
                if done {
                    return Ok(());
                }
            }
        }
    }
    if remote.source == "caldav" {
        let href = remote
            .remote_href
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .ok_or(SaveError::Validation(
                "backend.errors.calendarRemoteUnavailable",
            ))?;
        if remote
            .remote_etag
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
        {
            return Err(SaveError::Validation(
                "backend.errors.calendarRemoteUnavailable",
            ));
        }
        {
            let account = AccountRepository::new(pool)
                .calendar_connection(&remote.account_id)
                .await?;
            crate::providers::dav::delete_calendar_event_remote(
                &account.config,
                href,
                remote.remote_etag.as_deref(),
            )
            .await
            .map_err(|error| {
                tracing::warn!(%error, account_id = %remote.account_id, "CalDAV event deletion failed");
                SaveError::Remote(error)
            })?;
        }
    }
    repository.delete_event(&remote.account_id, row_id).await?;
    Ok(())
}

/// How far an expanded series reaches back and ahead of now.
const EXPAND_PAST_DAYS: i64 = 90;
const EXPAND_HORIZON_DAYS: i64 = 455;
const EXPAND_LIMIT: usize = 500;

/// Events for the grid. A series kept in a resource is listed by its
/// occurrences, each with an id that names the series and the occurrence.
pub async fn list_events(
    pool: &SqlitePool,
    account_id: Option<&str>,
) -> Result<Vec<CalendarEventRecord>, CalendarError> {
    let repository = CalendarRepository::new(pool);
    let events = repository.list_events(account_id).await?;
    let series = repository.series_resources(account_id).await?;
    if series.is_empty() {
        return Ok(events);
    }
    let after = Utc::now() - Duration::days(EXPAND_PAST_DAYS);
    let mut listed = Vec::with_capacity(events.len());
    for event in events {
        match series
            .get(&event.id)
            .and_then(|raw| expand_series(&event, raw, after))
        {
            Some(occurrences) => listed.extend(occurrences),
            None => listed.push(event),
        }
    }
    listed.sort_by(|a, b| a.starts_at.cmp(&b.starts_at));
    Ok(listed)
}

/// The occurrences of a stored series; `None` when its rule cannot be followed.
fn expand_series(
    event: &CalendarEventRecord,
    raw: &str,
    after: DateTime<Utc>,
) -> Option<Vec<CalendarEventRecord>> {
    let occurrences = crate::email::calendar::recurrence_occurrences_within(
        raw,
        after,
        EXPAND_LIMIT,
        EXPAND_HORIZON_DAYS,
    )?;
    Some(
        occurrences
            .iter()
            .map(|occurrence| shown_occurrence(event, occurrence))
            .collect(),
    )
}

/// The row the grid shows for one occurrence of a series: the master's fields,
/// replaced by what the occurrence's override says, at the override's own
/// time and date type.
pub(crate) fn shown_occurrence(
    event: &CalendarEventRecord,
    occurrence: &crate::email::calendar::RecurrenceOccurrence,
) -> CalendarEventRecord {
    let day = |text: &str| text.get(..10).unwrap_or(text).to_string();
    let replaced = occurrence
        .override_event
        .as_deref()
        .map(crate::email::calendar::override_fields);
    let key = replaced
        .as_ref()
        .and_then(|fields| fields.recurrence_id.clone())
        .unwrap_or_else(|| occurrence.starts_at.clone());
    let mut row = event.clone();
    row.id = series::occurrence_id(&event.id, &key);
    row.recurrence_instance = 1;
    row.all_day = i64::from(occurrence.all_day);
    if occurrence.all_day {
        row.starts_at = day(&occurrence.starts_at);
        row.ends_at = day(&occurrence.ends_at);
    } else {
        row.starts_at = occurrence.starts_at.clone();
        row.ends_at = occurrence.ends_at.clone();
    }
    // An override is a complete VEVENT: its alarms, none included, are the
    // occurrence's own.
    if let Some(block) = occurrence.override_event.as_deref() {
        row.reminders_json = Some(reminders::to_json(&reminders::parse_event_alarms(block)));
    }
    if let Some(fields) = replaced {
        if let Some(title) = fields.summary {
            row.title = title;
        }
        if fields.description.is_some() {
            row.description = fields.description;
        }
        if fields.location.is_some() {
            row.location = fields.location;
        }
    }
    row
}

/// Answer an invitation on a provider calendar as the account itself.
pub async fn respond_to_event(
    pool: &SqlitePool,
    id: &str,
    response: &str,
) -> Result<CalendarEventRecord, SaveError> {
    let (row_id, _) = series::split_occurrence_id(id).map_err(SaveError::Validation)?;
    let repository = CalendarRepository::new(pool);
    let remote = repository
        .event_sync_state_by_id(row_id)
        .await?
        .ok_or(CalendarError::EventNotFound)?;
    let edit = repository
        .event_edit_state(&remote.account_id, row_id)
        .await?
        .ok_or(CalendarError::EventNotFound)?;
    match remote.source.as_str() {
        "google" => google::respond(pool, &edit, response).await,
        _ => Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported",
        )),
    }
}

/// The scope a change to a provider row really has. A mirrored series master (2)
/// is changed as a whole only; an occurrence (1) takes what was asked; anything
/// else is one event.
pub(crate) fn provider_scope(
    instance: i64,
    scope: Option<RecurrenceScope>,
) -> Result<RecurrenceScope, SaveError> {
    match (instance, scope) {
        (2, Some(RecurrenceScope::All)) => Ok(RecurrenceScope::All),
        (2, Some(_)) => Err(SaveError::Validation(
            "backend.errors.calendarOccurrenceInvalid",
        )),
        (2, None) => Err(SaveError::Validation(
            "backend.errors.calendarScopeRequired",
        )),
        (1, scope) => Ok(scope.unwrap_or(RecurrenceScope::This)),
        _ => Ok(RecurrenceScope::This),
    }
}

/// An occurrence as the grid shows it and as the editor returns it.
pub(crate) struct Shown {
    pub shown: (DateTime<Utc>, DateTime<Utc>),
    pub edited: (DateTime<Utc>, DateTime<Utc>),
}

/// The text, date type and reminders of an event as a row holds them.
pub(crate) struct Values {
    pub title: String,
    pub description: Option<String>,
    pub location: Option<String>,
    pub all_day: bool,
    pub reminders: Vec<i64>,
}

impl Values {
    pub fn of(event: &CalendarEventRecord) -> Self {
        Self {
            title: event.title.clone(),
            description: event.description.clone(),
            location: event.location.clone(),
            all_day: event.all_day == 1,
            reminders: reminders::from_json(event.reminders_json.as_deref()).unwrap_or_default(),
        }
    }
}

/// What an edit of a shown occurrence writes to the series' master: only what
/// differs from the occurrence as shown. Whatever the occurrence overrides
/// (its own room, say) stays out of the master.
pub(crate) struct Carried {
    pub title: String,
    pub description: Option<String>,
    pub location: Option<String>,
    pub all_day: bool,
    /// `None` leaves the master's reminders alone.
    pub reminders: Option<Vec<i64>>,
}

pub(crate) fn carried(plan: &Plan<'_>, shown: &Values, master: &Values) -> Carried {
    fn text(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|text| !text.is_empty())
    }
    let pick = |edited: &Option<String>, was: &Option<String>, own: &Option<String>| {
        if text(edited.as_deref()) == text(was.as_deref()) {
            own.clone()
        } else {
            edited.clone()
        }
    };
    let mut wanted = plan.reminders.clone();
    let mut was = shown.reminders.clone();
    was.sort_unstable();
    was.dedup();
    if let Some(wanted) = wanted.as_mut() {
        wanted.sort_unstable();
        wanted.dedup();
    }
    Carried {
        title: if plan.title == shown.title.trim() {
            master.title.clone()
        } else {
            plan.title.to_string()
        },
        description: pick(
            &plan.input.description,
            &shown.description,
            &master.description,
        ),
        location: pick(&plan.input.location, &shown.location, &master.location),
        all_day: if plan.input.all_day == shown.all_day {
            master.all_day
        } else {
            plan.input.all_day
        },
        reminders: wanted.filter(|wanted| *wanted != was),
    }
}

/// The master's start and end after an edit of one shown occurrence applies
/// to the whole series. The edit is what differs from the occurrence as
/// shown (which may have been moved), never from the start it replaced.
pub(crate) fn rescheduled_master(
    master: (DateTime<Utc>, DateTime<Utc>),
    edit: &Shown,
    zone: Option<Tz>,
) -> Result<(DateTime<Utc>, DateTime<Utc>), SaveError> {
    let span = master.1.signed_duration_since(master.0)
        + (edit.edited.1.signed_duration_since(edit.edited.0)
            - edit.shown.1.signed_duration_since(edit.shown.0));
    let start = match zone {
        Some(zone) => shifted_wall(master.0, edit.shown.0, edit.edited.0, zone)?,
        None => shifted(master.0, edit.shown.0, edit.edited.0)?,
    };
    let end = start
        .checked_add_signed(span)
        .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?;
    Ok((start, end))
}

/// `starts` moved by the same step as `from` to `to`, checked: an occurrence
/// start and a shifted master come from a server or a mail.
pub(crate) fn shifted(
    base: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<DateTime<Utc>, SaveError> {
    let delta: Duration = to.signed_duration_since(from);
    base.checked_add_signed(delta)
        .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))
}

/// `base` moved by the wall-clock step from `from` to `to` in `zone`, so a
/// series spanning a daylight-saving change keeps its local time.
pub(crate) fn shifted_wall(
    base: DateTime<Utc>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    zone: Tz,
) -> Result<DateTime<Utc>, SaveError> {
    let invalid = SaveError::Validation("backend.errors.calendarTimeInvalid");
    let local = |at: DateTime<Utc>| at.with_timezone(&zone).naive_local();
    let moved = local(base)
        .checked_add_signed(local(to).signed_duration_since(local(from)))
        .ok_or(invalid)?;
    match zone.from_local_datetime(&moved) {
        LocalResult::Single(at) => Ok(at.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, _) => Ok(first.with_timezone(&Utc)),
        // A time the zone skips: fall back to the plain instant shift.
        LocalResult::None => shifted(base, from, to),
    }
}

fn build_invitation(invitation: Invitation) -> Result<QueuedAction, String> {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let digest = crate::utils::hex::lower_hex(&Sha256::digest(
        format!("{}\0{}", invitation.account_id, invitation.ics).as_bytes(),
    ));
    let outgoing = OutgoingMessageInput {
        to: invitation.attendees,
        subject: invitation.title.clone(),
        body: invitation.description.unwrap_or(invitation.title),
        attachments: vec![OutgoingAttachmentInput {
            filename: "invite.ics".into(),
            mime_type: "text/calendar; method=REQUEST; charset=UTF-8".into(),
            content_base64: base64::engine::general_purpose::STANDARD.encode(invitation.ics),
            content_id: None,
            inline: false,
        }],
        ..Default::default()
    };
    let mut action = build_send_action(invitation.account_id, outgoing, None)?;
    let mut payload: SendActionPayload =
        serde_json::from_value(action.payload).map_err(|error| error.to_string())?;
    payload.message_id_header = Some(format!("<calendar-event-{digest}@satchel.local>"));
    action.payload = serde_json::to_value(payload).map_err(|error| error.to_string())?;
    action.id = format!("calendar-event-{digest}");
    action.status = "pending".into();
    Ok(action)
}

// A CalDAV resource has no METHOD; mail invitations explicitly use REQUEST.
fn invitation_ics(raw: &str) -> String {
    let mut lines = raw
        .lines()
        .filter(|line| !line.to_ascii_uppercase().starts_with("METHOD:"))
        .map(str::to_string)
        .collect::<Vec<_>>();
    lines.insert(1, "METHOD:REQUEST".to_string());
    format!("{}\r\n", lines.join("\r\n"))
}

fn parse_calendar_time(
    raw: &str,
    all_day: bool,
) -> Result<chrono::DateTime<chrono::Utc>, SaveError> {
    if all_day {
        // The editor sends a DATE. Legacy mirrors encode that DATE at UTC
        // midnight; take its written date without applying a timezone offset.
        let date = if raw.len() == 10 {
            raw
        } else {
            chrono::DateTime::parse_from_rfc3339(raw)
                .map_err(|_| SaveError::Validation("backend.errors.calendarTimeInvalid"))?;
            raw.get(..10)
                .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"))?
        };
        return chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .ok()
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .map(|date| date.and_utc())
            .ok_or(SaveError::Validation("backend.errors.calendarTimeInvalid"));
    }
    chrono::DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .map_err(|_| SaveError::Validation("backend.errors.calendarTimeInvalid"))
}

fn normalize_attendees(input: &[String]) -> Vec<String> {
    let mut out = input
        .iter()
        .map(|value| value.trim().trim_matches(['<', '>']).to_ascii_lowercase())
        .filter(|value| value.contains('@'))
        .collect::<Vec<_>>();
    out.sort();
    out.dedup();
    out
}

/// What a new resource adds beyond one plain event.
pub(crate) struct NewSeries<'a> {
    pub rrule: Option<String>,
    pub zone: chrono_tz::Tz,
    pub reminders: &'a [i64],
}

/// The year a rule's last occurrence falls in: from UNTIL, or from COUNT times
/// the frequency and interval; a decade on for a series that never ends.
fn series_last_year(rrule: &str, first: i32) -> i32 {
    let part = |name: &str| {
        rrule
            .split(';')
            .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
    };
    if let Some(year) = part("UNTIL").and_then(|until| until.get(..4)?.parse().ok()) {
        return year;
    }
    let Some(count) = part("COUNT").and_then(|count| count.parse::<i64>().ok()) else {
        return first + 10;
    };
    let interval = part("INTERVAL")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let steps = (count - 1).max(0).saturating_mul(interval);
    let years = match part("FREQ").map(str::to_ascii_uppercase).as_deref() {
        Some("YEARLY") => steps,
        Some("MONTHLY") => steps / 12 + 1,
        Some("WEEKLY") => steps * 7 / 365 + 1,
        Some("DAILY") => steps / 365 + 1,
        _ => 10,
    };
    // The tz database ends in 2037; a longer series gains nothing from more.
    first + i32::try_from(years.clamp(0, 200)).unwrap_or(200)
}

pub(crate) fn build_request_ics(
    uid: &str,
    title: &str,
    description: Option<&str>,
    location: Option<&str>,
    starts_at: chrono::DateTime<chrono::Utc>,
    ends_at: chrono::DateTime<chrono::Utc>,
    all_day: bool,
    organizer_email: &str,
    organizer_name: Option<&str>,
    attendees: &[String],
    series: &NewSeries<'_>,
) -> String {
    let dtstamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let mut ics = String::new();
    ics.push_str("BEGIN:VCALENDAR\r\n");
    ics.push_str("PRODID:-//Satchel//EN\r\n");
    ics.push_str("VERSION:2.0\r\n");
    ics.push_str("METHOD:REQUEST\r\n");
    if series.rrule.is_some() && !all_day && series.zone != chrono_tz::UTC {
        // The zone's rules travel with the series, so every client reads the same wall clock.
        use chrono::Datelike;
        let year = starts_at.with_timezone(&series.zone).year();
        let last = series
            .rrule
            .as_deref()
            .map_or(year, |rule| series_last_year(rule, year));
        for line in vtimezone::vtimezone_lines(series.zone, series.zone.name(), year, last) {
            ics.push_str(&line);
            ics.push_str("\r\n");
        }
    }
    ics.push_str("BEGIN:VEVENT\r\n");
    ics.push_str(&format!("UID:{}\r\n", escape_ics(uid)));
    ics.push_str(&format!("DTSTAMP:{dtstamp}\r\n"));
    if all_day {
        ics.push_str(&format!(
            "DTSTART;VALUE=DATE:{}\r\n",
            starts_at.format("%Y%m%d")
        ));
        ics.push_str(&format!(
            "DTEND;VALUE=DATE:{}\r\n",
            ends_at.format("%Y%m%d")
        ));
    } else if series.rrule.is_some() {
        // A series follows the wall clock of its zone across daylight saving.
        let zone = series.zone;
        let tzid = zone.name();
        ics.push_str(&format!(
            "DTSTART;TZID={tzid}:{}\r\n",
            starts_at.with_timezone(&zone).format("%Y%m%dT%H%M%S")
        ));
        ics.push_str(&format!(
            "DTEND;TZID={tzid}:{}\r\n",
            ends_at.with_timezone(&zone).format("%Y%m%dT%H%M%S")
        ));
    } else {
        ics.push_str(&format!(
            "DTSTART:{}\r\n",
            starts_at.format("%Y%m%dT%H%M%SZ")
        ));
        ics.push_str(&format!("DTEND:{}\r\n", ends_at.format("%Y%m%dT%H%M%SZ")));
    }
    if let Some(rrule) = &series.rrule {
        ics.push_str(&format!("RRULE:{rrule}\r\n"));
    }
    ics.push_str(&format!("SUMMARY:{}\r\n", escape_ics(title)));
    if let Some(description) = description.filter(|value| !value.trim().is_empty()) {
        ics.push_str(&format!("DESCRIPTION:{}\r\n", escape_ics(description)));
    }
    if let Some(location) = location.filter(|value| !value.trim().is_empty()) {
        ics.push_str(&format!("LOCATION:{}\r\n", escape_ics(location)));
    }
    let cn = organizer_name
        .unwrap_or(organizer_email)
        .replace('^', "^^")
        .replace('"', "^'")
        .replace(['\r', '\n'], "");
    ics.push_str(&format!(
        "ORGANIZER;CN=\"{cn}\":mailto:{organizer_email}\r\n"
    ));
    for attendee in attendees {
        ics.push_str(&format!(
            "ATTENDEE;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:{}\r\n",
            attendee
        ));
    }
    for line in reminders::valarm_lines(
        series.reminders,
        title,
        all_day.then(|| starts_at.date_naive()),
    ) {
        ics.push_str(&line);
        ics.push_str("\r\n");
    }
    ics.push_str("END:VEVENT\r\n");
    ics.push_str("END:VCALENDAR\r\n");
    ics
}

pub(crate) fn escape_ics(input: &str) -> String {
    input
        .replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
        .replace('\r', "")
}

#[cfg(test)]
mod tests;
