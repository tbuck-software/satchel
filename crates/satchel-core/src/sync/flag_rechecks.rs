//! Flag changes a concurrent local edit held back, kept to be looked up again.

use chrono::{DateTime, Duration, Utc};
use sqlx::{Sqlite, SqlitePool, Transaction};

use crate::providers::traits::RemoteFlagUpdate;

/// A recheck older than this is dropped: it matches the week Gmail keeps
/// history, beyond which an unapplied change is not recovered either way.
pub const RECHECK_LIFETIME_DAYS: i64 = 7;

/// Remember `held`. An id already waiting keeps its first time.
pub async fn hold_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    held: &[RemoteFlagUpdate],
) -> Result<(), String> {
    let now = Utc::now().to_rfc3339();
    for update in held {
        sqlx::query(
            "INSERT OR IGNORE INTO gmail_flag_rechecks (account_id, remote_id, created_at)
             VALUES (?, ?, ?)",
        )
        .bind(account_id)
        .bind(&update.remote_id)
        .bind(&now)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// Up to `limit` waiting ids, oldest first; expired ones are dropped.
pub async fn due(
    pool: &SqlitePool,
    account_id: &str,
    now: DateTime<Utc>,
    limit: i64,
) -> Result<Vec<String>, String> {
    let cutoff = (now - Duration::days(RECHECK_LIFETIME_DAYS)).to_rfc3339();
    sqlx::query(
        "DELETE FROM gmail_flag_rechecks
         WHERE account_id = ? AND julianday(created_at) < julianday(?)",
    )
    .bind(account_id)
    .bind(cutoff)
    .execute(pool)
    .await
    .map_err(|err| err.to_string())?;
    sqlx::query_scalar(
        "SELECT remote_id FROM gmail_flag_rechecks WHERE account_id = ?
         ORDER BY created_at, remote_id LIMIT ?",
    )
    .bind(account_id)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|err| err.to_string())
}

/// Drop the looked-up `ids` except those held back again.
pub async fn settle_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    ids: &[String],
    held: &[RemoteFlagUpdate],
) -> Result<(), String> {
    for id in ids {
        if held.iter().any(|update| &update.remote_id == id) {
            continue;
        }
        sqlx::query("DELETE FROM gmail_flag_rechecks WHERE account_id = ? AND remote_id = ?")
            .bind(account_id)
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rechecks_expire_and_settle_unless_held_again() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        let update = |id: &str| RemoteFlagUpdate {
            remote_id: id.into(),
            is_read: true,
            is_starred: false,
            resume_cursor: None,
        };
        let mut tx = pool.begin().await.unwrap();
        hold_in_transaction(&mut tx, "a", &[update("m1"), update("m2")])
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let ids = due(&pool, "a", Utc::now(), 10).await.unwrap();
        assert_eq!(ids, ["m1", "m2"]);
        let mut tx = pool.begin().await.unwrap();
        settle_in_transaction(&mut tx, "a", &ids, &[update("m2")])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(due(&pool, "a", Utc::now(), 10).await.unwrap(), ["m2"]);

        let later = Utc::now() + Duration::days(RECHECK_LIFETIME_DAYS + 1);
        assert!(due(&pool, "a", later, 10).await.unwrap().is_empty());
    }
}
