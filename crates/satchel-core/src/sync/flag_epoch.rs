//! A per-account counter that tells an incremental flag read when a flag write
//! was released. A write the server refused changes no modseq, so CONDSTORE
//! would never report it and the optimistic local flag would outlive it.

use sqlx::SqlitePool;

fn key(account_id: &str) -> String {
    format!("imap_flag_epoch.{account_id}")
}

/// The current epoch; 0 before the first bump.
pub async fn read(pool: &SqlitePool, account_id: &str) -> Result<i64, String> {
    let value = sqlx::query_scalar::<_, String>("SELECT value FROM app_settings WHERE key = ?")
        .bind(key(account_id))
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(value.and_then(|value| value.parse().ok()).unwrap_or(0))
}

/// Call when a flag write reached a terminal state. Baselines recorded under
/// an older epoch are then ignored and the next snapshot reads every flag.
pub async fn bump(pool: &SqlitePool, account_id: &str) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at)
         VALUES (?, '1', strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
         ON CONFLICT(key) DO UPDATE SET
           value = CAST(CAST(value AS INTEGER) + 1 AS TEXT),
           updated_at = excluded.updated_at",
    )
    .bind(key(account_id))
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_epoch_counts_released_flag_writes_per_account() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        assert_eq!(read(&pool, "a").await.unwrap(), 0);
        bump(&pool, "a").await.unwrap();
        bump(&pool, "a").await.unwrap();
        bump(&pool, "b").await.unwrap();
        assert_eq!(read(&pool, "a").await.unwrap(), 2);
        assert_eq!(read(&pool, "b").await.unwrap(), 1);
    }
}
