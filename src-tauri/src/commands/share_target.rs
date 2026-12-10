//! Share target: text, links and files from another app's Share sheet.
//!
//! The native side copies what was shared before its grant lapses: Android's
//! `MainActivity` into `<cache>/share-inbox`, the iOS Share Extension into
//! `share-inbox` of the App Group. This module is the only reader: the webview
//! never names a path, it just asks for the pending share and gets the content
//! back as ordinary composer attachments. Reading is a peek: the queue and the
//! staged files stay until `ack_pending_share`.

#![cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]

use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::commands::error::CommandResult;
use crate::commands::read_grants::ReadGrants;
use satchel_core::drafts::outgoing::OutgoingAttachmentInput;

#[cfg(target_os = "android")]
use tauri::{
    ipc::{Channel, InvokeResponseBody},
    plugin::PluginHandle,
    Emitter, Manager,
};

/// Same numbers as `src/utils/attachmentLimits.ts`.
const MAX_FILE_BYTES: u64 = 25_000_000;
const MAX_TOTAL_BYTES: u64 = 20_000_000;
/// Must match `ShareInbox.DIRECTORY` (Android) and `ShareStaging.directory` (iOS).
const INBOX_DIRECTORY: &str = "share-inbox";

/// The iOS queue: one directory per share under the App Group's inbox, published
/// by its `share.json` (written by `ShareStaging.swift`). The extension evicts
/// concurrently, so a share is renamed to `claimed-<token>` before it is read:
/// whoever renames first owns it, and no lock outlives a suspended process.
#[cfg(any(target_os = "ios", test))]
mod app_group {
    use std::io::{self, Read as _};
    use std::path::Path;

    use serde::Deserialize;

    use super::NativeShare;

    /// Must match `ShareStaging.appGroup` and the entitlements.
    pub(super) const APP_GROUP: &str = "group.de.tbuck.satchel";
    const METADATA: &str = "share.json";
    const DROPPED_PREFIX: &str = "dropped-";
    pub(super) const CLAIMED_PREFIX: &str = "claimed-";
    /// Must match `ShareLimits.maxMetadataBytes`.
    const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Published {
        created_at: u64,
        #[serde(flatten)]
        share: NativeShare,
    }

    fn is_token(name: &str) -> bool {
        uuid::Uuid::parse_str(name).is_ok_and(|id| id.hyphenated().to_string() == name)
    }

    fn published(directory: &Path) -> Option<Published> {
        let file = std::fs::File::open(directory.join(METADATA)).ok()?;
        let mut json = Vec::new();
        file.take(MAX_METADATA_BYTES).read_to_end(&mut json).ok()?;
        serde_json::from_slice(&json).ok()
    }

