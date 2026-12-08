//! The journal of pending series splits (ADR 0028).
use sqlx::SqlitePool;

use super::calendar::CalendarError;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct SeriesSplitRow {
    pub id: String,
    pub account_id: String,
    pub provider: String,
    pub series_uid: String,
    /// The new series' UID, when it is known before the provider names it.
    pub next_uid: Option<String>,
    pub title: String,
    pub state: String,
    pub plan_json: String,
    pub error_key: Option<String>,
    pub attempts: i64,
}

const SELECT: &str = "SELECT id, account_id, provider, series_uid, next_uid, title, state,
    plan_json, error_key, attempts FROM calendar_series_splits";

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
                (id, account_id, provider, series_uid, next_uid, title, state, plan_json,
                 created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&row.id)
        .bind(&row.account_id)
        .bind(&row.provider)
        .bind(&row.series_uid)
        .bind(&row.next_uid)
        .bind(&row.title)
        .bind(&row.state)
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
             SET state = ?, plan_json = ?, error_key = ?, updated_at = ? WHERE id = ?",
        )
        .bind(&row.state)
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

    /// Unfinished splits due at `now`, oldest first.
    pub async fn due(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<String>, CalendarError> {
        Ok(sqlx::query_scalar(
            "SELECT id FROM calendar_series_splits
             WHERE state <> 'reverted' AND (next_attempt_at IS NULL OR next_attempt_at <= ?)
             ORDER BY created_at",
        )
        .bind(now.to_rfc3339())
        .fetch_all(self.pool)
        .await?)
    }

    /// Unfinished splits of one account and provider.
    pub async fn open(
        &self,
        account_id: &str,
        provider: &str,
    ) -> Result<Vec<SeriesSplitRow>, CalendarError> {
        Ok(sqlx::query_as::<_, SeriesSplitRow>(&format!(
            "{SELECT} WHERE account_id = ? AND provider = ? AND state <> 'reverted'"
        ))
        .bind(account_id)
        .bind(provider)
        .fetch_all(self.pool)
        .await?)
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
