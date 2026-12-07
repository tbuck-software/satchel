//! Accounts whose server rejected the credentials stop automatic sync.
//!
//! Automatic sync and IDLE retries log in every few seconds; after a password
//! change that is hundreds of failed logins an hour, which trips fail2ban and
//! provider lockouts. The rejected config's fingerprint is stored in the
//! database, so every process (app, mobile background worker) and every
//! restart sees it. Automatic runs skip the account until its stored config
//! changes; a manual sync always tries and clears the park on success. The
//! sync error stays on the account, so the banner keeps pointing at settings.

use std::time::Duration;

use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

/// How often a parked account's IDLE loop checks whether its config changed.
pub(crate) const PARK_RECHECK: Duration = Duration::from_secs(30);

fn key(account_id: &str) -> String {
    format!("sync.auth_parked.{account_id}")
}

fn fingerprint(config: &str) -> String {
    Sha256::digest(config.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Remember that `config` was rejected, in the caller's transaction so the
/// mark and the account's error status land together.
pub(crate) async fn park_in(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
    config: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key(account_id))
    .bind(fingerprint(config))
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(conn)
    .await?;
    Ok(())
}

pub(crate) async fn unpark_in(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM app_settings WHERE key = ?")
        .bind(key(account_id))
        .execute(conn)
        .await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn park(pool: &SqlitePool, account_id: &str, config: &str) {
    let mut conn = pool.acquire().await.unwrap();
    park_in(&mut conn, account_id, config).await.unwrap();
}

/// Whether automatic work for the account should stay quiet. A config that
/// changed since the rejection ends the park; the stale mark goes with the
/// next successful sync. Read-only. A database error keeps the park: no
/// answer is not a reason to try the login again.
pub(crate) async fn is_parked_for(pool: &SqlitePool, account_id: &str, config: &str) -> bool {
    let stored =
        match sqlx::query_scalar::<_, String>("SELECT value FROM app_settings WHERE key = ?")
            .bind(key(account_id))
            .fetch_optional(pool)
            .await
        {
            Ok(stored) => stored,
            Err(error) => {
                tracing::warn!(%account_id, %error, "could not read the rejected-credentials mark");
                return true;
            }
        };
    match stored {
        None => false,
        Some(stored) => stored == fingerprint(config),
    }
}

/// [`is_parked_for`] with the config read from the account row.
pub(crate) async fn is_parked(pool: &SqlitePool, account_id: &str) -> bool {
    match crate::sync::mailbox_sync::stored_account_config(pool, account_id).await {
        Ok(Some(config)) => is_parked_for(pool, account_id, &config).await,
        Ok(None) => false,
        Err(error) => {
            tracing::warn!(%account_id, %error, "could not read the account config");
            true
        }
    }
}

/// Block while the account is parked.
pub(crate) async fn wait_until_unparked(pool: &SqlitePool, account_id: &str) {
    while is_parked(pool, account_id).await {
        tokio::time::sleep(PARK_RECHECK).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool_with_account(account_id: &str, config: &str) -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES (?, 'T', 't@example.test', 'imap', ?, '', '', '')",
        )
        .bind(account_id)
        .bind(config)
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn a_parked_account_resumes_when_its_config_changes() {
        let pool = pool_with_account("acc-config", r#"{"password":"old"}"#).await;
        assert!(!is_parked(&pool, "acc-config").await);
        park(&pool, "acc-config", r#"{"password":"old"}"#).await;
        assert!(is_parked(&pool, "acc-config").await);

        sqlx::query("UPDATE accounts SET config = ? WHERE id = 'acc-config'")
            .bind(r#"{"password":"new"}"#)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!is_parked(&pool, "acc-config").await);
        // Reading never deletes: a check from IDLE must not race the sync.
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_settings WHERE key = ?")
            .bind(key("acc-config"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn the_park_outlives_the_process_and_a_failed_read() {
        let pool = pool_with_account("acc-persist", "{}").await;
        park(&pool, "acc-persist", "{}").await;
        // A restart has no in-memory state; the mark is in the database.
        assert!(is_parked_for(&pool, "acc-persist", "{}").await);
        // A read that fails answers "parked", and clears nothing.
        sqlx::query("ALTER TABLE app_settings RENAME TO app_settings_gone")
            .execute(&pool)
            .await
            .unwrap();
        assert!(is_parked_for(&pool, "acc-persist", "{}").await);
        sqlx::query("ALTER TABLE app_settings_gone RENAME TO app_settings")
            .execute(&pool)
            .await
            .unwrap();
        assert!(is_parked(&pool, "acc-persist").await);
    }

    #[tokio::test]
    async fn a_manual_success_unparks() {
        let pool = pool_with_account("acc-manual", "{}").await;
        park(&pool, "acc-manual", "{}").await;
        let mut conn = pool.acquire().await.unwrap();
        unpark_in(&mut conn, "acc-manual").await.unwrap();
        drop(conn);
        assert!(!is_parked(&pool, "acc-manual").await);
    }
}
