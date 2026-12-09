//! ZIP attachments, looked into without unpacking them.
//!
//! The listing reads only the central directory; nothing is decompressed and
//! nothing is written next to the cached file. A single entry is decompressed
//! into memory, bounded, and only when the preview asks for it.

use std::io::{BufReader, Read, Seek};

use base64::Engine;
use satchel_core::utils::filename::strip_filename_controls;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::AppHandle;
use zip::result::ZipError;

use super::attachments::{attachment_open_risk, prepare_attachment_inner, DownloadAttachmentInput};
use crate::commands::error::{CommandError, CommandResult};

/// Rows past this are counted, not listed. An archive of tens of thousands of
/// files is a backup, not something anyone scrolls through in a preview.
const MAX_LISTED_ENTRIES: usize = 2_000;

/// Largest entry handed to the preview, after decompression. It crosses IPC
/// as base64, which costs several times its size while in flight.
pub(crate) const MAX_PREVIEW_ENTRY_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/attachment_archive/")
)]
pub struct ArchiveListing {
    pub entries: Vec<ArchiveEntry>,
    /// All entries in the archive, listed or not.
    pub total_entries: u32,
    /// Entries larger than this are listed but cannot be previewed.
    pub preview_limit_bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/attachment_archive/")
)]
pub struct ArchiveEntry {
    /// Position in the central directory; the key for reading the entry.
    pub index: u32,
    /// The stored path, control and bidi characters removed. Never a filesystem path.
    pub name: String,
    pub size: u64,
    pub is_dir: bool,
    pub encrypted: bool,
    /// The same classification the open-with-system gate applies.
    pub executable: bool,
    pub double_extension: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/attachment_archive/", optional_fields = nullable)
)]
pub struct ArchiveEntryInput {
    pub attachment_id: String,
    pub index: u32,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/attachment_archive/")
)]
pub struct ArchiveEntryContent {
    pub name: String,
    pub data_base64: String,
}

#[tauri::command]
pub async fn list_attachment_archive(
    app: AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    input: DownloadAttachmentInput,
) -> CommandResult<ArchiveListing> {
    let prepared = prepare_attachment_inner(&app, pool.inner(), input).await?;
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&prepared.cached_path)
            .map_err(|err| CommandError::unexpected(format!("open archive: {err}")))?;
        list_archive(BufReader::new(file))
    })
    .await
    .map_err(CommandError::unexpected)?
}

#[tauri::command]
pub async fn read_attachment_archive_entry(
    app: AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    input: ArchiveEntryInput,
) -> CommandResult<ArchiveEntryContent> {
    let index = input.index;
    let prepared = prepare_attachment_inner(
        &app,
        pool.inner(),
        DownloadAttachmentInput {
            attachment_id: input.attachment_id,
        },
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&prepared.cached_path)
            .map_err(|err| CommandError::unexpected(format!("open archive: {err}")))?;
        let (name, bytes) = read_entry(BufReader::new(file), index, MAX_PREVIEW_ENTRY_BYTES)?;
        Ok(ArchiveEntryContent {
            name,
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    })
    .await
    .map_err(CommandError::unexpected)?
}

fn open_archive<R: Read + Seek>(reader: R) -> CommandResult<zip::ZipArchive<R>> {
    zip::ZipArchive::new(reader).map_err(|_| CommandError::new("backend.errors.archiveUnreadable"))
}

fn display_name(raw: &[u8], decoded: Option<&str>) -> String {
    let name = decoded.map_or_else(|| String::from_utf8_lossy(raw).into_owned(), str::to_string);
    strip_filename_controls(&name)
}

pub(crate) fn list_archive<R: Read + Seek>(reader: R) -> CommandResult<ArchiveListing> {
    let mut archive = open_archive(reader)?;
    let total = archive.len();
    let mut entries = Vec::with_capacity(total.min(MAX_LISTED_ENTRIES));
    for index in 0..total.min(MAX_LISTED_ENTRIES) {
        let entry = archive
            .by_index_raw(index)
            .map_err(|_| CommandError::new("backend.errors.archiveUnreadable"))?;
        let name = display_name(entry.name_raw(), entry.name().ok().as_deref());
        let is_dir = entry.is_dir();
        let risk = (!is_dir).then(|| attachment_open_risk(leaf_name(&name)));
        entries.push(ArchiveEntry {
            index: u32::try_from(index).unwrap_or(u32::MAX),
            name,
            size: entry.size(),
            is_dir,
            encrypted: entry.encrypted(),
            executable: risk.as_ref().is_some_and(|risk| risk.executable),
            double_extension: risk.as_ref().is_some_and(|risk| risk.double_extension),
        });
    }
    Ok(ArchiveListing {
        entries,
        total_entries: u32::try_from(total).unwrap_or(u32::MAX),
        preview_limit_bytes: MAX_PREVIEW_ENTRY_BYTES,
    })
}

fn leaf_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

