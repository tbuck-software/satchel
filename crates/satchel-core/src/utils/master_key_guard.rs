//! Keeps one master key per database. A key is only used if it authenticates
//! against what the database holds, and a new one is only minted when the
//! database holds nothing sealed (no recorded fingerprint, no ciphertext). A
//! missing keychain entry (renamed home, relocated profile) otherwise silently
//! orphans every stored credential.

use sqlx::{sqlite::SqliteConnectOptions, ConnectOptions, Connection, Row, SqliteConnection};
use std::path::Path;

use super::crypto::{self, SecretContext};

/// `app_settings` key holding the check value of the key that sealed this database.
pub const KEY_CHECK_SETTING: &str = "credentials.key_check";
/// Message key: the credential key is gone, or is not the one the database was sealed with.
pub const CREDENTIAL_KEY_MISSING: &str = "backend.errors.credentialKeyMissing";

/// A column that holds `enc:v1:`/`enc:v2:` ciphertext.
#[derive(Debug, Clone, Copy)]
pub struct ProtectedColumn {
    pub table: &'static str,
    pub id_column: &'static str,
    pub column: &'static str,
}

/// Every protected column; restore and the key guard both walk this list.
pub const PROTECTED_COLUMNS: [ProtectedColumn; 7] = [
    ProtectedColumn {
        table: "accounts",
        id_column: "id",
        column: "config",
    },
    ProtectedColumn {
        table: "pgp_keys",
        id_column: "id",
        column: "armored_key",
    },
    ProtectedColumn {
        table: "pgp_keys",
        id_column: "id",
        column: "passphrase",
    },
    ProtectedColumn {
        table: "smime_certificates",
        id_column: "id",
        column: "pem_private_key_encrypted",
    },
    ProtectedColumn {
        table: "oauth_flow_sessions",
        id_column: "state",
        column: "encrypted_code_verifier",
    },
    ProtectedColumn {
        table: "translation_engine_keys",
        id_column: "engine",
        column: "encrypted_api_key",
    },
    ProtectedColumn {
        table: "desktop_push_links",
        id_column: "id",
        column: "credential",
    },
];

/// The AEAD context a value of `column` in row `row_id` was sealed for.
pub fn context<'a>(column: &str, row_id: &'a str) -> SecretContext<'a> {
    match column {
        "config" => SecretContext::account_config(row_id),
        "armored_key" => SecretContext::pgp_armored_key(),
        "passphrase" => SecretContext::pgp_passphrase(),
        "pem_private_key_encrypted" => SecretContext::smime_private_key(),
        "encrypted_api_key" => SecretContext::translation_api_key(row_id),
        "credential" => SecretContext::push_link(row_id),
        _ => SecretContext::oauth_code_verifier(row_id),
    }
}

/// A non-secret check value: a hash of the key under a fixed domain.
pub fn key_check_value(key: &[u8; 32]) -> String {
    use sha2::Digest;
    let mut hash = sha2::Sha256::new();
    hash.update(b"satchel-master-key-check-v1");
    hash.update(key);
    crate::utils::hex::lower_hex(&hash.finalize())
}

/// One stored ciphertext, enough to test whether a key opens it.
#[derive(Debug, PartialEq, Eq)]
pub struct Sample {
    pub column: &'static str,
    pub row_id: String,
    pub value: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Evidence {
    pub check: Option<String>,
    pub samples: Vec<Sample>,
}

impl Evidence {
    /// A fingerprint, when recorded, is authoritative. Otherwise the key has to
    /// open at least one stored ciphertext; an empty database accepts any key.
    pub fn authenticates(&self, key: &[u8; 32]) -> bool {
        if let Some(check) = &self.check {
            return &key_check_value(key) == check;
        }
        self.samples.is_empty()
            || self.samples.iter().any(|sample| {
                crypto::decrypt_with_key(&sample.value, key, context(sample.column, &sample.row_id))
                    .is_ok()
            })
    }