    fn names(directory: &Path) -> io::Result<Vec<String>> {
        match std::fs::read_dir(directory) {
            Ok(entries) => Ok(entries
                .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                .collect()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    /// The oldest published share under `prefix` that is not in `skip`.
    fn oldest<'a>(
        root: &Path,
        entries: &'a [String],
        prefix: &str,
        skip: &[String],
    ) -> Option<(&'a str, NativeShare)> {
        entries
            .iter()
            .filter_map(|name| {
                let token = name.strip_prefix(prefix).filter(|token| is_token(token))?;
                if skip.iter().any(|skipped| skipped == token) {
                    return None;
                }
                Some((token, published(&root.join(name))?))
            })
            .min_by_key(|(token, entry)| (entry.created_at, *token))
            .map(|(token, entry)| (token, entry.share))
    }

    /// The oldest share not in `skip`, claimed and left in place until acknowledged.
    pub(super) fn peek(root: &Path, skip: &[String]) -> io::Result<Option<NativeShare>> {
        peek_with(root, skip, |_| {})
    }

    /// `before_claim` runs between choosing a share and taking it (tests).
    pub(super) fn peek_with(
        root: &Path,
        skip: &[String],
        mut before_claim: impl FnMut(&Path),
    ) -> io::Result<Option<NativeShare>> {
        loop {
            let entries = names(root)?;
            if let Some((token, share)) = oldest(root, &entries, CLAIMED_PREFIX, skip) {
                return hand_over(root, &entries, token, share).map(Some);
            }
            let Some((token, share)) = oldest(root, &entries, "", skip) else {
                return Ok(None);
            };
            let queued = root.join(token);
            before_claim(&queued);
            match std::fs::rename(&queued, root.join(format!("{CLAIMED_PREFIX}{token}"))) {
                Ok(()) => return hand_over(root, &entries, token, share).map(Some),
                // Evicted first: take the next one.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            }
        }
    }

    fn hand_over(
        root: &Path,
        entries: &[String],
        token: &str,
        mut share: NativeShare,
    ) -> io::Result<NativeShare> {
        let directory = root.join(format!("{CLAIMED_PREFIX}{token}"));
        share.queued = names(root)?
            .iter()
            .filter_map(|name| {
                let waiting = name.strip_prefix(CLAIMED_PREFIX).unwrap_or(name);
                (is_token(waiting) && root.join(name).join(METADATA).is_file())
                    .then(|| waiting.to_owned())
            })
            .collect();
        // Eviction reports move into the head, so acknowledging it drops exactly
        // those that were handed over.
        for marker in entries
            .iter()
            .filter(|name| name.starts_with(DROPPED_PREFIX))
        {
            let _ = std::fs::rename(root.join(marker), directory.join(marker));
        }
        share.dropped_shares = names(&directory)?
            .iter()
            .filter(|name| name.starts_with(DROPPED_PREFIX))
            .count() as u32;
        for file in &mut share.files {
            // Only the name counts: a stored path cannot point elsewhere.
            let name = Path::new(&file.path).file_name().unwrap_or_default();
            file.path = directory.join(name).to_string_lossy().into_owned();
        }
        share.pending = true;
        share.token = Some(token.to_owned());
        Ok(share)
    }

    /// Unknown or repeated tokens are a success.
    pub(super) fn acknowledge(root: &Path, token: &str) -> io::Result<()> {
        if !is_token(token) {
            return Ok(());
        }
        match std::fs::remove_dir_all(root.join(format!("{CLAIMED_PREFIX}{token}"))) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    /// `None` when the build carries no App Group entitlement.
    #[cfg(target_os = "ios")]
    pub(super) fn inbox() -> Option<std::path::PathBuf> {
        use objc2_foundation::{NSFileManager, NSString};
        let container = NSFileManager::defaultManager()
            .containerURLForSecurityApplicationGroupIdentifier(&NSString::from_str(APP_GROUP));
        let path = container.and_then(|url| url.path());
        if path.is_none() {
            tracing::warn!("the share inbox's App Group is not available");
        }
        path.map(|path| std::path::PathBuf::from(path.to_string()).join(super::INBOX_DIRECTORY))
    }
}

#[cfg(target_os = "android")]
struct NativeShareTarget<R: tauri::Runtime>(PluginHandle<R>);

#[cfg(target_os = "android")]
#[derive(Serialize)]
struct AndroidShareEventHandler {
    handler: Channel,
}

pub fn init<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    let builder = tauri::plugin::Builder::new("satchel-share-target");
    #[cfg(target_os = "android")]
    let builder = builder.setup(|app, api| {
        let handle = api.register_android_plugin("de.tbuck.satchel.share", "SharePlugin")?;
        let app_handle = app.clone();
        handle.run_mobile_plugin::<()>(
            "setShareEventHandler",
            AndroidShareEventHandler {
                handler: Channel::new(move |_event: InvokeResponseBody| {
                    let _ = app_handle.emit("mobile:share-ready", ());
                    Ok(())
                }),
            },
        )?;
        app.manage(NativeShareTarget(handle));
        Ok(())
    });
    builder.build()
}

/// What the plugin reports for one staged share.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct NativeShare {
    pending: bool,
    token: Option<String>,
    queued: Vec<String>,
    omitted: u32,
    dropped_shares: u32,
    subject: Option<String>,
    text: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    files: Vec<NativeFile>,
    rejected: Vec<NativeRejected>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeFile {
    path: String,
    name: String,
    mime_type: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct NativeRejected {
    name: String,
    reason: String,
    used_bytes: u64,
}

impl Default for NativeRejected {
    fn default() -> Self {
        Self {
            name: String::new(),
            reason: "readFailed".into(),
            used_bytes: 0,
        }
    }
}

/// A file that was not attached. `reason` is `tooLarge`, `totalExceeded` or
/// `readFailed`; the frontend turns it into a message.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/share_target/")
)]
pub struct RejectedShareFile {
    name: String,
    reason: String,
    used_bytes: u64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/share_target/")
)]
pub struct SharedContent {
    /// Names the share for `ack_pending_share`.
    token: String,
    subject: Option<String>,
    text: Option<String>,
    to: Vec<String>,
    cc: Vec<String>,
    bcc: Vec<String>,
    attachments: Vec<OutgoingAttachmentInput>,
    rejected: Vec<RejectedShareFile>,
    /// Files past the per-share cap that were never looked at.
    omitted_files: u32,
    /// Queued shares evicted before this one arrived.
    dropped_shares: u32,
    /// Every share waiting, this one included: a new token means another arrived.
    /// Android names only this one and announces new shares itself.
    queued: Vec<String>,
}

fn rejected(name: &str, reason: &str, used_bytes: u64) -> RejectedShareFile {
    let reason = match reason {
        "tooLarge" | "totalExceeded" => reason,
        _ => "readFailed",
    };
    RejectedShareFile {
        name: name.chars().take(200).collect(),
        reason: reason.into(),
        used_bytes,
    }
}

/// `path` as a canonical file inside `root`, or `None`. A path the plugin did
/// not stage (or a symlink out of the inbox) is never read.
fn staged_file(root: &Path, path: &Path) -> Option<PathBuf> {
    let root = std::fs::canonicalize(root).ok()?;
    let canonical = std::fs::canonicalize(path).ok()?;
    (canonical.starts_with(&root) && canonical != root && canonical.is_file()).then_some(canonical)
}

/// Read what the plugin staged, granting and reading each file. Nothing is deleted here.
fn load(root: &Path, native: NativeShare, grants: &ReadGrants) -> SharedContent {
    let mut attachments = Vec::new();
    let mut rejections: Vec<RejectedShareFile> = native
        .rejected
        .iter()
        .map(|item| rejected(&item.name, &item.reason, item.used_bytes))
        .collect();
    let mut used = 0u64;
    for file in &native.files {
        let name = file.name.clone();
        let Some(path) = staged_file(root, Path::new(&file.path)) else {
            rejections.push(rejected(&name, "readFailed", 0));
            continue;
        };
        // The inbox is OS-handed content, so the grant is created here, on the
        // native side, and read back through the same gate as every other path.
        grants.grant_file(&path);
        let outcome = match grants
            .file(&path)
            .ok()
            .and_then(|granted| Some((std::fs::metadata(&granted).ok()?.len(), granted)))
        {
            None => Err("readFailed"),
            Some((length, _)) if length > MAX_FILE_BYTES => Err("tooLarge"),
            Some((length, _)) if used + length > MAX_TOTAL_BYTES => Err("totalExceeded"),
            Some((length, granted)) => std::fs::read(granted)
                .map(|bytes| (bytes, length))
                .map_err(|_| "readFailed"),
        };
        match outcome {
            Ok((bytes, length)) => {
                used += length;
                attachments.push(OutgoingAttachmentInput {
                    filename: name,
                    mime_type: safe_mime(&file.mime_type),
                    content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                    content_id: None,
                    inline: false,
                });
            }
            Err(reason) => rejections.push(rejected(&name, reason, used)),
        }
    }
    let token = native.token.unwrap_or_default();
    let queued = if native.queued.is_empty() {
        vec![token.clone()]
    } else {
        native.queued
    };
    SharedContent {
        token,
        queued,
        subject: native.subject,
        text: native.text,
        to: native.to,
        cc: native.cc,
        bcc: native.bcc,
        attachments,
        rejected: rejections,
        omitted_files: native.omitted,
        dropped_shares: native.dropped_shares,
    }
}

fn safe_mime(value: &str) -> String {
    let valid = value.split_once('/').is_some_and(|(kind, subtype)| {
        let token = |part: &str| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte))
        };
        token(kind) && token(subtype)
    });
    if valid {
        value.to_ascii_lowercase()
    } else {
        "application/octet-stream".into()
    }
}

