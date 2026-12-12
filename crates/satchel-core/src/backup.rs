//! Restore preparation and crash recovery, independent of the app runtime.
//!
//! Only a fully validated database is published. Secrets are rewrapped under
//! the destination profile's key before publication, so restoring one profile
//! never replaces a shared operating-system key used by another profile. Only
//! a profile whose key is lost takes over the backup's key, with the swap.

use std::{
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    Executor, SqlitePool,
};

use crate::{
    db::{MASTER_KEY_FILES, RESTORE_PENDING_SUFFIX},
    utils::{
        crypto::{self, KeyEntries, KeyRollback, LiveKey},
        master_key_guard::{self, context, ProtectedColumn, PROTECTED_COLUMNS},
    },
};

pub mod publication;

const READY: &str = "satchel.restore-ready.json";
const APPLYING: &str = "satchel.restore-applying.json";
/// Outlives an adopting restore until a later start has seen its key persist.
const KEY_CHECK: &str = "satchel.restore-key-check.json";
const PREVIOUS_STAGING: &str = ".satchel.restore-previous";
const DATABASE: &str = "satchel.db";
/// Prefix of the directory that keeps the profile a restore displaced.
const REPLACED_PREFIX: &str = "satchel.db.replaced-";
const APPLY_INCOMING_CUTOFF: &str = include_str!("backup/apply_incoming_cutoff.sql");
const PROFILE_FILES: &[&str] = &[
    DATABASE,
    "satchel.db-wal",
    "satchel.db-shm",
    "satchel.db-journal",
];
/// Removed ahead of the swap; a rollback moves their copies back.
const RESTORED_SIDECARS: &[&str] = &["satchel.db-wal", "satchel.db-journal"];
/// Written beside `satchel.db` in a backup directory. Purely descriptive: the
/// authoritative schema version is the one inside the database, so a backup
/// from before this file existed still restores.
pub const BACKUP_MANIFEST: &str = "manifest.json";

/// What a backup says about itself, for listing it without opening it.
///
/// The counts are taken once, while the backup is being written. Reading them
/// back out of the database would mean opening every listed file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core//backup/"))]
pub struct BackupManifest {
    pub schema_version: i64,
    pub app_version: String,
    pub created_at: String,
    #[serde(default)]
    pub account_count: i64,
    #[serde(default)]
    pub message_count: i64,
    /// Whether the search index matched the message rows when the backup was
    /// written. `None` in a manifest from before this field — unknown is not
    /// the same as broken.
    #[serde(default)]
    pub search_index_ok: Option<bool>,
}

#[derive(Serialize, Deserialize)]
struct RestoreManifest {
    database_hash: String,
    key_hash: Option<String>,
    previous: Option<String>,
    #[serde(default)]
    replay_protection: ReplayProtection,
    #[serde(default)]
    activation_cutoff: Option<String>,
    /// Keychain account holding the key behind `key_hash`, which becomes the
    /// profile's with the swap.
    #[serde(default)]
    staged_key: Option<String>,
    /// Written before that key replaces anything, to undo it with the database.
    #[serde(default)]
    key_rollback: Option<KeyRollback>,
    /// The staged database this manifest selects; `None` in older stagings.
    #[serde(default)]
    pending: Option<String>,
    /// Cancelled mid-recovery: never apply, only finish the key rollback.
    #[serde(default)]
    cancelled: bool,
}

#[derive(Serialize, Deserialize)]
struct AdoptedKey {
    staged_key: String,
    key_hash: String,
    install: KeyRollback,
    /// The process that last wrote the profile entry.
    session: String,
}

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ReplayProtection {
    #[default]
    Legacy,
    Prepared,
    // The original hash was verified and the old sidecars were removed.
    // SQLite may have changed the hash or left a hot journal since then.
    RecoveringInstalled,
}

fn key_hash(key: &[u8; 32]) -> String {
    crate::utils::hex::lower_hex(&Sha256::digest(key))
}

fn file_hash(path: &Path) -> Result<String, String> {
    let mut input = File::open(path).map_err(|e| e.to_string())?;
    let mut digest = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = input.read(&mut buffer).map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(crate::utils::hex::lower_hex(&digest.finalize()))
}

fn sync_directory(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().ok_or("missing restore directory")?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
    temporary
        .write_all(bytes)
        .and_then(|_| temporary.as_file().sync_all())
        .map_err(|e| e.to_string())?;
    temporary.persist(path).map_err(|e| e.to_string())?;
    sync_directory(parent)
}

fn write_manifest(path: &Path, manifest: &RestoreManifest) -> Result<(), String> {
    atomic_write(
        path,
        &serde_json::to_vec(manifest).map_err(|e| e.to_string())?,
    )
}

fn read_manifest(path: &Path) -> Result<RestoreManifest, String> {
    serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

pub fn write_backup_manifest(directory: &Path, manifest: &BackupManifest) -> Result<(), String> {
    atomic_write(
        &directory.join(BACKUP_MANIFEST),
        &serde_json::to_vec_pretty(manifest).map_err(|e| e.to_string())?,
    )
}

/// A backup written before manifests existed simply has none.
pub fn read_backup_manifest(directory: &Path) -> Option<BackupManifest> {
    let bytes = fs::read(directory.join(BACKUP_MANIFEST)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Highest migration version recorded in a database file.
///
/// A file without `_sqlx_migrations` reports 0 rather than failing: an empty or
/// foreign database is the integrity check's business, not this one's.
pub async fn schema_version(pool: &SqlitePool) -> Result<i64, String> {
    let table: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    if table == 0 {
        return Ok(0);
    }
    sqlx::query_scalar("SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations")
        .fetch_one(pool)
        .await
        .map_err(|e| e.to_string())
}

fn schema_too_new(backup: i64, app: i64) -> String {
    serde_json::json!({
        "key": "backend.errors.restoreSchemaTooNew",
        "params": { "backupSchema": backup, "appSchema": app },
    })
    .to_string()
}

/// A restore the user can still see and cancel.
pub fn restore_pending(profile: &Path) -> bool {
    let applying = profile.join(APPLYING);
    if applying.is_file() {
        return !read_manifest(&applying).is_ok_and(|manifest| manifest.cancelled);
    }
    profile.join(READY).is_file()
}

/// Whether startup has a restore to apply or to recover.
pub(crate) fn restore_staged(profile: &Path) -> bool {
    profile.join(READY).is_file() || profile.join(APPLYING).is_file()
}

pub fn recovery_in_progress(profile: &Path) -> bool {
    profile.join(APPLYING).exists()
}

/// Keychain accounts holding a restored key that may not be the profile's yet.
pub(crate) fn pending_recovery_accounts(profile: &Path) -> Vec<String> {
    let staged = [READY, APPLYING]
        .into_iter()
        .filter_map(|name| read_manifest(&profile.join(name)).ok()?.staged_key);
    let adopted = fs::read(profile.join(KEY_CHECK))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<AdoptedKey>(&bytes).ok())
        .map(|adopted| adopted.staged_key);
    let mut accounts: Vec<String> = staged.chain(adopted).collect();
    accounts.dedup();
    accounts
}

/// Whether applying the staged restore needs an entry the system has to ask about.
fn restore_awaits_keychain(
    profile: &Path,
    entries: &dyn KeyEntries,
    live: &dyn Fn() -> Result<[u8; 32], String>,
) -> bool {
    let asks = |error: String| crate::utils::keychain_gate::is_keychain_access_error(&error);
    restore_staged(profile)
        && (live().err().is_some_and(asks)
            || pending_recovery_accounts(profile)
                .iter()
                .any(|account| entries.read(account).err().is_some_and(asks)))
}

/// Whether this start may swap in a staged restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StagedRestore {
    Apply,
    /// The user declined, or has not been asked yet: the live database stays.
    Defer,
}

/// Has `ask` explain and agree until the staged restore can read its keys.
/// Declining defers it: the staging and its key stay for later.
pub fn consent_for_restore(
    profile: &Path,
    entries: &dyn KeyEntries,
    live: &dyn Fn() -> Result<[u8; 32], String>,
    ask: &mut dyn FnMut() -> bool,
    consent: &dyn Fn(),
) -> StagedRestore {
    while restore_awaits_keychain(profile, entries, live) {
        if !ask() {
            return StagedRestore::Defer;
        }
        consent();
    }
    StagedRestore::Apply
}

/// Whether an unfinished recovery still owns the live database. It does not if
/// the swap never happened and no sidecar is left to move back.
pub fn blocks_open(profile: &Path) -> bool {
    let path = profile.join(APPLYING);
    if !path.exists() {
        return false;
    }
    let Ok(manifest) = read_manifest(&path) else {
        return true;
    };
    !manifest.cancelled && !live_database_is_complete(profile, &manifest).unwrap_or(false)
}

fn live_database_is_complete(profile: &Path, manifest: &RestoreManifest) -> Result<bool, String> {
    if manifest.replay_protection == ReplayProtection::RecoveringInstalled
        || !pending_path(profile, manifest)?
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Ok(false);
    }
    let previous = recovery_dir(profile, manifest)?;
    for name in RESTORED_SIDECARS {
        if previous
            .join(name)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn pending_prefix() -> String {
    format!("{DATABASE}{RESTORE_PENDING_SUFFIX}")
}

fn pending_path(profile: &Path, manifest: &RestoreManifest) -> Result<PathBuf, String> {
    let name = manifest.pending.clone().unwrap_or_else(pending_prefix);
    if !name.starts_with(&pending_prefix()) || name.contains(['/', '\\']) {
        return Err("invalid restore staging path".into());
    }
    Ok(profile.join(name))
}

/// The database file of the published staging.
pub fn staged_database(profile: &Path) -> Option<PathBuf> {
    pending_path(profile, &read_manifest(&profile.join(READY)).ok()?).ok()
}

fn recovery_dir(profile: &Path, manifest: &RestoreManifest) -> Result<PathBuf, String> {
    let previous = manifest
        .previous
        .as_deref()
        .ok_or("missing restore recovery path")?;
    if !previous.starts_with(REPLACED_PREFIX) || previous.contains(['/', '\\']) {
        return Err("invalid restore recovery path".into());
    }
    Ok(profile.join(previous))
}

fn remove_if_present(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// When a displaced-profile directory was made, if `name` is one Satchel
/// created: `satchel.db.replaced-<uuid>` (older builds, dated by mtime) or
/// `satchel.db.replaced-<YYYYMMDDTHHMMSSZ>-<8 hex>` (dated by its name).
fn displaced_profile_time(
    name: &str,
    modified: std::time::SystemTime,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let suffix = name.strip_prefix(REPLACED_PREFIX)?;
    // Only the exact spelling Satchel wrote: it must format back to the input.
    if uuid::Uuid::try_parse(suffix).is_ok_and(|id| id.hyphenated().to_string() == suffix) {
        return Some(modified.into());
    }
    let (stamp, tail) = suffix.split_once('-')?;
    if tail.len() != 8 || !tail.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let made = chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%SZ").ok()?;
    (made.format("%Y%m%dT%H%M%SZ").to_string() == stamp).then(|| made.and_utc())
}

/// Removes displaced profiles older than `max_age`, always keeping the newest.
/// Only directories Satchel named itself qualify. Skipped while a restore is
/// recovering: its manifest may still name one.
pub fn prune_replaced_profiles(
    profile: &Path,
    now: std::time::SystemTime,
    max_age: std::time::Duration,
) -> usize {
    if recovery_in_progress(profile) {
        return 0;
    }
    let Ok(entries) = fs::read_dir(profile) else {
        return 0;
    };
    let now: chrono::DateTime<chrono::Utc> = now.into();
    let mut copies: Vec<_> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            let made = displaced_profile_time(&entry.file_name().to_string_lossy(), modified)?;
            Some((made, entry.path()))
        })
        .collect();
    copies.sort_by_key(|copy| std::cmp::Reverse(copy.0));
    let mut removed = 0;
    for (made, path) in copies.into_iter().skip(1) {
        if now
            .signed_duration_since(made)
            .to_std()
            .is_ok_and(|age| age > max_age)
        {
            match fs::remove_dir_all(&path) {
                Ok(()) => removed += 1,
                Err(error) => {
                    tracing::warn!(%error, path = %path.display(), "could not remove an old displaced profile")
                }
            }
        }
    }
    removed
}

/// The keychain account of the currently published staging, if it has one.
fn staged_key_account(profile: &Path) -> Option<String> {
    read_manifest(&profile.join(READY)).ok()?.staged_key
}

pub fn cancel_restore(profile: &Path) -> Result<(), String> {
    cancel_restore_with(profile, &crypto::OsKeyEntries)
}

pub fn cancel_restore_with(profile: &Path, entries: &dyn KeyEntries) -> Result<(), String> {
    let applying = profile.join(APPLYING);
    if !applying.exists() {
        return remove_staging(profile, staged_key_account(profile), entries);
    }
    if blocks_open(profile) {
        return Err("backend.errors.restoreRecoveryInProgress".into());
    }
    let mut manifest = read_manifest(&applying)?;
    // Recorded first: without its staging file the swap would read as done.
    manifest.cancelled = true;
    write_manifest(&applying, &manifest)?;
    if let Err(error) = finish_cancel(profile, &manifest, entries) {
        tracing::warn!(%error, "cancelled restore not cleaned up; retried on the next start");
    }
    Ok(())
}

fn remove_staging(
    profile: &Path,
    staged_key: Option<String>,
    entries: &dyn KeyEntries,
) -> Result<(), String> {
    remove_if_present(&profile.join(READY))?;
    for entry in fs::read_dir(profile).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if entry
            .file_name()
            .to_string_lossy()
            .starts_with(&pending_prefix())
        {
            remove_if_present(&entry.path())?;
        }
    }
    for name in MASTER_KEY_FILES {
        remove_if_present(&profile.join(format!("{name}{RESTORE_PENDING_SUFFIX}")))?;
    }
    if let Some(account) = staged_key {
        crypto::discard_restore_key(entries, &account);
    }
    sync_directory(profile)
}

fn roll_back_keys(
    profile: &Path,
    manifest: &RestoreManifest,
    entries: &dyn KeyEntries,
) -> Result<(), String> {
    if let Some(rollback) = &manifest.key_rollback {
        let _lock = crypto::lock_profile_keys(profile)?;
        crypto::roll_back_key_install(entries, rollback)?;
    }
    Ok(())
}

/// Ends a rollback: the recovery manifest goes, then the redundant copy.
fn close_rollback(profile: &Path, manifest: &RestoreManifest) -> Result<(), String> {
    remove_if_present(&profile.join(APPLYING))?;
    sync_directory(profile)?;
    if let Ok(previous) = recovery_dir(profile, manifest) {
        discard_recovery_copy(&previous);
    }
    Ok(())
}

