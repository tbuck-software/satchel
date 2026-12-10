//! Attachments of a composer's recovery copy that its draft does not hold yet.
//! The webview's `localStorage` entry names them; the bytes are kept here.

use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Write},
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

/// A directory of this store. Absent is fine; a link or a file in its place is not.
fn confined(directory: PathBuf) -> io::Result<PathBuf> {
    match fs::symlink_metadata(&directory) {
        Ok(found) if !found.is_dir() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a recovery directory",
        )),
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(directory),
    }
}

fn copy_directory(root: &Path, key: &str) -> io::Result<PathBuf> {
    confined(confined(root.to_path_buf())?.join(file_name(key)?))
}

/// A regular file itself, not a link to one.
fn staged_len(path: &Path) -> Option<u64> {
    let found = fs::symlink_metadata(path).ok()?;
    found.is_file().then_some(found.len())
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

fn open_options() -> fs::OpenOptions {
    #[allow(unused_mut)]
    let mut options = fs::OpenOptions::new();
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// Idempotent: the id names the content, so a complete file is left alone.
fn stage(root: &Path, key: &str, id: &str, bytes: &[u8]) -> io::Result<()> {
    let directory = copy_directory(root, key)?;
    let target = directory.join(file_name(id)?);
    if staged_len(&target) == Some(bytes.len() as u64) {
        return Ok(());
    }
    if let Some(profile) = root.parent() {
        fs::create_dir_all(profile)?;
    }
    create_private_directory(root)?;
    create_private_directory(&directory)?;
    // A new file renamed into place: a quit leaves no half file under the id,
    // and nothing already there is written through.
    let partial = directory.join(format!("{id}.{}.part", uuid::Uuid::new_v4().simple()));
    let written = open_options()
        .write(true)
        .create_new(true)
        .open(&partial)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| fs::rename(&partial, &target));
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written
}

/// The ids of `ids` that have no staged file.
fn missing(root: &Path, key: &str, ids: Vec<String>) -> io::Result<Vec<String>> {
    let directory = copy_directory(root, key)?;
    let mut missing = Vec::new();
    for id in ids {
        if staged_len(&directory.join(file_name(&id)?)).is_none() {
            missing.push(id);
        }
    }
    Ok(missing)
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "attachment too large to stage")
}

fn read(root: &Path, key: &str, id: &str) -> io::Result<Vec<u8>> {
    let path = copy_directory(root, key)?.join(file_name(id)?);
    if staged_len(&path).is_none() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let mut bytes = Vec::new();
    open_options()
        .read(true)
        .open(path)?
        .take(MAX_IMPORT_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
}

/// Removes a link itself, never what it points at.
fn remove(path: &Path) -> io::Result<()> {
    let found = match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        found => found?,
    };
    if found.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn release(root: &Path, key: &str) -> io::Result<()> {
    remove(&confined(root.to_path_buf())?.join(file_name(key)?))
}

/// Remove what no stored recovery copy names any more.
fn sweep(root: &Path, keep: &HashSet<String>, now: SystemTime) -> io::Result<()> {
    let entries = match fs::read_dir(confined(root.to_path_buf())?) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        if keep.contains(entry.file_name().to_string_lossy().as_ref()) {
            continue;
        }
        let age = now.duration_since(fs::symlink_metadata(entry.path())?.modified()?);
        if age.is_ok_and(|age| age > SWEEP_GRACE) {
            remove(&entry.path())?;
        }
    }
    Ok(())
}

/// Decodes at most [`MAX_IMPORT_BYTES`].
fn decode(content_base64: &str) -> io::Result<Vec<u8>> {
    // Four characters for every three bytes, a started group included.
    if content_base64.len() as u64 > MAX_IMPORT_BYTES.div_ceil(3) * 4 {
        return Err(too_large());
    }
    let bytes = STANDARD
        .decode(content_base64)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(too_large());
    }
    Ok(bytes)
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
    in_directory(app, move |root| {
        stage(&root, &key, &id, &decode(&content_base64)?)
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

    #[cfg(unix)]
    #[test]
    fn links_are_neither_followed_nor_written_through() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret");
        fs::write(&secret, b"secret").unwrap();

        symlink(outside.path(), root.path().join("composer-linked")).unwrap();
        assert!(stage(root.path(), "composer-linked", "one", b"x").is_err());
        assert!(read(root.path(), "composer-linked", "secret").is_err());
        assert!(!outside.path().join("one").exists());

        stage(root.path(), "composer-a", "one", b"x").unwrap();
        symlink(&secret, root.path().join("composer-a/two")).unwrap();
        assert!(read(root.path(), "composer-a", "two").is_err());
        let two = vec!["two".to_owned()];
        assert_eq!(missing(root.path(), "composer-a", two).unwrap(), ["two"]);
        // Staging replaces the link and leaves what it pointed at.
        stage(root.path(), "composer-a", "two", b"mine").unwrap();
        assert_eq!(read(root.path(), "composer-a", "two").unwrap(), b"mine");

        release(root.path(), "composer-linked").unwrap();
        sweep(root.path(), &HashSet::new(), later()).unwrap();
        assert_eq!(fs::read(&secret).unwrap(), b"secret");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn the_largest_attachment_the_app_accepts_can_be_staged() {
        let largest = vec![0u8; MAX_IMPORT_BYTES as usize + 1];
        let fits = STANDARD.encode(&largest[1..]);
        assert_eq!(decode(&fits).unwrap().len() as u64, MAX_IMPORT_BYTES);
        // One byte more has the same base64 length.
        assert!(decode(&STANDARD.encode(&largest)).is_err());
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