/// The oldest share in the native queue not in `skip` (those the webview still
/// holds), left in place. Safe to call when nothing is pending and on platforms
/// without a share target.
#[tauri::command]
pub async fn take_pending_share(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
    skip: Vec<String>,
) -> CommandResult<Option<SharedContent>> {
    #[cfg(target_os = "android")]
    {
        let native: NativeShare = app
            .state::<NativeShareTarget<tauri::Wry>>()
            .0
            .run_mobile_plugin_async("peekPendingShare", serde_json::json!({ "skip": skip }))
            .await
            .map_err(|error| format!("Android share handover failed: {error}"))?;
        if !native.pending {
            return Ok(None);
        }
        let root = app
            .path()
            .app_cache_dir()
            .map_err(|error| error.to_string())?
            .join(INBOX_DIRECTORY);
        return Ok(Some(load(&root, native, &state.read_grants)));
    }
    #[cfg(target_os = "ios")]
    {
        let _ = app;
        let Some(root) = app_group::inbox() else {
            return Ok(None);
        };
        let native = app_group::peek(&root, &skip)
            .map_err(|error| format!("iOS share handover failed: {error}"))?;
        return Ok(native.map(|native| load(&root, native, &state.read_grants)));
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, state, skip);
        Ok(None)
    }
}