fn finish_cancel(
    profile: &Path,
    manifest: &RestoreManifest,
    entries: &dyn KeyEntries,
) -> Result<(), String> {
    remove_staging(profile, manifest.staged_key.clone(), entries)?;
    roll_back_keys(profile, manifest, entries)?;
    close_rollback(profile, manifest)
}

/// Convert every protected column. Missing columns are allowed for older
/// backups; malformed ciphertext or missing keys abort the whole transaction.
async fn rewrap_secrets(
    pool: &SqlitePool,
    source_keys: &[[u8; 32]],
    target: Option<&[u8; 32]>,
) -> Result<bool, String> {
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    let mut protected = false;
    for ProtectedColumn {
        table,
        id_column,
        column,
    } in PROTECTED_COLUMNS
    {
        let exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name = ?")
                .bind(table)
                .bind(column)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        if exists == 0 {
            if table == "accounts" {
                return Err("backend.errors.restoreDatabaseInvalid".into());
            }
            continue;
        }
        let rows = sqlx::query_as::<_, (i64, String, String)>(&format!(
            "SELECT rowid, CAST({id_column} AS TEXT), {column} FROM {table}
             WHERE {column} LIKE 'enc:v1:%' OR {column} LIKE 'enc:v2:%'"
        ))
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
        for (rowid, row_id, value) in rows {
            protected = true;
            let target = target.ok_or("backend.errors.restoreKeyUnavailable")?;
            let plain = std::iter::once(target)
                .chain(source_keys.iter())
                .find_map(|key| {
                    crypto::decrypt_with_key(&value, key, context(column, &row_id)).ok()
                })
                .ok_or("backend.errors.restoreKeyMismatch")?;
            let encrypted =
                crypto::encrypt_aead_with_key(&plain, target, context(column, &row_id))?;
            sqlx::query(&format!("UPDATE {table} SET {column} = ? WHERE rowid = ?"))
                .bind(encrypted)
                .bind(rowid)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    // The fingerprint follows the secrets: copied from the source it would
    // describe a key this profile never held and lock the restored accounts.
    match target {
        Some(target) => master_key_guard::write_check(&mut tx, target).await,
        None => sqlx::query("DELETE FROM app_settings WHERE key = ?")
            .bind(master_key_guard::KEY_CHECK_SETTING)
            .execute(&mut *tx)
            .await
            .map(|_| ()),
    }
    .map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(protected)
}

/// An expired sign-in can never be completed; it is the only protected row a
/// restore drops, so a stale one cannot fail the whole mailbox.
async fn drop_expired_sign_ins(pool: &SqlitePool) -> Result<(), String> {
    sqlx::query("DELETE FROM oauth_flow_sessions WHERE datetime(expires_at) <= datetime('now')")
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The key the restored database is sealed under.
#[derive(Clone, Copy)]
enum Seal<'a> {
    /// The profile's working key, or `None` while it cannot be read.
    Active(Option<&'a [u8; 32]>),
    /// The profile's key is lost: the backup's own takes over.
    Adopt,
}

/// Stages a restore re-sealed under the profile's working key.
pub async fn stage_restore(
    profile: &Path,
    source: &Path,
    source_keys: &[[u8; 32]],
    target_key: Option<&[u8; 32]>,
) -> Result<(), String> {
    stage_restore_with(
        profile,
        source,
        source_keys,
        target_key,
        &crypto::OsKeyEntries,
    )
    .await
}

pub async fn stage_restore_with(
    profile: &Path,
    source: &Path,
    source_keys: &[[u8; 32]],
    target_key: Option<&[u8; 32]>,
    entries: &dyn KeyEntries,
) -> Result<(), String> {
    stage(
        profile,
        source,
        source_keys,
        Seal::Active(target_key),
        entries,
    )
    .await
}

/// Stages a restore for a profile whose key is lost. The key out of
/// `source_keys` that opens the backup waits in the keychain and becomes the
/// profile's when the database is swapped; nothing live changes before that.
pub async fn stage_restore_adopting_key(
    profile: &Path,
    source: &Path,
    source_keys: &[[u8; 32]],
    entries: &dyn KeyEntries,
) -> Result<(), String> {
    stage(profile, source, source_keys, Seal::Adopt, entries).await
}

/// The carried key that by itself opens every secret in the backup, or `None`
/// if there are none. A matching fingerprint alone proves nothing.
async fn adoptable_key(
    pool: &SqlitePool,
    source_keys: &[[u8; 32]],
) -> Result<Option<[u8; 32]>, String> {
    let mut conn = pool.acquire().await.map_err(|e| e.to_string())?;
    let evidence = master_key_guard::evidence_full(&mut conn)
        .await
        .map_err(|e| e.to_string())?;
    if evidence.samples.is_empty() {
        return Ok(None);
    }
    source_keys
        .iter()
        .find(|key| evidence.is_fully_opened_by(key))
        .copied()
        .map(Some)
        .ok_or_else(|| "backend.errors.restoreKeyMismatch".to_string())
}

async fn stage(
    profile: &Path,
    source: &Path,
    source_keys: &[[u8; 32]],
    seal: Seal<'_>,
    entries: &dyn KeyEntries,
) -> Result<(), String> {
    fs::create_dir_all(profile).map_err(|e| e.to_string())?;
    if profile.join(APPLYING).exists() {
        return Err("backend.errors.restoreRecoveryInProgress".into());
    }
    let temporary = tempfile::NamedTempFile::new_in(profile).map_err(|e| e.to_string())?;
    // VACUUM INTO also makes imports from an open SQLite file WAL-consistent.
    // It is allowed to renumber the rowids of `messages` (no explicit INTEGER
    // PRIMARY KEY). The search indexes and projection use those rowids.
    let source_pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(SqliteConnectOptions::new().filename(source).read_only(true))
        .await
        .map_err(|e| e.to_string())?;
    let snapshot = sqlx::query("VACUUM INTO ?")
        .bind(temporary.path().to_string_lossy().as_ref())
        .execute(&source_pool)
        .await
        .map_err(|e| e.to_string());
    source_pool.close().await;
    snapshot?;
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(temporary.path())
                .journal_mode(SqliteJournalMode::Delete),
        )
        .await
        .map_err(|e| e.to_string())?;
    let result = async {
        let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&pool)
            .await
            .map_err(|e| e.to_string())?;
        if integrity != "ok" {
            return Err("backend.errors.restoreDatabaseInvalid".into());
        }
        // Downgrades are the dangerous direction: `set_ignore_missing(true)`
        // accepts unknown `_sqlx_migrations` rows, so a newer schema would run
        // under older code and only fail at the first trigger or constraint it
        // does not know about.
        let backup_schema = schema_version(&pool).await?;
        let app_schema = crate::db::latest_migration_version();
        if backup_schema == 0 {
            return Err("backend.errors.restoreDatabaseInvalid".into());
        }
        if backup_schema > app_schema {
            return Err(schema_too_new(backup_schema, app_schema));
        }
        // Inspect the source schema before migrating it. In particular, a
        // claimed send predating submission_started_at has an unknown outcome.
        suppress_copied_work(&pool, None).await.map_err(|error| {
            tracing::warn!(%error, "restore work could not be held");
            "backend.errors.restoreDatabaseInvalid".to_string()
        })?;
        // Use the startup migrator, including its checksum and dirty-version
        // checks. This private copy needs neither a migration lock nor WAL.
        if let Err(error) = crate::db::run_migrations(&pool).await {
            tracing::warn!(%error, "restore database could not be migrated");
            return Err("backend.errors.restoreDatabaseInvalid".into());
        }
        for statement in [
            "SELECT id, provider, is_active FROM accounts LIMIT 0",
            "SELECT key, value, updated_at FROM app_settings LIMIT 0",
            "SELECT id, account_id, uidvalidity FROM folders LIMIT 0",
            "SELECT id, account_id, workflow_state FROM threads LIMIT 0",
            "SELECT id, account_id, folder_id, thread_id, original_source FROM messages LIMIT 0",
            "SELECT rowid FROM messages_fts LIMIT 0",
            "SELECT message_rowid, message_id, thread_id, account_id, date FROM message_search_projection LIMIT 0",
            "SELECT rowid FROM message_cc_fts LIMIT 0",
        ] {
            if let Err(error) = sqlx::query(statement).execute(&pool).await {
                tracing::warn!(%error, "restore database schema is incomplete");
                return Err("backend.errors.restoreDatabaseInvalid".into());
            }
        }
        // Older backups can still be waiting for migration 0076's Cc backfill.
        // Complete it in one pass before judging index coverage. This private
        // snapshot has no concurrent writers that need a turn between blocks.
        use crate::db::data_repairs::{run_repair, CC_INDEX};
        run_repair(&pool, &CC_INDEX, i64::MAX, None, |_| {})
            .await
            .map_err(|err| err.to_string())?;
        if !crate::db::message_index_intact(&pool)
            .await
            .map_err(|err| err.to_string())?
        {
            return Err("backend.errors.restoreSearchIndexInvalid".into());
        }
        drop_expired_sign_ins(&pool).await?;
        let target_key = match seal {
            Seal::Active(key) => key.copied(),
            Seal::Adopt => adoptable_key(&pool, source_keys).await?,
        };
        let protected = rewrap_secrets(&pool, source_keys, target_key.as_ref()).await?;
        Ok((protected, target_key))
    }
    .await;
    pool.close().await;
    let (protected, target_key) = result?;
    temporary.as_file().sync_all().map_err(|e| e.to_string())?;
    let mut manifest = RestoreManifest {
        database_hash: file_hash(temporary.path())?,
        key_hash: if protected {
            target_key.as_ref().map(key_hash)
        } else {
            None
        },
        previous: None,
        replay_protection: ReplayProtection::Prepared,
        activation_cutoff: None,
        staged_key: None,
        key_rollback: None,
        pending: None,
        cancelled: false,
    };
    // Database and key share an id; the manifest that selects them goes last.
    let id = uuid::Uuid::new_v4().simple().to_string();
    let name = format!("{}-{id}", pending_prefix());
    manifest.pending = Some(name.clone());
    let superseded = (staged_database(profile), staged_key_account(profile));
    if let (Seal::Adopt, Some(key)) = (seal, &target_key) {
        manifest.staged_key = Some(crypto::stage_restore_key(entries, profile, &id, key)?);
    }
    let published = (|| {
        temporary
            .persist(profile.join(&name))
            .map_err(|e| e.to_string())?;
        sync_directory(profile)?;
        write_manifest(&profile.join(READY), &manifest)
    })();
    // Drop whichever pair the manifest does not select.
    let selected = read_manifest(&profile.join(READY))
        .is_ok_and(|current| current.pending.as_ref() == Some(&name));
    let (database, key) = if selected {
        superseded
    } else {
        (Some(profile.join(&name)), manifest.staged_key)
    };
    if let Some(database) = database {
        if let Err(error) = remove_if_present(&database) {
            tracing::warn!(%error, "unused restore staging not removed");
        }
    }
    if let Some(account) = key {
        crypto::discard_restore_key(entries, &account);
    }
    published
}

/// Also used before opening an interrupted restore, whose snapshot may
/// predate the current schema.
async fn hold_copied_work(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) -> Result<(), sqlx::Error> {
    let (submission_marker, draft_schedules, pending_folder, confirmed_task_delete):
        (bool, bool, bool, bool) = sqlx::query_as(
        "SELECT
            EXISTS (SELECT 1 FROM pragma_table_info('sync_queue') WHERE name = 'submission_started_at'),
            EXISTS (SELECT 1 FROM pragma_table_info('messages') WHERE name = 'scheduled_for'),
            EXISTS (SELECT 1 FROM pragma_table_info('messages') WHERE name = 'pending_folder_id'),
            EXISTS (SELECT 1 FROM pragma_table_info('tasks') WHERE name = 'delete_confirmed_at')",
    )
    .fetch_one(&mut **tx)
    .await?;
    let tables: std::collections::HashSet<String> =
        sqlx::query_scalar("SELECT name FROM sqlite_schema WHERE type = 'table'")
            .fetch_all(&mut **tx)
            .await?
            .into_iter()
            .collect();
    let (has_providers, has_account_cursors, has_folder_identity, has_thread_markers):
        (bool, bool, bool, bool) = sqlx::query_as(
        "SELECT
            (SELECT COUNT(*) = 2 FROM pragma_table_info('accounts') WHERE name IN ('id', 'provider')),
            EXISTS (SELECT 1 FROM pragma_table_info('accounts') WHERE name = 'sync_state'),
            (SELECT COUNT(*) = 4 FROM pragma_table_info('folders')
             WHERE name IN ('account_id', 'full_path', 'remote_id', 'uidvalidity')),
            (SELECT COUNT(*) = 2 FROM pragma_table_info('threads')
             WHERE name IN ('account_id', 'remote_workflow_marker'))",
    )
    .fetch_one(&mut **tx)
    .await?;
    let hold_sends = include_str!("backup/hold_sends.sql");
    let legacy_hold_sends;
    let hold_sends = if submission_marker {
        hold_sends
    } else {
        legacy_hold_sends =
            hold_sends.replace("submission_started_at IS NOT NULL", "status = 'sending'");
        &legacy_hold_sends
    };
    let hold_tasks = include_str!("backup/hold_task_writes.sql");
    let legacy_hold_tasks;
    let hold_tasks = if confirmed_task_delete {
        hold_tasks
    } else {
        legacy_hold_tasks = hold_tasks.replace("delete_confirmed_at IS NULL", "1");
        &legacy_hold_tasks
    };
    for (present, statement) in [
        (
            true,
            include_str!("db/migrations/0198_restore_queue_failures.sql"),
        ),
        (true, include_str!("backup/preserve_queue_failures.sql")),
        (true, hold_sends),
        (true, include_str!("backup/hold_sent_copies.sql")),
        (
            true,
            include_str!("db/migrations/0310_restore_work_quarantine.sql"),
        ),
        (
            has_providers && has_account_cursors,
            include_str!("backup/reset_outlook_delete_cursors.sql"),
        ),
        (
            has_providers && has_folder_identity,
            include_str!("db/folders/invalidate_legacy_imap_rename.sql"),
        ),
        (true, include_str!("backup/archive_sync_actions.sql")),
        (
            has_providers && has_thread_markers,
            include_str!("backup/release_snooze_ownership.sql"),
        ),
        (
            tables.contains("workflow_marker_observations"),
            include_str!("backup/reset_marker_observations.sql"),
        ),
        (
            tables.contains("discarded_gmail_workflow_marker_refs"),
            "DELETE FROM discarded_gmail_workflow_marker_refs;",
        ),
        (
            draft_schedules,
            include_str!("backup/clear_draft_schedules.sql"),
        ),
        (
            pending_folder,
            include_str!("backup/release_mail_projections.sql"),
        ),
        (
            tables.contains("sender_sweep_rules"),
            include_str!("backup/hold_sender_sweep_rules.sql"),
        ),
        (
            tables.contains("mail_action_receipts"),
            include_str!("backup/hold_mail_action_receipts.sql"),
        ),
        (
            tables.contains("mail_merge_jobs"),
            include_str!("backup/pause_mail_merge.sql"),
        ),
        (
            tables.contains("ingest_effects"),
            include_str!("backup/skip_ingest_rules.sql"),
        ),
        (
            tables.contains("notification_outbox"),
            include_str!("backup/clear_notification_intents.sql"),
        ),
        (
            tables.contains("webhook_deliveries"),
            include_str!("backup/hold_webhook_deliveries.sql"),
        ),
        (
            tables.contains("calendar_series_splits"),
            include_str!("backup/hold_calendar_splits.sql"),
        ),
        (
            tables.contains("contact_cards"),
            include_str!("backup/hold_contact_writes.sql"),
        ),
        (
            tables.contains("managesieve_accounts"),
            include_str!("backup/hold_managesieve_pushes.sql"),
        ),
        (
            tables.contains("provider_rule_accounts"),
            include_str!("backup/hold_api_rule_pushes.sql"),
        ),
        (tables.contains("tasks"), hold_tasks),
    ] {
        if present {
            tx.execute(sqlx::raw_sql(statement)).await?;
        }
    }
    Ok(())
}

async fn suppress_copied_work(
    pool: &SqlitePool,
    activation_cutoff: Option<&str>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    hold_copied_work(&mut tx).await?;
    if let Some(cutoff) = activation_cutoff {
        sqlx::query(include_str!("backup/record_incoming_cutoff.sql"))
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;
        let has_cutoff: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pragma_table_info('accounts') WHERE name = 'incoming_effects_cutoff')",
        )
        .fetch_one(&mut *tx)
        .await?;
        if has_cutoff {
            tx.execute(sqlx::raw_sql(APPLY_INCOMING_CUTOFF)).await?;
        }
    }
    tx.commit().await
}

