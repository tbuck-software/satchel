//! The journal of pending series splits (ADR 0028).
use sqlx::SqlitePool;

use super::calendar::CalendarError;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SeriesSplitRow {
    /// The operation id the cut series is marked with.
    pub id: String,
    pub account_id: String,
    pub provider: String,
    pub calendar_ref: String,
    pub series_uid: String,
    /// The new series' UID, when it is known before the provider names it.
    pub next_uid: Option<String>,
    /// The provider's id of the original series and, once known, of the new one.
    pub master_ref: String,
    pub next_ref: Option<String>,
    pub title: String,
    pub state: String,
    pub halted: Option<String>,
    /// What was last seen of each half on the server.
    pub original_seen: String,
    pub next_seen: String,
    /// When each was read from the server, `None` while not known.
    pub original_seen_at: Option<String>,
    pub next_seen_at: Option<String>,
    /// The first date of the new series.
    pub split_at: Option<String>,
    pub plan_json: String,
    pub error_key: Option<String>,
    pub attempts: i64,
}

const SELECT: &str = "SELECT id, account_id, provider, calendar_ref, series_uid, next_uid,
    master_ref, next_ref, title, state, halted, original_seen, next_seen, original_seen_at,
    next_seen_at, split_at, plan_json, error_key, attempts FROM calendar_series_splits";
/// Rows that still own their series.
const LOCKING: &str = "state <> 'reverted' AND (halted IS NULL OR halted = 'attention')";

pub struct SeriesSplitRepository<'a> {
    pool: &'a SqlitePool,
}

impl<'a> SeriesSplitRepository<'a> {
    pub fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn insert(&self, row: &SeriesSplitRow) -> Result<(), CalendarError> {
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO calendar_series_splits
                (id, account_id, provider, calendar_ref, series_uid, next_uid, master_ref,
                 next_ref, title, state, split_at, plan_json, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&row.id)
        .bind(&row.account_id)
        .bind(&row.provider)
        .bind(&row.calendar_ref)
        .bind(&row.series_uid)
        .bind(&row.next_uid)
        .bind(&row.master_ref)
        .bind(&row.next_ref)
        .bind(&row.title)
        .bind(&row.state)
        .bind(&row.split_at)
        .bind(&row.plan_json)
        .bind(&now)
        .bind(&now)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn get(&self, id: &str) -> Result<Option<SeriesSplitRow>, CalendarError> {
        Ok(
            sqlx::query_as::<_, SeriesSplitRow>(&format!("{SELECT} WHERE id = ?"))
                .bind(id)
                .fetch_optional(self.pool)
                .await?,
        )
    }

    /// Progress of one step: stored before the next remote write.
    pub async fn save(&self, row: &SeriesSplitRow) -> Result<(), CalendarError> {
        sqlx::query(
            "UPDATE calendar_series_splits
             SET state = ?, halted = ?, original_seen = ?, next_seen = ?, original_seen_at = ?,
                 next_seen_at = ?, next_ref = ?, plan_json = ?, error_key = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(&row.state)
        .bind(&row.halted)
        .bind(&row.original_seen)
        .bind(&row.next_seen)
        .bind(&row.original_seen_at)
        .bind(&row.next_seen_at)
        .bind(&row.next_ref)
        .bind(&row.plan_json)
        .bind(&row.error_key)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&row.id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Count a failed attempt and say when the next one is due.
    pub async fn postpone(
        &self,
        id: &str,
        next_attempt_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), CalendarError> {
        sqlx::query(
            "UPDATE calendar_series_splits
             SET attempts = attempts + 1, next_attempt_at = ? WHERE id = ?",
        )
        .bind(next_attempt_at.to_rfc3339())
        .bind(id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> Result<(), CalendarError> {
        sqlx::query("DELETE FROM calendar_series_splits WHERE id = ?")
            .bind(id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Splits to retry at `now`, oldest first.
    pub async fn due(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<String>, CalendarError> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM calendar_series_splits
             WHERE state <> 'reverted' AND halted IS NULL
               AND (next_attempt_at IS NULL OR next_attempt_at <= ?)
             ORDER BY created_at",
        )
        .bind(now.to_rfc3339())
        .fetch_all(self.pool)
        .await?)
    }

    /// Splits of one account and provider that lock their series.
    pub async fn locking(
        &self,
        account_id: &str,
        provider: &str,
    ) -> Result<Vec<SeriesSplitRow>, CalendarError> {
        Ok(sqlx::query_as::<_, SeriesSplitRow>(&format!(
            "{SELECT} WHERE account_id = ? AND provider = ? AND {LOCKING}"
        ))
        .bind(account_id)
        .bind(provider)
        .fetch_all(self.pool)
        .await?)
    }

    /// Everything the calendar still has to show, oldest first; dismissed
    /// records only on request.
    pub async fn unfinished(
        &self,
        include_dismissed: bool,
    ) -> Result<Vec<SeriesSplitRow>, CalendarError> {
        Ok(sqlx::query_as::<_, SeriesSplitRow>(&format!(
            "{SELECT} WHERE state <> 'reverted' AND (? OR COALESCE(halted, '') <> 'dismissed')
             ORDER BY created_at"
        ))
        .bind(include_dismissed)
        .fetch_all(self.pool)
        .await?)
    }

    /// The name the calendar goes by, if it was ever listed.
    pub async fn calendar_name(
        &self,
        row: &SeriesSplitRow,
    ) -> Result<Option<String>, CalendarError> {
        Ok(sqlx::query_scalar(
            "SELECT name FROM calendar_sources WHERE account_id = ? AND source = ? AND remote_id = ?",
        )
        .bind(&row.account_id)
        .bind(&row.provider)
        .bind(&row.calendar_ref)
        .fetch_optional(self.pool)
        .await?)
    }

    /// The user gives up on an unfinished split; the journal row stays.
    pub async fn stop(&self, id: &str) -> Result<(), CalendarError> {
        sqlx::query(
            "UPDATE calendar_series_splits SET halted = 'stopped', updated_at = ?
             WHERE id = ? AND state <> 'reverted' AND COALESCE(halted, '') <> 'dismissed'",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Hide a stopped split.
    pub async fn dismiss(&self, id: &str) -> Result<(), CalendarError> {
        sqlx::query(
            "UPDATE calendar_series_splits SET halted = 'dismissed', updated_at = ?
             WHERE id = ? AND halted = 'stopped'",
        )
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// The titles of changes undone in the background, each reported once.
    pub async fn take_reverted(&self) -> Result<Vec<String>, CalendarError> {
        Ok(sqlx::query_scalar(
            "DELETE FROM calendar_series_splits WHERE state = 'reverted' RETURNING title",
        )
        .fetch_all(self.pool)
        .await?)
    }
}
