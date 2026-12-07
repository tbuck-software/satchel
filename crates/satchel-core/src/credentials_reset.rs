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
/// Some stored credentials still open with a key we found.
const PARTLY_RECOVERABLE: &str = "backend.errors.credentialsPartiallyRecoverable";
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
///
/// The key lock is held from the re-check to the end: another process may have
/// created or restored a key meanwhile, and then there is nothing to reset.
pub async fn reset_stored_credentials(
    pool: &SqlitePool,
    profile_dir: &Path,
) -> Result<CredentialsResetReport, String> {
    let dir = profile_dir.to_path_buf();
    let lock = tokio::task::spawn_blocking(move || crypto::lock_profile_keys(&dir))
        .await
        .map_err(|err| err.to_string())??;
    let dir = profile_dir.to_path_buf();
    let state = tokio::task::spawn_blocking(move || crypto::load_master_key_locked(&dir))
        .await
        .map_err(|err| err.to_string())?;
    match state {
        Ok(key) => {
            // Found under the lock: adopt it, the profile is not locked after all.
            crypto::install_master_key(key);
            return Err(NOT_NEEDED.into());
        }
        Err(error) if error == CREDENTIAL_KEY_MISSING => {}
        Err(_) => return Err(KEY_UNAVAILABLE.into()),
    }
    // One write transaction from the scan to the commit: nothing can be sealed
    // under a candidate between "no key opens anything" and the clear.
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    // The startup probe samples a few rows. Before anything is destroyed, every
    // key we can find is tried against every ciphertext.
    let dir = profile_dir.to_path_buf();
    let (mut candidates, read_error) =
        tokio::task::spawn_blocking(move || crypto::stored_candidate_keys(&dir))
            .await
            .map_err(|err| err.to_string())?;
    candidates.extend(crypto::peek_master_key());
    ensure_no_key_opens_anything(&mut tx, &candidates).await?;
    if read_error.is_some() {
        // A store that cannot be read may hold the key: inconclusive.
        return Err(KEY_UNAVAILABLE.into());
    }
    // The key is stored first: if the transaction then fails, the old fingerprint
    // no longer matches it, the profile stays locked, and the reset can be repeated.
    let dir = profile_dir.to_path_buf();
    let key = tokio::task::spawn_blocking(move || crypto::mint_replacement_master_key(&dir))
        .await
        .map_err(|err| err.to_string())??;
    let report = clear_in(&mut tx, &key).await?;
    tx.commit().await.map_err(|err| err.to_string())?;
    crypto::install_master_key(key);
    drop(lock);
    Ok(report)
}

/// Refuses unless every row stays unreadable for every candidate.
async fn ensure_no_key_opens_anything(
    conn: &mut sqlx::SqliteConnection,
    candidates: &[[u8; 32]],
) -> Result<(), String> {
    let evidence = master_key_guard::evidence_full(conn)
        .await
        .map_err(|err| err.to_string())?;
    if candidates.iter().any(|key| evidence.is_usable_by(key)) {
        return Err(PARTLY_RECOVERABLE.into());
    }
    Ok(())
}

/// One transaction: clear what the old key sealed, re-seal accounts under
/// `key`, and record its fingerprint.
pub async fn clear_secrets(
    pool: &SqlitePool,
    key: &[u8; 32],
) -> Result<CredentialsResetReport, String> {
    let sql = |err: sqlx::Error| err.to_string();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(sql)?;
    let report = clear_in(&mut tx, key).await?;
    tx.commit().await.map_err(sql)?;
    Ok(report)
}

