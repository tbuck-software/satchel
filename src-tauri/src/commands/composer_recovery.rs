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
#[cfg(unix)]
use rustix::{
    fs::{mkdirat, openat, renameat, unlinkat, AtFlags, Mode, OFlags},
    io::Errno,
};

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

fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// One composer's staged files. On Unix every access goes through the open
/// directory, so what was checked is what gets used.
struct StagedCopy {
    #[cfg(unix)]
    directory: std::os::fd::OwnedFd,
    #[cfg(not(unix))]
    directory: PathBuf,
}

#[cfg(unix)]
const DIRECTORY_FLAGS: OFlags = OFlags::DIRECTORY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

#[cfg(unix)]
impl StagedCopy {
    /// `None` when nothing was staged under `key`; a link in the way is an error.
    fn open(root: &Path, key: &str) -> io::Result<Option<Self>> {
        let key = file_name(key)?;
        let opened = rustix::fs::open(root, DIRECTORY_FLAGS, Mode::empty())
            .and_then(|root| openat(&root, key, DIRECTORY_FLAGS, Mode::empty()));
        match opened {
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(error.into()),
            Ok(directory) => Ok(Some(Self { directory })),
        }
    }

    fn create(root: &Path, key: &str) -> io::Result<Self> {
        let key = file_name(key)?;
        create_private_directory(root)?;
        let root = rustix::fs::open(root, DIRECTORY_FLAGS, Mode::empty())?;
        match mkdirat(&root, key, Mode::RWXU) {
            Err(error) if error != Errno::EXIST => return Err(error.into()),
            _ => {}
        }
        let directory = openat(&root, key, DIRECTORY_FLAGS, Mode::empty())?;
        Ok(Self { directory })
    }

    /// The regular file `name` itself, open; `None` when there is none.
    fn file(&self, name: &str) -> io::Result<Option<fs::File>> {
        // Non-blocking, so a pipe under that name cannot hang the open.
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        match openat(&self.directory, name, flags, Mode::empty()) {
            Err(Errno::NOENT | Errno::LOOP) => Ok(None),
            Err(error) => Err(error.into()),
            Ok(file) => {
                let file = fs::File::from(file);
                Ok(file.metadata()?.is_file().then_some(file))
            }
        }
    }

    fn create_new(&self, name: &str) -> io::Result<fs::File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = openat(&self.directory, name, flags, Mode::RUSR | Mode::WUSR)?;
        Ok(file.into())
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        Ok(renameat(&self.directory, from, &self.directory, to)?)
    }

    fn discard(&self, name: &str) {
        let _ = unlinkat(&self.directory, name, AtFlags::empty());
    }
}

/// No directory handles here: each access checks the path again.
#[cfg(not(unix))]
impl StagedCopy {
    fn open(root: &Path, key: &str) -> io::Result<Option<Self>> {
        let directory = confined(confined(root.to_path_buf())?.join(file_name(key)?))?;
        Ok(directory.is_dir().then_some(Self { directory }))
    }

    fn create(root: &Path, key: &str) -> io::Result<Self> {
        create_private_directory(root)?;
        let directory = confined(root.to_path_buf())?.join(file_name(key)?);
        create_private_directory(&directory)?;
        Ok(Self {
            directory: confined(directory)?,
        })
    }

    fn file(&self, name: &str) -> io::Result<Option<fs::File>> {
        let path = self.directory.join(name);
        match fs::symlink_metadata(&path) {
            Ok(found) if found.is_file() => fs::File::open(path).map(Some),
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(None),
        }
    }

    fn create_new(&self, name: &str) -> io::Result<fs::File> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.directory.join(name))
    }

    fn rename(&self, from: &str, to: &str) -> io::Result<()> {
        fs::rename(self.directory.join(from), self.directory.join(to))
    }

    fn discard(&self, name: &str) {
        let _ = fs::remove_file(self.directory.join(name));
    }
}

impl StagedCopy {
    fn size(&self, name: &str) -> io::Result<Option<u64>> {
        Ok(match self.file(name)? {
            Some(file) => Some(file.metadata()?.len()),
            None => None,
        })
    }
}

