//! Reminders that have come due: which ones to show now, each exactly once.
use chrono::{DateTime, Duration, NaiveDate, Utc};
use sqlx::SqlitePool;

use super::{reminders, series};
use crate::db::calendar::CalendarError;

/// A reminder stays due until this long after the event began.
const LATE_MINUTES: i64 = 5;
/// A reminder missed for longer than this (the app was closed) is not shown.
const GRACE_HOURS: i64 = 24;
/// Log entries older than this can go: no reminder reaches back that far.
const LOG_DAYS: i64 = 2;
/// A claimed reminder nobody confirmed as delivered is offered again after this.
const RETRY_AFTER_SECONDS: i64 = 90;
/// Rows read per query; the scan continues from a cursor until it is exhausted.
const BATCH: i64 = 500;

/// The log row of one claimed reminder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimKey {
    pub log_id: String,
    pub occurrence_at: String,
    pub minutes: i64,
    /// When it was due; tells whether the OS holds this very firing.
    pub fire_at: String,
}

/// How a delivered reminder reached the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryState {
    /// Handed to the system's notification service.
    Os,
    /// The system would not take it; the window showed it.
    InApp,
}

impl DeliveryState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Os => "os",
            Self::InApp => "in_app",
        }
    }
}

pub(super) fn stamp(at: DateTime<Utc>) -> String {
    at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueReminder {
    /// Row id, or `<row id>#occ:<start>` for an occurrence of a series.
    pub event_id: String,
    pub title: String,
    pub location: Option<String>,
    pub starts_at: String,
    pub ends_at: String,
    pub all_day: bool,
    pub minutes: i64,
    /// Log rows to confirm with [`mark_delivered`] once the notification is out.
    pub claimed: Vec<ClaimKey>,
}

#[derive(sqlx::FromRow)]
pub(super) struct Candidate {
    id: String,
    account_id: String,
    uid: String,
    title: String,
    location: Option<String>,
    starts_at: String,
    ends_at: String,
    all_day: i64,
    reminders_json: Option<String>,
    raw_ics: Option<String>,
    source: String,
}

pub(super) struct Start {
    key: String,
    at: DateTime<Utc>,
    starts_at: String,
    ends_at: String,
    event_id: String,
    /// An override may be a date where its series has times, or the reverse.
    all_day: bool,
    /// The occurrence's own alarms when it has an override VEVENT (possibly none).
    alarms: Option<Vec<i64>>,
    /// What an override calls itself and where it moved.
    title: Option<String>,
    location: Option<String>,
}

/// An all-day event starts at midnight of the viewer's day.
fn instant(text: &str, all_day: bool) -> Option<DateTime<Utc>> {
    if all_day || text.len() == 10 {
        let midnight = NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d")
            .ok()?
            .and_hms_opt(0, 0, 0)?;
        return crate::email::calendar::local_to_utc(midnight);
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// The alarms an override VEVENT carries itself. An override is a complete
/// VEVENT: without VALARMs it means "no reminder", not "the master's".
fn override_alarms(block: &str) -> Vec<i64> {
    reminders::parse_event_alarms(block)
}

fn is_series_source(source: &str) -> bool {
    matches!(source, "local" | "caldav" | "invite")
}

/// The starts that can have a reminder due from `now` to `ahead` of it.
fn starts(row: &Candidate, now: DateTime<Utc>, ahead: Duration) -> Vec<Start> {
    let all_day = row.all_day == 1;
    // The master VEVENT decides whether this is a series; a stray "RRULE" in
    // a description or an override does not make a single event one.
    let expanded = row
        .raw_ics
        .as_deref()
        .filter(|_| is_series_source(&row.source))
        .and_then(|raw| {
            crate::email::calendar::recurrence_occurrences_within(
                raw,
                now - Duration::days(1),
                100,
                reminders::MAX_LEAD_MINUTES / (24 * 60) + 2 + ahead.num_days(),
            )
        });
    if let Some(found) = expanded {
        return found
            .into_iter()
            .filter_map(|occurrence| {
                let fields = occurrence
                    .override_event
                    .as_deref()
                    .map(crate::email::calendar::override_fields)
                    .unwrap_or_default();
                let key = fields
                    .recurrence_id
                    .unwrap_or_else(|| occurrence.starts_at.clone());
                Some(Start {
                    title: fields.summary,
                    location: fields.location,
                    at: instant(&occurrence.starts_at, occurrence.all_day)?,
                    all_day: occurrence.all_day,
                    event_id: series::occurrence_id(&row.id, &key),
                    key,
                    alarms: occurrence.override_event.as_deref().map(override_alarms),
                    starts_at: occurrence.starts_at,
                    ends_at: occurrence.ends_at,
                })
            })
            .collect();
    }
    match instant(&row.starts_at, all_day) {
        Some(at) => vec![Start {
            key: row.starts_at.clone(),
            at,
            starts_at: row.starts_at.clone(),
            ends_at: row.ends_at.clone(),
            event_id: row.id.clone(),
            all_day,
            alarms: None,
            title: None,
            location: None,
        }],
        None => Vec::new(),
    }
}

/// One reminder of one event: its log key and the notification's content.
pub(super) fn firings(
    row: &Candidate,
    now: DateTime<Utc>,
    ahead: Duration,
) -> Vec<(DateTime<Utc>, DueReminder)> {
    // A series may carry alarms on its overrides only.
    let stored = reminders::from_json(row.reminders_json.as_deref()).unwrap_or_default();
    // One delivery per account, UID, occurrence and lead time, whichever copy
    // of the event (provider mirror or imported invitation) is asked.
    let log_id = format!("{}\u{1f}{}", row.account_id, row.uid);
    let mut found = Vec::new();
    for start in starts(row, now, ahead) {
        if now > start.at + Duration::minutes(LATE_MINUTES) {
            continue;
        }
        for lead in start.alarms.as_ref().unwrap_or(&stored) {
            // All-day leads are wall-clock; timed ones are elapsed minutes.
            let fire_at = if start.all_day {
                start
                    .starts_at
                    .get(..10)
                    .and_then(|day| day.parse::<NaiveDate>().ok())
                    .and_then(|day| reminders::all_day_instant(day, *lead, &reminders::Wall))
            } else {
                start.at.checked_sub_signed(Duration::minutes(*lead))
            };
            let Some(fire_at) = fire_at else {
                continue;
            };
            let reminder = DueReminder {
                event_id: start.event_id.clone(),
                title: start.title.clone().unwrap_or_else(|| row.title.clone()),
                location: start.location.clone().or_else(|| row.location.clone()),
                starts_at: start.starts_at.clone(),
                ends_at: start.ends_at.clone(),
                all_day: start.all_day,
                minutes: *lead,
                claimed: vec![ClaimKey {
                    log_id: log_id.clone(),
                    occurrence_at: start.key.clone(),
                    minutes: *lead,
                    fire_at: stamp(fire_at),
                }],
            };
            found.push((fire_at, reminder));
        }
    }
    found
}

/// Claim what is due for one candidate. A claim that was never confirmed
/// as delivered is claimed again once it is old enough.
async fn claim_row(
    pool: &SqlitePool,
    row: &Candidate,
    now: DateTime<Utc>,
    due: &mut Vec<DueReminder>,
) -> Result<(), CalendarError> {
    let shown = stamp(now);
    let retry_before = stamp(now - Duration::seconds(RETRY_AFTER_SECONDS));
    for (fire_at, reminder) in firings(row, now, Duration::zero()) {
        if fire_at > now || fire_at < now - Duration::hours(GRACE_HOURS) {
            continue;
        }
        let key = &reminder.claimed[0];
        let claimed = sqlx::query(
            "INSERT INTO calendar_reminder_log (event_id, occurrence_at, minutes, shown_at)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(event_id, occurrence_at, minutes) DO UPDATE SET shown_at = excluded.shown_at
             WHERE calendar_reminder_log.delivered_at IS NULL
               AND calendar_reminder_log.shown_at < ?",
        )
        .bind(&key.log_id)
        .bind(&key.occurrence_at)
        .bind(key.minutes)
        .bind(&shown)
        .bind(&retry_before)
        .execute(pool)
        .await?
        .rows_affected();
        if claimed == 1 {
            due.push(reminder);
        }
    }
    Ok(())
}

/// Every row that can have a reminder due between now and `ahead` of it, in
/// batches: single events from the reminder-window index in keyset batches,
/// series and invitations in id batches.
pub(super) struct Scan {
    phase: u8,
    at: String,
    id: String,
    earliest: String,
    latest: String,
}

impl Scan {
    pub(super) fn new(now: DateTime<Utc>, ahead: Duration) -> Self {
        let lead_days = reminders::MAX_LEAD_MINUTES / (24 * 60) + 1;
        Self {
            phase: 0,
            at: String::new(),
            id: String::new(),
            earliest: (now - Duration::days(2)).format("%Y-%m-%d").to_string(),
            latest: (now + Duration::days(lead_days + 1) + ahead)
                .format("%Y-%m-%d")
                .to_string(),
        }
    }

    pub(super) async fn next(
        &mut self,
        pool: &SqlitePool,
    ) -> Result<Option<Vec<Candidate>>, CalendarError> {
        loop {
            let rows: Vec<Candidate> = match self.phase {
                // Single events: only those starting inside the window.
                0 => {
                    sqlx::query_as(
                        "SELECT id, account_id, uid, title, location, starts_at, ends_at, all_day, reminders_json, raw_ics, source
                         FROM calendar_events
                         WHERE reminders_json IS NOT NULL AND reminders_json NOT IN ('[]', '')
                           AND starts_at >= ? AND starts_at < ? AND (starts_at, id) > (?, ?)
                           AND COALESCE(response_status, '') <> 'declined'
                           AND NOT (source IN ('local', 'caldav') AND COALESCE(raw_ics, '') LIKE '%RRULE%')
                         ORDER BY starts_at, id LIMIT ?",
                    )
                    .bind(&self.earliest)
                    .bind(&self.latest)
                    .bind(&self.at)
                    .bind(&self.id)
                    .bind(BATCH)
                    .fetch_all(pool)
                    .await?
                }
                // Series: their own row starts in the past, so they are expanded.
                1 => {
                    sqlx::query_as(
                        "SELECT id, account_id, uid, title, location, starts_at, ends_at, all_day, reminders_json, raw_ics, source
                         FROM calendar_events
                         WHERE source IN ('local', 'caldav') AND raw_ics LIKE '%RRULE%'
                           AND (COALESCE(reminders_json, '[]') NOT IN ('[]', '') OR raw_ics LIKE '%RECURRENCE-ID%')
                           AND starts_at < ? AND id > ?
                           AND COALESCE(response_status, '') <> 'declined'
                         ORDER BY id LIMIT ?",
                    )
                    .bind(&self.latest)
                    .bind(&self.id)
                    .bind(BATCH)
                    .fetch_all(pool)
                    .await?
                }
                // Imported invitations that were accepted, unless a calendar
                // already holds the same event (its copy carries the reminders).
                2 => {
                    sqlx::query_as(
                        "SELECT i.id AS id, i.account_id AS account_id, i.uid AS uid, COALESCE(i.summary, '') AS title, i.location AS location,
                                i.starts_at AS starts_at, COALESCE(i.ends_at, i.starts_at) AS ends_at,
                                i.all_day AS all_day, NULL AS reminders_json, i.raw_ics AS raw_ics,
                                'invite' AS source
                         FROM calendar_invites i
                         WHERE i.rsvp_status IN ('accepted', 'tentative')
                           AND COALESCE(i.cancelled, 0) = 0
                           AND i.starts_at IS NOT NULL AND i.starts_at < ?
                           AND (i.starts_at >= ? OR i.raw_ics LIKE '%RRULE%')
                           AND i.raw_ics LIKE '%BEGIN:VALARM%'
                           AND i.id > ?
                           AND NOT EXISTS (SELECT 1 FROM calendar_events e
                                           WHERE e.account_id = i.account_id AND e.uid = i.uid)
                         ORDER BY i.id LIMIT ?",
                    )
                    .bind(&self.latest)
                    .bind(&self.earliest)
                    .bind(&self.id)
                    .bind(BATCH)
                    .fetch_all(pool)
                    .await?
                }
                _ => return Ok(None),
            };
            let invites = self.phase == 2;
            match rows.last() {
                Some(last) if rows.len() as i64 == BATCH => {
                    (self.at, self.id) = (last.starts_at.clone(), last.id.clone());
                }
                _ => {
                    self.phase += 1;
                    (self.at, self.id) = (String::new(), String::new());
                }
            }
            if rows.is_empty() {
                continue;
            }
            return Ok(Some(if invites {
                rows.into_iter().filter_map(with_invite_alarms).collect()
            } else {
                rows
            }));
        }
    }
}

/// An invitation keeps its alarms in the iCalendar text only.
fn with_invite_alarms(mut row: Candidate) -> Option<Candidate> {
    let raw = row.raw_ics.as_deref().unwrap_or_default();
    let alarms = reminders::parse_valarms(raw);
    // An override may carry the only alarms of a series.
    if alarms.is_empty() && !raw.contains("RECURRENCE-ID") {
        return None;
    }
    row.reminders_json = Some(reminders::to_json(&alarms));
    Some(row)
}

/// Every reminder due at `now` that was not shown before. Each one stays
/// claimed; [`mark_delivered`] confirms it once the notification went out.
pub async fn claim_due(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> Result<Vec<DueReminder>, CalendarError> {
    let mut due = Vec::new();
    let mut scan = Scan::new(now, Duration::zero());
    while let Some(rows) = scan.next(pool).await? {
        for row in &rows {
            claim_row(pool, row, now, &mut due).await?;
        }
    }

    sqlx::query("DELETE FROM calendar_reminder_log WHERE shown_at < ?")
        .bind(
            (now - Duration::days(LOG_DAYS))
                .format("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
        )
        .execute(pool)
        .await?;
    // One notification per event is enough when several reminders of it came
    // due together; the others travel along and are confirmed with it.
    due.sort_by(|a, b| (&a.event_id, a.minutes).cmp(&(&b.event_id, b.minutes)));
    let mut merged: Vec<DueReminder> = Vec::new();
    for reminder in due {
        match merged.last_mut() {
            Some(kept) if kept.event_id == reminder.event_id => {
                kept.claimed.extend(reminder.claimed);
            }
            _ => merged.push(reminder),
        }
    }
    Ok(merged)
}

/// Confirm that `reminder` reached the user.
pub async fn mark_delivered(
    pool: &SqlitePool,
    reminder: &DueReminder,
    now: DateTime<Utc>,
    state: DeliveryState,
) -> Result<(), CalendarError> {
    for key in &reminder.claimed {
        confirm(
            pool,
            &key.log_id,
            &key.occurrence_at,
            key.minutes,
            now,
            state,
        )
        .await?;
    }
    Ok(())
}

/// Confirm one log row. The first confirmation wins, so a late word from the
/// window never relabels what the system already showed.
pub async fn confirm(
    pool: &SqlitePool,
    log_id: &str,
    occurrence_at: &str,
    minutes: i64,
    now: DateTime<Utc>,
    state: DeliveryState,
) -> Result<(), CalendarError> {
    sqlx::query(
        "UPDATE calendar_reminder_log SET delivered_at = ?, delivery_state = ?
         WHERE event_id = ? AND occurrence_at = ? AND minutes = ? AND delivered_at IS NULL",
    )
    .bind(stamp(now))
    .bind(state.as_str())
    .bind(log_id)
    .bind(occurrence_at)
    .bind(minutes)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::calendar::{CalendarEventWrite, CalendarRepository, EventFlags};

    async fn pool() -> SqlitePool {
        crate::utils::crypto::seed_master_key_for_tests();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, sync_state, color, is_active, created_at, updated_at) VALUES ('a', 'Me', 'me@example.com', 'imap', '{}', '', '{}', '', 1, 'now', 'now')").execute(&pool).await.unwrap();
        pool
    }

    fn event<'a>(
        id: &'a str,
        starts: &'a str,
        ends: &'a str,
        raw: Option<&'a str>,
    ) -> CalendarEventWrite<'a> {
        CalendarEventWrite {
            id,
            account_id: "a",
            uid: id,
            title: "Standup",
            description: None,
            location: Some("Room 1"),
            starts_at: starts,
            ends_at: ends,
            all_day: false,
            attendees_json: "[]",
            source: "local",
            remote_href: None,
            remote_etag: None,
            collection_href: None,
            raw_ics: raw,
            flags: EventFlags::default(),
            reminders_json: Some("[15]"),
            response_status: None,
        }
    }

    fn at(text: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(text)
            .unwrap()
            .with_timezone(&Utc)
    }

    /// A series row as the CalDAV sync stores it: the reminders are what
    /// the master VEVENT carries, nothing else.
    async fn store_series(pool: &SqlitePool, id: &str, raw: &str) {
        let projected = reminders::to_json(&reminders::parse_valarms(raw));
        let mut row = event(
            id,
            "2026-12-01T10:00:00Z",
            "2026-12-01T11:00:00Z",
            Some(raw),
        );
        row.reminders_json = Some(&projected);
        CalendarRepository::new(pool)
            .upsert_event(row)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_reminder_shows_once_when_it_comes_due() {
        let pool = pool().await;
        CalendarRepository::new(&pool)
            .upsert_event(event(
                "e",
                "2026-12-08T10:00:00Z",
                "2026-12-08T11:00:00Z",
                None,
            ))
            .await
            .unwrap();
        assert!(claim_due(&pool, at("2026-12-08T09:44:00Z"))
            .await
            .unwrap()
            .is_empty());
        let due = claim_due(&pool, at("2026-12-08T09:45:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].event_id, "e");
        assert_eq!(due[0].minutes, 15);
        assert!(claim_due(&pool, at("2026-12-08T09:46:00Z"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn an_old_reminder_is_not_shown_after_the_event_began() {
        let pool = pool().await;
        CalendarRepository::new(&pool)
            .upsert_event(event(
                "e",
                "2026-12-08T10:00:00Z",
                "2026-12-08T11:00:00Z",
                None,
            ))
            .await
            .unwrap();
        assert!(claim_due(&pool, at("2026-12-08T10:30:00Z"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn each_occurrence_of_a_series_has_its_own_reminder() {
        let pool = pool().await;
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        CalendarRepository::new(&pool)
            .upsert_event(event(
                "s",
                "2026-12-01T10:00:00Z",
                "2026-12-01T11:00:00Z",
                Some(raw),
            ))
            .await
            .unwrap();
        let first = claim_due(&pool, at("2026-12-08T09:50:00Z")).await.unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].event_id, "s#occ:2026-12-08T10:00:00Z");
        let next = claim_due(&pool, at("2026-12-09T09:50:00Z")).await.unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].event_id, "s#occ:2026-12-09T10:00:00Z");
    }

    #[tokio::test]
    async fn declined_events_stay_quiet() {
        let pool = pool().await;
        let mut declined = event("d", "2026-12-08T10:00:00Z", "2026-12-08T11:00:00Z", None);
        declined.response_status = Some("declined");
        CalendarRepository::new(&pool)
            .upsert_event(declined)
            .await
            .unwrap();
        assert!(claim_due(&pool, at("2026-12-08T09:50:00Z"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn the_only_due_reminder_is_found_behind_two_thousand_that_are_not() {
        let pool = pool().await;
        let repository = CalendarRepository::new(&pool);
        // 2000 events inside the window whose 15 minute reminders are not due yet.
        for index in 0..2000 {
            let id = format!("a{index:04}");
            repository
                .upsert_event(event(
                    &id,
                    "2026-12-10T10:00:00Z",
                    "2026-12-10T11:00:00Z",
                    None,
                ))
                .await
                .unwrap();
        }
        repository
            .upsert_event(event(
                "z-due",
                "2026-12-08T10:00:00Z",
                "2026-12-08T11:00:00Z",
                None,
            ))
            .await
            .unwrap();
        let due = claim_due(&pool, at("2026-12-08T09:50:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].event_id, "z-due");
    }

    #[tokio::test]
    async fn a_series_behind_two_thousand_others_is_still_expanded() {
        let pool = pool().await;
        let repository = CalendarRepository::new(&pool);
        let raw = |uid: &str, hour: u32| {
            format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:20261201T{hour:02}0000Z\r\nDTEND:20261201T{hour:02}3000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:S\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
        };
        for index in 0..2000 {
            let id = format!("a{index:04}");
            let text = raw(&id, 18);
            repository
                .upsert_event(event(
                    &id,
                    "2026-12-01T18:00:00Z",
                    "2026-12-01T18:30:00Z",
                    Some(&text),
                ))
                .await
                .unwrap();
        }
        let text = raw("z-due", 10);
        repository
            .upsert_event(event(
                "z-due",
                "2026-12-01T10:00:00Z",
                "2026-12-01T10:30:00Z",
                Some(&text),
            ))
            .await
            .unwrap();
        let due = claim_due(&pool, at("2026-12-08T09:50:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].event_id, "z-due#occ:2026-12-08T10:00:00Z");
    }

    #[tokio::test]
    async fn an_undelivered_claim_comes_back_and_a_delivered_one_does_not() {
        let pool = pool().await;
        CalendarRepository::new(&pool)
            .upsert_event(event(
                "e",
                "2026-12-08T10:00:00Z",
                "2026-12-08T11:00:00Z",
                None,
            ))
            .await
            .unwrap();
        let first = claim_due(&pool, at("2026-12-08T09:45:00Z")).await.unwrap();
        assert_eq!(first.len(), 1);
        // The app died before the notification: the claim is offered again.
        assert!(claim_due(&pool, at("2026-12-08T09:45:30Z"))
            .await
            .unwrap()
            .is_empty());
        let again = claim_due(&pool, at("2026-12-08T09:47:00Z")).await.unwrap();
        assert_eq!(again.len(), 1);
        mark_delivered(
            &pool,
            &again[0],
            at("2026-12-08T09:47:01Z"),
            DeliveryState::Os,
        )
        .await
        .unwrap();
        assert!(claim_due(&pool, at("2026-12-08T09:50:00Z"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn an_override_with_its_own_alarm_replaces_the_masters() {
        let pool = pool().await;
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Standup\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261208T100000Z\r\nDTSTART:20261208T100000Z\r\nDTEND:20261208T110000Z\r\nSUMMARY:Standup\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT30M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        store_series(&pool, "s", raw).await;
        // The override's own 30 minutes fires ...
        let due = claim_due(&pool, at("2026-12-08T09:31:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].minutes, 30);
        mark_delivered(
            &pool,
            &due[0],
            at("2026-12-08T09:31:01Z"),
            DeliveryState::Os,
        )
        .await
        .unwrap();
        // ... and the master's 15 minutes does not apply to that day.
        assert!(claim_due(&pool, at("2026-12-08T09:46:00Z"))
            .await
            .unwrap()
            .is_empty());
        // The next day still uses the master's alarm.
        let next = claim_due(&pool, at("2026-12-09T09:46:00Z")).await.unwrap();
        assert_eq!(next[0].minutes, 15);
    }

    const OVERRIDE: &str = "BEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261208T100000Z\r\nDTSTART:20261208T100000Z\r\nDTEND:20261208T110000Z\r\nSUMMARY:Standup\r\n";

    #[tokio::test]
    async fn a_series_whose_master_has_no_alarm_still_fires_for_an_override_that_has_one() {
        let pool = pool().await;
        let raw = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n{OVERRIDE}BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT30M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        store_series(&pool, "s", &raw).await;
        let stored: Option<String> =
            sqlx::query_scalar("SELECT reminders_json FROM calendar_events WHERE id = 's'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored.as_deref(), Some("[]"));
        let due = claim_due(&pool, at("2026-12-08T09:31:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].minutes, 30);
        // Other days have no alarm at all.
        assert!(claim_due(&pool, at("2026-12-09T09:31:00Z"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn an_override_without_alarms_silences_its_occurrence_only() {
        let pool = pool().await;
        let raw = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Standup\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\n{OVERRIDE}END:VEVENT\r\nEND:VCALENDAR\r\n");
        store_series(&pool, "s", &raw).await;
        // The overridden day says "no reminder" ...
        assert!(claim_due(&pool, at("2026-12-08T09:50:00Z"))
            .await
            .unwrap()
            .is_empty());
        // ... the day after still follows the master.
        let next = claim_due(&pool, at("2026-12-09T09:50:00Z")).await.unwrap();
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].minutes, 15);
    }

    #[tokio::test]
    async fn an_invitation_delivered_once_does_not_fire_again_from_a_provider_copy() {
        let pool = pool().await;
        invite(&pool, "accepted", "twin").await;
        let first = claim_due(&pool, at("2026-12-08T09:51:00Z")).await.unwrap();
        assert_eq!(first.len(), 1);
        mark_delivered(
            &pool,
            &first[0],
            at("2026-12-08T09:51:01Z"),
            DeliveryState::Os,
        )
        .await
        .unwrap();
        // The calendar syncs the same event later, with the same alarm.
        let mut copy = event(
            "provider-copy",
            "2026-12-08T10:00:00Z",
            "2026-12-08T11:00:00Z",
            None,
        );
        copy.uid = "twin";
        copy.reminders_json = Some("[10]");
        CalendarRepository::new(&pool)
            .upsert_event(copy)
            .await
            .unwrap();
        assert!(claim_due(&pool, at("2026-12-08T09:52:00Z"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_cancelled_invitation_stays_quiet() {
        let pool = pool().await;
        invite(&pool, "accepted", "gone").await;
        sqlx::query("UPDATE calendar_invites SET cancelled = 1")
            .execute(&pool)
            .await
            .unwrap();
        assert!(claim_due(&pool, at("2026-12-08T09:51:00Z"))
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn a_single_event_that_only_mentions_a_rule_still_fires() {
        let pool = pool().await;
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:e\r\nDTSTART:20261208T100000Z\r\nDTEND:20261208T110000Z\r\nSUMMARY:Notes\r\nDESCRIPTION:RRULE:FREQ=DAILY is how it repeats\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        CalendarRepository::new(&pool)
            .upsert_event(event(
                "e",
                "2026-12-08T10:00:00Z",
                "2026-12-08T11:00:00Z",
                Some(raw),
            ))
            .await
            .unwrap();
        assert_eq!(
            claim_due(&pool, at("2026-12-08T09:50:00Z"))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn an_all_day_event_starts_at_local_midnight() {
        let pool = pool().await;
        let mut all_day = event("d", "2026-12-09", "2026-12-10", None);
        all_day.all_day = true;
        all_day.reminders_json = Some("[30]");
        CalendarRepository::new(&pool)
            .upsert_event(all_day)
            .await
            .unwrap();
        let midnight = instant("2026-12-09", true).unwrap();
        assert!(claim_due(&pool, midnight - Duration::minutes(31))
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            claim_due(&pool, midnight - Duration::minutes(30))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn an_exception_reminds_with_its_own_title_and_place() {
        let pool = pool().await;
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Standup\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261208T100000Z\r\nDTSTART:20261208T100000Z\r\nDTEND:20261208T110000Z\r\nSUMMARY:Retro\r\nLOCATION:Cafe\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        store_series(&pool, "s", raw).await;
        let due = claim_due(&pool, at("2026-12-08T09:45:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].title, "Retro");
        assert_eq!(due[0].location.as_deref(), Some("Cafe"));
    }

    #[tokio::test]
    async fn an_all_day_reminder_keeps_its_wall_clock_time() {
        let pool = pool().await;
        // 09:00 two days before, over a clock change wherever there is one.
        for (id, day) in [("spring", "2026-03-30"), ("autumn", "2026-10-26")] {
            let mut row = event(id, day, day, None);
            row.all_day = true;
            row.reminders_json = Some("[2340]");
            CalendarRepository::new(&pool)
                .upsert_event(row)
                .await
                .unwrap();
            let date: NaiveDate = day.parse().unwrap();
            let fire = reminders::all_day_instant(date, 2340, &chrono::Local).unwrap();
            assert_eq!(
                fire.with_timezone(&chrono::Local)
                    .format("%H:%M")
                    .to_string(),
                "09:00"
            );
            assert!(claim_due(&pool, fire - Duration::minutes(1))
                .await
                .unwrap()
                .is_empty());
            assert_eq!(claim_due(&pool, fire).await.unwrap().len(), 1);
        }
    }

    async fn invite(pool: &SqlitePool, status: &str, uid: &str) {
        let raw = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTART:20261208T100000Z\r\nDTEND:20261208T110000Z\r\nSUMMARY:Imported\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        sqlx::query("INSERT INTO calendar_invites (id, account_id, uid, summary, starts_at, ends_at, rsvp_status, raw_ics, created_at, updated_at) VALUES (?, 'a', ?, 'Imported', '2026-12-08T10:00:00Z', '2026-12-08T11:00:00Z', ?, ?, '', '')")
            .bind(format!("inv-{uid}"))
            .bind(uid)
            .bind(status)
            .bind(raw)
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_accepted_imported_invitation_reminds_unless_a_calendar_holds_it() {
        let pool = pool().await;
        invite(&pool, "accepted", "mine").await;
        invite(&pool, "needs-action", "unanswered").await;
        invite(&pool, "accepted", "synced").await;
        CalendarRepository::new(&pool)
            .upsert_event(event(
                "provider-copy",
                "2026-12-08T10:00:00Z",
                "2026-12-08T11:00:00Z",
                None,
            ))
            .await
            .unwrap();
        sqlx::query("UPDATE calendar_events SET uid = 'synced', reminders_json = '[]' WHERE id = 'provider-copy'")
            .execute(&pool)
            .await
            .unwrap();
        let due = claim_due(&pool, at("2026-12-08T09:51:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].event_id, "inv-mine");
        assert_eq!(due[0].minutes, 10);
    }

    #[tokio::test]
    async fn an_imported_series_with_alarms_only_on_an_override_still_reminds() {
        let pool = pool().await;
        let raw = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:inv\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:Standup\r\nEND:VEVENT\r\n{OVERRIDE_UID}BEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:-PT30M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n", OVERRIDE_UID = OVERRIDE.replace("UID:s", "UID:inv"));
        sqlx::query("INSERT INTO calendar_invites (id, account_id, uid, summary, starts_at, ends_at, rsvp_status, raw_ics, created_at, updated_at) VALUES ('inv-1', 'a', 'inv', 'Standup', '2026-12-01T10:00:00Z', '2026-12-01T11:00:00Z', 'accepted', ?, '', '')")
            .bind(&raw)
            .execute(&pool)
            .await
            .unwrap();
        let due = claim_due(&pool, at("2026-12-08T09:31:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].minutes, 30);
        // The invitation's id and the occurrence travel in one id the UI splits.
        assert_eq!(due[0].event_id, "inv-1#occ:2026-12-08T10:00:00Z");
    }

    #[tokio::test]
    async fn a_timed_override_of_an_all_day_series_fires_at_its_own_time() {
        let pool = pool().await;
        let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART;VALUE=DATE:20261207\r\nDTEND;VALUE=DATE:20261208\r\nRRULE:FREQ=DAILY;COUNT=5\r\nSUMMARY:Offsite\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID;VALUE=DATE:20261209\r\nDTSTART:20261209T140000Z\r\nDTEND:20261209T150000Z\r\nSUMMARY:Offsite\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:x\r\nTRIGGER:PT0S\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let mut row = event("s", "2026-12-07", "2026-12-08", Some(raw));
        row.all_day = true;
        row.reminders_json = Some("[]");
        CalendarRepository::new(&pool)
            .upsert_event(row)
            .await
            .unwrap();
        // Not at local midnight of that day ...
        let midnight = instant("2026-12-09", true).unwrap();
        assert!(claim_due(&pool, midnight).await.unwrap().is_empty());
        // ... but at 14:00, as the timed occurrence it is.
        let due = claim_due(&pool, at("2026-12-09T14:00:00Z")).await.unwrap();
        assert_eq!(due.len(), 1);
        assert!(!due[0].all_day);
        assert_eq!(due[0].starts_at, "2026-12-09T14:00:00Z");
    }
}
