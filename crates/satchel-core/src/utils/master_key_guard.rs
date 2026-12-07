//! Refuses to mint a replacement master key while the database still holds
//! secrets sealed under the old one. A missing keychain entry (renamed home,
//! relocated profile) otherwise silently orphans every stored credential.

use sqlx::{sqlite::SqliteConnectOptions, ConnectOptions, Connection, Row, SqliteConnection};
use std::path::Path;

/// `app_settings` key holding the check value of the key that sealed this database.
pub const KEY_CHECK_SETTING: &str = "credentials.key_check";
/// Message key: the credential key is gone but the database still needs it.
pub const CREDENTIAL_KEY_MISSING: &str = "backend.errors.credentialKeyMissing";

/// Every column that holds `enc:v1:`/`enc:v2:` ciphertext.
const SECRET_COLUMNS: &[(&str, &str)] = &[
    ("accounts", "config"),
    ("pgp_keys", "armored_key"),
    ("pgp_keys", "passphrase"),
    ("smime_certificates", "pem_private_key_encrypted"),
    ("translation_engine_keys", "encrypted_api_key"),
    ("desktop_push_links", "credential"),
];

/// A non-secret check value: a hash of the key under a fixed domain.
pub fn key_check_value(key: &[u8; 32]) -> String {
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    hash.update(b"satchel-master-key-check-v1");
    hash.update(key);
    crate::utils::hex::lower_hex(&hash.finalize())
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    pub check: Option<String>,
    pub has_ciphertext: bool,
}

async fn table_exists(conn: &mut SqliteConnection, table: &str) -> Result<bool, sqlx::Error> {
    Ok(
        sqlx::query("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")
            .bind(table)
            .fetch_optional(conn)
            .await?
            .is_some(),
    )
}

async fn has_ciphertext(conn: &mut SqliteConnection) -> Result<bool, sqlx::Error> {
    for (table, column) in SECRET_COLUMNS {
        if !table_exists(conn, table).await? {
            continue;
        }
        let sql = format!(
            "SELECT 1 FROM {table} WHERE {column} LIKE 'enc:v1:%' OR {column} LIKE 'enc:v2:%' LIMIT 1"
        );
        if sqlx::query(&sql)
            .fetch_optional(&mut *conn)
            .await?
            .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn read_evidence(db: &Path) -> Result<Evidence, sqlx::Error> {
    let mut conn = SqliteConnectOptions::new()
        .filename(db)
        .read_only(true)
        .busy_timeout(std::time::Duration::from_secs(5))
        .connect()
        .await?;
    let mut evidence = Evidence::default();
    if table_exists(&mut conn, "app_settings").await? {
        evidence.check = sqlx::query("SELECT value FROM app_settings WHERE key = ?")
            .bind(KEY_CHECK_SETTING)
            .fetch_optional(&mut conn)
            .await?
            .map(|row| row.get::<String, _>(0))
            .filter(|value| !value.is_empty());
    }
    evidence.has_ciphertext = has_ciphertext(&mut conn).await?;
    let _ = conn.close().await;
    Ok(evidence)
}

/// Reads the profile database without the pool: the key loads before it exists.
/// A profile without a database file has nothing to protect.
pub fn probe(profile_dir: &Path) -> Result<Evidence, String> {
    let db = profile_dir.join("satchel.db");
    if !db.is_file() {
        return Ok(Evidence::default());
    }
    let read = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())?
                    .block_on(read_evidence(&db))
                    .map_err(|err| err.to_string())
            })
            .join()
    });
    // Unreadable evidence blocks minting too: guessing "fresh install" is the bug.
    read.map_err(|_| "key guard probe panicked".to_string())?
        .map_err(|err| format!("could not inspect the credential database: {err}"))
}

/// Gate for creating a new key (`None`) or adopting a shared legacy one.
pub fn allow_new_key(profile_dir: &Path, adopting: Option<&[u8; 32]>) -> Result<(), String> {
    allow_new_key_given(probe(profile_dir)?, adopting)
}

