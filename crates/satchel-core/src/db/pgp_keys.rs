//! Persistence of stored OpenPGP keys and the per-address default signing key.
//! Rows carry armored keys and passphrases as stored (encrypted); decryption
//! and key parsing stay with the caller.

use sqlx::{Executor, FromRow, QueryBuilder, Sqlite, SqliteConnection};

/// Prefix of the `app_settings` key that names the signing key for an address.
pub const DEFAULT_KEY_PREFIX: &str = "pgp.default_key.";

#[derive(Debug, FromRow)]
pub struct PgpKeyRow {
    pub id: String,
    pub label: String,
    pub key_type: String,
    pub fingerprint: String,
    pub armored_key: String,
    pub has_passphrase: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(FromRow)]
pub struct PgpKeySecretRow {
    pub id: String,
    pub key_type: String,
    pub armored_key: String,
    pub passphrase: Option<String>,
}
crate::impl_redacted_debug!(PgpKeySecretRow { id, key_type; secret: armored_key, passphrase });

#[derive(FromRow)]
pub struct PgpKeyMaterialRow {
    pub id: String,
    pub armored_key: String,
}
crate::impl_redacted_debug!(PgpKeyMaterialRow { id; secret: armored_key });

#[derive(FromRow)]
pub struct LegacyPgpKeyRow {
    pub id: String,
    pub armored_key: String,
    pub passphrase: Option<String>,
}
crate::impl_redacted_debug!(LegacyPgpKeyRow { id; secret: armored_key, passphrase });

#[derive(FromRow)]
pub struct PgpFingerprintRow {
    pub id: String,
    pub key_type: String,
    pub fingerprint: String,
    pub armored_key: String,
}
crate::impl_redacted_debug!(PgpFingerprintRow { id, key_type, fingerprint; secret: armored_key });

#[derive(FromRow)]
pub struct PgpStoredKeyRow {
    pub id: String,
    pub label: String,
    pub key_type: String,
    pub armored_key: String,
    pub passphrase: Option<String>,
    pub created_at: String,
}
crate::impl_redacted_debug!(PgpStoredKeyRow { id, label, key_type, created_at; secret: armored_key, passphrase });

/// A key to insert; secrets already encrypted.
pub struct NewPgpKey<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub key_type: &'a str,
    pub fingerprint: &'a str,
    pub armored_key: &'a str,
    pub passphrase: Option<&'a str>,
    pub created_at: &'a str,
    pub updated_at: &'a str,
}

const KEY_LIST_COLUMNS: &str = "SELECT id,
                label,
                key_type,
                fingerprint,
                armored_key,
                CASE
                    WHEN passphrase IS NULL OR TRIM(passphrase) = '' THEN 0
                    ELSE 1
                END AS has_passphrase,
                created_at,
                updated_at
         FROM pgp_keys";

/// Every address the person can send from: email accounts and aliases.
pub async fn sender_addresses<'e, E>(executor: E) -> Result<Vec<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar::<_, String>(
        "SELECT email FROM accounts WHERE kind = 'email'
         UNION SELECT email FROM account_aliases ORDER BY 1",
    )
    .fetch_all(executor)
    .await
}

/// `(setting key, key id)` of every default signing key.
pub async fn default_key_settings<'e, E>(executor: E) -> Result<Vec<(String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, (String, String)>(
        "SELECT key, value FROM app_settings WHERE key LIKE 'pgp.default_key.%' ORDER BY key",
    )
    .fetch_all(executor)
    .await
}

pub async fn clear_default_key<'e, E>(executor: E, setting: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("DELETE FROM app_settings WHERE key = ?")
        .bind(setting)
        .execute(executor)
        .await?;
    Ok(())
}

/// The key id stored under the setting, if any.
pub async fn default_key_id<'e, E>(
    executor: E,
    setting: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar::<_, String>("SELECT value FROM app_settings WHERE key = ?")
        .bind(setting)
        .fetch_optional(executor)
        .await
}

