//! Reminders handed to a phone's alarm service ahead of time: its app is
//! suspended when most of them come due.
use std::collections::HashSet;
use std::future::Future;
use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::due::{self, ClaimKey, DueReminder, Scan};
use crate::db::calendar::CalendarError;

/// How far ahead reminders are handed over.
pub const HORIZON_DAYS: i64 = 7;
/// iOS keeps 64 pending notifications per app and silently drops the rest.
pub const MAX_PENDING: usize = 64;
/// A late alarm of an event that still exists stays this long.
const LATE_HOURS: i64 = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedReminder {
    /// Names one firing; a retimed event gets another.
    pub id: String,
    pub fire_at: DateTime<Utc>,
    pub reminder: DueReminder,
}

/// What the platform's alarm service answers to a replacement.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Held {
    /// Ids it holds or has shown.
    pub accepted: Vec<String>,
    /// Ids it fired but could not show; the app shows these itself.
    pub refused: Vec<String>,
}

/// The platform's alarm service.
pub trait Alarms {
    /// Schedule `plan`, leave the late requests named in `keep` alone and drop
    /// every other one.
    fn replace(
        &self,
        plan: &[PlannedReminder],
        keep: &[String],
    ) -> impl Future<Output = Result<Held, String>> + Send;
}

pub fn identifier(key: &ClaimKey) -> String {
    let mut hash = Sha256::new();
    for part in [
        &key.log_id,
        &key.occurrence_at,
        &key.minutes.to_string(),
        &key.fire_at,
    ] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let digest = hash.finalize();
    digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// An id for this install, in a directory no backup carries.
pub fn installation_id(dir: &Path) -> std::io::Result<String> {
    let path = dir.join("calendar-installation-id");
    if let Ok(text) = std::fs::read_to_string(&path) {
        if !text.trim().is_empty() {
            return Ok(text.trim().to_string());
        }
    }
    std::fs::create_dir_all(dir)?;
    let id = uuid::Uuid::new_v4().to_string();
    std::fs::write(path, &id)?;
    Ok(id)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Survey {
    /// The next reminders to come, soonest first, at most [`MAX_PENDING`].
    plan: Vec<PlannedReminder>,
    /// Firings that passed lately and still exist.
    keep: Vec<String>,
}

async fn survey(pool: &SqlitePool, now: DateTime<Utc>) -> Result<Survey, CalendarError> {
    let from = now - Duration::hours(LATE_HOURS);
    let ahead = Duration::days(HORIZON_DAYS) + Duration::hours(LATE_HOURS);
    let until = now + Duration::days(HORIZON_DAYS);
    let mut found = Vec::new();
    let mut keep = Vec::new();
    let mut scan = Scan::new(from, ahead);
    while let Some(rows) = scan.next(pool).await? {
        for row in &rows {
            for (fire_at, reminder) in due::firings(row, from, ahead) {
                if fire_at > now && fire_at <= until {
                    found.push((fire_at, reminder));
                } else if fire_at <= now && fire_at >= from {
                    keep.push(identifier(&reminder.claimed[0]));
                }
            }
        }
    }
    keep.sort();
    keep.dedup();
    found.sort_by(|(a, x), (b, y)| (a, &x.event_id, x.minutes).cmp(&(b, &y.event_id, y.minutes)));

    let mut plan: Vec<PlannedReminder> = Vec::new();
    for (fire_at, reminder) in found {
        if plan.len() == MAX_PENDING {
            break;
        }
        let key = &reminder.claimed[0];
        let id = identifier(key);
        // Two copies of one event, or a reminder already shown.
        if plan.iter().any(|planned| planned.id == id) {
            continue;
        }
        let shown: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM calendar_reminder_log
             WHERE event_id = ? AND occurrence_at = ? AND minutes = ? AND delivered_at IS NOT NULL",
        )
        .bind(&key.log_id)
        .bind(&key.occurrence_at)
        .bind(key.minutes)
        .fetch_optional(pool)
        .await?;
        if shown.is_none() {
            plan.push(PlannedReminder {
                id,
                fire_at,
                reminder,
            });
        }
    }
    Ok(Survey { plan, keep })
}

/// Make the rows say what the system holds: the accepted part of the plan,
/// plus passed ones that [`settle`] has yet to log. Writes only differences.
async fn record(
    pool: &SqlitePool,
    installation: &str,
    now: DateTime<Utc>,
    accepted: &[&PlannedReminder],
    keep: &[String],
) -> Result<(), CalendarError> {
    let held: Vec<(String, String)> =
        sqlx::query_as("SELECT id, fire_at FROM calendar_reminder_schedule WHERE installation = ?")
            .bind(installation)
            .fetch_all(pool)
            .await?;
    // Older than any late alarm: it fired long ago and only waits to be logged.
    let long_ago = due::stamp(now - Duration::hours(LATE_HOURS));
    let now = due::stamp(now);
    let wanted: HashSet<&str> = accepted.iter().map(|planned| planned.id.as_str()).collect();
    let stale: Vec<&String> = held
        .iter()
        .filter(|(id, fire_at)| {
            !(wanted.contains(id.as_str())
                || *fire_at < long_ago
                || (*fire_at <= now && keep.contains(id)))
        })
        .map(|(id, _)| id)
        .collect();
    let new: Vec<&&PlannedReminder> = accepted
        .iter()
        .filter(|planned| !held.iter().any(|(id, _)| *id == planned.id))
        .collect();
    if stale.is_empty() && new.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for id in stale {
        sqlx::query("DELETE FROM calendar_reminder_schedule WHERE installation = ? AND id = ?")
            .bind(installation)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    for planned in new {
        let key = &planned.reminder.claimed[0];
        sqlx::query(
            "INSERT OR REPLACE INTO calendar_reminder_schedule
             (installation, id, event_id, occurrence_at, minutes, fire_at)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(installation)
        .bind(&planned.id)
        .bind(&key.log_id)
        .bind(&key.occurrence_at)
        .bind(key.minutes)
        .bind(&key.fire_at)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Drop rows for firings the system could not show: nothing is logged, so the
/// due scan hands them to the app.
async fn forget(
    pool: &SqlitePool,
    installation: &str,
    ids: &[String],
) -> Result<(), CalendarError> {
    if ids.is_empty() {
        return Ok(());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    for id in ids {
        sqlx::query("DELETE FROM calendar_reminder_schedule WHERE installation = ? AND id = ?")
            .bind(installation)
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Log what the system fired by itself since the last look, whether or not
/// the due scan would still find it. Without permission it showed nothing.
pub async fn settle(
    pool: &SqlitePool,
    installation: &str,
    permitted: bool,
    now: DateTime<Utc>,
) -> Result<(), CalendarError> {
    let now = due::stamp(now);
    let pending: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM calendar_reminder_schedule WHERE installation <> ? OR fire_at <= ? LIMIT 1",
    )
    .bind(installation)
    .bind(&now)
    .fetch_optional(pool)
    .await?;
    if pending.is_none() {
        return Ok(());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if permitted {
        sqlx::query(
            "INSERT INTO calendar_reminder_log
                 (event_id, occurrence_at, minutes, shown_at, delivered_at, delivery_state)
             SELECT event_id, occurrence_at, minutes, ?1, ?1, 'os'
             FROM calendar_reminder_schedule WHERE installation = ?2 AND fire_at <= ?1
             ON CONFLICT(event_id, occurrence_at, minutes) DO UPDATE
                 SET delivered_at = excluded.delivered_at, delivery_state = 'os'
                 WHERE calendar_reminder_log.delivered_at IS NULL",
        )
        .bind(&now)
        .bind(installation)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query("DELETE FROM calendar_reminder_schedule WHERE installation <> ? OR fire_at <= ?")
        .bind(installation)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// What the last pass handed over, so an unchanged plan is not sent again.
#[derive(Debug, Default)]
pub struct Scheduler {
    sent: Option<Survey>,
}

impl Scheduler {
    pub const fn new() -> Self {
        Self { sent: None }
    }

    /// Bring the system's pending reminders in line with the calendar.
    /// `permitted` is the live notification permission; without it everything
    /// pending is withdrawn, so the worker shows reminders itself.
    pub async fn sync(
        &mut self,
        pool: &SqlitePool,
        alarms: &impl Alarms,
        installation: &str,
        permitted: bool,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let survey = if permitted {
            survey(pool, now).await.map_err(|error| error.to_string())?
        } else {
            Survey::default()
        };
        if self.sent.as_ref() == Some(&survey) {
            return Ok(());
        }
        self.sent = None;
        let answer = alarms.replace(&survey.plan, &survey.keep).await?;
        let held: HashSet<String> = answer.accepted.into_iter().collect();
        let accepted: Vec<&PlannedReminder> = survey
            .plan
            .iter()
            .filter(|planned| held.contains(&planned.id))
            .collect();
        record(pool, installation, now, &accepted, &survey.keep)
            .await
            .map_err(|error| error.to_string())?;
        forget(pool, installation, &answer.refused)
            .await
            .map_err(|error| error.to_string())?;
        // A partly refused plan is offered again on the next pass.
        if accepted.len() == survey.plan.len() {
            self.sent = Some(survey);
        }
        Ok(())
    }

    /// One pass over the calendar: hand over, log what the system fired, and
    /// return what the app has to show itself. The clock is read once, so a
    /// firing that falls between the steps cannot be both settled and claimed.
    pub async fn pass(
        &mut self,
        pool: &SqlitePool,
        alarms: &impl Alarms,
        installation: &str,
        permitted: bool,
        clock: impl FnOnce() -> DateTime<Utc>,
    ) -> Result<Vec<DueReminder>, String> {
        let now = clock();
        self.sync(pool, alarms, installation, permitted, now)
            .await?;
        // A reminder left in the schedule would be shown twice: by the system
        // and by the app. Without the log entry, leave it for the next pass.
        settle(pool, installation, permitted, now)
            .await
            .map_err(|error| error.to_string())?;
        due::claim_due(pool, now)
            .await
            .map_err(|error| error.to_string())
    }
}

/// Run `work`, then `reconcile` whether it worked or not: a sync that failed
/// midway may have written part of the calendar.
pub async fn then_reconcile<T>(
    work: impl Future<Output = T>,
    reconcile: impl Future<Output = ()>,
) -> T {
    let outcome = work.await;
    reconcile.await;
    outcome
}

/// Wait for the platform to take the calendar's new state before `write`'s
/// success is reported: a phone may be suspended right after.
pub async fn confirmed<T, E>(
    write: impl Future<Output = Result<T, E>>,
    reconcile: impl Future<Output = ()>,
) -> Result<T, E> {
    let done = write.await?;
    reconcile.await;
    Ok(done)
}

#[cfg(test)]
mod tests;
