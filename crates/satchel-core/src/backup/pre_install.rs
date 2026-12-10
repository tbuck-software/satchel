//! The installers' backup, taken by the installed app: only it may read the
//! profile's key without macOS asking.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use chrono::{DateTime, Utc};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

use super::{atomic_write, sync_directory, DATABASE};
use crate::db::{backup_snapshot, MASTER_KEY_FILES};
use crate::utils::crypto::{self, KeyEntries, LOCAL_BACKUP_KEY_MARKER};
use crate::utils::master_key_guard;

/// Installer and import backups kept, the new one included.
const KEPT: usize = 3;
/// The installers' own names, so their pruning and this one agree.
const PREFIXES: [&str; 2] = ["pre-install-", "pre-import-"];

/// Writes `backups/pre-install-<time>`: a database snapshot and, in a keychain
/// entry of its own, the key that was checked against it. The folder appears
/// whole or not at all. `None` without a database.
pub async fn create_pre_install_backup(
    profile: &Path,
    now: DateTime<Utc>,
    load_key: impl FnOnce() -> Result<[u8; 32], String>,
    entries: &dyn KeyEntries,
) -> Result<Option<PathBuf>, String> {
    let database = profile.join(DATABASE);
    if !database.is_file() {
        return Ok(None);
    }
    let backups = profile.join("backups");
    fs::create_dir_all(&backups).map_err(|e| e.to_string())?;
    let target = backups.join(format!(
        "{}{}",
        PREFIXES[0],
        now.format("%Y-%m-%dT%H-%M-%S-%3fZ")
    ));
    let staging = tempfile::Builder::new()
        .prefix(".pre-install-")
        .tempdir_in(&backups)
        .map_err(|e| e.to_string())?;

    let snapshot = staging.path().join(DATABASE);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(&database)
                .create_if_missing(false)
                .busy_timeout(Duration::from_secs(15)),
        )
        .await
        .map_err(|e| e.to_string())?;
    let copied = backup_snapshot::vacuum_into(&pool, &snapshot).await;
    pool.close().await;
    copied.map_err(|e| e.to_string())?;

    let probed = snapshot.clone();
    let evidence = tokio::task::spawn_blocking(move || master_key_guard::probe_database(&probed))
        .await
        .map_err(|e| e.to_string())??;
    // A database with nothing sealed needs no key, so none is looked for.
    let mut account = None;
    if !evidence.is_unsealed() {
        let key = load_key()?;
        if !evidence.authenticates(&key) {
            return Err(master_key_guard::CREDENTIAL_KEY_MISSING.into());
        }
        let name = crypto::profile_account(&target);
        match crypto::write_verified(entries, &name, &key) {
            Ok(()) => account = Some(name),
            // A profile that already keeps its key in a file may do so here too.
            Err(error) if profile.join(MASTER_KEY_FILES[0]).is_file() => {
                tracing::warn!(%error, "backup key kept in a file, like the profile's");
                atomic_write(
                    &staging.path().join(MASTER_KEY_FILES[0]),
                    STANDARD.encode(key).as_bytes(),
                )?;
            }
            Err(error) => return Err(error),
        }
    }

    let published = (|| {
        if let Some(account) = &account {
            atomic_write(
                &staging.path().join(LOCAL_BACKUP_KEY_MARKER),
                format!("{account}\n").as_bytes(),
            )?;
        }
        sync_directory(staging.path())?;
        fs::rename(staging.path(), &target).map_err(|e| e.to_string())?;
        sync_directory(&backups)
    })();
    if let Err(error) = published {
        if let Some(account) = &account {
            let _ = entries.delete(account);
        }
        return Err(error);
    }
    prune(&backups, entries);
    Ok(Some(target))
}

/// Best effort: a backup whose key cannot be removed stays.
fn prune(backups: &Path, entries: &dyn KeyEntries) {
    let Ok(listed) = fs::read_dir(backups) else {
        return;
    };
    let mut found: Vec<(String, PathBuf)> = listed
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let time = PREFIXES.iter().find_map(|p| name.strip_prefix(p))?;
            Some((time.to_string(), entry.path()))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, old) in found.into_iter().skip(KEPT) {
        let removed =
            crypto::remove_local_backup_master_key_with(&old, |account| entries.delete(account))
                .and_then(|()| fs::remove_dir_all(&old).map_err(|e| e.to_string()));
        if let Err(error) = removed {
            tracing::warn!(%error, "old install backup kept");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::crypto::memory::MemoryEntries;
    use crate::utils::crypto::SecretContext;

    const KEY: [u8; 32] = [5; 32];

    /// A profile whose database holds one config sealed with `KEY`.
    async fn profile_with(sealed: bool) -> tempfile::TempDir {
        let profile = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(profile.path().join(DATABASE))
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE accounts (id TEXT, config TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        if sealed {
            let config =
                crypto::encrypt_aead_with_key("{}", &KEY, SecretContext::account_config("a"))
                    .unwrap();
            sqlx::query("INSERT INTO accounts VALUES ('a', ?)")
                .bind(config)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;
        profile
    }

    fn at(second: u32) -> DateTime<Utc> {
        format!("2026-12-10T10:00:{second:02}Z").parse().unwrap()
    }

    fn names(profile: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(profile.join("backups"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn the_snapshot_gets_a_checked_key_in_an_entry_of_its_own() {
        let profile = profile_with(true).await;
        let entries = MemoryEntries::default();

        let backup = create_pre_install_backup(profile.path(), at(1), || Ok(KEY), &entries)
            .await
            .unwrap()
            .unwrap();

        let account = fs::read_to_string(backup.join(LOCAL_BACKUP_KEY_MARKER)).unwrap();
        assert_eq!(account.trim(), crypto::profile_account(&backup));
        assert_eq!(entries.read(account.trim()), Ok(Some(KEY)));
        assert!(backup.join(DATABASE).is_file());
        assert!(!backup.join(MASTER_KEY_FILES[0]).exists());
    }

    #[tokio::test]
    async fn a_key_that_does_not_open_the_snapshot_publishes_nothing() {
        let profile = profile_with(true).await;
        let entries = MemoryEntries::default();

        for key in [Ok([6; 32]), Err("keychain says no".to_string())] {
            create_pre_install_backup(profile.path(), at(1), || key, &entries)
                .await
                .unwrap_err();
        }

        assert!(names(profile.path()).is_empty());
        assert!(entries.entries.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_empty_profile_asks_for_no_key_and_old_backups_go() {
        let profile = profile_with(false).await;
        let entries = MemoryEntries::default();

        for second in 1..=5 {
            create_pre_install_backup(
                profile.path(),
                at(second),
                || panic!("nothing is sealed"),
                &entries,
            )
            .await
            .unwrap();
        }

        assert_eq!(
            names(profile.path()),
            [3, 4, 5].map(|s| format!("pre-install-2026-12-10T10-00-{s:02}-000Z"))
        );
    }
}