/// Set the default only if the private key still exists, so a delete racing
/// the caller's check cannot leave a dangling default. Rows written.
pub async fn store_default_key<'e, E>(
    executor: E,
    setting: &str,
    key_id: &str,
    now: &str,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at)
         SELECT ?, id, ? FROM pgp_keys WHERE id = ? AND key_type = 'private'
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(setting)
    .bind(now)
    .bind(key_id)
    .execute(executor)
    .await?
    .rows_affected())
}

pub async fn armored_key<'e, E>(executor: E, key_id: &str) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar::<_, String>("SELECT armored_key FROM pgp_keys WHERE id = ?")
        .bind(key_id)
        .fetch_optional(executor)
        .await
}

/// Delete a key; rows removed.
pub async fn delete_key(conn: &mut SqliteConnection, key_id: &str) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM pgp_keys WHERE id = ?")
        .bind(key_id)
        .execute(conn)
        .await?
        .rows_affected())
}

/// Drop every default signing key that points at the key.
pub async fn clear_defaults_pointing_at(
    conn: &mut SqliteConnection,
    key_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM app_settings WHERE key LIKE 'pgp.default_key.%' AND value = ?")
        .bind(key_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Public and private keys, by id.
pub async fn verification_keys<'e, E>(executor: E) -> Result<Vec<PgpKeySecretRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpKeySecretRow>(
        "SELECT id, key_type, armored_key, passphrase
         FROM pgp_keys WHERE key_type IN ('public', 'private') ORDER BY id",
    )
    .fetch_all(executor)
    .await
}

/// Private keys, by id.
pub async fn private_keys_by_id<'e, E>(executor: E) -> Result<Vec<PgpKeySecretRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpKeySecretRow>(
        "SELECT id, key_type, armored_key, passphrase
         FROM pgp_keys WHERE key_type = 'private' ORDER BY id",
    )
    .fetch_all(executor)
    .await
}

/// Private keys, newest first.
pub async fn private_keys_newest_first<'e, E>(
    executor: E,
) -> Result<Vec<PgpKeySecretRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpKeySecretRow>(
        "SELECT id, key_type, armored_key, passphrase
         FROM pgp_keys
         WHERE key_type = 'private'
         ORDER BY created_at DESC",
    )
    .fetch_all(executor)
    .await
}

/// One private key.
pub async fn private_key<'e, E>(
    executor: E,
    key_id: &str,
) -> Result<Option<PgpKeySecretRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpKeySecretRow>(
        "SELECT id, key_type, armored_key, passphrase
         FROM pgp_keys
         WHERE id = ? AND key_type = 'private'
         LIMIT 1",
    )
    .bind(key_id)
    .fetch_optional(executor)
    .await
}

pub async fn list_keys<'e, E>(executor: E) -> Result<Vec<PgpKeyRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpKeyRow>(&format!(
        "{KEY_LIST_COLUMNS}
         ORDER BY created_at DESC"
    ))
    .fetch_all(executor)
    .await
}

pub async fn key_by_fingerprint<'e, E>(
    executor: E,
    fingerprint: &str,
) -> Result<Option<PgpKeyRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpKeyRow>(&format!(
        "{KEY_LIST_COLUMNS}
         WHERE fingerprint = ?
         LIMIT 1"
    ))
    .bind(fingerprint)
    .fetch_optional(executor)
    .await
}

pub async fn key_type_by_id<'e, E>(executor: E, key_id: &str) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar::<_, String>(
        "SELECT key_type
         FROM pgp_keys
         WHERE id = ?
         LIMIT 1",
    )
    .bind(key_id)
    .fetch_optional(executor)
    .await
}

/// The private keys among `key_ids`; callers pass a non-empty list.
pub async fn private_key_material<'e, E>(
    executor: E,
    key_ids: &[String],
) -> Result<Vec<PgpKeyMaterialRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT id, armored_key
         FROM pgp_keys
         WHERE key_type = 'private' AND id IN (",
    );
    let mut separated = query.separated(", ");
    for key_id in key_ids {
        separated.push_bind(key_id);
    }
    separated.push_unseparated(")");

    query
        .build_query_as::<PgpKeyMaterialRow>()
        .fetch_all(executor)
        .await
}

