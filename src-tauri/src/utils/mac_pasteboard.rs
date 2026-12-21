//! Writes a copy of mail onto the general pasteboard as several items.
//!
//! The first item holds the words: plain text, HTML and, when there is HTML,
//! a web archive (`com.apple.webarchive`). Every picture follows as an item
//! of its own that holds only its `public.file-url`, the way Finder copies
//! files. Chromium (`clipboard_util::FilesFromPasteboard`) walks every item for
//! that type and offers the files as `clipboardData.files` next to the text,
//! so a paste into an Electron app can attach the pictures; text editors read
//! the first item's string.

use std::path::PathBuf;

use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSPasteboard, NSPasteboardItem, NSPasteboardTypeFileURL, NSPasteboardTypeHTML,
    NSPasteboardTypeString, NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString, NSURL};

/// The type Safari and WebKit put a copied selection under.
const WEB_ARCHIVE_TYPE: &str = "com.apple.webarchive";

pub fn write(
    text: &str,
    html: Option<&str>,
    web_archive: Option<&[u8]>,
    files: &[PathBuf],
) -> Result<(), String> {
    // Called off the main thread: without a pool, every autoreleased string
    // the pasteboard hands back would leak.
    autoreleasepool(|_| {
        let words = NSPasteboardItem::new();
        // SAFETY: AppKit's pasteboard type constants are immutable statics.
        let (string_type, html_type, file_url_type) = unsafe {
            (
                NSPasteboardTypeString,
                NSPasteboardTypeHTML,
                NSPasteboardTypeFileURL,
            )
        };
        if !words.setString_forType(&NSString::from_str(text), string_type) {
            return Err("pasteboard refused the text".to_string());
        }
        if let Some(html) = html {
            words.setString_forType(&NSString::from_str(html), html_type);
        }
        if let Some(archive) = web_archive {
            words.setData_forType(
                &NSData::with_bytes(archive),
                &NSString::from_str(WEB_ARCHIVE_TYPE),
            );
        }

        let mut items: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
            vec![ProtocolObject::from_retained(words)];
        for path in files {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let Some(location) = url.absoluteString() else {
                continue;
            };
            let item = NSPasteboardItem::new();
            if item.setString_forType(&location, file_url_type) {
                items.push(ProtocolObject::from_retained(item));
            }
        }

        let pasteboard = NSPasteboard::generalPasteboard();
        pasteboard.clearContents();
        if pasteboard.writeObjects(&NSArray::from_retained_slice(&items)) {
            Ok(())
        } else {
            Err("pasteboard refused the items".to_string())
        }
    })
}
