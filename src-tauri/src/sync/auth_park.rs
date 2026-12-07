//! Accounts whose server rejected the login stop polling until something changes.
//!
//! Automatic sync and IDLE retries log in every few seconds; after a password
//! change that is hundreds of failed logins an hour, which trips fail2ban and
//! provider lockouts. A parked account waits for its stored config to change
//! or for a manual sync to succeed. The sync error stays on the account, so
//! the existing banner keeps pointing at its settings.

use std::{
    collections::HashMap,
    hash::{Hash, Hasher},
    sync::Mutex,
    time::Duration,
};

use sqlx::SqlitePool;

/// How often a parked account checks whether its config was replaced.
pub(crate) const PARK_RECHECK: Duration = Duration::from_secs(30);

static PARKED: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

fn fingerprint(config: &str) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    config.hash(&mut hasher);
    hasher.finish()
}

/// Only a tagged NO/BAD on LOGIN counts; a dropped connection does not.
pub(crate) fn is_auth_rejection(error: &str) -> bool {
    error.to_ascii_lowercase().contains("imap login failed")
}

fn lock() -> std::sync::MutexGuard<'static, Option<HashMap<String, u64>>> {
    PARKED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub(crate) fn park_with_config(account_id: &str, config: &str) {
    lock()
        .get_or_insert_with(HashMap::new)
        .insert(account_id.to_string(), fingerprint(config));
}

pub(crate) fn unpark(account_id: &str) {
    if let Some(parked) = lock().as_mut() {
        parked.remove(account_id);
    }
}

fn parked_fingerprint(account_id: &str) -> Option<u64> {
    lock().as_ref()?.get(account_id).copied()
}

#[cfg(test)]
pub(crate) async fn park(pool: &SqlitePool, account_id: &str) {
    if let Some(config) = stored_config(pool, account_id).await {
        park_with_config(account_id, &config);
    }
}

async fn stored_config(pool: &SqlitePool, account_id: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT config FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
}

/// Whether automatic work for the account should stay quiet. A config that
/// changed since the rejection clears the park.
pub(crate) async fn is_parked(pool: &SqlitePool, account_id: &str) -> bool {
    let Some(parked) = parked_fingerprint(account_id) else {
        return false;
    };
    match stored_config(pool, account_id).await {
        Some(config) if fingerprint(&config) == parked => true,
        _ => {
            unpark(account_id);
            false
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

    async fn pool_with_account(config: &str) -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('parked-acc', 'T', 't@example.test', 'imap', ?, '', '', '')",
        )
        .bind(config)
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[test]
    fn only_a_refused_login_is_a_rejection() {
        assert!(is_auth_rejection(
            "imap login failed: No Response: [AUTHENTICATIONFAILED] Invalid credentials"
        ));
        assert!(!is_auth_rejection(
            "imap login interrupted: connection reset"
        ));
        assert!(!is_auth_rejection("imap login timed out"));
    }

    #[tokio::test]
    async fn a_parked_account_resumes_when_its_config_changes() {
        let pool = pool_with_account(r#"{"password":"old"}"#).await;
        assert!(!is_parked(&pool, "parked-acc").await);
        park(&pool, "parked-acc").await;
        assert!(is_parked(&pool, "parked-acc").await);

        sqlx::query("UPDATE accounts SET config = ? WHERE id = 'parked-acc'")
            .bind(r#"{"password":"new"}"#)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!is_parked(&pool, "parked-acc").await);
        // The park is gone for good, not just skipped once.
        assert!(parked_fingerprint("parked-acc").is_none());
    }

    #[tokio::test]
    async fn a_manual_success_unparks() {
        let pool = pool_with_account("{}").await;
        park(&pool, "parked-acc").await;
        unpark("parked-acc");
        assert!(!is_parked(&pool, "parked-acc").await);
    }
}
