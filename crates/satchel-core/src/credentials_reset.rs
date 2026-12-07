//! Recovery from a lost master key: the secrets it sealed cannot be read
//! again, so they are cleared and a new key takes over. Mail, folders and
//! account ids stay; each account is left waiting for a new sign-in.

use std::path::Path;

use sqlx::SqlitePool;

use crate::utils::{
    crypto::{self, SecretContext},
    master_key_guard::{self, CREDENTIAL_KEY_MISSING},
};

/// `accounts.last_oauth_error` of an account whose sign-in was cleared.
pub const CREDENTIALS_RESET_ERROR: &str = "backend.errors.credentialsReset";
const NOT_NEEDED: &str = "backend.errors.credentialsResetNotNeeded";
const KEY_UNAVAILABLE: &str = "backend.errors.credentialKeyUnavailable";

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CredentialsResetReport {
    pub accounts: u64,
    pub pgp_keys: u64,
    pub smime_keys: u64,
    pub other_secrets: u64,
}

/// Replaces the lost master key. Refuses unless the key is lost: a keychain
/// that is merely locked or unreachable must not lead to data being wiped.
pub async fn reset_stored_credentials(
    pool: &SqlitePool,
    profile_dir: &Path,
) -> Result<CredentialsResetReport, String> {
    match crypto::load_or_create_master_key(profile_dir) {
        Ok(_) => return Err(NOT_NEEDED.into()),
        Err(error) if error == CREDENTIAL_KEY_MISSING => {}
        Err(_) => return Err(KEY_UNAVAILABLE.into()),
    }
    reset_with_new_key(pool, profile_dir).await
}

/// The key is stored first: if the transaction then fails, the old fingerprint
/// no longer matches it, the profile stays locked, and the reset can be repeated.
pub async fn reset_with_new_key(
    pool: &SqlitePool,
    profile_dir: &Path,
) -> Result<CredentialsResetReport, String> {
    let key = crypto::mint_replacement_master_key(profile_dir)?;
    let report = clear_secrets(pool, &key).await?;
    crypto::install_master_key(key);
    Ok(report)
}

/// One transaction: clear what the old key sealed, re-seal accounts under
/// `key`, and record its fingerprint.
pub async fn clear_secrets(
    pool: &SqlitePool,
    key: &[u8; 32],
) -> Result<CredentialsResetReport, String> {
    let sql = |err: sqlx::Error| err.to_string();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(sql)?;
    let mut report = CredentialsResetReport::default();
    let now = chrono::Utc::now().to_rfc3339();

    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM accounts")
        .fetch_all(&mut *tx)
        .await
        .map_err(sql)?;
    for id in ids {
        let placeholder =
            crypto::encrypt_aead_with_key("{}", key, SecretContext::account_config(&id))?;
        sqlx::query(
            "UPDATE accounts SET config = ?, last_oauth_error = ?, last_oauth_error_at = ?,
                 updated_at = ? WHERE id = ?",
        )
        .bind(placeholder)
        .bind(CREDENTIALS_RESET_ERROR)
        .bind(&now)
        .bind(&now)
        .bind(&id)
        .execute(&mut *tx)
        .await
        .map_err(sql)?;
        report.accounts += 1;
    }

    let sealed = |column: &str| format!("{column} LIKE 'enc:v1:%' OR {column} LIKE 'enc:v2:%'");
    report.pgp_keys = sqlx::query(&format!(
        "DELETE FROM pgp_keys WHERE {} OR {}",
        sealed("armored_key"),
        sealed("passphrase")
    ))
    .execute(&mut *tx)
    .await
    .map_err(sql)?
    .rows_affected();
    // The certificate stays; only its private half was sealed.
    report.smime_keys = sqlx::query(&format!(
        "UPDATE smime_certificates SET pem_private_key_encrypted = NULL, has_passphrase = 0
         WHERE {}",
        sealed("pem_private_key_encrypted")
    ))
    .execute(&mut *tx)
    .await
    .map_err(sql)?
    .rows_affected();
    for (table, column) in [
        ("oauth_flow_sessions", "encrypted_code_verifier"),
        ("translation_engine_keys", "encrypted_api_key"),
        ("desktop_push_links", "credential"),
    ] {
        report.other_secrets +=
            sqlx::query(&format!("DELETE FROM {table} WHERE {}", sealed(column)))
                .execute(&mut *tx)
                .await
                .map_err(sql)?
                .rows_affected();
    }

    master_key_guard::write_check(&mut tx, key)
        .await
        .map_err(sql)?;
    tx.commit().await.map_err(sql)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::master_key_guard::{context, evidence_of};

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    async fn a_reset_keeps_mail_and_account_ids_and_re_seals_under_the_new_key() {
        let pool = pool().await;
        let (old, new) = ([1_u8; 32], [2_u8; 32]);
        let seal = |column: &str, row: &str| {
            crypto::encrypt_aead_with_key("secret", &old, context(column, row)).unwrap()
        };
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('a', 'A', 'a@example.test', 'imap', ?, 'ref', '', '')",
        )
        .bind(seal("config", "a"))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
             VALUES ('f', 'a', 'Inbox', 'INBOX', 'inbox', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO pgp_keys (id, label, key_type, fingerprint, armored_key, passphrase, created_at, updated_at)
             VALUES ('k', 'Key', 'private', 'ff', ?, ?, '', '')",
        )
        .bind(seal("armored_key", ""))
        .bind(seal("passphrase", ""))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO smime_certificates (id, label, cert_type, fingerprint, pem_certificate, pem_private_key_encrypted, has_passphrase, created_at, updated_at)
             VALUES ('c', 'Cert', 'private', 'ee', 'PEM', ?, 1, '', '')",
        )
        .bind(seal("pem_private_key_encrypted", ""))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO translation_engine_keys (engine, encrypted_api_key, updated_at) VALUES ('deepl', ?, '')")
            .bind(seal("encrypted_api_key", "deepl"))
            .execute(&pool)
            .await
            .unwrap();

        let report = clear_secrets(&pool, &new).await.unwrap();
        assert_eq!(
            report,
            CredentialsResetReport {
                accounts: 1,
                pgp_keys: 1,
                smime_keys: 1,
                other_secrets: 1
            }
        );

        // Account id, folder and certificate stay; the config opens under the new key only.
        let config: String = sqlx::query_scalar("SELECT config FROM accounts WHERE id = 'a'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            crypto::decrypt_with_key(&config, &new, context("config", "a")).unwrap(),
            "{}"
        );
        assert!(crypto::decrypt_with_key(&config, &old, context("config", "a")).is_err());
        for (table, expected) in [
            ("folders", 1),
            ("smime_certificates", 1),
            ("pgp_keys", 0),
            ("translation_engine_keys", 0),
        ] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, expected, "{table}");
        }
        let error: Option<String> =
            sqlx::query_scalar("SELECT last_oauth_error FROM accounts WHERE id = 'a'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(error.as_deref(), Some(CREDENTIALS_RESET_ERROR));

        // The fingerprint moved with the secrets, in the same transaction.
        let mut conn = pool.acquire().await.unwrap();
        let evidence = evidence_of(&mut conn).await.unwrap();
        assert!(evidence.authenticates(&new) && !evidence.authenticates(&old));
    }

    #[tokio::test]
    async fn a_working_key_is_never_reset() {
        let pool = pool().await;
        let dir = tempfile::tempdir().unwrap();
        // Under test the loader hands out a key, so nothing is lost and nothing may be wiped.
        assert_eq!(
            reset_stored_credentials(&pool, dir.path())
                .await
                .unwrap_err(),
            NOT_NEEDED
        );
    }
}
