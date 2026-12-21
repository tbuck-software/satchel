//! Copies mail to the clipboard with its pictures.
//!
//! The frontend builds the words (plain text, and HTML whose images are
//! `satchel-clipboard:<n>` placeholders); this module fetches the pictures,
//! writes each one to a file in the app's cache, and hands the lot to the
//! platform:
//!
//! - **macOS**: one pasteboard item with the text, the HTML (pictures as
//!   `data:` URLs) and a web archive (pictures as subresources), then one item
//!   per picture holding only its `public.file-url`. Chromium lists every
//!   item's file URL as `clipboardData.files` beside the text and HTML, so an
//!   Electron app attaches the pictures while the text pastes as text; WebKit
//!   (Mail, Notes, TextEdit) reads the web archive first and places them inline.
//! - **Windows and Linux**: the HTML with the pictures embedded, and the text
//!   as its fallback. No file items.
//! - **Mobile**: the text alone (a documented follow-up).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::{AppHandle, Manager};

use crate::commands::attachments::{prepare_attachment_inner, DownloadAttachmentInput};
use crate::commands::error::{CommandError, CommandResult};

/// The scheme the frontend writes where a picture goes.
const PLACEHOLDER: &str = "satchel-clipboard:";
/// Enough for a long thread of photos; more is skipped, and reported.
const MAX_IMAGES: usize = 40;
const MAX_IMAGE_BYTES_TOTAL: u64 = 64 * 1024 * 1024;
/// Above this the HTML flavour points at the files instead of carrying them.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MAX_INLINE_HTML_IMAGE_BYTES: usize = 16 * 1024 * 1024;
/// Earlier copies kept on disk: an app may still be reading the last one.
const KEPT_BATCHES: usize = 3;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/rich_clipboard/", optional_fields = nullable)
)]
pub struct RichClipboardImageInput {
    /// The name the picture is pasted under, extension included.
    pub file_name: String,
    /// A stored attachment; the backend reads its bytes.
    #[serde(default)]
    pub attachment_id: Option<String>,
    /// Bytes the reader already holds (a selection's pictures).
    #[serde(default)]
    pub data_base64: Option<String>,
    #[serde(default)]
    pub mime_type: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/rich_clipboard/", optional_fields = nullable)
)]
pub struct RichClipboardInput {
    pub text: String,
    /// Images appear as `satchel-clipboard:<index into images>`.
    #[serde(default)]
    pub html: Option<String>,
    #[serde(default)]
    pub images: Vec<RichClipboardImageInput>,
}

/// How the pictures reached the clipboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/rich_clipboard/")
)]
pub enum RichClipboardImageMode {
    /// One file item each, beside the text (macOS).
    Files,
    /// Embedded in the HTML flavour only.
    Inline,
    /// Not at all: this platform's clipboard takes text only.
    None,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/rich_clipboard/")
)]
pub struct RichClipboardResult {
    pub image_mode: RichClipboardImageMode,
    /// Pictures on the clipboard.
    pub images: u32,
    /// Pictures left out: unreadable, or past the limits.
    pub skipped: u32,
}

/// One picture, on disk in this copy's folder.
#[derive(Debug, Clone)]
struct StagedImage {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    path: PathBuf,
    mime_type: String,
    bytes: Vec<u8>,
}

#[tauri::command]
pub async fn write_rich_clipboard(
    app: AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    input: RichClipboardInput,
) -> CommandResult<RichClipboardResult> {
    write_rich_clipboard_inner(&app, pool.inner(), input).await
}

async fn write_rich_clipboard_inner(
    app: &AppHandle,
    pool: &SqlitePool,
    input: RichClipboardInput,
) -> CommandResult<RichClipboardResult> {
    let root = app
        .path()
        .app_cache_dir()
        .map_err(CommandError::unexpected)?
        .join("clipboard");
    let (staged, skipped) = stage_images(app, pool, &root, &input.images).await?;
    let image_count = staged.iter().flatten().count() as u32;
    // Encoding pictures for the HTML is CPU-bound; keep it off the async workers.
    let handle = app.clone();
    let mode = tokio::task::spawn_blocking(move || write_platform(&handle, &input, &staged))
        .await
        .map_err(CommandError::unexpected)??;
    let images = if mode == RichClipboardImageMode::None {
        0
    } else {
        image_count
    };
    Ok(RichClipboardResult {
        image_mode: mode,
        images,
        skipped: skipped + (image_count - images),
    })
}

