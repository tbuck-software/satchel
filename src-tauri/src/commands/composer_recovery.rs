//! Attachments of a composer's recovery copy that its draft does not hold yet.
//! The webview's `localStorage` entry names them; the bytes are kept here.

use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use base64::{engine::general_purpose::STANDARD, Engine};

use super::error::{CommandError, CommandResult};
use super::file_limits::MAX_IMPORT_BYTES;

const DIRECTORY: &str = "composer-recovery";
/// A copy staged a moment ago may not be listed yet by the window that sweeps.
const SWEEP_GRACE: Duration = Duration::from_secs(10 * 60);

/// Keys and ids become file names, so nothing but these characters passes.
fn file_name(value: &str) -> io::Result<&str> {
    let plain = !value.is_empty()
        && value.len() <= 80
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    plain
        .then_some(value)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a recovery file name"))
}

#[cfg(unix)]
fn private(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn private(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// Idempotent: the id names the content, so a complete file is left alone.
fn stage(root: &Path, key: &str, id: &str, bytes: &[u8]) -> io::Result<()> {
    let directory = root.join(file_name(key)?);
    let target = directory.join(file_name(id)?);
    if fs::metadata(&target).is_ok_and(|file| file.len() == bytes.len() as u64) {
        return Ok(());
    }
    fs::create_dir_all(&directory)?;
    private(&directory, 0o700)?;
    // Renamed into place, so a quit never leaves half a file under the id.
    let partial = directory.join(format!("{id}.part"));
    fs::write(&partial, bytes)?;
    private(&partial, 0o600)?;
    fs::rename(&partial, &target)
}

/// The ids of `ids` that have no staged file.
fn missing(root: &Path, key: &str, ids: Vec<String>) -> io::Result<Vec<String>> {
    let directory = root.join(file_name(key)?);
    let mut missing = Vec::new();
    for id in ids {
        if !fs::metadata(directory.join(file_name(&id)?)).is_ok_and(|file| file.is_file()) {
            missing.push(id);
        }
    }
    Ok(missing)
}

fn read(root: &Path, key: &str, id: &str) -> io::Result<Vec<u8>> {
    fs::read(root.join(file_name(key)?).join(file_name(id)?))
}

fn release(root: &Path, key: &str) -> io::Result<()> {
    match fs::remove_dir_all(root.join(file_name(key)?)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Remove what no stored recovery copy names any more.
fn sweep(root: &Path, keep: &HashSet<String>, now: SystemTime) -> io::Result<()> {
    let entries = match fs::read_dir(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if keep.contains(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        let age = now.duration_since(entry.metadata()?.modified()?);
        if age.is_ok_and(|age| age > SWEEP_GRACE) {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

async fn in_directory<T: Send + 'static>(
    app: tauri::AppHandle,
    work: impl FnOnce(PathBuf) -> io::Result<T> + Send + 'static,
) -> CommandResult<T> {
    let root = crate::utils::profile_dir(&app)
        .map_err(CommandError::unexpected)?
        .join(DIRECTORY);
    tokio::task::spawn_blocking(move || work(root))
        .await
        .map_err(CommandError::unexpected)?
        .map_err(CommandError::unexpected)
}

#[tauri::command]
pub async fn stage_recovery_attachment(
    app: tauri::AppHandle,
    key: String,
    id: String,
    content_base64: String,
) -> CommandResult<()> {
    if content_base64.len() as u64 > MAX_IMPORT_BYTES / 3 * 4 {
        return Err(CommandError::unexpected("attachment too large to stage"));
    }
    in_directory(app, move |root| {
        let bytes = STANDARD
            .decode(content_base64)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        stage(&root, &key, &id, &bytes)
    })
    .await
}

#[tauri::command]
pub async fn missing_recovery_attachments(
    app: tauri::AppHandle,
    key: String,
    ids: Vec<String>,
) -> CommandResult<Vec<String>> {
    in_directory(app, move |root| missing(&root, &key, ids)).await
}

#[tauri::command]
pub async fn read_recovery_attachment(
    app: tauri::AppHandle,
    key: String,
    id: String,
) -> CommandResult<String> {
    in_directory(app, move |root| {
        read(&root, &key, &id).map(|bytes| STANDARD.encode(bytes))
    })
    .await
}

#[tauri::command]
pub async fn release_recovery_attachments(app: tauri::AppHandle, key: String) -> CommandResult<()> {
    in_directory(app, move |root| release(&root, &key)).await
}

/// `keys` are the recovery copies the webview still stores.
#[tauri::command]
pub async fn sweep_recovery_attachments(
    app: tauri::AppHandle,
    keys: Vec<String>,
) -> CommandResult<()> {
    in_directory(app, move |root| {
        sweep(&root, &keys.into_iter().collect(), SystemTime::now())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn later() -> SystemTime {
        SystemTime::now() + SWEEP_GRACE + Duration::from_secs(60)
    }

    #[test]
    fn a_staged_file_comes_back_until_its_copy_is_released() {
        let root = tempfile::tempdir().unwrap();
        stage(root.path(), "composer-a", "one", b"report").unwrap();
        stage(root.path(), "composer-a", "one", b"report").unwrap();
        stage(root.path(), "composer-b", "one", b"other").unwrap();
        assert_eq!(read(root.path(), "composer-a", "one").unwrap(), b"report");
        assert!(!root.path().join("composer-a/one.part").exists());
        let ids = || vec!["one".to_owned(), "two".to_owned()];
        assert_eq!(missing(root.path(), "composer-a", ids()).unwrap(), ["two"]);

        release(root.path(), "composer-a").unwrap();
        release(root.path(), "composer-a").unwrap();
        assert!(read(root.path(), "composer-a", "one").is_err());
        assert_eq!(read(root.path(), "composer-b", "one").unwrap(), b"other");
    }

    #[cfg(unix)]
    #[test]
    fn staged_files_are_readable_by_their_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        stage(root.path(), "composer-a", "one", b"report").unwrap();
        let mode = |path: &str| {
            let meta = fs::metadata(root.path().join(path)).unwrap();
            meta.permissions().mode() & 0o777
        };
        assert_eq!(mode("composer-a"), 0o700);
        assert_eq!(mode("composer-a/one"), 0o600);
    }

    #[test]
    fn a_sweep_keeps_listed_and_recent_copies_only() {
        let root = tempfile::tempdir().unwrap();
        let keep = HashSet::from(["composer-kept".to_owned()]);
        sweep(&root.path().join("missing"), &keep, later()).unwrap();
        stage(root.path(), "composer-kept", "one", b"a").unwrap();
        stage(root.path(), "composer-gone", "one", b"b").unwrap();

        sweep(root.path(), &keep, SystemTime::now()).unwrap();
        assert!(read(root.path(), "composer-gone", "one").is_ok());

        sweep(root.path(), &keep, later()).unwrap();
        assert!(read(root.path(), "composer-gone", "one").is_err());
        assert!(read(root.path(), "composer-kept", "one").is_ok());
    }

    #[test]
    fn names_cannot_leave_the_directory() {
        let root = tempfile::tempdir().unwrap();
        for bad in ["", "..", "a/b", "../x", "a.part", &"a".repeat(81)] {
            assert!(stage(root.path(), bad, "one", b"x").is_err(), "{bad}");
            assert!(stage(root.path(), "key", bad, b"x").is_err(), "{bad}");
            assert!(read(root.path(), bad, "one").is_err(), "{bad}");
            assert!(release(root.path(), bad).is_err(), "{bad}");
        }
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }
}
