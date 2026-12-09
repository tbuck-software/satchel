//! Single-key access to `app_settings`, for callers that keep a claim or a
//! marker there rather than a typed preference.

use sqlx::{Executor, Sqlite};

pub async fn get<'e, E>(executor: E, key: &str) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
        .bind(key)
        .fetch_optional(executor)
        .await
}

pub async fn delete<'e, E>(executor: E, key: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("DELETE FROM app_settings WHERE key = ?")
        .bind(key)
        .execute(executor)
        .await?;
    Ok(())
}

/// Write the value unless the key exists; `true` when this call wrote it.
pub async fn insert_if_absent<'e, E>(
    executor: E,
    key: &str,
    value: &str,
    now: &str,
) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(
        sqlx::query("INSERT OR IGNORE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)")
            .bind(key)
            .bind(value)
            .bind(now)
            .execute(executor)
            .await?
            .rows_affected()
            == 1,
    )
}

/// Write the value, replacing any earlier one.
pub async fn set<'e, E>(executor: E, key: &str, value: &str, now: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(value)
    .bind(now)
    .execute(executor)
    .await?;
    Ok(())
}