/// Reads every picture and writes it into a fresh folder under `root`.
/// The result keeps the input's indices; a picture that could not be read is
/// `None` and its placeholder falls back to nothing.
async fn stage_images(
    app: &AppHandle,
    pool: &SqlitePool,
    root: &Path,
    images: &[RichClipboardImageInput],
) -> CommandResult<(Vec<Option<StagedImage>>, u32)> {
    if images.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let batch = root.join(batch_name());
    tokio::fs::create_dir_all(&batch)
        .await
        .map_err(CommandError::unexpected)?;
    prune_batches(root, &batch).await;

    let mut staged = Vec::with_capacity(images.len());
    let mut skipped = 0u32;
    let mut total = 0u64;
    let mut used_names = std::collections::HashSet::new();
    for (index, image) in images.iter().enumerate() {
        if index >= MAX_IMAGES {
            staged.push(None);
            skipped += 1;
            continue;
        }
        let Some((bytes, mime_type)) = read_image(app, pool, image).await else {
            staged.push(None);
            skipped += 1;
            continue;
        };
        total += bytes.len() as u64;
        if total > MAX_IMAGE_BYTES_TOTAL {
            staged.push(None);
            skipped += 1;
            continue;
        }
        let name = unique_name(
            &safe_file_name(&image.file_name, &mime_type, index),
            &mut used_names,
        );
        let path = batch.join(name);
        if tokio::fs::write(&path, &bytes).await.is_err() {
            staged.push(None);
            skipped += 1;
            continue;
        }
        staged.push(Some(StagedImage {
            path,
            mime_type,
            bytes,
        }));
    }
    Ok((staged, skipped))
}

async fn read_image(
    app: &AppHandle,
    pool: &SqlitePool,
    image: &RichClipboardImageInput,
) -> Option<(Vec<u8>, String)> {
    if let Some(data) = image.data_base64.as_deref() {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(data.trim())
            .ok()?;
        let mime = image.mime_type.clone().filter(|mime| is_image_mime(mime))?;
        return Some((bytes, mime));
    }
    let attachment_id = image.attachment_id.clone()?;
    let prepared = prepare_attachment_inner(app, pool, DownloadAttachmentInput { attachment_id })
        .await
        .ok()?;
    let mime = [Some(prepared.mime_type.clone()), image.mime_type.clone()]
        .into_iter()
        .flatten()
        .find(|mime| is_image_mime(mime))?;
    let bytes = tokio::fs::read(&prepared.cached_path).await.ok()?;
    Some((bytes, mime))
}

fn is_image_mime(mime: &str) -> bool {
    let mime = mime.trim().to_ascii_lowercase();
    mime.starts_with("image/") && mime.len() > "image/".len()
}

fn batch_name() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default();
    format!(
        "{millis:015}-{}",
        &uuid::Uuid::new_v4().simple().to_string()[..8]
    )
}

/// Keeps the newest few copies besides `current`; the clipboard has already
/// moved on from the others.
async fn prune_batches(root: &Path, current: &Path) {
    let Ok(mut entries) = tokio::fs::read_dir(root).await else {
        return;
    };
    let mut batches = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path != current && entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
            batches.push(path);
        }
    }
    for path in batches_to_prune(batches, KEPT_BATCHES) {
        let _ = tokio::fs::remove_dir_all(path).await;
    }
}

/// Batch names start with a zero-padded timestamp, so names sort by age.
fn batches_to_prune(mut batches: Vec<PathBuf>, keep: usize) -> Vec<PathBuf> {
    batches.sort();
    let excess = batches.len().saturating_sub(keep);
    batches.truncate(excess);
    batches
}