/// Insert a key unless its fingerprint is already stored; rows inserted.
pub async fn insert_key_ignoring_duplicates<'e, E>(
    executor: E,
    key: &NewPgpKey<'_>,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query(
        "INSERT OR IGNORE INTO pgp_keys (id, label, key_type, fingerprint, armored_key, passphrase, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(key.id)
    .bind(key.label)
    .bind(key.key_type)
    .bind(key.fingerprint)
    .bind(key.armored_key)
    .bind(key.passphrase)
    .bind(key.created_at)
    .bind(key.updated_at)
    .execute(executor)
    .await?
    .rows_affected())
}

/// Every stored key with its secrets, for splitting legacy keyrings.
pub async fn stored_keys<'e, E>(executor: E) -> Result<Vec<PgpStoredKeyRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpStoredKeyRow>(
        "SELECT id, label, key_type, armored_key, passphrase, created_at FROM pgp_keys",
    )
    .fetch_all(executor)
    .await
}

/// Remove a redundant row left by an earlier re-import of the same key.
pub async fn delete_duplicate_key(
    conn: &mut SqliteConnection,
    fingerprint: &str,
    key_type: &str,
    keep_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM pgp_keys WHERE fingerprint = ? AND key_type = ? AND id <> ?")
        .bind(fingerprint)
        .bind(key_type)
        .bind(keep_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Replace a row's label, fingerprint and armored key.
pub async fn replace_key_certificate(
    conn: &mut SqliteConnection,
    key_id: &str,
    label: &str,
    fingerprint: &str,
    armored_key: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE pgp_keys
             SET label = ?, fingerprint = ?, armored_key = ?, updated_at = ?
             WHERE id = ?",
    )
    .bind(label)
    .bind(fingerprint)
    .bind(armored_key)
    .bind(now)
    .bind(key_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Insert a certificate split off a keyring row.
pub async fn insert_split_key(
    conn: &mut SqliteConnection,
    key: &NewPgpKey<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR IGNORE INTO pgp_keys
                 (id, label, key_type, fingerprint, armored_key, passphrase, created_at, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(key.id)
    .bind(key.label)
    .bind(key.key_type)
    .bind(key.fingerprint)
    .bind(key.armored_key)
    .bind(key.passphrase)
    .bind(key.created_at)
    .bind(key.updated_at)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn fingerprint_rows<'e, E>(executor: E) -> Result<Vec<PgpFingerprintRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, PgpFingerprintRow>(
        "SELECT id, key_type, fingerprint, armored_key FROM pgp_keys",
    )
    .fetch_all(executor)
    .await
}

/// Set a row's fingerprint; ignored when another row already holds it.
pub async fn set_fingerprint_ignoring_duplicates<'e, E>(
    executor: E,
    key_id: &str,
    fingerprint: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE OR IGNORE pgp_keys SET fingerprint = ? WHERE id = ?")
        .bind(fingerprint)
        .bind(key_id)
        .execute(executor)
        .await?;
    Ok(())
}

/// Rows whose key or passphrase is not yet stored encrypted.
pub async fn legacy_plaintext_rows<'e, E>(executor: E) -> Result<Vec<LegacyPgpKeyRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, LegacyPgpKeyRow>(
        "SELECT id, armored_key, passphrase
         FROM pgp_keys
         WHERE (armored_key NOT LIKE 'enc:v1:%' AND armored_key NOT LIKE 'enc:v2:%')
            OR (passphrase IS NOT NULL
                AND passphrase NOT LIKE 'enc:v1:%' AND passphrase NOT LIKE 'enc:v2:%')",
    )
    .fetch_all(executor)
    .await
}

pub async fn set_secrets<'e, E>(
    executor: E,
    key_id: &str,
    armored_key: &str,
    passphrase: Option<&str>,
    now: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE pgp_keys SET armored_key = ?, passphrase = ?, updated_at = ? WHERE id = ?")
        .bind(armored_key)
        .bind(passphrase)
        .bind(now)
        .bind(key_id)
        .execute(executor)
        .await?;
    Ok(())
}

/// Whether any private key is stored.
pub async fn has_private_key<'e, E>(executor: E) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let count: i64 = sqlx::query_scalar("SELECT COUNT(1) FROM pgp_keys WHERE key_type = 'private'")
        .fetch_one(executor)
        .await?;
    Ok(count > 0)
}
