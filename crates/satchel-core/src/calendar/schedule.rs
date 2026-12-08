//! Reminders handed to a phone's alarm service ahead of time: its app is
//! suspended when most of them come due.
use std::future::Future;

use chrono::{DateTime, Duration, Utc};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::due::{self, ClaimKey, DueReminder, Scan};
use crate::db::calendar::CalendarError;

/// How far ahead reminders are handed over.
pub const HORIZON_DAYS: i64 = 7;
/// iOS keeps 64 pending notifications per app and silently drops the rest.
pub const MAX_PENDING: usize = 64;
/// A passed row is kept this long for the worker to find.
const KEEP_DAYS: i64 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedReminder {
    /// Names the pending request; stable for one lead time of one occurrence.
    pub id: String,
    pub fire_at: DateTime<Utc>,
    pub reminder: DueReminder,
}

/// What became of handing a plan to the system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Handover {
    Accepted,
    /// Notifications are not allowed, so nothing is pending.
    Refused,
}

/// The platform's alarm service.
pub trait Alarms {
    /// Make `plan` the complete set of future reminders. Requests whose time
    /// has passed are left alone: a late one has yet to fire.
    fn replace(
        &self,
        plan: &[PlannedReminder],
    ) -> impl Future<Output = Result<Handover, String>> + Send;
}

pub fn identifier(key: &ClaimKey) -> String {
    let mut hash = Sha256::new();
    for part in [&key.log_id, &key.occurrence_at, &key.minutes.to_string()] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    let digest = hash.finalize();
    digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The next reminders to come, soonest first, at most [`MAX_PENDING`].
pub async fn upcoming(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> Result<Vec<PlannedReminder>, CalendarError> {
    let ahead = Duration::days(HORIZON_DAYS);
    let until = now + ahead;
    let mut found = Vec::new();
    let mut scan = Scan::new(now, ahead);
    while let Some(rows) = scan.next(pool).await? {
        for row in &rows {
            found.extend(
                due::firings(row, now, ahead)
                    .into_iter()
                    .filter(|(fire_at, _)| *fire_at > now && *fire_at <= until),
            );
        }
    }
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
    Ok(plan)
}

/// Remember that `plan` is what the system now holds for the future.
async fn record(
    pool: &SqlitePool,
    now: DateTime<Utc>,
    plan: &[PlannedReminder],
) -> Result<(), CalendarError> {
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM calendar_reminder_schedule WHERE fire_at > ? OR fire_at < ?")
        .bind(due::stamp(now))
        .bind(due::stamp(now - Duration::days(KEEP_DAYS)))
        .execute(&mut *tx)
        .await?;
    for planned in plan {
        let key = &planned.reminder.claimed[0];
        sqlx::query(
            "INSERT OR REPLACE INTO calendar_reminder_schedule (event_id, occurrence_at, minutes, fire_at)
             VALUES (?, ?, ?, ?)",
        )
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

/// Whether the system was handed every firing `reminder` stands for.
pub async fn handed_over(pool: &SqlitePool, reminder: &DueReminder) -> Result<bool, CalendarError> {
    for key in &reminder.claimed {
        let held: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM calendar_reminder_schedule
             WHERE event_id = ? AND occurrence_at = ? AND minutes = ? AND fire_at = ?",
        )
        .bind(&key.log_id)
        .bind(&key.occurrence_at)
        .bind(key.minutes)
        .bind(&key.fire_at)
        .fetch_optional(pool)
        .await?;
        if held.is_none() {
            return Ok(false);
        }
    }
    Ok(!reminder.claimed.is_empty())
}

/// What the last pass handed over, so an unchanged plan is not sent again.
#[derive(Debug, Default)]
pub struct Scheduler {
    sent: Option<Vec<PlannedReminder>>,
}

impl Scheduler {
    /// Bring the system's pending reminders in line with the calendar.
    /// `permitted` is the live notification permission; without it everything
    /// pending is withdrawn, so the worker shows reminders itself.
    pub async fn sync(
        &mut self,
        pool: &SqlitePool,
        alarms: &impl Alarms,
        permitted: bool,
        now: DateTime<Utc>,
    ) -> Result<(), String> {
        let mut plan = if permitted {
            upcoming(pool, now)
                .await
                .map_err(|error| error.to_string())?
        } else {
            Vec::new()
        };
        if self.sent.as_ref() != Some(&plan) {
            self.sent = None;
            match alarms.replace(&plan).await? {
                Handover::Accepted => self.sent = Some(plan.clone()),
                Handover::Refused => plan.clear(),
            }
        }
        record(pool, now, &plan)
            .await
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests;