fn extension_for(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" | "image/pjpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/heic" => "heic",
        "image/heif" => "heif",
        "image/bmp" => "bmp",
        "image/tiff" => "tiff",
        "image/svg+xml" => "svg",
        "image/avif" => "avif",
        _ => "png",
    }
}

/// A plain file name: no folders, no control or reserved characters, and an
/// extension that says what the bytes are — Chromium types a pasted file by
/// its name.
fn safe_file_name(requested: &str, mime: &str, index: usize) -> String {
    let base = requested.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = base
        .chars()
        .map(|character| {
            if character.is_control() || "<>:\"|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').trim();
    let extension = extension_for(mime);
    let stem = match cleaned.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 5 => stem.trim(),
        _ => cleaned,
    };
    let stem: String = stem.chars().take(80).collect();
    if stem.is_empty() {
        format!("image-{}.{extension}", index + 1)
    } else {
        format!("{stem}.{extension}")
    }
}

fn unique_name(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    let (stem, extension) = name.rsplit_once('.').unwrap_or((name, ""));
    let mut candidate = name.to_string();
    let mut counter = 2;
    while !used.insert(candidate.to_lowercase()) {
        candidate = format!("{stem} {counter}.{extension}");
        counter += 1;
    }
    candidate
}

/// `file://` URL for an absolute path, percent-encoded.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn file_url(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut url = String::from("file://");
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' => {
                url.push(*byte as char)
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

#[cfg_attr(mobile, allow(dead_code))]
fn data_url(image: &StagedImage) -> String {
    format!(
        "data:{};base64,{}",
        image.mime_type,
        base64::engine::general_purpose::STANDARD.encode(&image.bytes)
    )
}

/// Puts each picture's URL where the frontend left its placeholder. A picture
/// that did not make it leaves no `<img>` source behind.
#[cfg_attr(mobile, allow(dead_code))]
fn fill_placeholders(html: &str, url_for: impl Fn(usize) -> Option<String>) -> String {
    let mut output = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(PLACEHOLDER) {
        output.push_str(&rest[..at]);
        let after = &rest[at + PLACEHOLDER.len()..];
        let digits = after.chars().take_while(char::is_ascii_digit).count();
        match after[..digits].parse::<usize>().ok() {
            Some(index) => {
                output.push_str(&url_for(index).unwrap_or_default());
                rest = &after[digits..];
            }
            None => {
                output.push_str(PLACEHOLDER);
                rest = after;
            }
        }
    }
    output.push_str(rest);
    output
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// A web archive as an XML property list: WebKit reads it before HTML and
/// keeps the pictures, which it would not fetch from a pasted `file:` URL.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn webarchive_xml(html: &str, resources: &[(String, &StagedImage)]) -> String {
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    let document = format!("<html><head><meta charset=\"utf-8\"></head><body>{html}</body></html>");
    let mut xml = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" ",
        "\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
        "<plist version=\"1.0\"><dict><key>WebMainResource</key><dict>",
    ));
    xml.push_str(&format!(
        "<key>WebResourceData</key><data>{}</data>",
        encode(document.as_bytes())
    ));
    xml.push_str(concat!(
        "<key>WebResourceFrameName</key><string></string>",
        "<key>WebResourceMIMEType</key><string>text/html</string>",
        "<key>WebResourceTextEncodingName</key><string>UTF-8</string>",
        "<key>WebResourceURL</key><string>about:blank</string></dict>",
    ));
    if !resources.is_empty() {
        xml.push_str("<key>WebSubresources</key><array>");
        for (url, image) in resources {
            xml.push_str(&format!(
                concat!(
                    "<dict><key>WebResourceData</key><data>{}</data>",
                    "<key>WebResourceMIMEType</key><string>{}</string>",
                    "<key>WebResourceURL</key><string>{}</string></dict>",
                ),
                encode(&image.bytes),
                xml_escape(&image.mime_type),
                xml_escape(url),
            ));
        }
        xml.push_str("</array>");
    }
    xml.push_str("</dict></plist>\n");
    xml
}

