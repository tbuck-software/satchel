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
}

#[derive(sqlx::FromRow)]
struct Candidate {
    id: String,
    title: String,
    location: Option<String>,
    starts_at: String,
    ends_at: String,
    all_day: i64,
    reminders_json: Option<String>,
    raw_ics: Option<String>,
    source: String,
}

struct Start {
    key: String,
    at: DateTime<Utc>,
    starts_at: String,
    ends_at: String,
    event_id: String,
}

fn instant(text: &str, all_day: bool) -> Option<DateTime<Utc>> {
    if all_day || text.len() == 10 {
        return NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d")
            .ok()?
            .and_hms_opt(0, 0, 0)
            .map(|time| time.and_utc());
    }
    DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// The starts that can have a reminder due around `now`.
fn starts(row: &Candidate, now: DateTime<Utc>) -> Vec<Start> {
    let all_day = row.all_day == 1;
    let series_raw = row
        .raw_ics
        .as_deref()
        .filter(|raw| matches!(row.source.as_str(), "local" | "caldav") && raw.contains("RRULE"));
    if let Some(raw) = series_raw {
        let after = now - Duration::days(1);
        let Some(found) = crate::email::calendar::recurrence_occurrences_within(
            raw,
            after,
            100,
            reminders::MAX_LEAD_MINUTES / (24 * 60) + 2,
        ) else {
            return Vec::new();
        };
        return found
            .into_iter()
            .filter_map(|occurrence| {
                let key = occurrence
                    .override_event
                    .as_deref()
                    .and_then(|block| crate::email::calendar::override_fields(block).recurrence_id)
                    .unwrap_or_else(|| occurrence.starts_at.clone());
                Some(Start {
                    at: instant(&occurrence.starts_at, all_day)?,
                    event_id: series::occurrence_id(&row.id, &key),
                    key,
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
        }],
        None => Vec::new(),
    }
}

/// Every reminder due at `now` that was not shown before, marked as shown.
pub async fn claim_due(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> Result<Vec<DueReminder>, CalendarError> {
    let lead_days = reminders::MAX_LEAD_MINUTES / (24 * 60) + 1;
    let latest = (now + Duration::days(lead_days))
        .format("%Y-%m-%d")
        .to_string();
    let earliest = (now - Duration::days(2)).format("%Y-%m-%d").to_string();
    // A series' own row starts in the past: it is expanded, not range-checked.
    let rows: Vec<Candidate> = sqlx::query_as(
        "SELECT id, title, location, starts_at, ends_at, all_day, reminders_json, raw_ics, source
         FROM calendar_events
         WHERE reminders_json IS NOT NULL AND reminders_json NOT IN ('[]', '')
           AND COALESCE(response_status, '') <> 'declined'
           AND ((substr(starts_at, 1, 10) <= ? AND substr(ends_at, 1, 10) >= ?)
                OR (raw_ics LIKE '%RRULE%' AND source IN ('local', 'caldav')))
         LIMIT 2000",
    )
    .bind(&latest)
    .bind(&earliest)
    .fetch_all(pool)
    .await?;
    let shown = now.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let mut due = Vec::new();
    for row in rows {
        let Some(minutes) = reminders::from_json(row.reminders_json.as_deref()) else {
            continue;
        };
        for start in starts(&row, now) {
            if now > start.at + Duration::minutes(LATE_MINUTES) {
                continue;
            }
            for lead in &minutes {
                let Some(fire_at) = start.at.checked_sub_signed(Duration::minutes(*lead)) else {
                    continue;
                };
                if fire_at > now || fire_at < now - Duration::hours(GRACE_HOURS) {
                    continue;
                }
                let claimed = sqlx::query(
                    "INSERT OR IGNORE INTO calendar_reminder_log
                     (event_id, occurrence_at, minutes, shown_at) VALUES (?, ?, ?, ?)",
                )
                .bind(&row.id)
                .bind(&start.key)
                .bind(lead)
                .bind(&shown)
                .execute(pool)
                .await?
                .rows_affected();
                if claimed == 1 {
                    due.push(DueReminder {
                        event_id: start.event_id.clone(),
                        title: row.title.clone(),
                        location: row.location.clone(),
                        starts_at: start.starts_at.clone(),
                        ends_at: start.ends_at.clone(),
                        all_day: row.all_day == 1,
                        minutes: *lead,
                    });
                }
            }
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
    // One notification per event is enough when several reminders of it came due together.
    due.sort_by(|a, b| (&a.event_id, a.minutes).cmp(&(&b.event_id, b.minutes)));
    due.dedup_by(|later, earlier| later.event_id == earlier.event_id);
    Ok(due)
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
}