    /// Whether `key` is the recorded one or opens any collected ciphertext.
    pub fn is_usable_by(&self, key: &[u8; 32]) -> bool {
        self.check.as_deref() == Some(key_check_value(key).as_str())
            || self.samples.iter().any(|sample| {
                crypto::decrypt_with_key(&sample.value, key, context(sample.column, &sample.row_id))
                    .is_ok()
            })
    }

    /// Whether `key` alone opens every collected ciphertext.
    pub fn is_fully_opened_by(&self, key: &[u8; 32]) -> bool {
        self.samples.iter().all(|sample| {
            crypto::decrypt_with_key(&sample.value, key, context(sample.column, &sample.row_id))
                .is_ok()
        })
    }

    /// Nothing is sealed, so a new key cannot orphan anything.
    pub(crate) fn is_unsealed(&self) -> bool {
        self.check.is_none() && self.samples.is_empty()
    }
}

async fn read_evidence(db: &Path) -> Result<Evidence, sqlx::Error> {
    let mut conn = SqliteConnectOptions::new()
        .filename(db)
        .read_only(true)
        .busy_timeout(std::time::Duration::from_secs(5))
        .connect()
        .await?;
    let evidence = evidence_of(&mut conn).await;
    let _ = conn.close().await;
    evidence
}

/// Several rows per column, so a few unreadable ones (a partly re-sealed
/// profile) do not condemn a key that opens the rest.
const SAMPLES_PER_COLUMN: usize = 5;

/// Reads the fingerprint and a few ciphertexts per protected column.
pub async fn evidence_of(conn: &mut SqliteConnection) -> Result<Evidence, sqlx::Error> {
    evidence_limited(conn, SAMPLES_PER_COLUMN as i64).await
}

/// Every ciphertext, for the rare decision that destroys data.
pub async fn evidence_full(conn: &mut SqliteConnection) -> Result<Evidence, sqlx::Error> {
    evidence_limited(conn, -1).await
}

async fn evidence_limited(
    conn: &mut SqliteConnection,
    limit: i64,
) -> Result<Evidence, sqlx::Error> {
    let mut evidence = Evidence::default();
    let has_settings: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'app_settings'",
    )
    .fetch_one(&mut *conn)
    .await?;
    if has_settings > 0 {
        evidence.check = stored_check(conn).await?;
    }
    for protected in PROTECTED_COLUMNS {
        let ProtectedColumn {
            table,
            id_column,
            column,
        } = protected;
        let present: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
                .bind(table)
                .bind(column)
                .fetch_one(&mut *conn)
                .await?;
        if present == 0 {
            continue;
        }
        let rows = sqlx::query(&format!(
            "SELECT CAST({id_column} AS TEXT), {column} FROM {table}
             WHERE {column} LIKE 'enc:v1:%' OR {column} LIKE 'enc:v2:%' LIMIT {limit}"
        ))
        .fetch_all(&mut *conn)
        .await?;
        for row in rows {
            evidence.samples.push(Sample {
                column,
                row_id: row.get(0),
                value: row.get(1),
            });
        }
    }
    Ok(evidence)
}

/// Reads the database at `db` without the pool: the key loads before it exists.
/// A missing file has nothing to protect; any other failure is an error.
pub fn probe_database(db: &Path) -> Result<Evidence, String> {
    match std::fs::metadata(db) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Evidence::default())
        }
        Err(error) => return Err(format!("could not inspect {}: {error}", db.display())),
    }
    let read = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|err| err.to_string())?
                    .block_on(read_evidence(db))
                    .map_err(|err| err.to_string())
            })
            .join()
    });
    // Unreadable evidence blocks too: guessing "fresh install" is the bug.
    read.map_err(|_| "key guard probe panicked".to_string())?
        .map_err(|err| format!("could not inspect the credential database: {err}"))
}

/// Whether anything stored still needs an old key; a fingerprint alone does not.
pub fn holds_ciphertext(profile_dir: &Path) -> Result<bool, String> {
    Ok(!probe_database(&profile_dir.join("satchel.db"))?
        .samples
        .is_empty())
}