/// The clearing itself, inside the caller's write transaction.
async fn clear_in(
    tx: &mut sqlx::SqliteConnection,
    key: &[u8; 32],
) -> Result<CredentialsResetReport, String> {
    let sql = |err: sqlx::Error| err.to_string();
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
    // The certificate stays as a public one, so importing the private key again
    // is not mistaken for a duplicate. An existing public copy wins the merge.
    let sealed_key = sealed("pem_private_key_encrypted");
    report.smime_keys = sqlx::query_scalar::<_, i64>(&format!(
        "SELECT COUNT(*) FROM smime_certificates WHERE {sealed_key}"
    ))
    .fetch_one(&mut *tx)
    .await
    .map_err(sql)? as u64;
    sqlx::query(&format!(
        "DELETE FROM smime_certificates
         WHERE ({sealed_key}) AND EXISTS (
             SELECT 1 FROM smime_certificates AS p
             WHERE p.fingerprint = smime_certificates.fingerprint AND p.cert_type = 'public')"
    ))
    .execute(&mut *tx)
    .await
    .map_err(sql)?;
    sqlx::query(&format!(
        "UPDATE smime_certificates
         SET cert_type = 'public', pem_private_key_encrypted = NULL, has_passphrase = 0
         WHERE {sealed_key}"
    ))
    .execute(&mut *tx)
    .await
    .map_err(sql)?;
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

    master_key_guard::write_check(tx, key).await.map_err(sql)?;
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

        // A second private certificate whose public copy is already stored.
        for (id, kind, key) in [("c2", "private", true), ("c2-pub", "public", false)] {
            sqlx::query(
                "INSERT INTO smime_certificates (id, label, cert_type, fingerprint, pem_certificate, pem_private_key_encrypted, has_passphrase, created_at, updated_at)
                 VALUES (?, 'Cert 2', ?, 'dd', 'PEM2', ?, 0, '', '')",
            )
            .bind(id)
            .bind(kind)
            .bind(key.then(|| seal("pem_private_key_encrypted", "")))
            .execute(&pool)
            .await
            .unwrap();
        }

        let report = clear_secrets(&pool, &new).await.unwrap();
        assert_eq!(
            report,
            CredentialsResetReport {
                accounts: 1,
                pgp_keys: 1,
                smime_keys: 2,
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
        // Both are public now (the duplicate merged), and the private key can come back.
        let types: Vec<(String, String)> = sqlx::query_as(
            "SELECT fingerprint, cert_type FROM smime_certificates ORDER BY fingerprint",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            types,
            vec![
                ("dd".to_string(), "public".to_string()),
                ("ee".to_string(), "public".to_string())
            ]
        );
        let imported = crate::db::smime::SmimeCertificateRepository::new(&pool)
            .insert(crate::db::smime::SmimeCertificateInsert {
                label: Some("Cert".into()),
                trust_origin: crate::db::smime::SmimeTrustOrigin::Manual,
                fingerprint: "ee".into(),
                subject_email: None,
                subject_cn: None,
                issuer_cn: None,
                not_before: None,
                not_after: None,
                pem_certificate: "PEM".into(),
                pem_private_key_encrypted: Some("sealed".into()),
                has_passphrase: false,
            })
            .await
            .unwrap();
        assert_eq!(imported.unwrap().cert_type, "private");
        for (table, expected) in [
            ("folders", 1),
            ("smime_certificates", 3),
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

    #[tokio::test]
    async fn a_candidate_that_opens_any_row_refuses_the_reset() {
        let pool = pool().await;
        let (unreadable, usable) = ([1_u8; 32], [2_u8; 32]);
        // A legacy profile (no fingerprint): five configs nobody can open, a sixth that opens.
        for index in 0..6 {
            let id = format!("a{index}");
            let key = if index == 5 { &usable } else { &unreadable };
            sqlx::query(
                "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
                 VALUES (?, 'A', ?, 'imap', ?, 'ref', '', '')",
            )
            .bind(&id)
            .bind(format!("{id}@example.test"))
            .bind(crypto::encrypt_aead_with_key("{}", key, context("config", &id)).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        }
        // The key that sealed the five is gone; the sixth's key is still stored somewhere.
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(
            ensure_no_key_opens_anything(&mut conn, &[[9; 32], usable])
                .await
                .unwrap_err(),
            PARTLY_RECOVERABLE
        );
        assert!(ensure_no_key_opens_anything(&mut conn, &[[9; 32]])
            .await
            .is_ok());
    }
}