/// Apply a legacy restore cutoff after migration. An imported Daily profile
/// can sit unused while Stable processes mail, so advance it on its first open.
pub(crate) async fn finish_imported_cutoff(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM app_settings WHERE key IN
          ('restore.incoming_effects_cutoff', 'daily_import.awaiting_first_open'))",
    )
    .fetch_one(pool)
    .await?;
    if pending {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let first_open =
            sqlx::query("DELETE FROM app_settings WHERE key = 'daily_import.awaiting_first_open'")
                .execute(&mut *tx)
                .await?
                .rows_affected()
                > 0;
        if first_open {
            // Older versions of the import script only held outgoing mail.
            // Finish holding the copied work before starting any workers.
            hold_copied_work(&mut tx).await?;
            sqlx::query(include_str!("backup/record_incoming_cutoff.sql"))
                .bind(activation_time())
                .execute(&mut *tx)
                .await?;
        }
        tx.execute(sqlx::raw_sql(APPLY_INCOMING_CUTOFF)).await?;
        tx.commit().await?;
    }
    Ok(())
}

fn activation_time() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn copy_synced(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to).map_err(|e| e.to_string())?;
    File::open(to)
        .and_then(|f| f.sync_all())
        .map_err(|e| e.to_string())
}

fn remove_previous_staging(staging: &Path) -> Result<(), String> {
    match fs::remove_dir_all(staging) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

/// Copy the live files under the exclusive profile lock. A killed process can
/// leave only one staging directory, which the next attempt clears.
fn stage_previous_profile(profile: &Path, backup: &Path) -> Result<(), String> {
    let staging = profile.join(PREVIOUS_STAGING);
    remove_previous_staging(&staging)?;
    fs::create_dir(&staging).map_err(|err| err.to_string())?;
    let result = (|| {
        for name in PROFILE_FILES {
            let live = profile.join(name);
            if live.try_exists().map_err(|err| err.to_string())? {
                copy_synced(&live, &staging.join(name))?;
            }
        }
        sync_directory(&staging)?;
        fs::rename(&staging, backup).map_err(|err| err.to_string())
    })();
    if result.is_err() {
        if let Err(error) = remove_previous_staging(&staging) {
            tracing::warn!(%error, "could not remove incomplete restore recovery copy");
        }
    }
    result
}

/// Finish an installed restore, or undo one whose atomic replacement did not
/// happen. The undo only moves files, so it works on a full disk.
async fn recover_interrupted_apply(
    profile: &Path,
    entries: &dyn KeyEntries,
) -> Result<bool, String> {
    let path = profile.join(APPLYING);
    if !path.exists() {
        return Ok(false);
    }
    let mut manifest = read_manifest(&path)?;
    if manifest.cancelled {
        finish_cancel(profile, &manifest, entries)?;
        return Ok(false);
    }
    // The atomic rename consumes staging. Hash equality alone cannot tell a
    // completed swap from an identical base database with newer WAL pages.
    let installed = !pending_path(profile, &manifest)?
        .try_exists()
        .map_err(|e| e.to_string())?;
    if !installed {
        if manifest.replay_protection == ReplayProtection::RecoveringInstalled {
            tracing::error!("unexpected staging file during installed restore recovery");
            return Err("backend.errors.restoreDatabaseInvalid".into());
        }
        let previous = recovery_dir(profile, &manifest)?;
        // The live database was never replaced. A sidecar without a copy is
        // left alone: it may hold writes made since a failed recovery.
        for name in RESTORED_SIDECARS {
            let held = previous.join(name);
            if held.try_exists().map_err(|e| e.to_string())? {
                fs::rename(held, profile.join(name)).map_err(|e| e.to_string())?;
            }
        }
        sync_directory(profile)?;
        // The key goes back with the database it belongs to.
        roll_back_keys(profile, &manifest, entries)?;
        close_rollback(profile, &manifest)?;
        return Ok(false);
    } else {
        let live = profile.join(DATABASE);
        if manifest.replay_protection != ReplayProtection::RecoveringInstalled {
            if file_hash(&live)? != manifest.database_hash {
                tracing::error!("installed restore does not match the recovery manifest");
                return Err("backend.errors.restoreDatabaseInvalid".into());
            }
            for name in &PROFILE_FILES[1..] {
                let sidecar = profile.join(name);
                if sidecar.exists() {
                    fs::remove_file(sidecar).map_err(|e| e.to_string())?;
                }
            }
        }
        if manifest.replay_protection != ReplayProtection::RecoveringInstalled
            || manifest.activation_cutoff.is_none()
        {
            // A retry must keep the activation time even if SQLite changed the hash.
            manifest.replay_protection = ReplayProtection::RecoveringInstalled;
            manifest
                .activation_cutoff
                .get_or_insert_with(activation_time);
            write_manifest(&path, &manifest)?;
        }
        let result = {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(
                    SqliteConnectOptions::new()
                        .filename(&live)
                        .journal_mode(SqliteJournalMode::Delete)
                        .synchronous(SqliteSynchronous::Extra),
                )
                .await
                .map_err(|e| e.to_string())?;
            let result = suppress_copied_work(&pool, manifest.activation_cutoff.as_deref()).await;
            pool.close().await;
            result
        };
        result.map_err(|e| e.to_string())?;
        if let (Some(staged_key), Some(key_hash), Some(install)) = (
            &manifest.staged_key,
            &manifest.key_hash,
            &manifest.key_rollback,
        ) {
            write_adopted_key(
                profile,
                &AdoptedKey {
                    staged_key: staged_key.clone(),
                    key_hash: key_hash.clone(),
                    install: install.clone(),
                    session: entries.session(),
                },
            )?;
        }
        if profile.join(READY).exists() {
            fs::remove_file(profile.join(READY)).map_err(|e| e.to_string())?;
        }
    }
    sync_directory(profile)?;
    fs::remove_file(path).map_err(|e| e.to_string())?;
    sync_directory(profile)?;
    Ok(true)
}

fn write_adopted_key(profile: &Path, adopted: &AdoptedKey) -> Result<(), String> {
    atomic_write(
        &profile.join(KEY_CHECK),
        &serde_json::to_vec(adopted).map_err(|e| e.to_string())?,
    )
}

/// A key store can report a write it never persisted (Android), so the staged
/// key stays until a later process finds the profile entry opening the database.
async fn check_adopted_key(profile: &Path, entries: &dyn KeyEntries) -> Result<(), String> {
    let path = profile.join(KEY_CHECK);
    if !path.exists() || recovery_in_progress(profile) {
        return Ok(());
    }
    let mut adopted: AdoptedKey =
        serde_json::from_slice(&fs::read(&path).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
    let _lock = crypto::lock_profile_keys(profile)?;
    let evidence = master_key_guard::probe_database(&profile.join(DATABASE))?;
    let held = entries.read(&crypto::profile_account(profile))?;
    if held.is_some_and(|key| evidence.authenticates(&key)) {
        if adopted.session != entries.session() {
            crypto::discard_restore_key(entries, &adopted.staged_key);
            remove_if_present(&path)?;
        }
        return Ok(());
    }
    let key = entries
        .read(&adopted.staged_key)?
        .filter(|key| key_hash(key) == adopted.key_hash && evidence.authenticates(key))
        .ok_or("the adopted master key is not in the keychain")?;
    crypto::install_planned_key(entries, &adopted.install, &key)?;
    adopted.session = entries.session();
    write_adopted_key(profile, &adopted)
}

pub(crate) async fn confirm_adopted_key(profile: &Path, entries: &dyn KeyEntries) {
    if let Err(error) = check_adopted_key(profile, entries).await {
        tracing::error!(%error, "adopted master key not confirmed; the staged copy is kept");
    }
}

/// A staged key only ever replaces a lost one. The staged key itself may read
/// as current if the entry already held it.
fn require_lost_key(live: LiveKey, manifest: &RestoreManifest) -> Result<(), String> {
    match live {
        LiveKey::Available(key) if Some(key_hash(&key)) != manifest.key_hash => {
            Err("backend.errors.restoreActiveKeyChanged".into())
        }
        LiveKey::Unavailable => Err("backend.errors.restoreKeyUnavailable".into()),
        _ => Ok(()),
    }
}

/// Everything about a key install short of writing it. The returned lock is
/// held until the database is swapped, so no loader sees one without the other.
fn prepare_key_install(
    profile: &Path,
    account: &str,
    manifest: &mut RestoreManifest,
    entries: &dyn KeyEntries,
) -> Result<(File, [u8; 32]), String> {
    let lock = crypto::lock_profile_keys(profile)?;
    require_lost_key(entries.live_key(profile), manifest)?;
    let key = entries
        .read(account)?
        .filter(|key| Some(key_hash(key)) == manifest.key_hash)
        .ok_or("backend.errors.restoreStagingChanged")?;
    manifest.key_rollback = Some(crypto::plan_key_install(entries, profile, &key)?);
    Ok((lock, key))
}

fn discard_recovery_copy(backup: &Path) {
    if let Err(error) = fs::remove_dir_all(backup) {
        tracing::warn!(%error, "could not remove unpublished restore recovery copy");
    }
}

/// Called before opening the live database; staged credentials use the active key.
pub async fn apply_pending_restore(
    profile: &Path,
    current_key: Option<&[u8; 32]>,
) -> Result<bool, String> {
    let live = current_key.map_or(LiveKey::Unavailable, |key| LiveKey::Available(*key));
    apply_pending_restore_with(profile, live, &crypto::OsKeyEntries).await
}

pub async fn apply_pending_restore_with(
    profile: &Path,
    live: LiveKey,
    entries: &dyn KeyEntries,
) -> Result<bool, String> {
    confirm_adopted_key(profile, entries).await;
    let installed = apply_staged_restore(profile, live, entries).await?;
    if installed {
        confirm_adopted_key(profile, entries).await;
    }
    Ok(installed)
}

async fn apply_staged_restore(
    profile: &Path,
    live: LiveKey,
    entries: &dyn KeyEntries,
) -> Result<bool, String> {
    if !restore_staged(profile) {
        return Ok(false);
    }
    // Another process (Android's WorkManager) still writes to the live file;
    // replacing it would orphan those commits. The next start tries again.
    let Some(_exclusive) = crate::db::profile_lock::try_exclusive(profile)? else {
        tracing::warn!("staged restore deferred: the database is open in another process");
        return Ok(false);
    };
    if recover_interrupted_apply(profile, entries).await? {
        return Ok(true);
    }
    let ready = profile.join(READY);
    if !ready.exists() {
        return Ok(false);
    }
    let mut manifest = read_manifest(&ready)?;
    let pending = pending_path(profile, &manifest)?;
    if manifest.replay_protection != ReplayProtection::Prepared
        || file_hash(&pending)? != manifest.database_hash
    {
        return Err("backend.errors.restoreStagingChanged".into());
    }
    if manifest.staged_key.is_some() {
        require_lost_key(live, &manifest)?;
    } else if manifest.key_hash.is_some()
        && !matches!(live, LiveKey::Available(key) if Some(key_hash(&key)) == manifest.key_hash)
    {
        return Err("backend.errors.restoreActiveKeyChanged".into());
    }
    // UTC timestamp first so the copies sort by age; the suffix keeps names unique.
    let previous = format!(
        "{REPLACED_PREFIX}{}-{}",
        chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    );
    let backup = profile.join(&previous);
    stage_previous_profile(profile, &backup)?;
    manifest.previous = Some(previous);
    manifest.activation_cutoff = Some(activation_time());
    let install = match manifest.staged_key.clone() {
        Some(account) => match prepare_key_install(profile, &account, &mut manifest, entries) {
            Ok(install) => Some(install),
            Err(error) => {
                discard_recovery_copy(&backup);
                return Err(error);
            }
        },
        None => None,
    };
    let applying = profile.join(APPLYING);
    if let Err(error) = write_manifest(&applying, &manifest) {
        // A parent sync failure can leave a published manifest that still
        // needs its recovery copy. Clean up only if publication did not occur.
        if applying.try_exists().is_ok_and(|exists| !exists) {
            discard_recovery_copy(&backup);
        }
        return Err(error);
    }
    let swapped = (|| {
        if let (Some((_, key)), Some(plan)) = (&install, &manifest.key_rollback) {
            crypto::install_planned_key(entries, plan, key)?;
        }
        for name in &PROFILE_FILES[1..] {
            let live = profile.join(name);
            if live.exists() {
                fs::remove_file(live).map_err(|e| e.to_string())?;
            }
        }
        fs::rename(&pending, profile.join(DATABASE)).map_err(|e| e.to_string())?;
        sync_directory(profile)
    })();
    // Recovery takes the key lock itself.
    drop(install);
    if let Err(error) = swapped {
        return match recover_interrupted_apply(profile, entries).await {
            Ok(true) => Ok(true),
            Ok(false) => Err(error),
            Err(recovery) => {
                tracing::error!(%recovery, "restore not rolled back; retried on the next start");
                Err(error)
            }
        };
    }
    recover_interrupted_apply(profile, entries).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crypto::memory::MemoryEntries;
    use std::sync::atomic::Ordering;

    #[tokio::test]
    async fn daily_first_open_applies_its_cutoff_once() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(
            "CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT, updated_at TEXT);
             INSERT INTO app_settings VALUES ('daily_import.awaiting_first_open', '1', '');
             CREATE TABLE accounts (id TEXT PRIMARY KEY, incoming_effects_cutoff TEXT, last_sync_at TEXT, created_at TEXT);
             INSERT INTO accounts VALUES ('account', '2001-01-01', '2000-01-01', '1999-01-01');
             CREATE TABLE sync_queue (id TEXT PRIMARY KEY, account_id, action_type, payload, status,
                retry_count, last_error, created_at, updated_at);
             INSERT INTO sync_queue VALUES ('old', 'account', 'remote_mutation',
                '{\"kind\":\"delete_folder\"}', 'pending', 0, NULL, '', '');"
        ).execute(&pool).await.unwrap();
        let before = activation_time();
        finish_imported_cutoff(&pool).await.unwrap();
        let cutoff: String = sqlx::query_scalar("SELECT incoming_effects_cutoff FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(cutoff >= before && cutoff <= activation_time());
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT queue_id FROM restored_sync_actions")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "old"
        );
        sqlx::raw_sql(
            "UPDATE accounts SET incoming_effects_cutoff = '2002-01-01';
             INSERT INTO sync_queue VALUES ('new', 'account', 'remote_mutation',
                '{\"kind\":\"delete_folder\"}', 'pending', 0, NULL, '', '');",
        )
        .execute(&pool)
        .await
        .unwrap();
        finish_imported_cutoff(&pool).await.unwrap();
        let next: String = sqlx::query_scalar("SELECT incoming_effects_cutoff FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(next, "2002-01-01");
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT id FROM sync_queue")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "new"
        );
    }

    /// Backup manifests record this hash next to the key they carry.
    #[test]
    fn key_hash_is_pinned() {
        assert_eq!(
            key_hash(&[0; 32]),
            "66687aadf862bd776c8fc18b8e9f8e20089714856ee233b3902a591d0d5f2925"
        );
    }

    /// Every fixture row is `row-1`.
    fn test_context(column: &str) -> crypto::SecretContext<'static> {
        match column {
            "config" => crypto::SecretContext::account_config("row-1"),
            "armored_key" => crypto::SecretContext::pgp_armored_key(),
            "passphrase" => crypto::SecretContext::pgp_passphrase(),
            "pem_private_key_encrypted" => crypto::SecretContext::smime_private_key(),
            "encrypted_api_key" => crypto::SecretContext::translation_api_key("row-1"),
            "credential" => crypto::SecretContext::push_link("row-1"),
            _ => crypto::SecretContext::oauth_code_verifier("row-1"),
        }
    }

    async fn backup_file(path: &Path, key: &[u8; 32]) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        // Include every protected column, using deliberately different secrets.
        for statement in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('row-1', 'Backup', 'backup@example.test', 'imap', '', '', '', '')",
            "INSERT INTO pgp_keys (id, label, key_type, fingerprint, armored_key, created_at, updated_at)
             VALUES ('row-1', 'Backup', 'private', 'test', '', '', '')",
            "INSERT INTO smime_certificates (id, label, cert_type, fingerprint, pem_certificate, created_at, updated_at)
             VALUES ('row-1', 'Backup', 'private', 'test', '', '', '')",
            "INSERT INTO oauth_flow_sessions (state, account_id, provider, encrypted_code_verifier, created_at, expires_at)
             VALUES ('row-1', 'row-1', 'gmail', '', '', '')",
            "INSERT INTO translation_engine_keys (engine, encrypted_api_key, updated_at)
             VALUES ('row-1', '', '')",
            "INSERT INTO desktop_push_links (id, name, credential) VALUES ('row-1', 'Phone', '')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        for (table, column) in [
            ("accounts", "config"),
            ("pgp_keys", "armored_key"),
            ("pgp_keys", "passphrase"),
            ("smime_certificates", "pem_private_key_encrypted"),
            ("oauth_flow_sessions", "encrypted_code_verifier"),
            ("translation_engine_keys", "encrypted_api_key"),
            ("desktop_push_links", "credential"),
        ] {
            sqlx::query(&format!("UPDATE {table} SET {column} = ?"))
                .bind(crypto::encrypt_aead_with_key(column, key, test_context(column)).unwrap())
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;
    }

    const LOST_KEY: [u8; 32] = [1; 32];
    const BACKUP_KEY: [u8; 32] = [2; 32];
    const STALE_KEY: [u8; 32] = [4; 32];

    /// A profile whose key is lost (its entry holds an unrelated one) and a
    /// backup that brings its own key.
    async fn locked_profile(
        directory: &Path,
    ) -> (std::path::PathBuf, std::path::PathBuf, MemoryEntries) {
        let profile = directory.join("profile");
        let source = directory.join("backup.db");
        fs::create_dir_all(&profile).unwrap();
        backup_file(&profile.join(DATABASE), &LOST_KEY).await;
        backup_file(&source, &BACKUP_KEY).await;
        let entries = MemoryEntries::default();
        entries
            .write(&crypto::profile_account(&profile), &STALE_KEY)
            .unwrap();
        (profile, source, entries)
    }

    fn profile_key(entries: &MemoryEntries, profile: &Path) -> Option<[u8; 32]> {
        entries.read(&crypto::profile_account(profile)).unwrap()
    }

    async fn execute_on(database: &Path, statement: &str, value: String) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(database))
            .await
            .unwrap();
        sqlx::query(statement)
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    async fn stored_config(database: &Path) -> String {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(database)
                    .read_only(true),
            )
            .await
            .unwrap();
        let config = sqlx::query_scalar("SELECT config FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        config
    }

    /// Keys waiting for a staged restore.
    fn staged_keys(entries: &MemoryEntries) -> Vec<[u8; 32]> {
        entries
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name.contains(":restore-pending-"))
            .map(|(_, key)| *key)
            .collect()
    }

    fn after_write(entries: &MemoryEntries, hook: impl Fn(&str) + Send + 'static) {
        *entries
            .after_write
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Box::new(hook));
    }

    fn no_recovery_copy(profile: &Path) -> bool {
        fs::read_dir(profile).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(REPLACED_PREFIX)
        })
    }

    async fn start(profile: &Path, entries: &MemoryEntries) -> Result<bool, String> {
        crate::db::apply_pending_restore_with(profile, LiveKey::Missing, entries).await
    }

    /// A locked profile with an adopting restore waiting, and the live hash.
    async fn staged_adoption(directory: &Path) -> (std::path::PathBuf, MemoryEntries, String) {
        let (profile, source, entries) = locked_profile(directory).await;
        stage_restore_adopting_key(&profile, &source, &[BACKUP_KEY], &entries)
            .await
            .unwrap();
        let live = file_hash(&profile.join(DATABASE)).unwrap();
        (profile, entries, live)
    }

    /// The live database and its key are both still the old ones.
    fn assert_untouched(profile: &Path, entries: &MemoryEntries, live: &str) {
        assert_eq!(file_hash(&profile.join(DATABASE)).unwrap(), live);
        assert_eq!(profile_key(entries, profile), Some(STALE_KEY));
        assert!(restore_pending(profile));
    }

    #[tokio::test]
    async fn a_locked_profile_takes_over_the_backup_key_with_the_swap() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        // Nothing live changes while staging, and no key file is written.
        assert_untouched(&profile, &entries, &live);
        assert_eq!(staged_keys(&entries), [BACKUP_KEY]);
        assert!(MASTER_KEY_FILES
            .iter()
            .all(|name| !profile.join(name).exists()));

        assert!(start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
        // A later process confirms the write before the staged copy goes.
        assert_eq!(staged_keys(&entries), [BACKUP_KEY]);
        entries.restart();
        assert!(!start(&profile, &entries).await.unwrap());
        assert!(staged_keys(&entries).is_empty());
        assert!(!profile.join(KEY_CHECK).exists());
        assert!(entries
            .entries
            .lock()
            .unwrap()
            .iter()
            .any(|(name, key)| name.contains(":previous-") && *key == STALE_KEY));
        let config = stored_config(&profile.join(DATABASE)).await;
        assert!(crypto::decrypt_with_key(&config, &BACKUP_KEY, test_context("config")).is_ok());
        let db = profile.join(DATABASE);
        let evidence = tokio::task::spawn_blocking(move || master_key_guard::probe_database(&db))
            .await
            .unwrap()
            .unwrap();
        assert!(evidence.authenticates(&BACKUP_KEY));
    }

    #[tokio::test]
    async fn a_staged_key_that_needs_permission_is_asked_for_and_never_dropped() {
        const PENDING: &str = crate::utils::keychain_gate::KEYCHAIN_PROMPT_PENDING;
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        let staged = pending_recovery_accounts(&profile);
        assert_eq!(staged.len(), 1);
        *entries.asks.lock().unwrap() = Some(staged[0].clone());
        // The live key is gone, not waiting for permission.
        let no_key = || Err(master_key_guard::CREDENTIAL_KEY_MISSING.to_string());

        assert!(!start(&profile, &entries).await.unwrap());
        let mut asked = 0;
        let declined = consent_for_restore(
            &profile,
            &entries,
            &no_key,
            &mut || {
                asked += 1;
                false
            },
            &|| panic!("declined"),
        );
        assert!(declined == StagedRestore::Defer && asked == 1);
        assert_untouched(&profile, &entries, &live);
        assert_eq!(staged_keys(&entries), [BACKUP_KEY]);

        let agreed = consent_for_restore(&profile, &entries, &no_key, &mut || true, &|| {
            *entries.asks.lock().unwrap() = None
        });
        assert_eq!(agreed, StagedRestore::Apply);
        assert!(start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
        // Adopted but unconfirmed: still somewhere to look before "lost".
        assert_eq!(pending_recovery_accounts(&profile), staged);

        // A live key waiting for permission is asked about too.
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, _) = staged_adoption(directory.path()).await;
        let waiting = std::cell::Cell::new(true);
        let live_key = || {
            if waiting.get() {
                Err(PENDING.to_string())
            } else {
                no_key()
            }
        };
        let agreed = consent_for_restore(&profile, &entries, &live_key, &mut || true, &|| {
            waiting.set(false)
        });
        assert_eq!(agreed, StagedRestore::Apply);
        assert!(!waiting.get());
    }

    /// A restore without a single secret needs no key to be swapped in, so
    /// only the decision keeps a cancelled one out.
    #[tokio::test]
    async fn cancel_at_startup_keeps_the_live_database_and_the_staged_restore() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("source.db");
        fs::create_dir_all(&profile).unwrap();
        backup_file(&profile.join(DATABASE), &BACKUP_KEY).await;
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&source)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        pool.close().await;
        let entries = MemoryEntries::default();
        stage_restore_with(&profile, &source, &[], Some(&BACKUP_KEY), &entries)
            .await
            .unwrap();
        let staged = staged_database(&profile).unwrap();

        let decision = consent_for_restore(
            &profile,
            &entries,
            &|| Err(crate::utils::keychain_gate::KEYCHAIN_PROMPT_PENDING.to_string()),
            &mut || false,
            &|| panic!("declined"),
        );
        let pools = crate::db::connect_pools_with(profile.join(DATABASE), decision)
            .await
            .unwrap();

        let accounts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
            .fetch_one(&pools.write)
            .await
            .unwrap();
        assert_eq!(accounts, 1, "the live database was replaced");
        assert!(restore_pending(&profile) && staged.is_file());
    }

    #[tokio::test]
    async fn cancelling_an_adopting_restore_drops_the_staged_key() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, _) = staged_adoption(directory.path()).await;

        cancel_restore_with(&profile, &entries).unwrap();

        assert!(!restore_pending(&profile));
        assert!(staged_keys(&entries).is_empty());
        assert_eq!(profile_key(&entries, &profile), Some(STALE_KEY));
    }

    #[tokio::test]
    async fn a_backup_key_that_does_not_open_the_backup_stages_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, source, entries) = locked_profile(directory.path()).await;
        for keys in [vec![], vec![[9; 32]]] {
            assert_eq!(
                stage_restore_adopting_key(&profile, &source, &keys, &entries)
                    .await
                    .unwrap_err(),
                "backend.errors.restoreKeyMismatch"
            );
        }
        // One account sealed with a different key is enough to refuse.
        let foreign =
            crypto::encrypt_aead_with_key("{}", &[9; 32], test_context("config")).unwrap();
        execute_on(&source, "UPDATE accounts SET config = ?", foreign).await;
        assert!(
            stage_restore_adopting_key(&profile, &source, &[BACKUP_KEY], &entries)
                .await
                .is_err()
        );
        assert!(!restore_pending(&profile));
        assert_eq!(entries.entries.lock().unwrap().len(), 1);
    }

    /// A key can carry the backup's fingerprint and still open none of it.
    #[tokio::test]
    async fn the_adopted_key_has_to_open_the_secrets_itself() {
        const FINGERPRINTED: [u8; 32] = [5; 32];
        let fingerprint = "INSERT OR REPLACE INTO app_settings (key, value, updated_at)
                           VALUES ('credentials.key_check', ?, '')";
        let directory = tempfile::tempdir().unwrap();
        let (profile, source, entries) = locked_profile(directory.path()).await;
        execute_on(
            &source,
            fingerprint,
            master_key_guard::key_check_value(&FINGERPRINTED),
        )
        .await;
        let keys = [FINGERPRINTED, BACKUP_KEY];

        stage_restore_adopting_key(&profile, &source, &keys, &entries)
            .await
            .unwrap();
        assert_eq!(staged_keys(&entries), [BACKUP_KEY]);

        // No carried key opens everything: the earlier staging stays as it was.
        let foreign =
            crypto::encrypt_aead_with_key("{}", &[9; 32], test_context("config")).unwrap();
        execute_on(&source, "UPDATE accounts SET config = ?", foreign).await;
        let ready = fs::read(profile.join(READY)).unwrap();
        let held = entries.entries.lock().unwrap().clone();
        assert_eq!(
            stage_restore_adopting_key(&profile, &source, &keys, &entries)
                .await
                .unwrap_err(),
            "backend.errors.restoreKeyMismatch"
        );
        assert_eq!(*entries.entries.lock().unwrap(), held);
        assert_eq!(fs::read(profile.join(READY)).unwrap(), ready);
        assert!(start(&profile, &entries).await.unwrap());
    }

    /// Names of the staged database files in the profile.
    fn pending_files(profile: &Path) -> Vec<String> {
        fs::read_dir(profile)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(&pending_prefix()))
            .collect()
    }

    #[tokio::test]
    async fn a_failed_second_staging_leaves_the_first_one_applicable() {
        const OTHER: [u8; 32] = [6; 32];
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, _) = staged_adoption(directory.path()).await;
        let second = directory.path().join("second.db");
        backup_file(&second, &OTHER).await;
        let first = pending_files(&profile);
        // The second manifest cannot be published once its database is written.
        let ready = profile.join(READY);
        let aside = directory.path().join("aside");
        let (manifest, kept) = (ready.clone(), aside.clone());
        after_write(&entries, move |written| {
            if written.contains(":restore-pending-") {
                fs::rename(&manifest, &kept).unwrap();
                fs::create_dir_all(manifest.join("blocker")).unwrap();
            }
        });

        assert!(
            stage_restore_adopting_key(&profile, &second, &[OTHER], &entries)
                .await
                .is_err()
        );

        *entries.after_write.lock().unwrap() = None;
        fs::remove_dir_all(&ready).unwrap();
        fs::rename(&aside, &ready).unwrap();
        assert_eq!(pending_files(&profile), first);
        assert_eq!(staged_keys(&entries), [BACKUP_KEY]);
        assert!(start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
    }

    #[tokio::test]
    async fn a_second_staging_retires_the_first_staged_key() {
        const OTHER: [u8; 32] = [6; 32];
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, _) = staged_adoption(directory.path()).await;
        let second = directory.path().join("second.db");
        backup_file(&second, &OTHER).await;

        stage_restore_adopting_key(&profile, &second, &[OTHER], &entries)
            .await
            .unwrap();

        assert_eq!(staged_keys(&entries), [OTHER]);
        assert_eq!(pending_files(&profile).len(), 1);
    }

    #[tokio::test]
    async fn an_adopting_restore_never_replaces_a_key_that_works_again() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        assert_eq!(
            apply_pending_restore_with(&profile, LiveKey::Available(LOST_KEY), &entries)
                .await
                .unwrap_err(),
            "backend.errors.restoreActiveKeyChanged"
        );

        // It came back between the first look and the one under the key lock.
        entries
            .write(&crypto::profile_account(&profile), &LOST_KEY)
            .unwrap();
        assert_eq!(
            apply_pending_restore_with(&profile, LiveKey::Missing, &entries)
                .await
                .unwrap_err(),
            "backend.errors.restoreActiveKeyChanged"
        );
        assert_eq!(file_hash(&profile.join(DATABASE)).unwrap(), live);
        assert_eq!(profile_key(&entries, &profile), Some(LOST_KEY));
        assert!(!recovery_in_progress(&profile));
        assert!(no_recovery_copy(&profile));
    }

    #[tokio::test]
    async fn an_unreadable_key_is_not_a_lost_one() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        assert!(
            !crate::db::apply_pending_restore_with(&profile, LiveKey::Unavailable, &entries)
                .await
                .unwrap()
        );
        assert_untouched(&profile, &entries, &live);

        *entries.broken.lock().unwrap() = Some(crypto::profile_account(&profile));
        assert!(!start(&profile, &entries).await.unwrap());
        *entries.broken.lock().unwrap() = None;
        assert_untouched(&profile, &entries, &live);
    }

    #[tokio::test]
    async fn a_start_that_cannot_copy_the_old_profile_keeps_its_key() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        // Stands in for a full disk: the recovery copy cannot be made.
        fs::write(profile.join(PREVIOUS_STAGING), b"in the way").unwrap();

        assert!(!start(&profile, &entries).await.unwrap());
        assert_untouched(&profile, &entries, &live);

        cancel_restore_with(&profile, &entries).unwrap();
        assert_eq!(profile_key(&entries, &profile), Some(STALE_KEY));
    }

    #[tokio::test]
    async fn a_swap_that_fails_after_the_key_changed_rolls_both_back() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        let account = crypto::profile_account(&profile);
        // Blocks the swap right after the install, and clears when the old key
        // is written back.
        let blocker = profile.join("satchel.db-wal");
        after_write(&entries, move |written| {
            if written != account {
                return;
            }
            if blocker.exists() {
                fs::remove_dir_all(&blocker).unwrap();
            } else {
                fs::create_dir_all(blocker.join("full")).unwrap();
            }
        });

        assert!(!start(&profile, &entries).await.unwrap());
        assert_untouched(&profile, &entries, &live);
        assert!(!recovery_in_progress(&profile));
    }

    /// The process dies between installing the key and swapping the database.
    async fn die_after_key_install(profile: &Path, entries: &std::sync::Arc<MemoryEntries>) {
        let account = crypto::profile_account(profile);
        after_write(entries, move |written| {
            assert!(written != account, "simulated crash");
        });
        let (dying_profile, dying_entries) = (profile.to_path_buf(), entries.clone());
        let died = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(start(&dying_profile, &dying_entries))
        })
        .join();
        assert!(died.is_err());
        assert_eq!(profile_key(entries, profile), Some(BACKUP_KEY));
        assert!(recovery_in_progress(profile));
        entries.after_write.clear_poison();
        *entries.after_write.lock().unwrap() = None;
        entries.restart();
    }

    fn recovery_copies(profile: &Path) -> usize {
        fs::read_dir(profile)
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with(REPLACED_PREFIX)
            })
            .count()
    }

    #[tokio::test]
    async fn a_start_after_a_crash_mid_swap_rolls_the_key_back_with_the_database() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        let entries = std::sync::Arc::new(entries);
        die_after_key_install(&profile, &entries).await;

        // The retry cannot copy the profile, so the rollback is what remains.
        fs::write(profile.join(PREVIOUS_STAGING), b"in the way").unwrap();
        assert!(!start(&profile, &entries).await.unwrap());
        assert_untouched(&profile, &entries, &live);
        assert!(!recovery_in_progress(&profile));
        assert!(no_recovery_copy(&profile));

        fs::remove_file(profile.join(PREVIOUS_STAGING)).unwrap();
        assert!(start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
    }

    #[tokio::test]
    async fn a_recovery_that_cannot_finish_still_starts_and_can_be_cancelled() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        let entries = std::sync::Arc::new(entries);
        die_after_key_install(&profile, &entries).await;
        entries.read_only.store(true, Ordering::SeqCst);

        for _ in 0..3 {
            assert!(!start(&profile, &entries).await.unwrap());
            crate::db::profile_lock::hold_open(&profile).await.unwrap();
            assert!(restore_pending(&profile));
            assert_eq!(file_hash(&profile.join(DATABASE)).unwrap(), live);
            assert_eq!(recovery_copies(&profile), 1);
        }

        cancel_restore_with(&profile, &*entries).unwrap();
        assert!(!restore_pending(&profile));
        assert!(pending_files(&profile).is_empty());
        assert!(staged_keys(&entries).is_empty());
        assert!(!start(&profile, &entries).await.unwrap());
        crate::db::profile_lock::hold_open(&profile).await.unwrap();

        entries.read_only.store(false, Ordering::SeqCst);
        assert!(!start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(STALE_KEY));
        assert!(!recovery_in_progress(&profile));
        assert!(no_recovery_copy(&profile));
        assert_eq!(file_hash(&profile.join(DATABASE)).unwrap(), live);
    }

    /// macOS can report a delete that did not happen.
    #[tokio::test]
    async fn a_key_that_survives_its_delete_keeps_the_recovery_pending() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, _) = staged_adoption(directory.path()).await;
        let account = crypto::profile_account(&profile);
        entries.entries.lock().unwrap().remove(&account);
        let entries = std::sync::Arc::new(entries);
        die_after_key_install(&profile, &entries).await;
        entries.keep_on_delete.store(true, Ordering::SeqCst);

        assert!(!start(&profile, &entries).await.unwrap());
        assert!(recovery_in_progress(&profile));
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));

        entries.keep_on_delete.store(false, Ordering::SeqCst);
        assert!(start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
    }

    /// Android can report a commit that never reached disk.
    #[tokio::test]
    async fn a_key_write_lost_at_restart_is_repeated_from_the_staged_copy() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, _) = staged_adoption(directory.path()).await;
        *entries.volatile.lock().unwrap() = Some(crypto::profile_account(&profile));
        assert!(start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));

        entries.restart();
        assert_eq!(profile_key(&entries, &profile), Some(STALE_KEY));
        assert!(!start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
        assert_eq!(staged_keys(&entries), [BACKUP_KEY]);

        entries.restart();
        assert!(!start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
        assert!(staged_keys(&entries).is_empty());
        assert!(!profile.join(KEY_CHECK).exists());
    }

    #[tokio::test]
    async fn a_locked_keychain_keeps_the_live_database_until_a_later_start() {
        let directory = tempfile::tempdir().unwrap();
        let (profile, entries, live) = staged_adoption(directory.path()).await;
        entries.read_only.store(true, Ordering::SeqCst);
        #[cfg(unix)]
        let inode = |path: &Path| std::os::unix::fs::MetadataExt::ino(&fs::metadata(path).unwrap());
        #[cfg(unix)]
        let before = inode(&profile.join(DATABASE));

        // A refused write after the recovery copy, launch after launch.
        for _ in 0..2 {
            assert!(!start(&profile, &entries).await.unwrap());
            assert_untouched(&profile, &entries, &live);
            assert!(!recovery_in_progress(&profile));
            assert!(no_recovery_copy(&profile));
        }
        // Rolling back never rewrote the live database.
        #[cfg(unix)]
        assert_eq!(inode(&profile.join(DATABASE)), before);

        entries.read_only.store(false, Ordering::SeqCst);
        assert!(start(&profile, &entries).await.unwrap());
        assert_eq!(profile_key(&entries, &profile), Some(BACKUP_KEY));
    }

    #[tokio::test]
    async fn a_secret_that_cannot_be_re_sealed_refuses_the_restore() {
        for (table, column) in [
            ("oauth_flow_sessions", "encrypted_code_verifier"),
            ("translation_engine_keys", "encrypted_api_key"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let profile = directory.path().join("profile");
            let source = directory.path().join("backup.db");
            backup_file(&source, &BACKUP_KEY).await;
            execute_on(
                &source,
                "UPDATE oauth_flow_sessions SET expires_at = ?",
                "2999-01-01T00:00:00+00:00".into(),
            )
            .await;
            let foreign =
                crypto::encrypt_aead_with_key("x", &[9; 32], test_context(column)).unwrap();
            execute_on(
                &source,
                &format!("UPDATE {table} SET {column} = ?"),
                foreign,
            )
            .await;

            assert_eq!(
                stage_restore(&profile, &source, &[BACKUP_KEY], Some(&[3; 32]))
                    .await
                    .unwrap_err(),
                "backend.errors.restoreKeyMismatch",
                "{table}"
            );
            assert!(!restore_pending(&profile));
        }
    }

    #[tokio::test]
    async fn only_an_expired_sign_in_is_dropped() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        backup_file(&source, &BACKUP_KEY).await;
        execute_on(
            &source,
            "UPDATE oauth_flow_sessions SET expires_at = ?",
            "2000-01-01T00:00:00+00:00".into(),
        )
        .await;
        let foreign =
            crypto::encrypt_aead_with_key("x", &[9; 32], test_context("encrypted_code_verifier"))
                .unwrap();
        execute_on(
            &source,
            "UPDATE oauth_flow_sessions SET encrypted_code_verifier = ?",
            foreign,
        )
        .await;

        stage_restore(&profile, &source, &[BACKUP_KEY], Some(&[3; 32]))
            .await
            .unwrap();
        assert!(apply_pending_restore(&profile, Some(&[3; 32]))
            .await
            .unwrap());

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(profile.join(DATABASE)))
            .await
            .unwrap();
        let sessions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM oauth_flow_sessions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(sessions, 0);
        let api_key: String =
            sqlx::query_scalar("SELECT encrypted_api_key FROM translation_engine_keys")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            crypto::decrypt_with_key(&api_key, &[3; 32], test_context("encrypted_api_key")).is_ok()
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn apply_pending_restore_defers_while_the_database_is_open_elsewhere() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        let key = [7; 32];
        backup_file(&source, &key).await;
        stage_restore(&profile, &source, &[key], Some(&key))
            .await
            .unwrap();
        let live = profile.join(DATABASE);
        fs::write(&live, b"live database").unwrap();

        // What the background process holds while its pool is open.
        let open = crate::db::profile_lock::hold_open(&profile).await.unwrap();
        assert!(!apply_pending_restore(&profile, Some(&key)).await.unwrap());
        assert!(restore_pending(&profile));
        assert_eq!(fs::read(&live).unwrap(), b"live database");

        drop(open);
        assert!(apply_pending_restore(&profile, Some(&key)).await.unwrap());
        assert!(!restore_pending(&profile));
    }

    #[tokio::test]
    async fn after_a_reset_a_restore_re_seals_the_backup_under_the_new_key() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        // Under test the loader's key is [7; 32], which is what gets wrapped.
        let (lost, backup_key, new_key) = ([1; 32], [7; 32], [3; 32]);
        fs::create_dir_all(&profile).unwrap();
        backup_file(&profile.join(DATABASE), &lost).await;
        backup_file(&source, &backup_key).await;

        // The profile key is lost: an explicit reset gives the profile a live key.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(profile.join(DATABASE)))
            .await
            .unwrap();
        crate::credentials_reset::clear_secrets(&pool, &new_key)
            .await
            .unwrap();
        pool.close().await;

        // The backup's key file is a real wrapped one, opened with its passphrase.
        let passphrase = "a long enough passphrase";
        crypto::export_master_key(&profile, directory.path(), Some(passphrase)).unwrap();
        let key_file = fs::read_to_string(directory.path().join(MASTER_KEY_FILES[0])).unwrap();
        assert!(key_file.starts_with("wrapped:v1:"));
        let keys = crypto::backup_master_keys(directory.path(), Some(passphrase)).unwrap();
        assert_eq!(keys, vec![backup_key]);

        // The restore then goes the normal way.
        stage_restore(&profile, &source, &keys, Some(&new_key))
            .await
            .unwrap();
        assert!(apply_pending_restore(&profile, Some(&new_key))
            .await
            .unwrap());

        let db = profile.join(DATABASE);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&db).read_only(true))
            .await
            .unwrap();
        let config: String = sqlx::query_scalar("SELECT config FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        pool.close().await;
        // Usable under the live key, and the fingerprint agrees.
        assert!(crypto::decrypt_with_key(&config, &new_key, test_context("config")).is_ok());
        assert!(crypto::decrypt_with_key(&config, &backup_key, test_context("config")).is_err());
        let evidence = tokio::task::spawn_blocking(move || master_key_guard::probe_database(&db))
            .await
            .unwrap()
            .unwrap();
        assert!(evidence.authenticates(&new_key) && !evidence.authenticates(&backup_key));
    }

    #[tokio::test]
    async fn a_restore_under_another_key_moves_the_fingerprint_with_the_secrets() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        let (source_key, destination_key) = ([7; 32], [9; 32]);
        backup_file(&source, &source_key).await;
        // The source profile recorded its own key.
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&source))
            .await
            .unwrap();
        {
            let mut conn = pool.acquire().await.unwrap();
            master_key_guard::write_check(&mut conn, &source_key)
                .await
                .unwrap();
        }
        pool.close().await;

        stage_restore(&profile, &source, &[source_key], Some(&destination_key))
            .await
            .unwrap();
        assert!(apply_pending_restore(&profile, Some(&destination_key))
            .await
            .unwrap());

        let db = profile.join(DATABASE);
        let evidence = tokio::task::spawn_blocking(move || master_key_guard::probe_database(&db))
            .await
            .unwrap()
            .unwrap();
        assert!(!evidence.samples.is_empty());
        // Restart: the destination key is admitted, the source key is not.
        assert!(evidence.authenticates(&destination_key));
        assert!(!evidence.authenticates(&source_key));
    }

    #[tokio::test]
    async fn a_restore_without_secrets_and_without_a_key_drops_the_source_fingerprint() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&source)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        {
            let mut conn = pool.acquire().await.unwrap();
            master_key_guard::write_check(&mut conn, &[7; 32])
                .await
                .unwrap();
        }
        pool.close().await;
        stage_restore(&profile, &source, &[], None).await.unwrap();
        let staged = staged_database(&profile).unwrap();
        let evidence =
            tokio::task::spawn_blocking(move || master_key_guard::probe_database(&staged))
                .await
                .unwrap()
                .unwrap();
        assert!(evidence.check.is_none());
    }

    #[tokio::test]
    async fn failed_previous_profile_copies_do_not_accumulate_across_restarts() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        let key = [7; 32];
        backup_file(&source, &key).await;
        stage_restore(&profile, &source, &[key], Some(&key))
            .await
            .unwrap();
        let live = profile.join(DATABASE);
        fs::write(&live, b"live database").unwrap();
        // The DB copy succeeds first. A directory at the WAL path makes the
        // second copy fail deterministically on any account.
        let blocked_wal = profile.join("satchel.db-wal");
        fs::create_dir(&blocked_wal).unwrap();
        let displaced_profiles = || {
            fs::read_dir(&profile)
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(REPLACED_PREFIX)
                })
                .map(|entry| entry.path())
                .collect::<Vec<_>>()
        };
        for _ in 0..3 {
            assert!(apply_pending_restore(&profile, Some(&key)).await.is_err());
            assert!(restore_pending(&profile));
            assert!(!recovery_in_progress(&profile));
            assert_eq!(fs::read(&live).unwrap(), b"live database");
            assert!(displaced_profiles().is_empty());
            assert!(!profile.join(PREVIOUS_STAGING).exists());
        }

        // A process killed during copying can leave this staging directory.
        let staging = profile.join(PREVIOUS_STAGING);
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("satchel.db-wal"), b"stale partial WAL").unwrap();
        fs::remove_dir(&blocked_wal).unwrap();
        assert!(apply_pending_restore(&profile, Some(&key)).await.unwrap());
        let displaced = displaced_profiles();
        assert_eq!(displaced.len(), 1);
        assert_eq!(
            fs::read(displaced[0].join(DATABASE)).unwrap(),
            b"live database"
        );
        assert!(!displaced[0].join("satchel.db-wal").exists());
        // `satchel.db.replaced-<UTC timestamp>-<suffix>`
        let name = displaced[0].file_name().unwrap().to_string_lossy();
        let stamp = name.strip_prefix(REPLACED_PREFIX).unwrap();
        assert!(
            chrono::NaiveDateTime::parse_from_str(&stamp[..16], "%Y%m%dT%H%M%SZ").is_ok(),
            "{name}"
        );
        assert!(!staging.exists());
        assert!(!restore_pending(&profile));
    }

    #[tokio::test]
    async fn restore_rewraps_all_secrets_for_existing_destination_key() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        let source_key = [7; 32];
        let active_key = [9; 32];
        backup_file(&source, &source_key).await;
        stage_restore(&profile, &source, &[source_key], Some(&active_key))
            .await
            .unwrap();
        // Keychain changes between staging and restart must never activate an
        // unreadable profile.
        assert!(apply_pending_restore(&profile, Some(&source_key))
            .await
            .is_err());
        assert!(!profile.join(DATABASE).exists());
        assert!(apply_pending_restore(&profile, Some(&active_key))
            .await
            .unwrap());
        assert!(!restore_pending(&profile));
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(profile.join(DATABASE)))
            .await
            .unwrap();
        for (table, column) in [
            ("accounts", "config"),
            ("pgp_keys", "armored_key"),
            ("pgp_keys", "passphrase"),
            ("smime_certificates", "pem_private_key_encrypted"),
            ("oauth_flow_sessions", "encrypted_code_verifier"),
            ("translation_engine_keys", "encrypted_api_key"),
            ("desktop_push_links", "credential"),
        ] {
            let value: String = sqlx::query_scalar(&format!("SELECT {column} FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(
                crypto::decrypt_with_key(&value, &active_key, test_context(column)).unwrap(),
                column
            );
            assert!(crypto::decrypt_with_key(&value, &source_key, test_context(column)).is_err());
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn restore_holds_send_work_until_explicitly_reopened_or_resumed() {
        use crate::{
            drafts::{
                outgoing::{OutgoingAttachmentInput, OutgoingMessageInput},
                send_queue::build_send_action,
            },
            sync::queue::{QueuedAction, SyncQueue, ACTION_RULE_FORWARD},
        };

        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        let key = [7; 32];
        backup_file(&source, &key).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&source))
            .await
            .unwrap();
        let queue = SyncQueue::new();
        let now = chrono::Utc::now();
        let scheduled = build_send_action(
            "row-1".into(),
            OutgoingMessageInput {
                to: vec!["recipient@example.test".into()],
                draft_id: Some("saved-draft".into()),
                subject: "Preserved draft".into(),
                body: "Unsent body".into(),
                attachments: vec![OutgoingAttachmentInput {
                    filename: "offer.pdf".into(),
                    mime_type: "application/pdf".into(),
                    content_base64: "YXR0YWNobWVudA==".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            Some(now + chrono::Duration::days(1)),
        )
        .unwrap();
        crate::drafts::enqueue_send_with_draft(&pool, &queue, &scheduled)
            .await
            .unwrap();

        let make_action = |id: &str, status: &str, action_type, last_error: Option<&str>| {
            let mut action = QueuedAction::new("row-1".into(), action_type, serde_json::json!({}));
            action.id = id.into();
            action.status = status.into();
            action.last_error = last_error.map(str::to_owned);
            action
        };
        let mut submitted = make_action("submitted", "sending", "send_message", None);
        submitted.submission_started_at = Some(now.to_rfc3339());
        for action in [
            make_action("pending", "pending", "send_message", None),
            submitted,
            make_action(
                "old-failure",
                "failed",
                "send_message",
                Some("network offline"),
            ),
            make_action("forward", "pending", ACTION_RULE_FORWARD, None),
            make_action("merge-copy", "pending", "send_message", None),
        ] {
            queue.enqueue(&pool, action).await.unwrap();
        }
        let mut sent_copy = make_action("sent-copy", "sending", "remote_mutation", None);
        sent_copy.payload = serde_json::json!({
            "kind": "append_sent",
            "raw_base64": "bWFpbA==",
            "folder_hint": "Sent"
        });
        sent_copy.last_error = Some("network offline".into());
        queue.enqueue(&pool, sent_copy.clone()).await.unwrap();
        let mut discard_copy = sent_copy.clone();
        discard_copy.id = "discard-copy".into();
        queue.enqueue(&pool, discard_copy).await.unwrap();

        for statement in [
            "INSERT INTO threads (id, account_id, last_message_date, created_at, updated_at)
             VALUES ('incoming-thread', 'row-1', '', '', '')",
            "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address,
                  to_addresses, date, created_at, updated_at)
             SELECT 'incoming', account_id, folder_id, 'incoming-thread',
                    'sender@example.test', '[]', '', '', ''
             FROM messages WHERE id = 'saved-draft'",
            "INSERT INTO ingest_effects (message_id, thread_id, account_id, run_rules, created_at)
             VALUES ('incoming', 'incoming-thread', 'row-1', 1, '')",
            "INSERT OR REPLACE INTO notification_outbox (message_id, state, created_at)
             VALUES ('incoming', 'pending', '')",
            "INSERT INTO mail_merge_jobs (id, account_id, status, subject, template,
                  delay_seconds, created_at, updated_at)
             VALUES ('merge', 'row-1', 'running', 'Merge', '{}', 10, '', '')",
            "INSERT INTO mail_merge_recipients (id, job_id, position, email, fields, status,
                  queue_id, message_id_header, updated_at)
             VALUES ('recipient', 'merge', 1, 'recipient@example.test', '{}', 'queued',
                     'merge-copy', '<merge@example.test>', '')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        pool.close().await;

        stage_restore(&profile, &source, &[key], Some(&key))
            .await
            .unwrap();
        assert!(apply_pending_restore(&profile, Some(&key)).await.unwrap());
        let restored = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(profile.join(DATABASE)))
            .await
            .unwrap();
        assert_eq!(queue.reset_sending(&restored).await.unwrap(), 0);
        assert_eq!(queue.requeue_failed_transient(&restored).await.unwrap(), 0);
        assert!(queue.claim_next(&restored).await.unwrap().is_none());
        let pending_notifications: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_outbox WHERE state IN ('pending', 'dispatching')",
        )
        .fetch_one(&restored)
        .await
        .unwrap();
        assert_eq!(pending_notifications, 0);
        let run_rules: i64 = sqlx::query_scalar("SELECT run_rules FROM ingest_effects")
            .fetch_one(&restored)
            .await
            .unwrap();
        assert_eq!(run_rules, 0);
        assert!(queue.requeue_mail(&restored, "submitted").await.is_err());
        assert_eq!(
            queue
                .requeue_failed_remote_mutations(&restored)
                .await
                .unwrap(),
            0
        );
        let failed = queue.list_failed_sync_actions(&restored).await.unwrap();
        assert!(failed.iter().any(|action| action.id == "forward"));
        let held_copy = failed
            .iter()
            .find(|action| action.id == "sent-copy")
            .unwrap();
        assert_eq!(held_copy.payload, sent_copy.payload);
        assert_eq!(
            held_copy.pre_restore_error.as_deref(),
            Some("network offline")
        );
        let mail = queue.list_mail_outbox(&restored).await.unwrap();
        assert_eq!(
            mail.iter()
                .find(|item| item.id == "old-failure")
                .unwrap()
                .pre_restore_error
                .as_deref(),
            Some("network offline")
        );
        assert!(
            crate::mail_actions::discard_failed_sync_action(&restored, "discard-copy")
                .await
                .unwrap()
        );
        assert!(
            !crate::mail_actions::discard_failed_sync_action(&restored, "discard-copy")
                .await
                .unwrap()
        );
        assert!(!queue
            .list_failed_sync_actions(&restored)
            .await
            .unwrap()
            .iter()
            .any(|item| item.id == "discard-copy"));
        let merge: (String, String) = sqlx::query_as(
            "SELECT j.status, r.status FROM mail_merge_jobs j
             JOIN mail_merge_recipients r ON r.job_id = j.id",
        )
        .fetch_one(&restored)
        .await
        .unwrap();
        assert_eq!(merge, ("paused".into(), "queued".into()));
        let schedule: Option<String> =
            sqlx::query_scalar("SELECT scheduled_for FROM messages WHERE is_draft = 1")
                .fetch_one(&restored)
                .await
                .unwrap();
        assert!(schedule.is_none());
        let draft = crate::drafts::restore_queued_draft(&restored, &queue, &scheduled.id)
            .await
            .unwrap();
        assert_eq!(draft.subject, "Preserved draft");
        assert_eq!(draft.body, "Unsent body");
        assert_eq!(draft.to, ["recipient@example.test"]);
        assert!(draft.scheduled_for.is_none());
        assert_eq!(draft.attachments[0].content_base64, "YXR0YWNobWVudA==");

        queue.requeue_mail(&restored, "pending").await.unwrap();
        assert_eq!(
            queue.claim_next(&restored).await.unwrap().unwrap().id,
            "pending"
        );
        assert!(queue
            .requeue_failed_sync_action(&restored, "forward")
            .await
            .unwrap());
        assert_eq!(
            queue.claim_next(&restored).await.unwrap().unwrap().id,
            "forward"
        );
        assert!(queue
            .requeue_failed_sync_action(&restored, "sent-copy")
            .await
            .unwrap());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM restored_queue_failures WHERE queue_id IN ('discard-copy', 'sent-copy')")
                .fetch_one(&restored).await.unwrap(),
            0
        );
        assert_eq!(
            queue.claim_next(&restored).await.unwrap().unwrap().id,
            "sent-copy"
        );
    }

    #[tokio::test]
    async fn copied_imap_timer_cannot_clear_a_reused_server_keyword() {
        use crate::sync::{queue::SyncQueue, workflow_markers::enqueue_wake_clear_in_transaction};
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::run_migrations(&pool).await.unwrap();
        sqlx::raw_sql(
            r#"INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
               VALUES ('acc', 'Account', 'a@example.test', 'imap', '{}', '', '', '');
               INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
               VALUES ('inbox', 'acc', 'INBOX', 'INBOX', 'inbox', 'INBOX', 1, '', ''),
                      ('new', 'acc', 'New', 'New', 'custom', 'New', 71, '', '');
               INSERT INTO sync_queue (id, account_id, action_type, payload, status, created_at, updated_at)
               VALUES ('legacy', 'acc', 'remote_mutation', '{"kind":"rename_folder","from_path":"Old","to_path":"New"}', 'failed', '', '');
               INSERT INTO threads (id, account_id, last_message_date, workflow_state, snooze_until, remote_workflow_marker, created_at, updated_at)
               VALUES ('t', 'acc', '', 'snoozed', '2020-01-01T00:00:00Z', 'snoozed:1:2020-01-01T00:00:00Z', '', '');
               INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, remote_id, created_at, updated_at)
               VALUES ('msg', 'acc', 'inbox', 't', 'b@example.test', '[]', '', '42', '', '');
               INSERT INTO workflow_marker_observations (message_id, account_id) VALUES ('msg', 'acc');"#,
        ).execute(&pool).await.unwrap();

        suppress_copied_work(&pool, None).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let state: (String, String, bool, bool, bool) = sqlx::query_as(
            "SELECT snooze_until, remote_workflow_marker,
               (SELECT uidvalidity IS NULL FROM folders WHERE id = 'new'),
               (SELECT workflow_marker_recheck FROM messages WHERE id = 'msg'),
               NOT EXISTS (SELECT 1 FROM workflow_marker_observations)
             FROM threads WHERE id = 't'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(
            state,
            (
                "2020-01-01T00:00:00Z".into(),
                "snoozed:1:".into(),
                true,
                true,
                true
            )
        );
        let queued = enqueue_wake_clear_in_transaction(&mut tx, &SyncQueue::new(), "t")
            .await
            .unwrap();
        assert!(queued.is_empty());
    }

    #[tokio::test]
    async fn restore_quarantines_provider_writes_and_stale_claims() {
        use crate::db::{
            calendar_splits::SeriesSplitRepository, tasks::TaskRepository,
            webhooks::WebhookRepository,
        };
        use crate::server_rules::{remote::store, service};
        use crate::sync::queue::{QueuedAction, SyncQueue};

        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("backup.db");
        let profile = directory.path().join("restored");
        let key = [7; 32];
        backup_file(&source, &key).await;
        let pool = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(&source))
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"INSERT INTO sync_queue
                (id, account_id, action_type, payload, status, last_error, created_at, updated_at)
               VALUES ('folder', 'row-1', 'remote_mutation', '{"kind":"delete_folder","path":"Projects"}',
                       'failed', 'network offline', '', ''),
                      ('draft', 'row-1', 'sync_draft', '{"subject":"Unsaved mail"}', 'sending', NULL, '', ''),
                      ('rules', 'row-1', 'server_rules_sync', '{"generation":1}', 'pending', NULL, '', '');
               INSERT INTO local_webhooks (id, url, created_at, updated_at)
               VALUES ('hook', 'https://receiver.example.test', '', '');
               INSERT INTO webhook_deliveries
                   (id, webhook_id, event_name, idempotency_key, payload_json,
                    status, next_attempt_at, created_at, updated_at)
               VALUES ('pending', 'hook', 'mail:new', 'first', '{"old":1}', 'pending', '2000-01-01', '', ''),
                      ('in-flight', 'hook', 'mail:new', 'second', '{"old":2}', 'sending', '2000-01-01', '', '');
               INSERT INTO calendar_series_splits
                   (id, account_id, provider, calendar_ref, series_uid, master_ref,
                    title, state, plan_json, created_at, updated_at)
               VALUES ('split', 'row-1', 'caldav', 'cal', 'uid', 'master',
                       'Series', 'planned', '{"old":3}', '', '');
               INSERT INTO task_lists (id, account_id, provider, remote_id, created_at, updated_at)
               VALUES ('remote', 'row-1', 'caldav', 'list', '', '');
               INSERT INTO tasks
                   (id, list_id, uid, title, remote_id, remote_version, pending_op, created_at, updated_at)
               VALUES ('task', 'remote', 'task', 'Edited title', 'task.ics', 'v1', 'update', '', '');
               INSERT INTO provider_rule_accounts (account_id, enabled, updated_at) VALUES ('row-1', 1, '');
               INSERT INTO managesieve_accounts (account_id, enabled, updated_at) VALUES ('row-1', 1, '');"#,
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        stage_restore(&profile, &source, &[key], Some(&key))
            .await
            .unwrap();
        assert!(apply_pending_restore(&profile, Some(&key)).await.unwrap());
        let restored = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(profile.join(DATABASE)))
            .await
            .unwrap();
        let queue = SyncQueue::new();
        assert_eq!(queue.reset_sending(&restored).await.unwrap(), 0);
        assert_eq!(queue.requeue_failed_transient(&restored).await.unwrap(), 0);
        assert_eq!(
            queue
                .requeue_failed_remote_mutations(&restored)
                .await
                .unwrap(),
            0
        );
        assert!(!queue
            .requeue_failed_sync_action(&restored, "folder")
            .await
            .unwrap());
        assert!(matches!(
            service::refresh_account(&restored, "row-1", |_| true).await,
            Err(service::ServiceError::RestoreHeld)
        ));
        store::request_sync(&restored, &queue, "row-1", None)
            .await
            .unwrap();
        assert!(queue.claim_next(&restored).await.unwrap().is_none());
        let archived: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT queue_id, status, payload, last_error
             FROM restored_sync_actions WHERE action_type <> 'task_update' ORDER BY queue_id",
        )
        .fetch_all(&restored)
        .await
        .unwrap();
        assert_eq!(
            archived,
            [
                (
                    "draft".into(),
                    "sending".into(),
                    r#"{"subject":"Unsaved mail"}"#.into(),
                    None
                ),
                (
                    "folder".into(),
                    "failed".into(),
                    r#"{"kind":"delete_folder","path":"Projects"}"#.into(),
                    Some("network offline".into())
                ),
                (
                    "rules".into(),
                    "pending".into(),
                    r#"{"generation":1}"#.into(),
                    None
                ),
            ]
        );

        let webhooks = WebhookRepository::new(&restored);
        assert!(webhooks.load_due().await.unwrap().is_empty());
        assert!(webhooks.claim("in-flight").await.unwrap().is_none());
        assert!(webhooks.claim("pending").await.unwrap().is_none());
        let splits = SeriesSplitRepository::new(&restored);
        assert!(splits.due(chrono::Utc::now()).await.unwrap().is_empty());
        let split = splits.get("split").await.unwrap().unwrap();
        assert_eq!(split.halted.as_deref(), Some("attention"));
        assert_eq!(split.plan_json, r#"{"old":3}"#);
        assert!(TaskRepository::new(&restored)
            .pending_due("remote", true)
            .await
            .unwrap()
            .is_empty());
        let saved: String =
            sqlx::query_scalar("SELECT title FROM tasks WHERE list_id = 'tasks-local-default'")
                .fetch_one(&restored)
                .await
                .unwrap();
        assert_eq!(saved, "Edited title");
        assert_eq!(
            sqlx::query_scalar::<_, String>(
                "SELECT payload FROM restored_sync_actions WHERE action_type = 'task_update'",
            )
            .fetch_one(&restored)
            .await
            .unwrap(),
            r#"{"list_id":"remote","uid":"task","remote_id":"task.ics","remote_version":"v1","retry_at":null}"#
        );

        let mut fresh = QueuedAction::new(
            "row-1".into(),
            "remote_mutation",
            serde_json::json!({"kind": "delete_folder", "path": "Another folder"}),
        );
        fresh.id = "folder".into();
        queue.enqueue(&restored, fresh).await.unwrap();
        assert_eq!(
            queue.claim_next(&restored).await.unwrap().unwrap().id,
            "folder"
        );
        // A genuine restart can still reclaim a write created after import.
        sqlx::query(
            "UPDATE sync_queue SET sending_session = 'previous-session' WHERE id = 'folder'",
        )
        .execute(&restored)
        .await
        .unwrap();
        assert_eq!(queue.reset_sending(&restored).await.unwrap(), 1);
        assert_eq!(
            queue.claim_next(&restored).await.unwrap().unwrap().id,
            "folder"
        );

        store::request_reviewed_sync(&restored, &queue, "row-1", None)
            .await
            .unwrap();
        assert_eq!(
            queue
                .claim_next(&restored)
                .await
                .unwrap()
                .unwrap()
                .action_type,
            "server_rules_sync"
        );
    }

    #[tokio::test]
    async fn a_restore_staged_before_send_holding_cannot_replace_the_live_database() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path();
        let pending = profile.join(format!("{DATABASE}{RESTORE_PENDING_SUFFIX}"));
        fs::write(&pending, b"old staged database").unwrap();
        fs::write(profile.join(DATABASE), b"live database").unwrap();
        atomic_write(
            &profile.join(READY),
            &serde_json::to_vec(&serde_json::json!({
                "database_hash": file_hash(&pending).unwrap(),
                "key_hash": null,
                "previous": null
            }))
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            apply_pending_restore(profile, None).await.unwrap_err(),
            "backend.errors.restoreStagingChanged"
        );
        assert_eq!(fs::read(profile.join(DATABASE)).unwrap(), b"live database");
    }

    /// Record a schema version in a backup file the way sqlx would.
    async fn set_schema_version(path: &Path, version: i64) {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(path))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO _sqlx_migrations
             (version, description, installed_on, success, checksum, execution_time)
             VALUES (?, 'test', '2026-01-01', 1, X'00', 0)",
        )
        .bind(version)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    /// The installers' backup is a snapshot and no key: it restores into the
    /// profile it came from, and into no other.
    #[tokio::test]
    async fn a_keyless_installer_snapshot_restores_under_the_profiles_own_key() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let backup = directory.path().join("pre-install");
        fs::create_dir_all(&profile).unwrap();
        fs::create_dir_all(&backup).unwrap();
        fs::write(backup.join("sealed-with-profile-key"), "note").unwrap();
        let database = backup.join(DATABASE);
        backup_file(&database, &BACKUP_KEY).await;
        let entries = MemoryEntries::default();
        let carried = crypto::backup_master_keys(&backup, None).unwrap();
        assert!(carried.is_empty());

        // The profile's key is gone: nothing here can stand in for it.
        stage_restore_adopting_key(&profile, &database, &carried, &entries)
            .await
            .unwrap_err();
        // A row sealed with another key refuses the whole restore.
        let mixed = directory.path().join("mixed.db");
        backup_file(&mixed, &BACKUP_KEY).await;
        let other = crypto::encrypt_aead_with_key("x", &STALE_KEY, test_context("config")).unwrap();
        execute_on(&mixed, "UPDATE accounts SET config = ?", other).await;
        let error = stage_restore_with(&profile, &mixed, &carried, Some(&BACKUP_KEY), &entries)
            .await
            .unwrap_err();
        assert_eq!(error, "backend.errors.restoreKeyMismatch");
        assert!(!restore_pending(&profile));
        assert!(pending_files(&profile).is_empty());

        stage_restore_with(&profile, &database, &carried, Some(&BACKUP_KEY), &entries)
            .await
            .unwrap();
        assert!(restore_pending(&profile));
    }

    #[tokio::test]
    async fn restore_rejects_a_backup_from_a_newer_schema() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        backup_file(&source, &[7; 32]).await;
        let newer = crate::db::latest_migration_version() + 1;
        set_schema_version(&source, newer).await;
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(DATABASE), b"live database").unwrap();

        let error = stage_restore(&profile, &source, &[[7; 32]], Some(&[9; 32]))
            .await
            .expect_err("a newer schema must not be staged");
        let decoded: serde_json::Value = serde_json::from_str(&error).expect("encoded error");
        assert_eq!(decoded["key"], "backend.errors.restoreSchemaTooNew");
        assert_eq!(decoded["params"]["backupSchema"], newer);

        assert!(!restore_pending(&profile));
        assert_eq!(fs::read(profile.join(DATABASE)).unwrap(), b"live database");
    }

    #[tokio::test]
    async fn restore_rejects_a_changed_migration_checksum_before_publication() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        backup_file(&source, &[7; 32]).await;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(&source))
            .await
            .unwrap();
        sqlx::query("UPDATE _sqlx_migrations SET checksum = X'00' WHERE version = 1")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;

        let error = stage_restore(&profile, &source, &[[7; 32]], Some(&[9; 32]))
            .await
            .expect_err("a changed applied migration must not be staged");
        assert_eq!(error, "backend.errors.restoreDatabaseInvalid");
        assert!(!restore_pending(&profile));
    }

    #[tokio::test]
    async fn restore_accepts_a_backup_without_a_manifest() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("backup.db");
        backup_file(&source, &[7; 32]).await;
        assert!(read_backup_manifest(directory.path()).is_none());

        stage_restore(&profile, &source, &[[7; 32]], Some(&[9; 32]))
            .await
            .expect("a backup predating manifests still restores");
        assert!(restore_pending(&profile));
    }

    #[tokio::test]
    async fn restore_migrates_the_staging_copy_without_changing_the_backup() {
        use sqlx::migrate::Migrate;
        use sqlx::Connection;

        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path().join("profile");
        let source = directory.path().join("old-backup.db");
        let mut old = sqlx::SqliteConnection::connect_with(
            &SqliteConnectOptions::new()
                .filename(&source)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        let migrations = sqlx::migrate!("./src/db/migrations");
        old.ensure_migrations_table().await.unwrap();
        old.apply(migrations.iter().next().unwrap()).await.unwrap();
        old.execute(sqlx::raw_sql(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Backup', 'backup@example.test', 'imap', '{}', '', '', '');
             INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
             VALUES ('fld', 'acc', 'INBOX', 'INBOX', 'inbox', '', '');
             INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses, cc_addresses, date, created_at, updated_at)
             VALUES ('old-mail', 'acc', 'fld', 'sender@example.test', '[]', '[\"alice@example.test\"]', '', '', '');",
        ))
        .await
        .unwrap();
        old.close().await.unwrap();
        let source_hash = file_hash(&source).unwrap();

        stage_restore(&profile, &source, &[], None).await.unwrap();
        assert!(apply_pending_restore(&profile, None).await.unwrap());
        let restored = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(profile.join(DATABASE)))
            .await
            .unwrap();
        assert_eq!(
            schema_version(&restored).await.unwrap(),
            crate::db::latest_migration_version(),
        );
        let cc_hit: String = sqlx::query_scalar(
            "SELECT m.id FROM message_cc_fts
             JOIN messages AS m ON m.rowid = message_cc_fts.rowid
             WHERE message_cc_fts MATCH 'alice'",
        )
        .fetch_one(&restored)
        .await
        .unwrap();
        assert_eq!(cc_hit, "old-mail");
        assert_eq!(file_hash(&source).unwrap(), source_hash);
        restored.close().await;
    }

    #[test]
    fn a_backup_manifest_round_trips() {
        let directory = tempfile::tempdir().unwrap();
        write_backup_manifest(
            directory.path(),
            &BackupManifest {
                schema_version: 42,
                app_version: "0.1.0".into(),
                created_at: "2026-09-10T00:00:00Z".into(),
                account_count: 2,
                message_count: 1500,
                search_index_ok: Some(true),
            },
        )
        .unwrap();
        let manifest = read_backup_manifest(directory.path()).expect("manifest");
        assert_eq!(manifest.schema_version, 42);
        assert_eq!(manifest.app_version, "0.1.0");
        assert_eq!(manifest.message_count, 1500);
        assert_eq!(manifest.search_index_ok, Some(true));
    }

    /// A manifest written before the counts existed still reads.
    #[test]
    fn an_older_manifest_reads_without_the_counts() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(
            directory.path().join(BACKUP_MANIFEST),
            br#"{"schema_version":7,"app_version":"0.1.0","created_at":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();

        let manifest = read_backup_manifest(directory.path()).expect("manifest");
        assert_eq!(manifest.schema_version, 7);
        assert_eq!(manifest.message_count, 0);
        assert_eq!(manifest.search_index_ok, None);
    }

    #[tokio::test]
    async fn wrong_source_key_never_publishes_a_restore() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("backup.db");
        let profile = directory.path().join("profile");
        backup_file(&source, &[7; 32]).await;
        assert!(stage_restore(&profile, &source, &[[1; 32]], Some(&[9; 32]))
            .await
            .is_err());
        assert!(!restore_pending(&profile));
        assert!(pending_files(&profile).is_empty());
    }

    #[tokio::test]
    async fn changed_staging_never_replaces_existing_database() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("backup.db");
        let profile = directory.path().join("profile");
        backup_file(&source, &[7; 32]).await;
        stage_restore(&profile, &source, &[[7; 32]], Some(&[9; 32]))
            .await
            .unwrap();
        fs::write(profile.join(DATABASE), b"existing database").unwrap();
        fs::write(staged_database(&profile).unwrap(), b"partial").unwrap();
        assert!(apply_pending_restore(&profile, Some(&[9; 32]))
            .await
            .is_err());
        assert_eq!(
            fs::read(profile.join(DATABASE)).unwrap(),
            b"existing database"
        );
        cancel_restore(&profile).unwrap();
        assert!(!restore_pending(&profile));
    }

    #[tokio::test]
    async fn interruption_before_swap_restores_wal_even_when_database_hash_matches() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path();
        let previous = "satchel.db.replaced-test";
        fs::create_dir(profile.join(previous)).unwrap();
        fs::write(profile.join(previous).join(DATABASE), b"same base").unwrap();
        fs::write(
            profile.join(previous).join("satchel.db-wal"),
            b"committed newer pages",
        )
        .unwrap();
        fs::write(profile.join(DATABASE), b"same base").unwrap();
        fs::write(
            profile.join(format!("{DATABASE}{RESTORE_PENDING_SUFFIX}")),
            b"same base",
        )
        .unwrap();
        let manifest = RestoreManifest {
            staged_key: None,
            key_rollback: None,
            database_hash: file_hash(&profile.join(DATABASE)).unwrap(),
            key_hash: None,
            previous: Some(previous.into()),
            replay_protection: ReplayProtection::Legacy,
            activation_cutoff: None,
            pending: None,
            cancelled: false,
        };
        write_manifest(&profile.join(APPLYING), &manifest).unwrap();
        recover_interrupted_apply(profile, &MemoryEntries::default())
            .await
            .unwrap();
        assert_eq!(
            fs::read(profile.join("satchel.db-wal")).unwrap(),
            b"committed newer pages"
        );
        assert!(!profile.join(APPLYING).exists());
        assert!(!profile.join(previous).exists());
    }

    #[tokio::test]
    async fn interruption_after_swap_finishes_without_reverting_new_database() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path();
        older_backup_file(&profile.join(DATABASE)).await;
        fs::write(profile.join("satchel.db-wal"), b"stale pages").unwrap();
        let manifest = RestoreManifest {
            staged_key: None,
            key_rollback: None,
            database_hash: file_hash(&profile.join(DATABASE)).unwrap(),
            key_hash: None,
            previous: Some("satchel.db.replaced-test".into()),
            replay_protection: ReplayProtection::Prepared,
            activation_cutoff: Some("2026-01-01T01:00:00Z".into()),
            pending: None,
            cancelled: false,
        };
        write_manifest(&profile.join(READY), &manifest).unwrap();
        write_manifest(&profile.join(APPLYING), &manifest).unwrap();
        recover_interrupted_apply(profile, &MemoryEntries::default())
            .await
            .unwrap();
        assert_eq!(
            assert_older_work_held(&profile.join(DATABASE)).await,
            "2026-01-01T01:00:00Z"
        );
        assert!(!profile.join("satchel.db-wal").exists());
        assert!(!restore_pending(profile));
    }

    /// Migration 57 has notification leases but predates submission markers,
    /// ingest effects and mail merge.
    async fn older_backup_file(path: &Path) {
        use sqlx::migrate::Migrate;
        use sqlx::Connection;

        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true);
        let mut conn = sqlx::SqliteConnection::connect_with(&options)
            .await
            .unwrap();
        conn.ensure_migrations_table().await.unwrap();
        for migration in sqlx::migrate!("./src/db/migrations")
            .iter()
            .take_while(|m| m.version <= 57)
        {
            conn.apply(migration).await.unwrap();
        }
        for statement in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('a', 'Backup', 'backup@example.test', 'imap', '', '', '', '')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
             VALUES ('f', 'a', 'Inbox', 'INBOX', 'inbox', '', '')",
            "INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses, date, created_at, updated_at)
             VALUES ('new', 'a', 'f', 'sender@example.test', '[]', '', '', ''),
                    ('claimed', 'a', 'f', 'sender@example.test', '[]', '', '', ''),
                    ('shown', 'a', 'f', 'sender@example.test', '[]', '', '', '')",
            "INSERT OR REPLACE INTO notification_outbox (message_id, state, created_at, dispatch_token, dispatch_at)
             VALUES ('new', 'pending', '', NULL, NULL), ('claimed', 'dispatching', '', 'old-token', ''),
                    ('shown', 'delivered', '', NULL, NULL)",
            r#"INSERT INTO sync_queue (id, account_id, action_type, payload, status, last_error, created_at, updated_at)
               VALUES ('send', 'a', 'send_message', '{"input":{"subject":"Original draft"}}', 'sending', NULL, '', ''),
                      ('copy', 'a', 'remote_mutation', '{"kind":"append_sent","raw_base64":"bWFpbA=="}', 'failed', 'network offline', '', ''),
                      ('flags', 'a', 'remote_mutation', '{"kind":"flags","refs":[{"remote_id":"1","source_folder":"INBOX","kind":"append_sent"}],"read":true}', 'pending', NULL, '', ''),
                      ('bad', 'a', 'remote_mutation', 'malformed append_sent payload', 'failed', 'old error', '', '')"#,
        ] {
            sqlx::query(statement).execute(&mut conn).await.unwrap();
        }
        conn.close().await.unwrap();
    }

    async fn assert_older_work_held(path: &Path) -> String {
        let pool = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(path))
            .await
            .unwrap();
        let rows: Vec<(String, String, Option<String>, String)> =
            sqlx::query_as("SELECT id, status, last_error, payload FROM sync_queue ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            rows,
            [
                (
                    "copy".into(),
                    "failed".into(),
                    Some("backend.errors.sentCopyHeldAfterRestore".into()),
                    r#"{"kind":"append_sent","raw_base64":"bWFpbA=="}"#.into()
                ),
                (
                    "send".into(),
                    "delivery_unknown".into(),
                    Some("backend.errors.messageDeliveryStatusUnknown".into()),
                    r#"{"input":{"subject":"Original draft"}}"#.into()
                ),
            ]
        );
        let archived: Vec<(String, String, Option<String>, String)> = sqlx::query_as(
            "SELECT queue_id, status, last_error, payload FROM restored_sync_actions ORDER BY queue_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            archived,
            [
                (
                    "bad".into(),
                    "failed".into(),
                    Some("old error".into()),
                    "malformed append_sent payload".into()
                ),
                (
                    "flags".into(),
                    "pending".into(),
                    None,
                    r#"{"kind":"flags","refs":[{"remote_id":"1","source_folder":"INBOX","kind":"append_sent"}],"read":true}"#.into()
                ),
            ]
        );
        let notifications: Vec<String> =
            sqlx::query_scalar("SELECT message_id FROM notification_outbox")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(notifications, ["shown"]);
        let message_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(message_count, 3);
        crate::db::run_migrations(&pool).await.unwrap();
        let cutoff: String = sqlx::query_scalar("SELECT incoming_effects_cutoff FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, from_address,
                                   to_addresses, date, created_at, updated_at)
             VALUES ('fresh', 'a', 'f', 'sender@example.test', '[]', datetime(?, '+1 second'), '', ''),
                    ('catchup', 'a', 'f', 'sender@example.test', '[]', datetime(?, '-1 second'), '', '')",
        )
        .bind(&cutoff)
        .bind(&cutoff)
        .execute(&pool)
        .await
        .unwrap();
        let fresh: String =
            sqlx::query_scalar("SELECT state FROM notification_outbox WHERE message_id = 'fresh'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(fresh, "pending");
        let catchup: String = sqlx::query_scalar(
            "SELECT state FROM notification_outbox WHERE message_id = 'catchup'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(catchup, "dismissed");
        pool.close().await;
        cutoff
    }

    #[tokio::test]
    async fn restore_holds_work_from_before_submission_markers() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("old-backup.db");
        older_backup_file(&source).await;
        let hash = file_hash(&source).unwrap();

        let profile = directory.path().join("profile");
        stage_restore(&profile, &source, &[], None).await.unwrap();
        assert!(apply_pending_restore(&profile, None).await.unwrap());
        assert_older_work_held(&profile.join(DATABASE)).await;
        assert_eq!(file_hash(&source).unwrap(), hash);
    }

    #[tokio::test]
    async fn old_applying_manifest_preserves_an_installed_database_and_holds_its_work() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path();
        let live = profile.join(DATABASE);
        older_backup_file(&live).await;
        let previous = profile.join("satchel.db.replaced-test");
        fs::create_dir(&previous).unwrap();
        fs::write(previous.join(DATABASE), b"previous profile").unwrap();
        let old_manifest = serde_json::json!({
            "database_hash": file_hash(&live).unwrap(),
            "key_hash": null,
            "previous": previous.file_name().unwrap().to_str().unwrap(),
        });
        let json = serde_json::to_vec(&old_manifest).unwrap();
        atomic_write(&profile.join(READY), &json).unwrap();
        atomic_write(&profile.join(APPLYING), &json).unwrap();

        assert!(apply_pending_restore(profile, None).await.unwrap());
        assert_older_work_held(&live).await;
        assert_eq!(
            fs::read(previous.join(DATABASE)).unwrap(),
            b"previous profile"
        );
        assert!(!restore_pending(profile));
    }

    #[tokio::test]
    async fn interrupted_legacy_cleanup_retries_after_the_live_hash_changes() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path();
        let live = profile.join(DATABASE);
        older_backup_file(&live).await;
        let manifest = RestoreManifest {
            staged_key: None,
            key_rollback: None,
            database_hash: file_hash(&live).unwrap(),
            key_hash: None,
            previous: Some("satchel.db.replaced-test".into()),
            replay_protection: ReplayProtection::RecoveringInstalled,
            activation_cutoff: Some("2026-01-01T01:00:00Z".into()),
            pending: None,
            cancelled: false,
        };
        write_manifest(&profile.join(APPLYING), &manifest).unwrap();
        // SQLite committed the holds; the process died before clearing APPLYING.
        let pool = SqlitePoolOptions::new()
            .connect_with(SqliteConnectOptions::new().filename(&live))
            .await
            .unwrap();
        suppress_copied_work(&pool, manifest.activation_cutoff.as_deref())
            .await
            .unwrap();
        pool.close().await;
        assert_ne!(file_hash(&live).unwrap(), manifest.database_hash);

        assert!(apply_pending_restore(profile, None).await.unwrap());
        assert_eq!(assert_older_work_held(&live).await, "2026-01-01T01:00:00Z");
        assert!(!restore_pending(profile));
    }

    #[tokio::test]
    async fn a_missing_staging_file_and_unverified_live_hash_leave_recovery_pending() {
        let directory = tempfile::tempdir().unwrap();
        let profile = directory.path();
        let live = profile.join(DATABASE);
        let previous = "satchel.db.replaced-test";
        fs::create_dir(profile.join(previous)).unwrap();
        fs::write(
            profile.join(previous).join(DATABASE),
            b"retained previous database",
        )
        .unwrap();
        fs::write(&live, b"unverified live database").unwrap();
        write_manifest(
            &profile.join(APPLYING),
            &RestoreManifest {
                staged_key: None,
                key_rollback: None,
                database_hash: "expected hash".into(),
                key_hash: None,
                previous: Some(previous.into()),
                replay_protection: ReplayProtection::Legacy,
                activation_cutoff: None,
                pending: None,
                cancelled: false,
            },
        )
        .unwrap();
        assert!(apply_pending_restore(profile, None).await.is_err());
        assert_eq!(fs::read(live).unwrap(), b"unverified live database");
        assert!(recovery_in_progress(profile));
        // This database may be the unheld restore: neither opened nor dropped.
        assert!(blocks_open(profile));
        assert!(cancel_restore_with(profile, &MemoryEntries::default()).is_err());
    }

    #[test]
    fn old_displaced_profiles_are_pruned_but_the_newest_stays() {
        use std::time::{Duration, SystemTime};
        let profile = tempfile::tempdir().unwrap();
        let month = Duration::from_secs(30 * 24 * 3600);
        let uuid = uuid::Uuid::new_v4();
        let made = |name: String| fs::create_dir(profile.path().join(name)).unwrap();
        // Two timestamped copies, one older-format copy, and things Satchel never made.
        let stamp = |days: i64| {
            (chrono::Utc::now() - chrono::Duration::days(days))
                .format("%Y%m%dT%H%M%SZ")
                .to_string()
        };
        let (first, second) = (
            format!("{}-deadbeef", stamp(10)),
            format!("{}-cafe0123", stamp(5)),
        );
        made(format!("{REPLACED_PREFIX}{first}"));
        made(format!("{REPLACED_PREFIX}{second}"));
        made(format!("{REPLACED_PREFIX}{uuid}"));
        for foreign in [
            "a",
            "b",
            "20250101T000000Z",
            "20250101T000000Z-nothex!!",
            "backup-copy",
            // Parses, but is not how Satchel writes a timestamp or an 8-hex suffix.
            "20250101T00000Z-deadbeef",
            "2025101T000000Z-deadbeef",
            "20250101T000000Z-DEADBEEF",
            "20250101T000000Z-deadbeef0",
        ] {
            made(format!("{REPLACED_PREFIX}{foreign}"));
        }
        made("unrelated".into());
        fs::write(profile.path().join(format!("{REPLACED_PREFIX}file")), b"x").unwrap();

        // Nothing is old yet.
        assert_eq!(
            prune_replaced_profiles(profile.path(), SystemTime::now(), month),
            0
        );

        // A recovering restore may still name one of them.
        let later = SystemTime::now() + Duration::from_secs(3 * 365 * 24 * 3600);
        fs::write(profile.path().join(APPLYING), b"{}").unwrap();
        assert_eq!(prune_replaced_profiles(profile.path(), later, month), 0);
        fs::remove_file(profile.path().join(APPLYING)).unwrap();

        // Dated by the embedded timestamp, not the mtime (all are fresh on disk): both
        // timestamped copies are old. The uuid copy, dated by its mtime, is the newest.
        assert_eq!(prune_replaced_profiles(profile.path(), later, month), 2);
        assert!(profile
            .path()
            .join(format!("{REPLACED_PREFIX}{uuid}"))
            .is_dir());
        for gone in [&first, &second] {
            assert!(!profile
                .path()
                .join(format!("{REPLACED_PREFIX}{gone}"))
                .exists());
        }
        for kept in [
            "a",
            "b",
            "20250101T000000Z",
            "20250101T000000Z-nothex!!",
            "backup-copy",
            "20250101T00000Z-deadbeef",
            "2025101T000000Z-deadbeef",
            "20250101T000000Z-DEADBEEF",
            "20250101T000000Z-deadbeef0",
        ] {
            assert!(
                profile
                    .path()
                    .join(format!("{REPLACED_PREFIX}{kept}"))
                    .is_dir(),
                "{kept}"
            );
        }
        assert!(profile.path().join("unrelated").is_dir());
        assert!(profile
            .path()
            .join(format!("{REPLACED_PREFIX}file"))
            .is_file());
    }
}
