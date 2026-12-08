//! Android share target: text, links and files from another app's Share sheet.
//!
//! `MainActivity` copies the shared streams into `<cache>/share-inbox` before
//! the other app's `content://` grant lapses. This module is the only reader:
//! the webview never names a path, it just asks for the pending share and gets
//! the content back as ordinary composer attachments. Reading is a peek: the
//! native queue and the staged files stay until `ack_pending_share`.

#![cfg_attr(not(target_os = "android"), allow(dead_code))]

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
/// Must match `ShareInbox.DIRECTORY` in the Android project.
const INBOX_DIRECTORY: &str = "share-inbox";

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
    SharedContent {
        token: native.token.unwrap_or_default(),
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

/// The share at the head of the native queue, if any, left in place. Safe to
/// call when nothing is pending and on platforms without a share target.
#[tauri::command]
pub async fn take_pending_share(
    app: tauri::AppHandle,
    state: tauri::State<'_, crate::AppState>,
) -> CommandResult<Option<SharedContent>> {
    #[cfg(target_os = "android")]
    {
        let native: NativeShare = app
            .state::<NativeShareTarget<tauri::Wry>>()
            .0
            .run_mobile_plugin_async("peekPendingShare", serde_json::json!({}))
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
    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, state);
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
    #[cfg(not(target_os = "android"))]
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
