//! Tauri-free persistence for calendar invitations, events and remote mirrors.

use serde::Serialize;
use sqlx::{FromRow, SqlitePool};
use thiserror::Error;

use crate::email::calendar::{invitation_method_sql, ParsedInvite};

const INVITE_SELECT: &str =
    "SELECT id, message_id, account_id, uid, organizer_email, organizer_name, summary,
            description, location, starts_at, ends_at, all_day, rsvp_status, raw_ics,
            sequence, method, cancelled, NULLIF(recurrence_id, '') AS recurrence_id,
            recurring, recurrence_unbounded, created_at, updated_at
     FROM calendar_invites";

const EVENT_SELECT: &str =
    "SELECT id, account_id, uid, title, description, location, starts_at, ends_at,
            all_day, attendees_json, source, collection_href, read_only, recurrence_instance,
            rich_description, reminders_json, response_status, created_at, updated_at
     FROM calendar_events";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/db/calendar/"))]
pub struct CalendarInviteRecord {
    pub id: String,
    pub message_id: Option<String>,
    pub account_id: String,
    pub uid: String,
    pub organizer_email: Option<String>,
    pub organizer_name: Option<String>,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub location: Option<String>,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub all_day: i64,
    pub rsvp_status: String,
    pub raw_ics: String,
    pub sequence: Option<i64>,
    pub method: Option<String>,
    pub cancelled: i64,
    pub recurrence_id: Option<String>,
    pub recurring: i64,
    pub recurrence_unbounded: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/db/calendar/"))]
pub struct CalendarEventRecord {
    pub id: String,
    pub account_id: String,
    pub uid: String,
    pub title: String,
    pub description: Option<String>,
    pub location: Option<String>,
    pub starts_at: String,
    pub ends_at: String,
    pub all_day: i64,
    pub attendees_json: String,
    pub source: String,
    pub collection_href: Option<String>,
    /// 1 when the provider does not let this account change the event.
    pub read_only: i64,
    /// 1 for one occurrence of a recurring series; 2 for a series' master that
    /// is mirrored as it is because its occurrences have not been read yet.
    pub recurrence_instance: i64,
    /// 1 when the description is formatted text the editor cannot keep.
    pub rich_description: i64,
    /// JSON array of minutes before the start; `null` while unknown.
    pub reminders_json: Option<String>,
    /// The account's own answer to the event, when it is an attendee.
    pub response_status: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, FromRow)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/db/calendar/"))]
pub struct CalendarSourceRecord {
    pub account_id: String,
    pub source: String,
    pub remote_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct CalendarEventSyncState {
    pub account_id: String,
    pub uid: String,
    pub source: String,
    pub remote_href: Option<String>,
    pub remote_etag: Option<String>,
    pub read_only: i64,
}

#[derive(Debug, Clone, FromRow)]
pub struct CalendarEventEditState {
    #[sqlx(flatten)]
    pub event: CalendarEventRecord,
    pub raw_ics: Option<String>,
    pub remote_href: Option<String>,
    pub remote_etag: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CalendarEventWrite<'a> {
    pub id: &'a str,
    pub account_id: &'a str,
    pub uid: &'a str,
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub starts_at: &'a str,
    pub ends_at: &'a str,
    pub all_day: bool,
    pub attendees_json: &'a str,
    pub source: &'a str,
    pub remote_href: Option<&'a str>,
    pub remote_etag: Option<&'a str>,
    pub collection_href: Option<&'a str>,
    pub raw_ics: Option<&'a str>,
    pub flags: EventFlags,
    pub reminders_json: Option<&'a str>,
    pub response_status: Option<&'a str>,
}

/// What a provider says about an event beyond its fields. Local, CalDAV and
/// Google rows keep the defaults, apart from `transparent`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventFlags {
    pub read_only: bool,
    pub recurrence_instance: bool,
    pub rich_description: bool,
    /// The event leaves its time free (TRANSP:TRANSPARENT, Google's
    /// `transparency`, Graph's `showAs: free`). Free/busy skips it.
    pub transparent: bool,
}

#[derive(Debug, Clone)]
pub struct GoogleCalendarSource<'a> {
    pub remote_id: &'a str,
    pub name: &'a str,
}

#[derive(Debug, Clone)]
pub struct GoogleCalendarEvent<'a> {
    pub id: &'a str,
    pub uid: &'a str,
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub starts_at: &'a str,
    pub ends_at: &'a str,
    pub all_day: bool,
    pub attendees_json: &'a str,
    pub calendar_id: &'a str,
    /// Google's `transparency: transparent`, or an invitation the account declined.
    pub transparent: bool,
    /// `<event id>/<calendar id>`: unique per account, as the same event can sit in two calendars.
    pub remote_href: &'a str,
    pub etag: Option<&'a str>,
    pub read_only: bool,
    pub recurrence_instance: bool,
    /// The description is HTML the editor would flatten.
    pub rich_description: bool,
    pub reminders_json: Option<&'a str>,
    pub response_status: Option<&'a str>,
}

/// One event of an Outlook calendar as Graph reported it.
#[derive(Debug, Clone)]
pub struct OutlookCalendarEvent<'a> {
    pub id: &'a str,
    /// The Graph event id; edits and deletions address the event by it.
    pub remote_id: &'a str,
    /// Graph's `changeKey`, compared before every write.
    pub change_key: Option<&'a str>,
    pub flags: EventFlags,
    pub uid: &'a str,
    pub title: &'a str,
    pub description: Option<&'a str>,
    pub location: Option<&'a str>,
    pub starts_at: &'a str,
    pub ends_at: &'a str,
    pub all_day: bool,
    pub attendees_json: &'a str,
    pub reminders_json: Option<&'a str>,
    pub response_status: Option<&'a str>,
}