#[cfg(target_os = "macos")]
fn write_platform(
    _app: &AppHandle,
    input: &RichClipboardInput,
    staged: &[Option<StagedImage>],
) -> CommandResult<RichClipboardImageMode> {
    let image_at = |index: usize| staged.get(index).and_then(Option::as_ref);
    let files: Vec<PathBuf> = staged
        .iter()
        .flatten()
        .map(|image| image.path.clone())
        .collect();
    let flavours = input.html.as_deref().map(|html| {
        let inline_bytes: usize = staged.iter().flatten().map(|image| image.bytes.len()).sum();
        let html_flavour = fill_placeholders(html, |index| {
            image_at(index).map(|image| {
                if inline_bytes <= MAX_INLINE_HTML_IMAGE_BYTES {
                    data_url(image)
                } else {
                    file_url(&image.path)
                }
            })
        });
        let archive_html = fill_placeholders(html, |index| {
            image_at(index).map(|image| file_url(&image.path))
        });
        let resources: Vec<(String, &StagedImage)> = staged
            .iter()
            .flatten()
            .map(|image| (file_url(&image.path), image))
            .collect();
        (
            format!("<meta charset=\"utf-8\">{html_flavour}"),
            webarchive_xml(&archive_html, &resources).into_bytes(),
        )
    });
    crate::utils::mac_pasteboard::write(
        &input.text,
        flavours.as_ref().map(|(html, _)| html.as_str()),
        flavours.as_ref().map(|(_, archive)| archive.as_slice()),
        &files,
    )
    .map_err(CommandError::unexpected)?;
    Ok(if files.is_empty() {
        RichClipboardImageMode::None
    } else {
        RichClipboardImageMode::Files
    })
}

#[cfg(all(desktop, not(target_os = "macos")))]
fn write_platform(
    app: &AppHandle,
    input: &RichClipboardInput,
    staged: &[Option<StagedImage>],
) -> CommandResult<RichClipboardImageMode> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let Some(html) = input.html.as_deref() else {
        app.clipboard()
            .write_text(input.text.as_str())
            .map_err(CommandError::unexpected)?;
        return Ok(RichClipboardImageMode::None);
    };
    let html = fill_placeholders(html, |index| {
        staged.get(index).and_then(Option::as_ref).map(data_url)
    });
    app.clipboard()
        .write_html(html.as_str(), Some(input.text.as_str()))
        .map_err(CommandError::unexpected)?;
    Ok(if staged.iter().flatten().next().is_some() {
        RichClipboardImageMode::Inline
    } else {
        RichClipboardImageMode::None
    })
}