pub(crate) fn read_entry<R: Read + Seek>(
    reader: R,
    index: u32,
    limit: u64,
) -> CommandResult<(String, Vec<u8>)> {
    let mut archive = open_archive(reader)?;
    let index = usize::try_from(index).unwrap_or(usize::MAX);
    if index >= archive.len() {
        return Err(CommandError::new("backend.errors.archiveUnreadable"));
    }
    {
        // Check the declared metadata before any decompressor runs.
        let raw = archive
            .by_index_raw(index)
            .map_err(|_| CommandError::new("backend.errors.archiveUnreadable"))?;
        if raw.encrypted() {
            return Err(CommandError::new("backend.errors.archiveEntryEncrypted"));
        }
        if raw.is_dir() {
            return Err(CommandError::new("backend.errors.archiveUnreadable"));
        }
        if raw.size() > limit {
            return Err(too_large(limit));
        }
    }
    let entry = archive.by_index(index).map_err(|error| match error {
        ZipError::UnsupportedArchive(_) | ZipError::CompressionMethodNotSupported(_) => {
            CommandError::new("backend.errors.archiveEntryUnsupported")
        }
        _ => CommandError::new("backend.errors.archiveUnreadable"),
    })?;
    let name = display_name(entry.name_raw(), entry.name().ok().as_deref());
    // The declared size is the archive's claim; the bound holds whatever it says.
    let mut bytes = Vec::new();
    entry
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| CommandError::new("backend.errors.archiveUnreadable"))?;
    if bytes.len() as u64 > limit {
        return Err(too_large(limit));
    }
    Ok((name, bytes))
}

fn too_large(limit: u64) -> CommandError {
    CommandError::new("backend.errors.archiveEntryTooLarge")
        .with_param("limit", limit / (1024 * 1024))
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;
    use zip::CompressionMethod;

    use super::*;

    fn archive(files: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes, method) in files {
            if name.ends_with('/') {
                writer
                    .add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
                continue;
            }
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(*method),
                )
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn lists_entries_with_their_risk() {
        let bytes = archive(&[
            ("docs/", b"", CompressionMethod::Stored),
            ("docs/swagger.json", b"{}", CompressionMethod::Deflated),
            ("rechnung.pdf.exe", b"MZ", CompressionMethod::Stored),
            ("evil\u{202e}fdp.exe", b"MZ", CompressionMethod::Stored),
        ]);
        let listing = list_archive(Cursor::new(bytes)).unwrap();
        assert_eq!(listing.total_entries, 4);
        let names: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "docs/",
                "docs/swagger.json",
                "rechnung.pdf.exe",
                "evilfdp.exe"
            ]
        );
        assert!(listing.entries[0].is_dir);
        assert!(!listing.entries[0].executable);
        assert_eq!(listing.entries[1].size, 2);
        assert!(!listing.entries[1].executable);
        assert!(listing.entries[2].executable && listing.entries[2].double_extension);
        assert!(listing.entries[3].executable);
    }

    #[test]
    fn caps_the_listing_but_counts_everything() {
        let names: Vec<String> = (0..MAX_LISTED_ENTRIES + 5)
            .map(|index| format!("f{index}.txt"))
            .collect();
        let files: Vec<_> = names
            .iter()
            .map(|name| (name.as_str(), &b""[..], CompressionMethod::Stored))
            .collect();
        let listing = list_archive(Cursor::new(archive(&files))).unwrap();
        assert_eq!(listing.entries.len(), MAX_LISTED_ENTRIES);
        assert_eq!(listing.total_entries as usize, MAX_LISTED_ENTRIES + 5);
    }

    #[test]
    fn rejects_what_is_not_a_zip() {
        let error = list_archive(Cursor::new(b"not a zip".to_vec())).unwrap_err();
        assert_eq!(error.key, "backend.errors.archiveUnreadable");
    }

    #[test]
    fn reads_one_entry() {
        let bytes = archive(&[
            ("a.txt", b"first", CompressionMethod::Stored),
            ("b.txt", b"second", CompressionMethod::Deflated),
        ]);
        let (name, content) = read_entry(Cursor::new(bytes), 1, 1024).unwrap();
        assert_eq!(name, "b.txt");
        assert_eq!(content, b"second");
    }

    #[test]
    fn refuses_entries_over_the_bound() {
        let payload = vec![0u8; 4096];
        let bytes = archive(&[("zeros.bin", &payload, CompressionMethod::Deflated)]);
        let error = read_entry(Cursor::new(bytes), 0, 1024).unwrap_err();
        assert_eq!(error.key, "backend.errors.archiveEntryTooLarge");
    }

    #[test]
    fn bound_holds_when_the_declared_size_lies() {
        let payload = vec![0u8; 4096];
        let mut bytes = archive(&[("zeros.bin", &payload, CompressionMethod::Deflated)]);
        // Rewrite the uncompressed size in both headers to claim 16 bytes.
        for signature in [&b"PK\x03\x04"[..], &b"PK\x01\x02"[..]] {
            let at = bytes
                .windows(4)
                .position(|window| window == signature)
                .unwrap();
            let field = if signature[2] == 3 { at + 22 } else { at + 24 };
            bytes[field..field + 4].copy_from_slice(&16u32.to_le_bytes());
        }
        let result = read_entry(Cursor::new(bytes), 0, 1024);
        let error = result.unwrap_err();
        assert!(
            matches!(
                error.key.as_str(),
                "backend.errors.archiveEntryTooLarge" | "backend.errors.archiveUnreadable"
            ),
            "{}",
            error.key
        );
    }

    #[test]
    fn rejects_an_index_past_the_end() {
        let bytes = archive(&[("a.txt", b"first", CompressionMethod::Stored)]);
        let error = read_entry(Cursor::new(bytes), 7, 1024).unwrap_err();
        assert_eq!(error.key, "backend.errors.archiveUnreadable");
    }
}