/// What one delta pass of an Outlook calendar changed.
#[derive(Debug, Clone)]
pub struct OutlookCalendarDelta<'a> {
    pub calendar_id: &'a str,
    pub calendar_name: &'a str,
    pub changed: &'a [OutlookCalendarEvent<'a>],
    /// Graph event ids the pass reported deleted or cancelled.
    pub removed: &'a [&'a str],
    /// A pass from scratch lists every event; anything else is gone.
    pub complete: bool,
    /// Where the next pass resumes; `None` starts it from scratch.
    pub cursor: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct CalendarSourceCursor {
    pub remote_id: String,
    pub sync_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct UpcomingCalendarRecord {
    pub title: String,
    pub starts_at: String,
    pub ends_at: String,
    pub all_day: bool,
    pub location: Option<String>,
    pub raw_ics: Option<String>,
}

#[derive(Debug, Error)]
pub enum CalendarError {
    #[error("calendar invitation was not found")]
    InviteNotFound,
    #[error("calendar event belongs to another account")]
    EventOwnership,
    #[error("calendar event was not found")]
    EventNotFound,
    #[error("calendar event changed during editing")]
    EventChanged,
    #[error("calendar persistence failed")]
    Persistence(#[source] sqlx::Error),
}

impl From<sqlx::Error> for CalendarError {
    fn from(error: sqlx::Error) -> Self {
        Self::Persistence(error)
    }
}

/// Owns calendar persistence. The calendar application service coordinates
/// ICS editing, provider calls and invitation queue transactions.
pub struct CalendarRepository<'a> {
    pool: &'a SqlitePool,
}

impl<'a> CalendarRepository<'a> {
    pub fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn list_invites(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<CalendarInviteRecord>, CalendarError> {
        // Rows stored before ingest skipped answers stay out of every list.
        let invitation = invitation_method_sql("method");
        match account_id {
            Some(account_id) => sqlx::query_as::<_, CalendarInviteRecord>(&format!(
                "{INVITE_SELECT} WHERE account_id = ? AND {invitation} ORDER BY starts_at ASC"
            ))
            .bind(account_id)
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
            None => sqlx::query_as::<_, CalendarInviteRecord>(&format!(
                "{INVITE_SELECT} WHERE {invitation} ORDER BY starts_at ASC"
            ))
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
        }
    }

    pub async fn list_events(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<CalendarEventRecord>, CalendarError> {
        match account_id {
            Some(account_id) => sqlx::query_as::<_, CalendarEventRecord>(&format!(
                "{EVENT_SELECT} WHERE account_id = ? ORDER BY starts_at ASC"
            ))
            .bind(account_id)
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
            None => sqlx::query_as::<_, CalendarEventRecord>(&format!(
                "{EVENT_SELECT} ORDER BY starts_at ASC"
            ))
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
        }
    }

    pub async fn list_sources(
        &self,
        account_id: Option<&str>,
    ) -> Result<Vec<CalendarSourceRecord>, CalendarError> {
        let select = "SELECT account_id, source, remote_id, name FROM calendar_sources";
        match account_id {
            Some(account_id) => sqlx::query_as::<_, CalendarSourceRecord>(&format!(
                "{select} WHERE account_id = ? ORDER BY name COLLATE NOCASE ASC"
            ))
            .bind(account_id)
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
            None => sqlx::query_as::<_, CalendarSourceRecord>(&format!(
                "{select} ORDER BY name COLLATE NOCASE ASC"
            ))
            .fetch_all(self.pool)
            .await
            .map_err(Into::into),
        }
    }

    pub async fn get_invite(&self, id: &str) -> Result<CalendarInviteRecord, CalendarError> {
        sqlx::query_as::<_, CalendarInviteRecord>(&format!("{INVITE_SELECT} WHERE id = ?"))
            .bind(id)
            .fetch_optional(self.pool)
            .await?
            .ok_or(CalendarError::InviteNotFound)
    }

    pub async fn find_invite(
        &self,
        account_id: &str,
        uid: &str,
        recurrence_id: Option<&str>,
    ) -> Result<CalendarInviteRecord, CalendarError> {
        sqlx::query_as::<_, CalendarInviteRecord>(&format!(
            "{INVITE_SELECT}
             WHERE account_id = ? AND uid = ? AND recurrence_id = ? LIMIT 1"
        ))
        .bind(account_id)
        .bind(uid)
        .bind(recurrence_id.unwrap_or(""))
        .fetch_optional(self.pool)
        .await?
        .ok_or(CalendarError::InviteNotFound)
    }

    pub async fn upsert_invite(
        &self,
        account_id: &str,
        origin: InviteOrigin<'_>,
        invite: &ParsedInvite,
    ) -> Result<CalendarInviteRecord, CalendarError> {
        let mut connection = self.pool.acquire().await?;
        Self::upsert_invite_on_connection(&mut connection, account_id, origin, invite).await?;
        drop(connection);
        self.find_invite(account_id, &invite.uid, invite.recurrence_id.as_deref())
            .await
    }

    /// Publish a parsed mail attachment inside the caller's identity guard.
    ///
    /// Every ingest path ends here, so this is where an answer to an
    /// invitation (`METHOD:REPLY` and its kin) is dropped: it is not an
    /// invitation, and under the same UID it would overwrite the real one.
    /// An invite that may not update the stored one (see [`may_update_invite`])
    /// is dropped too, leaving the stored row and its message untouched.
    pub async fn upsert_invite_on_connection(
        connection: &mut sqlx::SqliteConnection,
        account_id: &str,
        origin: InviteOrigin<'_>,
        invite: &ParsedInvite,
    ) -> Result<(), CalendarError> {
        if invite.uid.trim().is_empty() || !invite.is_invitation() {
            return Ok(());
        }
        let now = chrono::Utc::now().to_rfc3339();
        let recurrence_id = invite.recurrence_id.as_deref().unwrap_or("");
        let message_id = origin.message_id();
        let sender: Option<String> = match message_id {
            Some(message_id) => {
                sqlx::query_scalar("SELECT from_address FROM messages WHERE id = ?")
                    .bind(message_id)
                    .fetch_optional(&mut *connection)
                    .await?
            }
            None => None,
        };
        let stored = sqlx::query_as::<_, StoredInviteAuthority>(
            "SELECT ci.message_id, ci.organizer_email, ci.sequence,
                    COALESCE(ci.source_sender, m.from_address) AS source_sender
             FROM calendar_invites ci
             LEFT JOIN messages m ON m.id = ci.message_id
             WHERE ci.account_id = ? AND ci.uid = ? AND ci.recurrence_id = ?",
        )
        .bind(account_id)
        .bind(&invite.uid)
        .bind(recurrence_id)
        .fetch_optional(&mut *connection)
        .await?;
        if let Some(stored) = &stored {
            if !may_update_invite(stored, origin, sender.as_deref(), invite) {
                tracing::debug!("calendar invite update from a different sender ignored");
                return Ok(());
            }
        }
        let id = invite_id(account_id, &invite.uid, recurrence_id);
        sqlx::query(
            "INSERT INTO calendar_invites
                (id, message_id, account_id, uid, organizer_email, organizer_name, summary,
                 description, location, starts_at, ends_at, all_day, rsvp_status, raw_ics,
                 sequence, method, cancelled, recurrence_id, recurring, recurrence_unbounded,
                 source_sender, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'needs-action', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(account_id, uid, recurrence_id) DO UPDATE SET
                message_id = excluded.message_id,
                organizer_email = excluded.organizer_email,
                organizer_name = excluded.organizer_name,
                summary = excluded.summary,
                description = excluded.description,
                location = excluded.location,
                starts_at = excluded.starts_at,
                ends_at = excluded.ends_at,
                all_day = excluded.all_day,
                raw_ics = excluded.raw_ics,
                sequence = excluded.sequence,
                method = excluded.method,
                recurring = excluded.recurring,
                recurrence_unbounded = excluded.recurrence_unbounded,
                cancelled = MAX(calendar_invites.cancelled, excluded.cancelled),
                updated_at = excluded.updated_at",
        )
        .bind(id)
        .bind(message_id)
        .bind(account_id)
        .bind(&invite.uid)
        .bind(invite.organizer_email.as_deref())
        .bind(invite.organizer_name.as_deref())
        .bind(invite.summary.as_deref())
        .bind(invite.description.as_deref())
        .bind(invite.location.as_deref())
        .bind(invite.starts_at.as_deref())
        .bind(invite.ends_at.as_deref())
        .bind(if invite.all_day { 1_i64 } else { 0_i64 })
        .bind(&invite.raw_ics)
        .bind(invite.sequence)
        .bind(invite.method.as_deref())
        .bind(if invite.cancelled { 1_i64 } else { 0_i64 })
        .bind(recurrence_id)
        .bind(if invite.recurring { 1_i64 } else { 0_i64 })
        .bind(if invite.recurrence_unbounded {
            1_i64
        } else {
            0_i64
        })
        .bind(sender.as_deref().map(normalize_email))
        .bind(&now)
        .bind(&now)
        .execute(connection)
        .await?;
        Ok(())
    }

    /// Keep the resource body, form projection and DAV precondition together.
    pub async fn event_edit_state(
        &self,
        account_id: &str,
        id: &str,
    ) -> Result<Option<CalendarEventEditState>, CalendarError> {
        let state = sqlx::query_as::<_, CalendarEventEditState>(
            "SELECT * FROM calendar_events WHERE id = ? LIMIT 1",
        )
        .bind(id)
        .fetch_optional(self.pool)
        .await?;
        match state {
            Some(state) if state.event.account_id != account_id => {
                Err(CalendarError::EventOwnership)
            }
            state => Ok(state),
        }
    }

    /// The edit state of the event with this iCalendar UID, if the mirror has it.
    pub async fn event_edit_state_by_uid(
        &self,
        account_id: &str,
        uid: &str,
    ) -> Result<Option<CalendarEventEditState>, CalendarError> {
        sqlx::query_as::<_, CalendarEventEditState>(
            "SELECT * FROM calendar_events WHERE account_id = ? AND uid = ? ORDER BY id LIMIT 1",
        )
        .bind(account_id)
        .bind(uid)
        .fetch_optional(self.pool)
        .await
        .map_err(Into::into)
    }

    /// Recheck the snapshot after provider I/O, while holding the writer lock.
    pub async fn require_event_version(
        &self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        expected: &CalendarEventEditState,
    ) -> Result<(), CalendarError> {
        let unchanged: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM calendar_events WHERE id = ? AND account_id = ?
             AND updated_at = ? AND raw_ics IS ? AND remote_etag IS ?)",
        )
        .bind(&expected.event.id)
        .bind(&expected.event.account_id)
        .bind(&expected.event.updated_at)
        .bind(expected.raw_ics.as_deref())
        .bind(expected.remote_etag.as_deref())
        .fetch_one(&mut **transaction)
        .await?;
        if unchanged {
            Ok(())
        } else {
            Err(CalendarError::EventChanged)
        }
    }

    pub async fn event_sync_state(
        &self,
        account_id: &str,
        id: &str,
    ) -> Result<Option<CalendarEventSyncState>, CalendarError> {
        let state = sqlx::query_as::<_, CalendarEventSyncState>(
            "SELECT account_id, uid, source, remote_href, remote_etag, read_only
             FROM calendar_events WHERE id = ? LIMIT 1",
        )
        .bind(id)
        .fetch_optional(self.pool)
        .await?;
        match state {
            Some(state) if state.account_id != account_id => Err(CalendarError::EventOwnership),
            state => Ok(state),
        }
    }

    pub async fn event_sync_state_by_id(
        &self,
        id: &str,
    ) -> Result<Option<CalendarEventSyncState>, CalendarError> {
        sqlx::query_as::<_, CalendarEventSyncState>(
            "SELECT account_id, uid, source, remote_href, remote_etag, read_only
             FROM calendar_events WHERE id = ? LIMIT 1",
        )
        .bind(id)
        .fetch_optional(self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn upsert_event(
        &self,
        event: CalendarEventWrite<'_>,
    ) -> Result<CalendarEventRecord, CalendarError> {
        let mut connection = self.pool.acquire().await?;
        Self::write_event(&mut connection, event).await
    }

    pub async fn upsert_event_in_transaction(
        &self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        event: CalendarEventWrite<'_>,
    ) -> Result<CalendarEventRecord, CalendarError> {
        Self::write_event(transaction, event).await
    }

    async fn write_event(
        connection: &mut sqlx::SqliteConnection,
        event: CalendarEventWrite<'_>,
    ) -> Result<CalendarEventRecord, CalendarError> {
        // Providers may still supply legacy UTC-midnight mirrors of DATE
        // values. Normalize every writer, so a sync cannot reverse an edit's
        // representation and invalidate the editor revision without a change.
        let starts_at = if event.all_day {
            event.starts_at.get(..10).unwrap_or(event.starts_at)
        } else {
            event.starts_at
        };
        let ends_at = if event.all_day {
            event.ends_at.get(..10).unwrap_or(event.ends_at)
        } else {
            event.ends_at
        };
        let now = chrono::Utc::now().to_rfc3339();
        let result = sqlx::query(
            "INSERT INTO calendar_events
                (id, account_id, uid, title, description, location, starts_at, ends_at, all_day,
                 attendees_json, source, remote_href, remote_etag, collection_href, raw_ics,
                 read_only, recurrence_instance, rich_description, transparent, reminders_json,
                 response_status, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                uid = excluded.uid,
                title = excluded.title,
                description = excluded.description,
                location = excluded.location,
                starts_at = excluded.starts_at,
                ends_at = excluded.ends_at,
                all_day = excluded.all_day,
                attendees_json = excluded.attendees_json,
                source = excluded.source,
                remote_href = excluded.remote_href,
                remote_etag = excluded.remote_etag,
                collection_href = excluded.collection_href,
                raw_ics = excluded.raw_ics,
                read_only = excluded.read_only,
                recurrence_instance = excluded.recurrence_instance,
                rich_description = excluded.rich_description,
                transparent = excluded.transparent,
                reminders_json = excluded.reminders_json,
                response_status = excluded.response_status,
                updated_at = CASE WHEN
                    (calendar_events.uid, calendar_events.title, calendar_events.description,
                     calendar_events.location, calendar_events.starts_at, calendar_events.ends_at,
                     calendar_events.all_day, calendar_events.attendees_json, calendar_events.source,
                     calendar_events.remote_href, calendar_events.remote_etag,
                     calendar_events.collection_href, calendar_events.raw_ics,
                     calendar_events.read_only, calendar_events.recurrence_instance,
                     calendar_events.rich_description, calendar_events.transparent,
                     calendar_events.reminders_json, calendar_events.response_status)
                    IS (excluded.uid, excluded.title, excluded.description, excluded.location,
                        excluded.starts_at, excluded.ends_at, excluded.all_day,
                        excluded.attendees_json, excluded.source, excluded.remote_href,
                        excluded.remote_etag, excluded.collection_href, excluded.raw_ics,
                        excluded.read_only, excluded.recurrence_instance,
                        excluded.rich_description, excluded.transparent,
                        excluded.reminders_json, excluded.response_status)
                    THEN calendar_events.updated_at ELSE excluded.updated_at END
             WHERE calendar_events.account_id = excluded.account_id",
        )
        .bind(event.id)
        .bind(event.account_id)
        .bind(event.uid)
        .bind(event.title)
        .bind(event.description)
        .bind(event.location)
        .bind(starts_at)
        .bind(ends_at)
        .bind(if event.all_day { 1_i64 } else { 0_i64 })
        .bind(event.attendees_json)
        .bind(event.source)
        .bind(event.remote_href)
        .bind(event.remote_etag)
        .bind(event.collection_href)
        .bind(event.raw_ics)
        .bind(i64::from(event.flags.read_only))
        .bind(i64::from(event.flags.recurrence_instance))
        .bind(i64::from(event.flags.rich_description))
        .bind(i64::from(event.flags.transparent))
        .bind(event.reminders_json)
        .bind(event.response_status)
        .bind(&now)
        .bind(&now)
        .execute(&mut *connection)
        .await?;
        if result.rows_affected() == 0 {
            return Err(CalendarError::EventOwnership);
        }
        sqlx::query_as::<_, CalendarEventRecord>(&format!(
            "{EVENT_SELECT} WHERE account_id = ? AND id = ?"
        ))
        .bind(event.account_id)
        .bind(event.id)
        .fetch_optional(&mut *connection)
        .await?
        .ok_or(CalendarError::EventNotFound)
    }

    /// Mark a stored provider row as the master of a series (see
    /// `CalendarEventRecord::recurrence_instance`): it may only be changed as a whole.
    pub async fn mark_series_master(
        &self,
        account_id: &str,
        id: &str,
    ) -> Result<CalendarEventRecord, CalendarError> {
        sqlx::query(
            "UPDATE calendar_events SET recurrence_instance = 2 WHERE account_id = ? AND id = ?",
        )
        .bind(account_id)
        .bind(id)
        .execute(self.pool)
        .await?;
        self.get_event(account_id, id).await
    }

    pub async fn get_event(
        &self,
        account_id: &str,
        id: &str,
    ) -> Result<CalendarEventRecord, CalendarError> {
        sqlx::query_as::<_, CalendarEventRecord>(&format!(
            "{EVENT_SELECT} WHERE account_id = ? AND id = ?"
        ))
        .bind(account_id)
        .bind(id)
        .fetch_optional(self.pool)
        .await?
        .ok_or(CalendarError::EventNotFound)
    }

    pub async fn delete_event(&self, account_id: &str, id: &str) -> Result<(), CalendarError> {
        let result = sqlx::query("DELETE FROM calendar_events WHERE account_id = ? AND id = ?")
            .bind(account_id)
            .bind(id)
            .execute(self.pool)
            .await?;
        if result.rows_affected() == 0 {
            return Err(CalendarError::EventNotFound);
        }
        Ok(())
    }

    /// Reserve a response in the transaction that will also enqueue its mail.
    /// A concurrent identical response shares the existing delivery.
    pub async fn change_rsvp_in_transaction(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        invite: &CalendarInviteRecord,
        status: &str,
    ) -> Result<bool, CalendarError> {
        let current: (String, String) =
            sqlx::query_as("SELECT rsvp_status, updated_at FROM calendar_invites WHERE id = ?")
                .bind(&invite.id)
                .fetch_optional(&mut **tx)
                .await?
                .ok_or(CalendarError::InviteNotFound)?;
        if current.0 == status {
            return Ok(false);
        }
        if current.1 != invite.updated_at {
            return Err(CalendarError::EventChanged);
        }
        Self::write_rsvp(&mut **tx, &invite.id, status).await?;
        Ok(true)
    }

    pub async fn update_rsvp_status(
        &self,
        invite_id: &str,
        status: &str,
    ) -> Result<(), CalendarError> {
        Self::write_rsvp(self.pool, invite_id, status).await
    }

    async fn write_rsvp<'e>(
        executor: impl sqlx::Executor<'e, Database = sqlx::Sqlite>,
        invite_id: &str,
        status: &str,
    ) -> Result<(), CalendarError> {
        let result =
            sqlx::query("UPDATE calendar_invites SET rsvp_status = ?, updated_at = ? WHERE id = ?")
                .bind(status)
                .bind(chrono::Utc::now().to_rfc3339())
                .bind(invite_id)
                .execute(executor)
                .await?;
        if result.rows_affected() == 0 {
            return Err(CalendarError::InviteNotFound);
        }
        Ok(())
    }

    pub async fn replace_google_mirror(
        &self,
        account_id: &str,
        sources: &[GoogleCalendarSource<'_>],
        events: &[GoogleCalendarEvent<'_>],
    ) -> Result<(), CalendarError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query("DELETE FROM calendar_sources WHERE account_id = ? AND source = 'google'")
            .bind(account_id)
            .execute(&mut *transaction)
            .await?;

        let now = chrono::Utc::now().to_rfc3339();
        for source in sources {
            sqlx::query(
                "INSERT INTO calendar_sources
                    (account_id, source, remote_id, name, updated_at)
                 VALUES (?, 'google', ?, ?, ?)",
            )
            .bind(account_id)
            .bind(source.remote_id)
            .bind(source.name)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        }
        // Rows are written in place: one that did not change keeps its
        // `updated_at`, which is the revision an open editor holds.
        let listed = events
            .iter()
            .map(|event| event.id)
            .collect::<std::collections::HashSet<_>>();
        let mirrored: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM calendar_events WHERE account_id = ? AND source = 'google'",
        )
        .bind(account_id)
        .fetch_all(&mut *transaction)
        .await?;
        for stale in mirrored.iter().filter(|id| !listed.contains(id.as_str())) {
            sqlx::query("DELETE FROM calendar_events WHERE account_id = ? AND id = ?")
                .bind(account_id)
                .bind(stale)
                .execute(&mut *transaction)
                .await?;
        }
        for event in events {
            Self::write_event(&mut transaction, google_event_write(account_id, event)).await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Store an event Google just returned for a write, outside any sync pass.
    pub async fn upsert_google_event(
        &self,
        account_id: &str,
        event: &GoogleCalendarEvent<'_>,
    ) -> Result<CalendarEventRecord, CalendarError> {
        self.upsert_event(google_event_write(account_id, event))
            .await
    }

    /// Whether the account has any event mirrored from Google Calendar.
    pub async fn has_google_mirror(&self, account_id: &str) -> Result<bool, CalendarError> {
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM calendar_events WHERE account_id = ? AND source = 'google' LIMIT 1",
        )
        .bind(account_id)
        .fetch_optional(self.pool)
        .await?;
        Ok(found.is_some())
    }

    /// Resources of local and CalDAV events that repeat, by row id.
    pub async fn series_resources(
        &self,
        account_id: Option<&str>,
    ) -> Result<std::collections::HashMap<String, String>, CalendarError> {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, raw_ics FROM calendar_events
             WHERE source IN ('local', 'caldav') AND raw_ics LIKE '%RRULE%'
             AND (? IS NULL OR account_id = ?)",
        )
        .bind(account_id)
        .bind(account_id)
        .fetch_all(self.pool)
        .await?;
        Ok(rows.into_iter().collect())
    }

    /// The first mirrored occurrence of the provider series with `uid`.
    pub async fn first_occurrence(
        &self,
        account_id: &str,
        source: &str,
        uid: &str,
    ) -> Result<CalendarEventRecord, CalendarError> {
        sqlx::query_as::<_, CalendarEventRecord>(&format!(
            "{EVENT_SELECT} WHERE account_id = ? AND source = ? AND uid = ?
             ORDER BY starts_at ASC LIMIT 1"
        ))
        .bind(account_id)
        .bind(source)
        .bind(uid)
        .fetch_optional(self.pool)
        .await?
        .ok_or(CalendarError::EventNotFound)
    }

    /// Resume points of the account's mirrored Outlook calendars.
    pub async fn outlook_cursors(
        &self,
        account_id: &str,
    ) -> Result<Vec<CalendarSourceCursor>, CalendarError> {
        sqlx::query_as::<_, CalendarSourceCursor>(
            "SELECT remote_id, sync_cursor FROM calendar_sources
             WHERE account_id = ? AND source = 'outlook'",
        )
        .bind(account_id)
        .fetch_all(self.pool)
        .await
        .map_err(Into::into)
    }

    /// Apply one delta pass of one Outlook calendar together with its new
    /// cursor, so a pass is either recorded whole or resumed whole.
    pub async fn apply_outlook_delta(
        &self,
        account_id: &str,
        delta: OutlookCalendarDelta<'_>,
    ) -> Result<(), CalendarError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let now = chrono::Utc::now().to_rfc3339();
        // An incremental pass started from a stored cursor. If that cursor is
        // gone now, something asked for a fresh listing while the pass ran
        // (the `outlook_calendar_resync` repair); saving the pass's new link
        // would quietly undo that, so the next pass starts over instead.
        let cursor = if delta.complete {
            delta.cursor
        } else {
            let stored: Option<Option<String>> = sqlx::query_scalar(
                "SELECT sync_cursor FROM calendar_sources
                 WHERE account_id = ? AND source = 'outlook' AND remote_id = ?",
            )
            .bind(account_id)
            .bind(delta.calendar_id)
            .fetch_optional(&mut *transaction)
            .await?;
            match stored {
                Some(None) => None,
                _ => delta.cursor,
            }
        };
        sqlx::query(
            "INSERT INTO calendar_sources (account_id, source, remote_id, name, updated_at, sync_cursor)
             VALUES (?, 'outlook', ?, ?, ?, ?)
             ON CONFLICT(account_id, source, remote_id) DO UPDATE SET
                name = excluded.name,
                updated_at = excluded.updated_at,
                sync_cursor = excluded.sync_cursor",
        )
        .bind(account_id)
        .bind(delta.calendar_id)
        .bind(delta.calendar_name)
        .bind(&now)
        .bind(cursor)
        .execute(&mut *transaction)
        .await?;
        for removed in delta.removed {
            sqlx::query(
                "DELETE FROM calendar_events
                 WHERE account_id = ? AND source = 'outlook' AND collection_href = ? AND remote_href = ?",
            )
            .bind(account_id)
            .bind(delta.calendar_id)
            .bind(removed)
            .execute(&mut *transaction)
            .await?;
        }
        if delta.complete {
            let mirrored: Vec<String> = sqlx::query_scalar(
                "SELECT remote_href FROM calendar_events
                 WHERE account_id = ? AND source = 'outlook' AND collection_href = ?",
            )
            .bind(account_id)
            .bind(delta.calendar_id)
            .fetch_all(&mut *transaction)
            .await?;
            let listed = delta
                .changed
                .iter()
                .map(|event| event.remote_id)
                .collect::<std::collections::HashSet<_>>();
            for stale in mirrored.iter().filter(|id| !listed.contains(id.as_str())) {
                sqlx::query(
                    "DELETE FROM calendar_events
                     WHERE account_id = ? AND source = 'outlook' AND collection_href = ? AND remote_href = ?",
                )
                .bind(account_id)
                .bind(delta.calendar_id)
                .bind(stale)
                .execute(&mut *transaction)
                .await?;
            }
        }
        for event in delta.changed {
            Self::write_event(
                &mut transaction,
                outlook_event_write(account_id, delta.calendar_id, event),
            )
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Store an event Graph just returned for a write, outside any sync pass.
    pub async fn upsert_outlook_event(
        &self,
        account_id: &str,
        calendar_id: &str,
        event: &OutlookCalendarEvent<'_>,
    ) -> Result<CalendarEventRecord, CalendarError> {
        self.upsert_event(outlook_event_write(account_id, calendar_id, event))
            .await
    }

    /// Drop Outlook calendars the account no longer lists, with their events.
    pub async fn retain_outlook_calendars(
        &self,
        account_id: &str,
        listed: &[&str],
    ) -> Result<(), CalendarError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mirrored: Vec<String> = sqlx::query_scalar(
            "SELECT remote_id FROM calendar_sources WHERE account_id = ? AND source = 'outlook'",
        )
        .bind(account_id)
        .fetch_all(&mut *transaction)
        .await?;
        for gone in mirrored.iter().filter(|id| !listed.contains(&id.as_str())) {
            sqlx::query(
                "DELETE FROM calendar_events
                 WHERE account_id = ? AND source = 'outlook' AND collection_href = ?",
            )
            .bind(account_id)
            .bind(gone)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "DELETE FROM calendar_sources
                 WHERE account_id = ? AND source = 'outlook' AND remote_id = ?",
            )
            .bind(account_id)
            .bind(gone)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn count_events(&self, account_id: &str, source: &str) -> Result<i64, CalendarError> {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM calendar_events WHERE account_id = ? AND source = ?",
        )
        .bind(account_id)
        .bind(source)
        .fetch_one(self.pool)
        .await
        .map_err(Into::into)
    }

    pub async fn upsert_caldav_event(
        &self,
        account_id: &str,
        collection_href: &str,
        remote_href: &str,
        etag: Option<&str>,
        raw_ics: &str,
    ) -> Result<bool, CalendarError> {
        let id = caldav_event_id(account_id, remote_href);
        self.upsert_caldav_resource(&id, account_id, collection_href, remote_href, etag, raw_ics)
            .await
    }

    /// [`Self::upsert_caldav_event`] into the row `id`. A row already holding
    /// the resource keeps its id: an href has one row.
    pub async fn upsert_caldav_resource(
        &self,
        id: &str,
        account_id: &str,
        collection_href: &str,
        remote_href: &str,
        etag: Option<&str>,
        raw_ics: &str,
    ) -> Result<bool, CalendarError> {
        let Some(event) = crate::email::calendar::parse_invite(raw_ics) else {
            return Ok(false);
        };
        let Some(starts_at) = event.starts_at.as_deref() else {
            return Ok(false);
        };
        let ends_at = event.ends_at.as_deref().unwrap_or(starts_at);
        let attendees_json = serde_json::to_string(&parse_ics_attendees(raw_ics))
            .unwrap_or_else(|_| "[]".to_string());
        // A meeting this account declined stays on the calendar but takes no time.
        let own = crate::calendar::availability::account_addresses(self.pool, account_id).await?;
        let transparent = crate::calendar::availability::ics_transparent(raw_ics)
            || crate::calendar::availability::ics_declined_by(raw_ics, &own);
        let reminders = crate::calendar::reminders::to_json(
            &crate::calendar::reminders::parse_valarms(raw_ics),
        );
        let held: Option<String> = sqlx::query_scalar(
            "SELECT id FROM calendar_events
             WHERE account_id = ? AND source = 'caldav' AND remote_href = ?",
        )
        .bind(account_id)
        .bind(remote_href)
        .fetch_optional(self.pool)
        .await?;
        self.upsert_event(CalendarEventWrite {
            id: held.as_deref().unwrap_or(id),
            account_id,
            uid: &event.uid,
            // An empty title is the frontend's to name in the viewer's language.
            title: event.summary.as_deref().unwrap_or_default(),
            description: event.description.as_deref(),
            location: event.location.as_deref(),
            starts_at,
            ends_at,
            all_day: event.all_day,
            attendees_json: &attendees_json,
            source: "caldav",
            remote_href: Some(remote_href),
            remote_etag: etag,
            collection_href: Some(collection_href),
            raw_ics: Some(raw_ics),
            flags: EventFlags {
                transparent,
                ..EventFlags::default()
            },
            reminders_json: Some(&reminders),
            response_status: None,
        })
        .await?;
        Ok(true)
    }

    /// Include a one-day margin for DATE ends. The caller interprets those
    /// calendar dates in the viewer's timezone and filters the exact boundary.
    pub async fn upcoming(&self, now: &str) -> Result<Vec<UpcomingCalendarRecord>, CalendarError> {
        let invitation = invitation_method_sql("invites.method");
        sqlx::query_as::<_, UpcomingCalendarRecord>(&format!(
            "SELECT title, starts_at, ends_at, all_day, location, raw_ics
             FROM (
                 SELECT title, starts_at, ends_at, all_day, location, raw_ics
                 FROM calendar_events
                 WHERE CASE WHEN all_day = 1 THEN datetime(substr(ends_at, 1, 10), '+1 day') ELSE datetime(ends_at) END >= datetime(?)
                    OR (
                        raw_ics IS NOT NULL
                        AND instr(upper(substr(raw_ics, instr(raw_ics, 'BEGIN:VEVENT'))), 'RRULE:') > 0
                    )
                 UNION ALL
                 SELECT COALESCE(NULLIF(TRIM(invites.summary), ''), 'Termin') AS title,
                        invites.starts_at, invites.ends_at, invites.all_day, invites.location,
                        NULL AS raw_ics
                 FROM calendar_invites invites
                 WHERE invites.starts_at IS NOT NULL
                   AND invites.ends_at IS NOT NULL
                   AND CASE WHEN invites.all_day = 1 THEN datetime(substr(invites.ends_at, 1, 10), '+1 day') ELSE datetime(invites.ends_at) END >= datetime(?)
                   AND COALESCE(invites.cancelled, 0) = 0
                   AND invites.rsvp_status != 'declined'
                   AND {invitation}
                   AND NOT EXISTS (
                       SELECT 1 FROM calendar_events events
                       WHERE events.account_id = invites.account_id AND events.uid = invites.uid
                   )
             ) upcoming",
        ))
        .bind(now)
        .bind(now)
        .fetch_all(self.pool)
        .await
        .map_err(Into::into)
    }
}

/// Where a parsed invite came from, which decides whether it may change an
/// invite already stored under the same UID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteOrigin<'a> {
    /// A file the user imported themselves.
    Import,
    /// A `text/calendar` part or `.ics` attachment of this message.
    MailPart(&'a str),
    /// A VCALENDAR block found in this message's text or HTML body.
    MailBody(&'a str),
}

impl<'a> InviteOrigin<'a> {
    fn message_id(self) -> Option<&'a str> {
        match self {
            Self::Import => None,
            Self::MailPart(id) | Self::MailBody(id) => Some(id),
        }
    }
}

#[derive(Debug, FromRow)]
struct StoredInviteAuthority {
    message_id: Option<String>,
    organizer_email: Option<String>,
    sequence: Option<i64>,
    source_sender: Option<String>,
}

/// An update (cancellation included) from another mail needs a calendar part,
/// the same organizer, a sender that is the organizer or the stored invite's
/// sender, and a SEQUENCE no lower than the stored one.
fn may_update_invite(
    stored: &StoredInviteAuthority,
    origin: InviteOrigin<'_>,
    sender: Option<&str>,
    invite: &ParsedInvite,
) -> bool {
    let message_id = match origin {
        InviteOrigin::Import => return true,
        InviteOrigin::MailPart(id) | InviteOrigin::MailBody(id) => id,
    };
    if stored.message_id.as_deref() == Some(message_id) {
        return true;
    }
    if matches!(origin, InviteOrigin::MailBody(_)) {
        return false;
    }
    let organizer = stored.organizer_email.as_deref().map(normalize_email);
    if organizer != invite.organizer_email.as_deref().map(normalize_email) {
        return false;
    }
    let Some(sender) = sender.map(normalize_email).filter(|s| !s.is_empty()) else {
        return false;
    };
    let source = stored.source_sender.as_deref().map(normalize_email);
    let authorized =
        organizer.as_deref() == Some(sender.as_str()) || source.as_deref() == Some(sender.as_str());
    authorized && invite.sequence.unwrap_or(0) >= stored.sequence.unwrap_or(0)
}

fn normalize_email(value: &str) -> String {
    let value = value.trim();
    let value = match value.get(..7) {
        Some(scheme) if scheme.eq_ignore_ascii_case("mailto:") => &value[7..],
        _ => value,
    };
    value.trim().to_ascii_lowercase()
}

fn invite_id(account_id: &str, uid: &str, recurrence_id: &str) -> String {
    crate::sync::provider_identity::provider_local_id(
        "inv",
        "calendar",
        &[account_id, uid, recurrence_id],
    )
}

/// The generic write of a Google event.
pub fn google_event_write<'a>(
    account_id: &'a str,
    event: &GoogleCalendarEvent<'a>,
) -> CalendarEventWrite<'a> {
    CalendarEventWrite {
        id: event.id,
        account_id,
        uid: event.uid,
        title: event.title,
        description: event.description,
        location: event.location,
        starts_at: event.starts_at,
        ends_at: event.ends_at,
        all_day: event.all_day,
        attendees_json: event.attendees_json,
        source: "google",
        remote_href: Some(event.remote_href),
        remote_etag: event.etag,
        collection_href: Some(event.calendar_id),
        raw_ics: None,
        flags: EventFlags {
            read_only: event.read_only,
            recurrence_instance: event.recurrence_instance,
            rich_description: event.rich_description,
            transparent: event.transparent,
        },
        reminders_json: event.reminders_json,
        response_status: event.response_status,
    }
}

/// The generic write of an Outlook event in `calendar_id`.
pub fn outlook_event_write<'a>(
    account_id: &'a str,
    calendar_id: &'a str,
    event: &OutlookCalendarEvent<'a>,
) -> CalendarEventWrite<'a> {
    CalendarEventWrite {
        id: event.id,
        account_id,
        uid: event.uid,
        title: event.title,
        description: event.description,
        location: event.location,
        starts_at: event.starts_at,
        ends_at: event.ends_at,
        all_day: event.all_day,
        attendees_json: event.attendees_json,
        source: "outlook",
        remote_href: Some(event.remote_id),
        remote_etag: event.change_key,
        collection_href: Some(calendar_id),
        raw_ics: None,
        flags: event.flags,
        reminders_json: event.reminders_json,
        response_status: event.response_status,
    }
}