/// Idempotent: the id names the content, so a complete file is left alone.
fn stage(root: &Path, key: &str, id: &str, bytes: &[u8]) -> io::Result<()> {
    let id = file_name(id)?;
    file_name(key)?;
    if let Some(profile) = root.parent() {
        fs::create_dir_all(profile)?;
    }
    let copy = StagedCopy::create(root, key)?;
    if copy.size(id)? == Some(bytes.len() as u64) {
        return Ok(());
    }
    // A new file renamed into place: a quit leaves no half file under the id,
    // and nothing already there is written through.
    let partial = format!("{id}.{}.part", uuid::Uuid::new_v4().simple());
    let written = copy
        .create_new(&partial)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| copy.rename(&partial, id));
    if written.is_err() {
        copy.discard(&partial);
    }
    written
}

/// A file the webview expects to be staged.
#[derive(serde::Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/composer_recovery/")
)]
pub struct RecoveryFile {
    id: String,
    /// Its decoded length.
    size: u64,
}

/// The ids of `files` that are not staged complete and readable.
fn missing(root: &Path, key: &str, files: Vec<RecoveryFile>) -> io::Result<Vec<String>> {
    let copy = StagedCopy::open(root, key)?;
    let mut missing = Vec::new();
    for RecoveryFile { id, size } in files {
        let name = file_name(&id)?;
        let found = match &copy {
            Some(copy) => copy.size(name)?,
            None => None,
        };
        if size > MAX_IMPORT_BYTES || found != Some(size) {
            missing.push(id);
        }
    }
    Ok(missing)
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "attachment too large to stage")
}

fn read(root: &Path, key: &str, id: &str) -> io::Result<Vec<u8>> {
    let id = file_name(id)?;
    let file = match StagedCopy::open(root, key)? {
        Some(copy) => copy.file(id)?,
        None => None,
    };
    let mut bytes = Vec::new();
    file.ok_or(io::ErrorKind::NotFound)?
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
    files: Vec<RecoveryFile>,
) -> CommandResult<Vec<String>> {
    in_directory(app, move |root| missing(&root, &key, files)).await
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

    fn expected(files: &[(&str, u64)]) -> Vec<RecoveryFile> {
        files
            .iter()
            .map(|&(id, size)| RecoveryFile {
                id: id.to_owned(),
                size,
            })
            .collect()
    }

    #[test]
    fn truncated_and_oversized_files_are_missing() {
        let root = tempfile::tempdir().unwrap();
        stage(root.path(), "composer-a", "one", b"report").unwrap();
        let check = |size| missing(root.path(), "composer-a", expected(&[("one", size)])).unwrap();
        assert!(check(6).is_empty());
        assert_eq!(check(7), ["one"], "truncated");
        assert_eq!(check(5), ["one"], "longer than expected");

        let huge = fs::OpenOptions::new()
            .write(true)
            .open(root.path().join("composer-a/one"))
            .unwrap();
        huge.set_len(MAX_IMPORT_BYTES + 1).unwrap();
        assert_eq!(check(MAX_IMPORT_BYTES + 1), ["one"], "over the read limit");
        assert!(read(root.path(), "composer-a", "one").is_err());
        // Staging puts the right content back.
        stage(root.path(), "composer-a", "one", b"report").unwrap();
        assert!(check(6).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn an_open_copy_stays_the_directory_that_was_checked() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("one"), b"secret").unwrap();
        stage(root.path(), "composer-a", "one", b"report").unwrap();

        let copy = StagedCopy::open(root.path(), "composer-a")
            .unwrap()
            .unwrap();
        fs::rename(root.path().join("composer-a"), root.path().join("moved")).unwrap();
        symlink(outside.path(), root.path().join("composer-a")).unwrap();

        let mut content = String::new();
        let mut file = copy.file("one").unwrap().unwrap();
        file.read_to_string(&mut content).unwrap();
        assert_eq!(content, "report");
    }

    #[test]
    fn a_staged_file_comes_back_until_its_copy_is_released() {
        let root = tempfile::tempdir().unwrap();
        stage(root.path(), "composer-a", "one", b"report").unwrap();
        stage(root.path(), "composer-a", "one", b"report").unwrap();
        stage(root.path(), "composer-b", "one", b"other").unwrap();
        assert_eq!(read(root.path(), "composer-a", "one").unwrap(), b"report");
        assert!(!root.path().join("composer-a/one.part").exists());
        let files = expected(&[("one", 6), ("two", 1)]);
        assert_eq!(missing(root.path(), "composer-a", files).unwrap(), ["two"]);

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
        let two = expected(&[("two", 6)]);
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