/// Gate for every key about to be used: `None` for a freshly minted one,
/// `Some(key)` for one found in the keychain, a file or a shared legacy entry.
pub fn admit(profile_dir: &Path, candidate: Option<&[u8; 32]>) -> Result<(), String> {
    admit_given(&probe_database(&profile_dir.join("satchel.db"))?, candidate)
}

fn admit_given(evidence: &Evidence, candidate: Option<&[u8; 32]>) -> Result<(), String> {
    let allowed = match candidate {
        None => evidence.is_unsealed(),
        Some(key) => evidence.authenticates(key),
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

/// Writes the fingerprint of `key`, replacing any earlier one. Call it inside
/// the transaction that re-seals the secrets.
pub async fn write_check(conn: &mut SqliteConnection, key: &[u8; 32]) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(KEY_CHECK_SETTING)
    .bind(key_check_value(key))
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(conn)
    .await?;
    Ok(())
}

/// Records the fingerprint of the key in use the first time, then compares.
/// It stays after the last secret is removed: only a reset replaces it.
pub async fn verify_or_record(
    pool: &sqlx::SqlitePool,
    key: &[u8; 32],
) -> Result<KeyCheck, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    match stored_check(&mut conn).await? {
        Some(stored) if stored == key_check_value(key) => Ok(KeyCheck::Matches),
        Some(_) => Ok(KeyCheck::Mismatch),
        None => {
            write_check(&mut conn, key).await?;
            Ok(KeyCheck::Recorded)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealed(key: &[u8; 32]) -> Sample {
        Sample {
            column: "config",
            row_id: "a".into(),
            value: crypto::encrypt_aead_with_key("{}", key, context("config", "a")).unwrap(),
        }
    }

    #[test]
    fn a_fresh_profile_may_mint_a_key() {
        let dir = tempfile::tempdir().unwrap();
        assert!(admit(dir.path(), None).is_ok());
    }

    #[test]
    fn a_metadata_error_is_not_a_missing_database() {
        let dir = tempfile::tempdir().unwrap();
        // A file where the profile directory should be: the path cannot be inspected.
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        assert!(probe_database(&file.join("satchel.db")).is_err());
        assert_eq!(
            probe_database(&dir.path().join("absent.db")).unwrap(),
            Evidence::default()
        );
    }

    #[test]
    fn stored_ciphertext_or_a_fingerprint_forbids_minting() {
        let with_ciphertext = Evidence {
            check: None,
            samples: vec![sealed(&[1; 32])],
        };
        // Every account removed, but the fingerprint stays until a reset.
        let emptied = Evidence {
            check: Some(key_check_value(&[1; 32])),
            samples: vec![],
        };
        for evidence in [with_ciphertext, emptied] {
            assert_eq!(
                admit_given(&evidence, None).unwrap_err(),
                CREDENTIAL_KEY_MISSING
            );
        }
        assert!(admit_given(&Evidence::default(), None).is_ok());
    }

    #[test]
    fn a_key_must_open_what_the_database_holds() {
        // Upgrade: ciphertext but no fingerprint yet.
        let upgraded = Evidence {
            check: None,
            samples: vec![sealed(&[1; 32])],
        };
        assert!(admit_given(&upgraded, Some(&[1; 32])).is_ok());
        assert!(admit_given(&upgraded, Some(&[2; 32])).is_err());
        // With a fingerprint it is authoritative, even with no ciphertext left.
        let emptied = Evidence {
            check: Some(key_check_value(&[1; 32])),
            samples: vec![],
        };
        assert!(admit_given(&emptied, Some(&[1; 32])).is_ok());
        assert!(admit_given(&emptied, Some(&[2; 32])).is_err());
        assert!(admit_given(&Evidence::default(), Some(&[2; 32])).is_ok());
    }

    async fn profile_with(accounts: &[&str], key: &[u8; 32]) -> tempfile::TempDir {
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
        for id in accounts {
            let config = crypto::encrypt_aead_with_key("{}", key, context("config", id)).unwrap();
            sqlx::query(
                "INSERT INTO accounts
                 (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
                 VALUES (?, 'A', ?, 'imap', ?, 'ref', '', '')",
            )
            .bind(id)
            .bind(format!("{id}@example.test"))
            .bind(config)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;
        dir
    }

    async fn probe_off_runtime(dir: &Path) -> Result<Evidence, String> {
        let db = dir.join("satchel.db");
        tokio::task::spawn_blocking(move || probe_database(&db))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn the_probe_reads_a_migrated_database_and_authenticates_by_ciphertext() {
        let dir = profile_with(&["a"], &[1; 32]).await;
        let evidence = probe_off_runtime(dir.path()).await.unwrap();
        assert_eq!(evidence.samples.len(), 1);
        assert!(evidence.authenticates(&[1; 32]));
        assert!(!evidence.authenticates(&[2; 32]));
        assert!(admit_given(&evidence, None).is_err());
    }

    #[tokio::test]
    async fn every_protected_column_is_part_of_the_inventory() {
        let names: Vec<_> = PROTECTED_COLUMNS.iter().map(|p| p.column).collect();
        assert!(names.contains(&"encrypted_code_verifier"));
        let dir = profile_with(&[], &[1; 32]).await;
        let db = dir.path().join("satchel.db");
        // No account row: only this column may vouch for the key.
        let pool = sqlx::SqlitePool::connect_with(
            SqliteConnectOptions::new()
                .filename(&db)
                .foreign_keys(false),
        )
        .await
        .unwrap();
        let value =
            crypto::encrypt_aead_with_key("v", &[1; 32], context("encrypted_code_verifier", "s1"))
                .unwrap();
        sqlx::query(
            "INSERT INTO oauth_flow_sessions
             (state, account_id, provider, encrypted_code_verifier, created_at, expires_at)
             VALUES ('s1', 'a', 'gmail', ?, '', '')",
        )
        .bind(value)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        let evidence = probe_off_runtime(dir.path()).await.unwrap();
        assert!(evidence.authenticates(&[1; 32]) && !evidence.authenticates(&[2; 32]));
    }

    #[tokio::test]
    async fn the_fingerprint_survives_removing_every_account_and_the_next_one() {
        let dir = profile_with(&["a"], &[1; 32]).await;
        let db = dir.path().join("satchel.db");
        let pool = sqlx::SqlitePool::connect_with(SqliteConnectOptions::new().filename(&db))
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
        sqlx::query("DELETE FROM accounts")
            .execute(&pool)
            .await
            .unwrap();
        // Emptied: a lost keychain entry still must not be answered with a new key.
        let emptied = {
            let mut conn = pool.acquire().await.unwrap();
            evidence_of(&mut conn).await.unwrap()
        };
        assert!(emptied.samples.is_empty());
        assert!(admit_given(&emptied, None).is_err());
        // The next account is sealed under the same key and the fingerprint still matches.
        let config = crypto::encrypt_aead_with_key("{}", &[1; 32], context("config", "b")).unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('b', 'B', 'b@example.test', 'imap', ?, 'ref', '', '')",
        )
        .bind(config)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
        // Restart: the stored fingerprint is honoured, a foreign key is refused.
        let evidence = probe_off_runtime(dir.path()).await.unwrap();
        assert!(admit_given(&evidence, Some(&[1; 32])).is_ok());
        assert!(admit_given(&evidence, Some(&[2; 32])).is_err());
        assert!(admit_given(&evidence, None).is_err());
    }

    #[test]
    fn a_key_that_opens_any_sampled_row_is_accepted() {
        // A partly re-sealed profile: one row under another key, one under this.
        let evidence = Evidence {
            check: None,
            samples: vec![sealed(&[2; 32]), sealed(&[1; 32])],
        };
        assert!(evidence.authenticates(&[1; 32]));
        assert!(evidence.authenticates(&[2; 32]));
        assert!(!evidence.authenticates(&[3; 32]));
    }
}