fn allow_new_key_given(evidence: Evidence, adopting: Option<&[u8; 32]>) -> Result<(), String> {
    // With nothing sealed under an old key there is nothing a new one can orphan.
    let allowed = !evidence.has_ciphertext
        || match (adopting, &evidence.check) {
            // A key from elsewhere is fine as long as it is the one that sealed this database.
            (Some(key), Some(check)) => &key_check_value(key) == check,
            (Some(_), None) => true,
            (None, _) => false,
        };
    if allowed {
        Ok(())
    } else {
        Err(CREDENTIAL_KEY_MISSING.to_string())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum KeyCheck {
    Recorded,
    Matches,
    Mismatch,
}

async fn stored_check(conn: &mut SqliteConnection) -> Result<Option<String>, sqlx::Error> {
    Ok(
        sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
            .bind(KEY_CHECK_SETTING)
            .fetch_optional(conn)
            .await?
            .filter(|value: &String| !value.is_empty()),
    )
}

/// Whether `key` may open this database's secrets: true unless a different key
/// sealed ciphertext that is still stored.
pub async fn matches_recorded(
    pool: &sqlx::SqlitePool,
    key: &[u8; 32],
) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    match stored_check(&mut conn).await? {
        Some(stored) if stored != key_check_value(key) => Ok(!has_ciphertext(&mut conn).await?),
        _ => Ok(true),
    }
}

/// Records the check value once secrets exist; afterwards compares against it.
/// A stale value with no ciphertext left is replaced, not reported.
pub async fn verify_or_record(
    pool: &sqlx::SqlitePool,
    key: &[u8; 32],
) -> Result<KeyCheck, sqlx::Error> {
    let check = key_check_value(key);
    let mut conn = pool.acquire().await?;
    let stored = stored_check(&mut conn).await?;
    if stored.as_deref() == Some(check.as_str()) {
        return Ok(KeyCheck::Matches);
    }
    let sealed = has_ciphertext(&mut conn).await?;
    if stored.is_some() && sealed {
        return Ok(KeyCheck::Mismatch);
    }
    if !sealed {
        return Ok(KeyCheck::Matches);
    }
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(KEY_CHECK_SETTING)
    .bind(&check)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(&mut *conn)
    .await?;
    Ok(KeyCheck::Recorded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_profile_may_mint_a_key() {
        let dir = tempfile::tempdir().unwrap();
        assert!(allow_new_key(dir.path(), None).is_ok());
    }

    #[test]
    fn only_stored_ciphertext_forbids_minting() {
        let sealed = Evidence {
            check: None,
            has_ciphertext: true,
        };
        assert_eq!(
            allow_new_key_given(sealed, None).unwrap_err(),
            CREDENTIAL_KEY_MISSING
        );
        // A recorded check without secrets left (all accounts removed) protects nothing.
        let emptied = Evidence {
            check: Some("x".into()),
            has_ciphertext: false,
        };
        assert!(allow_new_key_given(emptied, None).is_ok());
    }

    #[test]
    fn an_adopted_key_must_match_the_recorded_check() {
        let evidence = |key: &[u8; 32]| Evidence {
            check: Some(key_check_value(key)),
            has_ciphertext: true,
        };
        assert!(allow_new_key_given(evidence(&[1; 32]), Some(&[1; 32])).is_ok());
        assert!(allow_new_key_given(evidence(&[1; 32]), Some(&[2; 32])).is_err());
        let unrecorded = Evidence {
            check: None,
            has_ciphertext: true,
        };
        assert!(allow_new_key_given(unrecorded, Some(&[2; 32])).is_ok());
    }

    async fn seeded_profile(ciphertext: bool) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(dir.path().join("satchel.db"))
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        if ciphertext {
            sqlx::query(
                "INSERT INTO accounts
                 (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
                 VALUES ('a', 'A', 'a@example.test', 'imap', 'enc:v2:AAAA:BBBB', 'ref', '', '')",
            )
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;
        dir
    }

    #[tokio::test]
    async fn a_migrated_database_with_an_encrypted_account_forbids_minting() {
        let dir = seeded_profile(true).await;
        let path = dir.path().to_path_buf();
        let outcome = tokio::task::spawn_blocking(move || allow_new_key(&path, None))
            .await
            .unwrap();
        assert_eq!(outcome.unwrap_err(), CREDENTIAL_KEY_MISSING);
    }

    #[tokio::test]
    async fn a_migrated_database_without_secrets_allows_minting() {
        let dir = seeded_profile(false).await;
        let path = dir.path().to_path_buf();
        let outcome = tokio::task::spawn_blocking(move || allow_new_key(&path, None))
            .await
            .unwrap();
        assert!(outcome.is_ok());
    }

    #[tokio::test]
    async fn the_check_value_is_recorded_once_secrets_exist_and_then_compared() {
        let dir = seeded_profile(true).await;
        let pool = sqlx::SqlitePool::connect_with(
            SqliteConnectOptions::new().filename(dir.path().join("satchel.db")),
        )
        .await
        .unwrap();
        assert_eq!(
            verify_or_record(&pool, &[1; 32]).await.unwrap(),
            KeyCheck::Recorded
        );
        assert_eq!(
            verify_or_record(&pool, &[1; 32]).await.unwrap(),
            KeyCheck::Matches
        );
        assert_eq!(
            verify_or_record(&pool, &[2; 32]).await.unwrap(),
            KeyCheck::Mismatch
        );
        assert!(matches_recorded(&pool, &[1; 32]).await.unwrap());
        assert!(!matches_recorded(&pool, &[2; 32]).await.unwrap());

        // Without ciphertext the stale value is replaced, never reported.
        sqlx::query("DELETE FROM accounts")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches_recorded(&pool, &[2; 32]).await.unwrap());
        assert_eq!(
            verify_or_record(&pool, &[2; 32]).await.unwrap(),
            KeyCheck::Matches
        );
    }

    #[tokio::test]
    async fn nothing_is_recorded_for_a_database_without_secrets() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        assert_eq!(
            verify_or_record(&pool, &[1; 32]).await.unwrap(),
            KeyCheck::Matches
        );
        let stored: Option<String> =
            sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
                .bind(KEY_CHECK_SETTING)
                .fetch_optional(&pool)
                .await
                .unwrap();
        assert!(stored.is_none());
    }
}