#[cfg(mobile)]
fn write_platform(
    app: &AppHandle,
    input: &RichClipboardInput,
    _staged: &[Option<StagedImage>],
) -> CommandResult<RichClipboardImageMode> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    app.clipboard()
        .write_text(input.text.as_str())
        .map_err(CommandError::unexpected)?;
    Ok(RichClipboardImageMode::None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staged(path: &str, mime: &str, bytes: &[u8]) -> StagedImage {
        StagedImage {
            path: PathBuf::from(path),
            mime_type: mime.to_string(),
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn file_names_keep_the_name_and_take_the_type_from_the_bytes() {
        assert_eq!(safe_file_name("Plan.PNG", "image/png", 0), "Plan.png");
        assert_eq!(safe_file_name("photo.jpeg", "image/jpeg", 0), "photo.jpg");
        assert_eq!(
            safe_file_name("../../etc/passwd", "image/png", 0),
            "passwd.png"
        );
        assert_eq!(
            safe_file_name("C:\\x\\shot.gif", "image/gif", 0),
            "shot.gif"
        );
        assert_eq!(safe_file_name("", "image/webp", 2), "image-3.webp");
        assert_eq!(safe_file_name(".hidden", "image/png", 0), "hidden.png");
        assert_eq!(safe_file_name("a<b>:c?.png", "image/png", 0), "a_b__c_.png");
        assert_eq!(
            safe_file_name("logo", "application/x-unknown", 0),
            "logo.png"
        );
    }

    #[test]
    fn repeated_names_are_numbered() {
        let mut used = std::collections::HashSet::new();
        assert_eq!(unique_name("logo.png", &mut used), "logo.png");
        assert_eq!(unique_name("Logo.png", &mut used), "Logo 2.png");
        assert_eq!(unique_name("logo.png", &mut used), "logo 3.png");
    }

    #[test]
    fn placeholders_take_the_url_of_their_picture() {
        let html = r#"<p>a<img src="satchel-clipboard:0"><img src="satchel-clipboard:12"></p>satchel-clipboard:x"#;
        let filled = fill_placeholders(html, |index| {
            (index == 0).then(|| "data:image/png;base64,AA".into())
        });
        assert_eq!(
            filled,
            r#"<p>a<img src="data:image/png;base64,AA"><img src=""></p>satchel-clipboard:x"#
        );
    }

    #[test]
    fn file_urls_are_percent_encoded() {
        assert_eq!(
            file_url(Path::new("/Users/me/Library/Caches/x/Plan März #2.png")),
            "file:///Users/me/Library/Caches/x/Plan%20M%C3%A4rz%20%232.png"
        );
    }

    #[test]
    fn webarchive_carries_the_document_and_each_picture() {
        let image = staged("/tmp/a.png", "image/png", b"png-bytes");
        let xml = webarchive_xml(
            r#"<p>Hi<img src="file:///tmp/a.png"></p>"#,
            &[("file:///tmp/a.png".to_string(), &image)],
        );
        assert!(xml.starts_with("<?xml"));
        assert!(xml.contains("<key>WebMainResource</key>"));
        assert!(xml.contains("<string>text/html</string>"));
        assert!(xml.contains("<key>WebSubresources</key>"));
        assert!(xml.contains("<string>file:///tmp/a.png</string>"));
        let encoded = base64::engine::general_purpose::STANDARD.encode(b"png-bytes");
        assert!(xml.contains(&format!("<data>{encoded}</data>")));
        let document = base64::engine::general_purpose::STANDARD
            .encode(r#"<html><head><meta charset="utf-8"></head><body><p>Hi<img src="file:///tmp/a.png"></p></body></html>"#);
        assert!(xml.contains(&format!("<data>{document}</data>")));
    }

    #[test]
    fn webarchive_without_pictures_has_no_subresources() {
        let xml = webarchive_xml("<p>Text</p>", &[]);
        assert!(!xml.contains("WebSubresources"));
    }

    #[test]
    fn data_urls_carry_the_mime_type() {
        assert_eq!(
            data_url(&staged("/x.gif", "image/gif", b"GIF")),
            "data:image/gif;base64,R0lG"
        );
    }

    #[test]
    fn only_the_newest_batches_survive() {
        let batches = vec![
            PathBuf::from("/c/000000000000003-a"),
            PathBuf::from("/c/000000000000001-b"),
            PathBuf::from("/c/000000000000004-c"),
            PathBuf::from("/c/000000000000002-d"),
        ];
        assert_eq!(
            batches_to_prune(batches, 2),
            vec![
                PathBuf::from("/c/000000000000001-b"),
                PathBuf::from("/c/000000000000002-d"),
            ]
        );
        assert!(batches_to_prune(vec![PathBuf::from("/c/1")], 3).is_empty());
    }

    #[test]
    fn only_image_types_count_as_pictures() {
        assert!(is_image_mime("image/png"));
        assert!(is_image_mime(" Image/JPEG "));
        assert!(!is_image_mime("image/"));
        assert!(!is_image_mime("application/pdf"));
    }

    #[test]
    fn batch_names_sort_by_time() {
        let first = batch_name();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let second = batch_name();
        assert!(first < second, "{first} !< {second}");
    }
}