/// The row id a sync gives the CalDAV resource at `href`.
pub(crate) fn caldav_event_id(account_id: &str, href: &str) -> String {
    stable_id("dav-event", &format!("{account_id}|{href}"))
}

fn stable_id(prefix: &str, value: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(value.as_bytes());
    let suffix = digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    format!("{prefix}-{suffix}")
}

fn parse_ics_attendees(raw_ics: &str) -> Vec<String> {
    let mut attendees = Vec::new();
    for line in crate::calendar::content_lines::unfold_lines(raw_ics) {
        let Some((header, value)) = crate::calendar::content_lines::split_header_value(&line)
        else {
            continue;
        };
        let name = crate::calendar::content_lines::split_header_parts(header)[0];
        if !name.trim().eq_ignore_ascii_case("ATTENDEE") {
            continue;
        }
        let email = value
            .trim()
            .trim_start_matches("mailto:")
            .trim_start_matches("MAILTO:")
            .to_ascii_lowercase();
        if email.contains('@') {
            attendees.push(email);
        }
    }
    attendees.sort();
    attendees.dedup();
    attendees
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attendees_with_a_quoted_colon_in_their_name_keep_their_address() {
        let ics = "BEGIN:VEVENT\r\nATTENDEE;CN=\"Support: Europe\":mailto:Help@Example.com\r\nATTENDEE;CN=\"Long\r\n  Name\";PARTSTAT=ACCEPTED:MAILTO:b@example.com\r\nATTENDEES-X:mailto:not@attendee.example\r\nEND:VEVENT\r\n";
        assert_eq!(
            parse_ics_attendees(ics),
            ["b@example.com", "help@example.com"]
        );
    }
    use sqlx::sqlite::SqlitePoolOptions;

    const REQUEST: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:event@example.test\r\nORGANIZER;CN=Alice:mailto:alice@example.test\r\nSUMMARY:Planning\r\nDTSTART:20260910T100000Z\r\nDTEND:20260910T110000Z\r\nSEQUENCE:1\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    const CANCEL: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:CANCEL\r\nBEGIN:VEVENT\r\nUID:event@example.test\r\nORGANIZER;CN=Alice:mailto:alice@example.test\r\nSUMMARY:Planning\r\nDTSTART:20260910T100000Z\r\nDTEND:20260910T110000Z\r\nSEQUENCE:2\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        pool
    }

    async fn account(pool: &SqlitePool, id: &str, created_at: &str) {
        sqlx::query(
            "INSERT INTO accounts
                (id, display_name, email, provider, config, credentials_ref, sync_state,
                 color, is_active, created_at, updated_at)
             VALUES (?, ?, ?, 'imap', '{}', '', '{}', '#123456', 1, ?, ?)",
        )
        .bind(id)
        .bind(id)
        .bind(format!("{id}@example.test"))
        .bind(created_at)
        .bind(created_at)
        .execute(pool)
        .await
        .unwrap();
    }

    fn local_event<'a>(id: &'a str, account_id: &'a str, title: &'a str) -> CalendarEventWrite<'a> {
        CalendarEventWrite {
            id,
            account_id,
            uid: id,
            title,
            description: None,
            location: None,
            starts_at: "2026-09-10T10:00:00Z",
            ends_at: "2026-09-10T11:00:00Z",
            all_day: false,
            attendees_json: "[]",
            source: "local",
            remote_href: None,
            remote_etag: None,
            collection_href: None,
            raw_ics: None,
            flags: EventFlags::default(),
            reminders_json: None,
            response_status: None,
        }
    }

    #[tokio::test]
    async fn lists_calendar_records_with_original_scope_and_sorting() {
        let pool = pool().await;
        account(&pool, "b", "2026-01-02").await;
        account(&pool, "a", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        repository
            .upsert_event(local_event("late", "a", "Late"))
            .await
            .unwrap();
        let mut early = local_event("early", "b", "Early");
        early.starts_at = "2026-09-09T10:00:00Z";
        early.ends_at = "2026-09-09T11:00:00Z";
        repository.upsert_event(early).await.unwrap();
        sqlx::query(
            "INSERT INTO calendar_sources (account_id, source, remote_id, name, updated_at)
             VALUES ('a', 'google', 'z', 'Zulu', 'now'), ('a', 'google', 'a', 'alpha', 'now'),
                    ('b', 'google', 'b', 'Beta', 'now')",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(
            repository
                .list_events(None)
                .await
                .unwrap()
                .iter()
                .map(|event| event.id.as_str())
                .collect::<Vec<_>>(),
            vec!["early", "late"]
        );
        assert_eq!(repository.list_events(Some("a")).await.unwrap().len(), 1);
        assert_eq!(
            repository
                .list_sources(Some("a"))
                .await
                .unwrap()
                .iter()
                .map(|source| source.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "Zulu"]
        );
    }

    async fn mail_from(pool: &SqlitePool, id: &str, from: &str) {
        sqlx::query(
            "INSERT OR IGNORE INTO folders (id, account_id, name, full_path, remote_id, folder_type, created_at, updated_at)
             VALUES ('inbox', 'account', 'Inbox', 'INBOX', 'INBOX', 'inbox', '', '')",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, remote_id, from_address, to_addresses, date, created_at, updated_at)
             VALUES (?, 'account', 'inbox', ?, ?, '[]', '', '', '')",
        )
        .bind(id)
        .bind(id)
        .bind(from)
        .execute(pool)
        .await
        .unwrap();
    }

    /// The invite stored from `m-original`, sent by `from`.
    async fn stored_invite(from: &str) -> SqlitePool {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        mail_from(&pool, "m-original", from).await;
        let request = crate::email::calendar::parse_invite(REQUEST).unwrap();
        CalendarRepository::new(&pool)
            .upsert_invite("account", InviteOrigin::MailPart("m-original"), &request)
            .await
            .unwrap();
        pool
    }

    async fn deliver(
        pool: &SqlitePool,
        origin: InviteOrigin<'_>,
        ics: &str,
    ) -> CalendarInviteRecord {
        let invite = crate::email::calendar::parse_invite(ics).unwrap();
        CalendarRepository::new(pool)
            .upsert_invite("account", origin, &invite)
            .await
            .unwrap()
    }

    fn revised(sequence: u32) -> String {
        REQUEST
            .replace("SUMMARY:Planning", "SUMMARY:Moved planning")
            .replace("SEQUENCE:1", &format!("SEQUENCE:{sequence}"))
    }

    #[tokio::test]
    async fn the_organizer_can_update_an_invite() {
        let pool = stored_invite("alice@example.test").await;
        mail_from(&pool, "m-update", "Alice@Example.test").await;

        let row = deliver(&pool, InviteOrigin::MailPart("m-update"), &revised(2)).await;

        assert_eq!(row.summary.as_deref(), Some("Moved planning"));
        assert_eq!(row.message_id.as_deref(), Some("m-update"));
    }

    #[tokio::test]
    async fn the_sender_of_the_original_invite_can_update_it() {
        // Calendar services send on the organizer's behalf from their own address.
        let pool = stored_invite("calendar-notification@service.example").await;
        mail_from(&pool, "m-update", "calendar-notification@service.example").await;
        sqlx::query("DELETE FROM messages WHERE id = 'm-original'")
            .execute(&pool)
            .await
            .unwrap();

        let row = deliver(&pool, InviteOrigin::MailPart("m-update"), &revised(2)).await;

        assert_eq!(row.summary.as_deref(), Some("Moved planning"));
    }

    #[tokio::test]
    async fn an_invite_from_a_different_sender_leaves_the_stored_one_alone() {
        let pool = stored_invite("alice@example.test").await;
        mail_from(&pool, "m-foreign", "mallory@other.example").await;

        let row = deliver(&pool, InviteOrigin::MailPart("m-foreign"), &revised(5)).await;

        assert_eq!(row.summary.as_deref(), Some("Planning"));
        assert_eq!(row.message_id.as_deref(), Some("m-original"));
    }

    #[tokio::test]
    async fn an_invite_naming_a_different_organizer_leaves_the_stored_one_alone() {
        let pool = stored_invite("alice@example.test").await;
        mail_from(&pool, "m-foreign", "mallory@other.example").await;
        let ics = revised(5).replace("mailto:alice@example.test", "mailto:mallory@other.example");

        let row = deliver(&pool, InviteOrigin::MailPart("m-foreign"), &ics).await;

        assert_eq!(row.summary.as_deref(), Some("Planning"));
        assert_eq!(row.organizer_email.as_deref(), Some("alice@example.test"));
        assert_eq!(row.message_id.as_deref(), Some("m-original"));
    }

    #[tokio::test]
    async fn a_lower_sequence_does_not_replace_a_newer_invite() {
        let pool = stored_invite("alice@example.test").await;
        mail_from(&pool, "m-update", "alice@example.test").await;
        mail_from(&pool, "m-stale", "alice@example.test").await;
        deliver(&pool, InviteOrigin::MailPart("m-update"), &revised(3)).await;

        let row = deliver(
            &pool,
            InviteOrigin::MailPart("m-stale"),
            &REQUEST.replace("SUMMARY:Planning", "SUMMARY:Stale"),
        )
        .await;

        assert_eq!(row.summary.as_deref(), Some("Moved planning"));
        assert_eq!(row.message_id.as_deref(), Some("m-update"));
    }

    #[tokio::test]
    async fn a_cancellation_from_a_different_sender_is_ignored() {
        let pool = stored_invite("alice@example.test").await;
        mail_from(&pool, "m-foreign", "mallory@other.example").await;

        let row = deliver(&pool, InviteOrigin::MailPart("m-foreign"), CANCEL).await;

        assert_eq!(row.cancelled, 0);
        assert_eq!(row.message_id.as_deref(), Some("m-original"));
    }

    #[tokio::test]
    async fn the_organizer_can_cancel_an_invite() {
        let pool = stored_invite("alice@example.test").await;
        mail_from(&pool, "m-cancel", "alice@example.test").await;

        let row = deliver(&pool, InviteOrigin::MailPart("m-cancel"), CANCEL).await;

        assert_eq!(row.cancelled, 1);
    }

    #[tokio::test]
    async fn an_invite_found_in_a_mail_body_cannot_update_a_stored_one() {
        let pool = stored_invite("alice@example.test").await;
        mail_from(&pool, "m-body", "alice@example.test").await;

        let row = deliver(&pool, InviteOrigin::MailBody("m-body"), &revised(2)).await;
        assert_eq!(row.summary.as_deref(), Some("Planning"));
        assert_eq!(row.message_id.as_deref(), Some("m-original"));

        // It may still create an invite nobody has stored yet.
        let other = revised(1).replace("UID:event@example.test", "UID:other@example.test");
        let created = deliver(&pool, InviteOrigin::MailBody("m-body"), &other).await;
        assert_eq!(created.message_id.as_deref(), Some("m-body"));
    }

    #[tokio::test]
    async fn the_same_mail_can_store_its_invite_again() {
        let pool = stored_invite("calendar@service.example").await;

        let row = deliver(&pool, InviteOrigin::MailPart("m-original"), REQUEST).await;

        assert_eq!(row.message_id.as_deref(), Some("m-original"));
    }

    #[tokio::test]
    async fn an_invite_without_a_uid_is_not_stored() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let mut invite = crate::email::calendar::parse_invite(REQUEST).unwrap();
        invite.uid = "  ".into();
        CalendarRepository::upsert_invite_on_connection(
            &mut pool.acquire().await.unwrap(),
            "account",
            InviteOrigin::Import,
            &invite,
        )
        .await
        .unwrap();

        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM calendar_invites")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        assert!(crate::email::calendar::parse_invite(
            &REQUEST.replace("UID:event@example.test", "UID: ")
        )
        .is_none());
    }

    #[tokio::test]
    async fn invitation_identity_preserves_a_legacy_id_and_rsvp_on_reimport() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        sqlx::query("INSERT INTO calendar_invites (id, account_id, uid, rsvp_status, raw_ics, created_at, updated_at) VALUES ('inv-legacy-event', 'account', 'event@example.test', 'accepted', ?, '', '')")
            .bind(REQUEST).execute(&pool).await.unwrap();
        let repository = CalendarRepository::new(&pool);
        let revised = REQUEST.replace("SUMMARY:Planning", "SUMMARY:Revised planning");
        let request = crate::email::calendar::parse_invite(&revised).unwrap();
        let updated = repository
            .upsert_invite("account", InviteOrigin::Import, &request)
            .await
            .unwrap();
        assert_eq!(updated.id, "inv-legacy-event");
        assert_eq!(updated.rsvp_status, "accepted");
        assert_eq!(updated.summary.as_deref(), Some("Revised planning"));
        assert_eq!(
            repository.get_invite("inv-legacy-event").await.unwrap(),
            updated
        );
        assert_eq!(
            repository
                .list_invites(Some("account"))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn invitation_identity_distinguishes_punctuation_in_imported_ics_uids() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        let mut ids = Vec::new();
        for uid in ["meeting/a", "meeting-a"] {
            let raw = REQUEST.replace("UID:event@example.test", &format!("UID:{uid}"));
            let request = crate::email::calendar::parse_invite(&raw).unwrap();
            assert_eq!(request.uid, uid);
            let invitation = repository
                .upsert_invite("account", InviteOrigin::Import, &request)
                .await
                .unwrap();
            ids.push(invitation.id);
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(
            repository
                .find_invite("account", "meeting/a", None)
                .await
                .unwrap()
                .id,
            ids[0]
        );
        assert_eq!(
            repository
                .find_invite("account", "meeting-a", None)
                .await
                .unwrap()
                .id,
            ids[1]
        );
        assert_eq!(
            repository
                .list_invites(Some("account"))
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn answers_to_invitations_are_neither_stored_nor_listed() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        let request = crate::email::calendar::parse_invite(REQUEST).unwrap();
        let stored = repository
            .upsert_invite("account", InviteOrigin::Import, &request)
            .await
            .unwrap();

        // An attendee's REPLY under the same UID must not overwrite the
        // invitation with its empty title and time.
        let reply = REQUEST
            .replace("METHOD:REQUEST", "METHOD:REPLY")
            .replace("SUMMARY:Planning\r\n", "");
        let reply = crate::email::calendar::parse_invite(&reply).unwrap();
        repository
            .upsert_invite("account", InviteOrigin::Import, &reply)
            .await
            .unwrap();
        let kept = repository.get_invite(&stored.id).await.unwrap();
        assert_eq!(kept.method.as_deref(), Some("REQUEST"));
        assert_eq!(kept.summary.as_deref(), Some("Planning"));

        // A row stored before ingest skipped answers stays out of the lists.
        sqlx::query(
            "INSERT INTO calendar_invites
             (id, account_id, uid, starts_at, ends_at, raw_ics, method, created_at, updated_at)
             VALUES ('legacy-reply', 'account', 'reply@example.test',
                     '2026-09-10T12:00:00Z', '2026-09-10T13:00:00Z',
                     'BEGIN:VCALENDAR', 'REPLY', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let listed = repository.list_invites(None).await.unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|invite| invite.id.as_str())
                .collect::<Vec<_>>(),
            vec![stored.id.as_str()]
        );
        assert_eq!(
            repository
                .list_invites(Some("account"))
                .await
                .unwrap()
                .len(),
            1
        );
        let upcoming = repository.upcoming("2026-09-01T00:00:00Z").await.unwrap();
        assert_eq!(
            upcoming
                .iter()
                .map(|row| row.title.as_str())
                .collect::<Vec<_>>(),
            vec!["Planning"]
        );
    }

    #[tokio::test]
    async fn invite_reimports_preserve_rsvp_and_cancellation_is_terminal() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        let request = crate::email::calendar::parse_invite(REQUEST).unwrap();
        let first = repository
            .upsert_invite("account", InviteOrigin::Import, &request)
            .await
            .unwrap();
        repository
            .update_rsvp_status(&first.id, "accepted")
            .await
            .unwrap();
        repository
            .upsert_invite("account", InviteOrigin::Import, &request)
            .await
            .unwrap();
        assert_eq!(
            repository.get_invite(&first.id).await.unwrap().rsvp_status,
            "accepted"
        );

        let cancel = crate::email::calendar::parse_invite(CANCEL).unwrap();
        repository
            .upsert_invite("account", InviteOrigin::Import, &cancel)
            .await
            .unwrap();
        repository
            .upsert_invite("account", InviteOrigin::Import, &request)
            .await
            .unwrap();
        assert_eq!(repository.get_invite(&first.id).await.unwrap().cancelled, 1);

        let recurring =
            REQUEST.replace("SEQUENCE:1", "RECURRENCE-ID:20260917T100000Z\r\nSEQUENCE:1");
        let recurring = crate::email::calendar::parse_invite(&recurring).unwrap();
        let occurrence = repository
            .upsert_invite("account", InviteOrigin::Import, &recurring)
            .await
            .unwrap();
        assert_ne!(occurrence.id, first.id);
        assert_eq!(
            repository
                .list_invites(Some("account"))
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test]
    async fn event_updates_and_deletes_are_account_safe() {
        let pool = pool().await;
        account(&pool, "one", "2026-01-01").await;
        account(&pool, "two", "2026-01-02").await;
        let repository = CalendarRepository::new(&pool);
        repository
            .upsert_event(local_event("event", "one", "Original"))
            .await
            .unwrap();

        assert!(matches!(
            repository.event_sync_state("two", "event").await,
            Err(CalendarError::EventOwnership)
        ));
        assert!(matches!(
            repository
                .upsert_event(local_event("event", "two", "Stolen"))
                .await,
            Err(CalendarError::EventOwnership)
        ));
        assert_eq!(
            repository.get_event("one", "event").await.unwrap().title,
            "Original"
        );
        assert!(matches!(
            repository.delete_event("two", "event").await,
            Err(CalendarError::EventNotFound)
        ));
        repository.delete_event("one", "event").await.unwrap();
        assert!(matches!(
            repository.get_event("one", "event").await,
            Err(CalendarError::EventNotFound)
        ));
    }

    #[tokio::test]
    async fn google_mirror_replacement_rolls_back_as_one_change() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        repository
            .replace_google_mirror(
                "account",
                &[GoogleCalendarSource {
                    remote_id: "old",
                    name: "Old",
                }],
                &[GoogleCalendarEvent {
                    id: "old-event",
                    uid: "old-event",
                    title: "Old",
                    description: None,
                    location: None,
                    starts_at: "2026-09-10T10:00:00Z",
                    ends_at: "2026-09-10T11:00:00Z",
                    all_day: false,
                    attendees_json: "[]",
                    calendar_id: "old",
                    transparent: false,
                    remote_href: "old-event/old",
                    etag: None,
                    read_only: false,
                    recurrence_instance: false,
                    rich_description: false,
                    reminders_json: None,
                    response_status: None,
                }],
            )
            .await
            .unwrap();
        let duplicate = GoogleCalendarSource {
            remote_id: "duplicate",
            name: "Duplicate",
        };
        assert!(repository
            .replace_google_mirror("account", &[duplicate.clone(), duplicate], &[])
            .await
            .is_err());
        assert_eq!(
            repository.list_sources(Some("account")).await.unwrap()[0].remote_id,
            "old"
        );
        assert_eq!(
            repository.list_events(Some("account")).await.unwrap()[0].id,
            "old-event"
        );
    }

    #[tokio::test]
    async fn an_incremental_pass_does_not_restore_a_cursor_cleared_meanwhile() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        let delta = |cursor: &'static str, complete: bool| OutlookCalendarDelta {
            calendar_id: "cal",
            calendar_name: "Calendar",
            changed: &[],
            removed: &[],
            complete,
            cursor: Some(cursor),
        };
        let stored = || async {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT sync_cursor FROM calendar_sources WHERE remote_id = 'cal'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        repository
            .apply_outlook_delta("account", delta("first", true))
            .await
            .unwrap();
        repository
            .apply_outlook_delta("account", delta("second", false))
            .await
            .unwrap();
        assert_eq!(stored().await.as_deref(), Some("second"));

        // The resync repair clears the cursor while an incremental pass runs.
        sqlx::query("UPDATE calendar_sources SET sync_cursor = NULL WHERE source = 'outlook'")
            .execute(&pool)
            .await
            .unwrap();
        repository
            .apply_outlook_delta("account", delta("third", false))
            .await
            .unwrap();
        assert_eq!(
            stored().await,
            None,
            "the next pass must list the calendar whole"
        );
        // That full pass stores its cursor again.
        repository
            .apply_outlook_delta("account", delta("fourth", true))
            .await
            .unwrap();
        assert_eq!(stored().await.as_deref(), Some("fourth"));
    }

    #[tokio::test]
    async fn a_series_takes_its_free_or_declined_flag_from_its_main_event() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        // Overrides first: one cancelled, one the account declined. The
        // series itself is an ordinary busy meeting.
        let series = |main_extra: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n\
                 BEGIN:VEVENT\r\nUID:s@example.test\r\nRECURRENCE-ID:20260911T100000Z\r\n\
                 DTSTART:20260911T100000Z\r\nDTEND:20260911T110000Z\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:s@example.test\r\nRECURRENCE-ID:20260912T100000Z\r\n\
                 DTSTART:20260912T100000Z\r\nDTEND:20260912T110000Z\r\n\
                 ATTENDEE;PARTSTAT=DECLINED:mailto:account@example.test\r\nEND:VEVENT\r\n\
                 BEGIN:VEVENT\r\nUID:s@example.test\r\nSUMMARY:Daily\r\n\
                 DTSTART:20260910T100000Z\r\nDTEND:20260910T110000Z\r\nRRULE:FREQ=DAILY\r\n\
                 {main_extra}END:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let transparent = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT transparent FROM calendar_events WHERE source = 'caldav'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        repository
            .upsert_caldav_event("account", "/cal/", "/cal/s.ics", Some("1"), &series(""))
            .await
            .unwrap();
        assert_eq!(transparent().await, 0);
        repository
            .upsert_caldav_event(
                "account",
                "/cal/",
                "/cal/s.ics",
                Some("2"),
                &series(
                    "ATTENDEE;CN=\"Me: Account\";PARTSTAT=DECLINED:mailto:account@example.test\r\n",
                ),
            )
            .await
            .unwrap();
        assert_eq!(transparent().await, 1);
    }

    /// A task in a mixed collection (Nextcloud, Fastmail) is a task, not an
    /// event: it is neither mirrored as one nor makes anyone busy.
    #[tokio::test]
    async fn a_vtodo_resource_is_no_calendar_event_and_takes_no_time() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        let task = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:task@example.test\r\n\
                    SUMMARY:File the report\r\nDTSTART:20261109T090000Z\r\nDUE:20261109T170000Z\r\n\
                    END:VTODO\r\nEND:VCALENDAR\r\n";
        assert!(!repository
            .upsert_caldav_event("account", "/cal/", "/cal/task.ics", Some("1"), task)
            .await
            .unwrap());
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM calendar_events")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        let at = |text: &str| chrono::DateTime::parse_from_rfc3339(text).unwrap().to_utc();
        let busy = crate::calendar::availability::own_busy(
            &pool,
            at("2026-11-09T00:00:00Z"),
            at("2026-11-10T00:00:00Z"),
            chrono_tz::UTC,
            &[],
            None,
        )
        .await
        .unwrap();
        assert!(busy.is_empty());
    }

    #[tokio::test]
    async fn caldav_projection_keeps_stable_identity_and_updates_etag() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        let raw = REQUEST.replace(
            "ORGANIZER;CN=Alice:mailto:alice@example.test",
            "ORGANIZER;CN=Alice:mailto:alice@example.test\r\nATTENDEE:mailto:PERSON@EXAMPLE.TEST",
        );
        assert!(repository
            .upsert_caldav_event(
                "account",
                "/calendar/",
                "/calendar/event.ics",
                Some("one"),
                &raw
            )
            .await
            .unwrap());
        assert!(repository
            .upsert_caldav_event(
                "account",
                "/calendar/",
                "/calendar/event.ics",
                Some("two"),
                &raw
            )
            .await
            .unwrap());
        let stored: (i64, String, String) = sqlx::query_as(
            "SELECT COUNT(*), MAX(remote_etag), MAX(attendees_json) FROM calendar_events
             WHERE account_id = 'account' AND source = 'caldav'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            stored,
            (1, "two".into(), "[\"person@example.test\"]".into())
        );
    }

    #[tokio::test]
    async fn upcoming_selection_excludes_declines_cancellations_and_mirrored_invites() {
        let pool = pool().await;
        account(&pool, "account", "2026-01-01").await;
        let repository = CalendarRepository::new(&pool);
        let request = crate::email::calendar::parse_invite(REQUEST).unwrap();
        let invite = repository
            .upsert_invite("account", InviteOrigin::Import, &request)
            .await
            .unwrap();
        assert_eq!(
            repository
                .upcoming("2026-09-01T00:00:00Z")
                .await
                .unwrap()
                .len(),
            1
        );
        repository
            .update_rsvp_status(&invite.id, "declined")
            .await
            .unwrap();
        assert!(repository
            .upcoming("2026-09-01T00:00:00Z")
            .await
            .unwrap()
            .is_empty());
        repository
            .update_rsvp_status(&invite.id, "accepted")
            .await
            .unwrap();
        repository
            .upsert_event(local_event("mirror", "account", "Planning"))
            .await
            .unwrap();
        sqlx::query("UPDATE calendar_events SET uid = ? WHERE id = 'mirror'")
            .bind(&request.uid)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            repository
                .upcoming("2026-09-01T00:00:00Z")
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn persistence_errors_hide_database_detail() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let error = CalendarRepository::new(&pool)
            .list_events(None)
            .await
            .unwrap_err();
        assert!(matches!(error, CalendarError::Persistence(_)));
        assert_eq!(error.to_string(), "calendar persistence failed");
        assert!(!error.to_string().contains("no such table"));
    }
}