/// The composer has the share: drop it from the native queue and delete its
/// staged files. An unknown or already acknowledged token is a success.
#[tauri::command]
pub async fn ack_pending_share(app: tauri::AppHandle, token: String) -> CommandResult<()> {
    #[cfg(target_os = "android")]
    {
        app.state::<NativeShareTarget<tauri::Wry>>()
            .0
            .run_mobile_plugin_async::<serde_json::Value>(
                "acknowledgeShare",
                serde_json::json!({ "token": token }),
            )
            .await
            .map_err(|error| format!("Android share acknowledgement failed: {error}"))?;
        Ok(())
    }
    #[cfg(target_os = "ios")]
    {
        let _ = app;
        if let Some(root) = app_group::inbox() {
            app_group::acknowledge(&root, &token)
                .map_err(|error| format!("iOS share acknowledgement failed: {error}"))?;
        }
        Ok(())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, token);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn native(files: &[(&Path, &str)]) -> NativeShare {
        NativeShare {
            pending: true,
            token: Some("t-1".into()),
            text: Some("hello".into()),
            files: files
                .iter()
                .map(|(path, name)| NativeFile {
                    path: path.to_string_lossy().into_owned(),
                    name: (*name).into(),
                    mime_type: "IMAGE/PNG".into(),
                })
                .collect(),
            ..Default::default()
        }
    }

    fn staged(root: &Path, index: &str, bytes: &[u8]) -> PathBuf {
        let directory = root.join("share-1");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(index);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn peeking_reads_staged_files_and_leaves_them_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        let path = staged(&root, "0", b"abc");
        let grants = ReadGrants::default();
        let shared = load(&root, native(&[(&path, "a.png")]), &grants);
        assert_eq!(shared.attachments.len(), 1);
        assert_eq!(shared.attachments[0].filename, "a.png");
        assert_eq!(shared.attachments[0].mime_type, "image/png");
        assert_eq!(shared.attachments[0].content_base64, "YWJj");
        assert!(shared.rejected.is_empty());
        assert!(path.exists());
        assert_eq!(shared.text.as_deref(), Some("hello"));
        assert_eq!(shared.token, "t-1");
        assert_eq!(shared.queued, ["t-1"]);
        assert_eq!((shared.omitted_files, shared.dropped_shares), (0, 0));
    }

    #[test]
    fn a_path_outside_the_inbox_is_never_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        std::fs::create_dir_all(&root).unwrap();
        let secret = dir.path().join("satchel.db");
        std::fs::write(&secret, b"secret").unwrap();
        #[cfg(unix)]
        let link = {
            let link = root.join("link");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            link
        };
        let grants = ReadGrants::default();
        let mut files = vec![(secret.as_path(), "db")];
        #[cfg(unix)]
        files.push((link.as_path(), "link"));
        let shared = load(&root, native(&files), &grants);
        assert!(shared.attachments.is_empty());
        assert_eq!(shared.rejected.len(), files.len());
        assert!(secret.exists());
        // Nothing was granted to the webview's later calls either.
        assert!(grants.file(&secret).is_err());
    }

    #[test]
    fn limits_match_the_composer() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        let first = staged(&root, "0", &vec![0; 12_000_000]);
        let second = staged(&root, "1", &vec![0; 9_000_000]);
        let huge = staged(&root, "2", &vec![0; 25_000_001]);
        let grants = ReadGrants::default();
        let shared = load(
            &root,
            native(&[(&first, "a"), (&second, "b"), (&huge, "c")]),
            &grants,
        );
        assert_eq!(shared.attachments.len(), 1);
        let reasons: Vec<_> = shared.rejected.iter().map(|r| r.reason.as_str()).collect();
        assert_eq!(reasons, ["totalExceeded", "tooLarge"]);
        assert!(first.exists() && second.exists() && huge.exists());
    }

    #[test]
    fn unknown_reasons_and_mime_types_are_normalised() {
        assert_eq!(rejected("x", "whatever", 0).reason, "readFailed");
        assert_eq!(safe_mime("text/plain; x=y"), "application/octet-stream");
        assert_eq!(safe_mime("*/*"), "application/octet-stream");
        assert_eq!(safe_mime("Application/PDF"), "application/pdf");
    }

    const FIXTURE: &str = include_str!("../../../tests/ios-share-staging/share.json");
    const FIRST: &str = "00000000-0000-4000-8000-000000000001";
    const SECOND: &str = "00000000-0000-4000-8000-000000000002";

    /// A share as `ShareStaging.swift` leaves it (the fixture its host test compares to).
    fn publish(root: &Path, token: &str, created_at: u64) -> PathBuf {
        let directory = root.join(token);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("0"), b"abc").unwrap();
        let mut json: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        json["token"] = token.into();
        json["createdAt"] = created_at.into();
        std::fs::write(directory.join("share.json"), json.to_string()).unwrap();
        directory
    }

    fn peek(root: &Path) -> Option<SharedContent> {
        app_group::peek(root, &[])
            .unwrap()
            .map(|native| load(root, native, &ReadGrants::default()))
    }

    fn claimed(root: &Path, token: &str) -> PathBuf {
        root.join(format!("{}{token}", app_group::CLAIMED_PREFIX))
    }

    /// What the extension may remove: shares nobody has claimed.
    fn evict(root: &Path, token: &str) {
        let _ = std::fs::rename(root.join(token), root.join(format!("dropped-{token}")));
    }

    #[test]
    fn a_share_evicted_by_a_dying_extension_is_still_reported() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        publish(&root, FIRST, 1);
        publish(&root, SECOND, 2);
        // Renamed, then nothing else happened: its files are still in the record.
        evict(&root, FIRST);
        let shared = peek(&root).unwrap();
        assert_eq!((shared.token.as_str(), shared.dropped_shares), (SECOND, 1));
        app_group::acknowledge(&root, SECOND).unwrap();
        assert!(peek(&root).is_none());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn a_skipped_share_stays_claimed_while_the_next_one_is_handed_over() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        publish(&root, FIRST, 1);
        publish(&root, SECOND, 2);
        assert_eq!(peek(&root).unwrap().token, FIRST);

        let skip = [FIRST.to_owned()];
        let next = app_group::peek(&root, &skip).unwrap().unwrap();
        assert_eq!(next.token.as_deref(), Some(SECOND));
        assert!(claimed(&root, FIRST).exists());
        let both = [FIRST.to_owned(), SECOND.to_owned()];
        assert!(app_group::peek(&root, &both).unwrap().is_none());
        assert_eq!(peek(&root).unwrap().token, FIRST);
    }

    #[test]
    fn a_peek_names_every_waiting_share() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        publish(&root, FIRST, 1);
        assert_eq!(peek(&root).unwrap().queued, [FIRST]);
        publish(&root, SECOND, 2);
        let mut queued = peek(&root).unwrap().queued;
        queued.sort();
        assert_eq!(queued, [FIRST, SECOND]);
    }

    #[test]
    fn a_sixth_share_arriving_during_a_peek_cannot_remove_what_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        publish(&root, FIRST, 1);
        publish(&root, SECOND, 2);
        let native = app_group::peek(&root, &[]).unwrap().unwrap();
        // Paused between peek and load; the extension evicts all it can reach.
        evict(&root, FIRST);
        evict(&root, SECOND);
        let shared = load(&root, native, &ReadGrants::default());
        assert_eq!(shared.token, FIRST);
        assert_eq!(shared.attachments[0].content_base64, "YWJj");
        assert_eq!(peek(&root).unwrap().token, FIRST);
    }

    #[test]
    fn an_eviction_that_wins_the_claim_hands_over_the_next_share() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        publish(&root, FIRST, 1);
        publish(&root, SECOND, 2);
        let native = app_group::peek_with(&root, &[], |queued| {
            if queued.ends_with(FIRST) {
                evict(&root, FIRST);
            }
        });
        let native = native.unwrap().unwrap();
        assert_eq!(native.token.as_deref(), Some(SECOND));
    }

    #[test]
    fn the_widest_share_the_extension_writes_is_still_read() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        let directory = publish(&root, FIRST, 1);
        let mut json: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        // 200,000 UTF-16 units of the longest JSON escape, and 50 full names.
        json["text"] = "\u{1}".repeat(200_000).into();
        json["subject"] = "\u{1}".repeat(998).into();
        json["rejected"] = vec![
            serde_json::json!({ "name": "\u{1}".repeat(120), "reason": "readFailed", "usedBytes": 0 });
            50
        ]
        .into();
        std::fs::write(directory.join("share.json"), json.to_string()).unwrap();
        assert_eq!(peek(&root).unwrap().text.unwrap().len(), 200_000);
    }

    #[test]
    fn app_group_shares_are_peeked_in_order_until_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        assert!(peek(&root).is_none());
        publish(&root, SECOND, 1);
        publish(&root, FIRST, 2);
        // Still being written: no share.json.
        std::fs::create_dir_all(root.join("00000000-0000-4000-8000-000000000000")).unwrap();

        let shared = peek(&root).unwrap();
        assert_eq!(shared.token, SECOND);
        assert_eq!(shared.subject.as_deref(), Some("Page"));
        assert_eq!(shared.text.as_deref(), Some("https://example.org/a"));
        assert_eq!(shared.attachments[0].filename, "a.png");
        assert_eq!(shared.attachments[0].content_base64, "YWJj");
        assert_eq!(shared.rejected[0].reason, "readFailed");
        assert_eq!(peek(&root).unwrap().token, SECOND);

        app_group::acknowledge(&root, SECOND).unwrap();
        app_group::acknowledge(&root, SECOND).unwrap();
        assert!(!root.join(SECOND).exists() && !claimed(&root, SECOND).exists());
        assert_eq!(peek(&root).unwrap().token, FIRST);
    }

    #[test]
    fn evictions_are_reported_until_their_share_is_acknowledged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        publish(&root, FIRST, 1);
        publish(&root, SECOND, 2);
        std::fs::write(root.join("dropped-a"), b"").unwrap();
        assert_eq!(peek(&root).unwrap().dropped_shares, 1);
        assert_eq!(peek(&root).unwrap().dropped_shares, 1);
        std::fs::write(root.join("dropped-b"), b"").unwrap();
        assert_eq!(peek(&root).unwrap().dropped_shares, 2);
        app_group::acknowledge(&root, FIRST).unwrap();
        assert_eq!(peek(&root).unwrap().dropped_shares, 0);
    }

    #[test]
    fn app_group_paths_and_tokens_cannot_leave_the_inbox() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(INBOX_DIRECTORY);
        let secret = dir.path().join("satchel.db");
        std::fs::write(&secret, b"secret").unwrap();
        let directory = publish(&root, FIRST, 1);
        let mut json: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        json["files"][0]["path"] = secret.to_string_lossy().into_owned().into();
        std::fs::write(directory.join("share.json"), json.to_string()).unwrap();
        let shared = peek(&root).unwrap();
        assert!(shared.attachments.is_empty());
        for token in ["..", "", "../satchel.db"] {
            app_group::acknowledge(&root, token).unwrap();
        }
        assert!(secret.exists() && !directory.exists() && claimed(&root, FIRST).exists());
    }

    #[test]
    fn the_inbox_names_and_limits_match_the_extension() {
        let staging = include_str!("../../ios/ShareExtension/ShareStaging.swift");
        for name in [
            app_group::APP_GROUP,
            INBOX_DIRECTORY,
            app_group::CLAIMED_PREFIX,
        ] {
            assert!(staging.contains(&format!("\"{name}\"")), "{name}");
        }
        assert!(staging.contains("maxMetadataBytes = 4 * 1024 * 1024"));
    }

    #[test]
    fn native_payloads_deserialize_with_defaults() {
        let none: NativeShare = serde_json::from_str(r#"{"pending":false}"#).unwrap();
        assert!(!none.pending && none.files.is_empty());
        let some: NativeShare = serde_json::from_str(
            r#"{"pending":true,"token":"abc","omitted":3,"droppedShares":1,"subject":null,"text":"t","files":[{"path":"/x","name":"n","mimeType":"a/b","size":1}],"rejected":[{"name":"r","reason":"tooLarge"}]}"#,
        )
        .unwrap();
        assert_eq!(some.files[0].name, "n");
        assert_eq!(
            (some.token.as_deref(), some.omitted, some.dropped_shares),
            (Some("abc"), 3, 1)
        );
        assert_eq!(some.rejected[0].used_bytes, 0);
    }
}
