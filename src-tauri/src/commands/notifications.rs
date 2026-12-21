//! Mail notification preferences and the delivery dispatcher.
//!
//! # The path from ingestion to a banner
//!
//! 1. `sync::message_ingest::upsert_provider_message` inserts into `messages`.
//! 2. The SQLite trigger `messages_notification_outbox_ai` (migration 0060)
//!    writes a `notification_outbox` row in the *same* transaction — `pending`
//!    when the message is notifiable, `dismissed` with a reason otherwise.
//! 3. `publish_pending_mail_notifications` claims pending rows, re-checks the
//!    mailbox state, and publishes `AppEvent::NewMail`.
//! 4. `lib.rs`'s event bridge calls [`show_mail_notification`], which takes the
//!    native macOS path (`utils::mac_notify`) or falls back to
//!    `tauri-plugin-notification`.
//! 5. The row ends as `delivered` or `dismissed`.
//!
//! # Every branch that ends in no notification
//!
//! Each one records `last_error = "<reason_code>: <detail>"` on the outbox row,
//! so „warum hat Satchel das nicht gezeigt?" is answerable from the Diagnose
//! pane instead of from a log nobody kept.
//!
//! Decided by the trigger, before a row would otherwise exist:
//!
//! - `filter_own_sent` — `is_sent`, `is_draft`, or the sender is the account
//!   itself.
//! - `filter_account_inactive` — account inactive, or not `kind = 'email'`.
//! - `filter_not_inbox` — the message's folder is not the account's Inbox.
//! - `filter_no_date` — the receive timestamp or fallback date does not parse.
//! - `filter_too_old` — the arrival predates the previous successful INBOX fetch.
//!   Mail older than that watermark by more than a day writes no row at all:
//!   that is backfill, and a row per backfilled message would double the
//!   mailbox on disk.
//!
//! Decided by the dispatcher, on a row that already exists:
//!
//! - `filter_before_session` — mail predates this app session, including retries
//!   left by the previous process. Android foreground delivery skips these rows
//!   instead of discarding them, so WorkManager can still deliver them.
//! - `setting_disabled` — the preferences decline the banner; the mail is still published.
//! - `filter_account_resting` — the account rests under its visibility
//!   schedule. Mail carrying a one-time code is exempt and gets its banner and
//!   auto-copy. The rest is published as `AppEvent::QuietMail`, which only
//!   refreshes the lists.
//! - `filter_message_gone` — the message was deleted before delivery.
//! - `filter_account_inactive`, `filter_not_inbox` — moved or disabled since.
//! - `filter_own_sent` — reclassified since ingestion.
//! - `filter_already_read` — read on another client first. This is the normal
//!   case for a phone that got there before the desktop.
//! - `filter_muted_thread` — `threads.is_muted`.
//! - `filter_muted_sender` — a `blocked_senders` address or domain pattern.
//! - `dispatch_timeout` — claimed but never acknowledged for ten minutes,
//!   because the process died or the event bus dropped the event under load
//!   (`broadcast` lag). The row returns to `pending` and is retried.
//!
//! Decided at the moment of delivery:
//!
//! - `permission_denied` — macOS refused notification authorization. The row is
//!   dismissed; nothing was shown.
//! - `not_bundled_fallback` — no `.app` bundle (`cargo tauri dev`), or
//!   `UNUserNotificationCenter` was unavailable. The banner *is* shown through
//!   the plugin, but clicks and quick actions do nothing.
//! - `dispatch_error` — the notification backend returned an error. The row goes
//!   back to `pending` and the next sync retries it.
//!
//! Not a branch here, but the same user-visible symptom: a provider rate-limit
//! block stops the sync run, so the message is never ingested and no outbox row
//! exists. That block is its own section in the Diagnose pane.
//!
//! - `filter_coalesced` — (desktop) more than [`BURST_LIMIT`] mails within
//!   [`BURST_WINDOW`]. The first ones get their banners; the rest share one
//!   summary banner ("{count} new emails") instead of one each.
//!
//! There are deliberately no quiet hours and no per-thread "already notified"
//! dedupe. The burst limit is the only rate limit, and every notifiable
//! message still gets its own row.

use std::collections::HashMap;

use satchel_core::db::{
    app_settings, body_window,
    notification_outbox::{self as outbox, DismissalReason},
    trash,
};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tauri::AppHandle;
use tauri_plugin_notification::NotificationExt;

pub use satchel_core::db::notification_settings::NotifyVerdict;

use crate::{
    commands::error::{CommandError, CommandResult},
    events::bus::{AppEvent, EventBus},
    utils::mime::decode_html_entities,
};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/notifications/")
)]
pub struct PendingMailNotification {
    pub event_id: String,
    pub thread_id: String,
    pub account_id: String,
    pub account_label: String,
    pub from_name: Option<String>,
    pub from_address: String,
    pub subject: String,
    pub preview: String,
    /// Resolved for this account and sender: the account's override first,
    /// then the global setting.
    pub sound: bool,
    /// Why no banner is wanted (`reason: detail`), when the preferences say so.
    /// The row is still claimed and published: automations see the mail.
    #[serde(skip)]
    #[cfg_attr(feature = "ipc-types", ts(skip))]
    pub suppressed: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/notifications/")
)]
pub struct NotificationPreferences {
    /// Master toggle.
    pub enabled: bool,
    /// "all" | "inbox" | "vip" | "off". Accounts inherit it and may override it.
    pub scope: String,
    pub sound: bool,
    /// Number of seconds the user has to undo a send before the network call fires.
    /// 0 disables Undo Send.
    pub undo_send_seconds: i64,
    /// Number of days a trashed thread stays around before the maintenance worker
    /// hard-deletes it. 0 disables auto-cleanup.
    pub trash_auto_delete_days: i64,
    /// Whether to add a `Disposition-Notification-To` header to outgoing mail
    /// requesting a read receipt. Off by default for privacy.
    pub send_read_receipts: bool,
    /// How many days of mail are stored with their body. 0 keeps everything.
    ///
    /// Older mail keeps its sender, subject, date and place in the thread — all
    /// of that comes from the header — and fetches its body when opened. A
    /// phone defaults to a month — what Gmail and Outlook Mobile both do —
    /// because a mailbox stored whole costs what a mailbox costs; a desktop
    /// keeps everything, which is what offline search over years of mail rests
    /// on.
    pub body_window_days: i64,
    /// Desktop opt-in: copy recognized one-time codes to the clipboard on arrival.
    #[serde(default)]
    pub otp_auto_copy: bool,
    /// Archive (mark as done) the email automatically after copying its one-time code.
    #[serde(default = "default_true")]
    pub otp_archive_on_copy: bool,
}

/// Only the preferences the user edited. An absent field leaves its stored value intact.
#[derive(Debug, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/notifications/")
)]
pub struct NotificationPreferencesPatch {
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub enabled: Option<bool>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub scope: Option<String>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub sound: Option<bool>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub undo_send_seconds: Option<i64>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub trash_auto_delete_days: Option<i64>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub send_read_receipts: Option<bool>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub body_window_days: Option<i64>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub otp_auto_copy: Option<bool>,
    #[cfg_attr(feature = "ipc-types", ts(optional))]
    pub otp_archive_on_copy: Option<bool>,
}

const ENABLED: &str = "notifications.enabled";
const SCOPE: &str = "notifications.scope";
const SOUND: &str = "notifications.sound";
const UNDO_SEND: &str = "compose.undo_send_seconds";
const RECEIPTS: &str = "compose.send_read_receipts";
const BODY_WINDOW: &str = "sync.body_window_days";
const OTP_AUTO_COPY: &str = "notifications.otp_auto_copy";
const OTP_ARCHIVE_ON_COPY: &str = "notifications.otp_archive_on_copy";
const MAX_UNDO_SECONDS: i64 = 60;

fn default_true() -> bool {
    true
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            enabled: true,
            scope: "inbox".into(),
            sound: true,
            undo_send_seconds: 5,
            trash_auto_delete_days: trash::DEFAULT_RETENTION_DAYS,
            send_read_receipts: false,
            body_window_days: default_body_window_days(),
            otp_auto_copy: false,
            otp_archive_on_copy: true,
        }
    }
}

/// A month on a phone, everything on a desktop.
///
/// Thirty days is what Gmail for Android and Outlook Mobile both default to,
/// and Outlook refuses to go beyond ninety at all.
pub(crate) fn default_body_window_days() -> i64 {
    if cfg!(any(target_os = "android", target_os = "ios")) {
        30
    } else {
        0
    }
}

/// Stable snake_case reason codes stored as the prefix of
/// `notification_outbox.last_error`. The Diagnose pane groups on them, so they
/// are renamed only together with its labels.
pub mod reason {
    pub const SETTING_DISABLED: &str = "setting_disabled";
    pub const FILTER_MESSAGE_GONE: &str = "filter_message_gone";
    pub const FILTER_ACCOUNT_RESTING: &str = "filter_account_resting";
    pub const FILTER_ACCOUNT_INACTIVE: &str = "filter_account_inactive";
    pub const FILTER_NOT_INBOX: &str = "filter_not_inbox";
    pub const FILTER_OWN_SENT: &str = "filter_own_sent";
    pub const FILTER_ALREADY_READ: &str = "filter_already_read";
    pub const FILTER_MUTED_THREAD: &str = "filter_muted_thread";
    pub const FILTER_MUTED_SENDER: &str = "filter_muted_sender";
    /// The account (or the global default) notifies for VIP senders only.
    pub const FILTER_NOT_VIP: &str = "filter_not_vip";
    /// The local spam filter moved the message to Spam. A message it only
    /// marked still notifies: a false positive must stay visible.
    pub const FILTER_SPAM_MOVED: &str = "filter_spam_moved";
    /// Trigger-only (migration 0060); listed here so the pane's label set is
    /// complete.
    pub const FILTER_NO_DATE: &str = "filter_no_date";
    pub const FILTER_TOO_OLD: &str = "filter_too_old";
    pub const FILTER_BEFORE_SESSION: &str = "filter_before_session";
    pub const DISPATCH_TIMEOUT: &str = "dispatch_timeout";
    /// The notification policy could not be read; the row waits and is
    /// dismissed with this reason after [`POLICY_RETENTION_HOURS`].
    pub const POLICY_UNAVAILABLE: &str = "policy_unavailable";
    pub const DISPATCH_ERROR: &str = "dispatch_error";
    pub const PERMISSION_DENIED: &str = "permission_denied";
    pub const NOT_BUNDLED_FALLBACK: &str = "not_bundled_fallback";
    pub const FILTER_COALESCED: &str = "filter_coalesced";
}

/// Mails a burst may show individually before the summary takes over.
pub const BURST_LIMIT: usize = 5;
/// How long a burst lasts after its latest mail.
pub const BURST_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BurstDecision {
    Deliver,
    /// Show the summary instead; `count` mails of this burst went without a banner.
    Coalesce {
        count: u32,
    },
}

/// Counts deliveries in a sliding window. A mailing list dropping 200 mails
/// otherwise filled the notification centre with 200 entries.
#[derive(Debug, Default)]
pub struct BurstCoalescer {
    recent: std::collections::VecDeque<std::time::Instant>,
    coalesced: u32,
}

impl BurstCoalescer {
    pub fn decide(&mut self, now: std::time::Instant) -> BurstDecision {
        while self
            .recent
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) >= BURST_WINDOW)
        {
            self.recent.pop_front();
        }
        if self.recent.is_empty() {
            self.coalesced = 0;
        }
        self.recent.push_back(now);
        if self.recent.len() <= BURST_LIMIT {
            return BurstDecision::Deliver;
        }
        self.coalesced += 1;
        BurstDecision::Coalesce {
            count: self.coalesced,
        }
    }
}

/// The process-wide burst state for mail banners.
pub fn decide_mail_burst() -> BurstDecision {
    static COALESCER: std::sync::Mutex<BurstCoalescer> = std::sync::Mutex::new(BurstCoalescer {
        recent: std::collections::VecDeque::new(),
        coalesced: 0,
    });
    COALESCER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .decide(std::time::Instant::now())
}

/// One banner for the mails of a burst; each call replaces the previous one.
pub async fn show_mail_summary(app: &AppHandle, count: u32, sound: bool) -> Result<(), String> {
    let text = crate::commands::ui_strings::current()
        .notification_summary
        .replace("{count}", &count.to_string());
    #[cfg(target_os = "macos")]
    {
        use crate::utils::mac_notify::NativeDelivery;
        match crate::utils::mac_notify::deliver_summary(&text, sound).await {
            Ok(NativeDelivery::Delivered) => return Ok(()),
            Ok(NativeDelivery::PermissionDenied) => return Err(mac_permission_denied()),
            Ok(NativeDelivery::NotBundled | NativeDelivery::Unavailable) => {}
            Err(error) => return Err(reason_note(reason::DISPATCH_ERROR, error)),
        }
    }
    let mut builder = app
        .notification()
        .builder()
        .title(decode_html_entities(&text));
    if sound {
        builder = builder.sound("default");
    }
    builder
        .show()
        .map_err(|error| reason_note(reason::DISPATCH_ERROR, error))
}

#[cfg(target_os = "macos")]
fn mac_permission_denied() -> String {
    reason_note(
        reason::PERMISSION_DENIED,
        "macOS notification authorization denied",
    )
}

/// `<reason_code>: <detail>` — the one format the Diagnose pane parses.
pub fn reason_note(code: &str, detail: impl std::fmt::Display) -> String {
    format!("{code}: {detail}")
}

/// Sound and the banner note for an event published outside the claim. An
/// unreadable policy declines the banner; the event itself still goes out.
pub async fn banner_verdict(
    pool: &SqlitePool,
    account_id: &str,
    from_address: &str,
) -> (bool, Option<String>) {
    match resolve_mail_notification(pool, account_id, from_address).await {
        Ok(NotifyVerdict::Notify { sound }) => (sound, None),
        Ok(NotifyVerdict::Suppress { code, detail }) => (false, Some(reason_note(code, detail))),
        Err(error) => (false, Some(reason_note(reason::POLICY_UNAVAILABLE, error))),
    }
}

/// The verdict for one mail: global master, the account's override, VIP.
///
/// A failed read is an error: the caller keeps the row retryable instead of
/// guessing "inherit" or "not a VIP".
pub async fn resolve_mail_notification(
    pool: &SqlitePool,
    account_id: &str,
    from_address: &str,
) -> Result<NotifyVerdict, String> {
    let snapshot = satchel_core::db::notification_settings::PolicySnapshot::load(pool)
        .await
        .map_err(|error| format!("{POLICY_ERROR_PREFIX}: {error}"))?;
    Ok(snapshot.verdict(account_id, from_address))
}

/// What actually happened when a mail notification was handed to the OS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MailDeliveryOutcome {
    /// Shown natively. Clicks and quick actions reach the app.
    Native,
    /// Shown, but through a path that cannot report clicks. Carries the
    /// reason note explaining why the native path was skipped.
    Fallback(String),
    /// Not shown at all. Carries the reason note.
    Suppressed(String),
}

/// What the mobile plugin's answer for one mail means for the outbox row.
///
/// The plugin resolves for a notification it dropped as well and says so:
/// `{"shown": false, "reason": "permission_denied"}` when the user refused
/// `POST_NOTIFICATIONS`. Same reason code as the macOS refusal, so the Diagnose
/// page needs no second case. An answer without `shown` predates this contract
/// and means the mail was posted — an old plugin must not turn every delivery
/// into a suppression.
pub fn mobile_delivery_outcome(response: &serde_json::Value) -> MailDeliveryOutcome {
    if response
        .get("shown")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true)
    {
        return MailDeliveryOutcome::Native;
    }
    match response.get("reason").and_then(serde_json::Value::as_str) {
        Some(reason::PERMISSION_DENIED) => MailDeliveryOutcome::Suppressed(reason_note(
            reason::PERMISSION_DENIED,
            "Mobile mail notifications blocked by permission or notification settings",
        )),
        Some(other) => MailDeliveryOutcome::Suppressed(reason_note(
            reason::DISPATCH_ERROR,
            format!("The mobile OS did not show the notification: {other}"),
        )),
        None => MailDeliveryOutcome::Suppressed(reason_note(
            reason::DISPATCH_ERROR,
            "The mobile OS did not show the notification and gave no reason",
        )),
    }
}

/// Apply what happened to one mail notification to its outbox row.
///
/// The foreground event bridge and the headless Android worker both end here,
/// so a refusal is `permission_denied` on either path instead of one path
/// recording a delivery and the other a `dispatch_timeout` ten minutes later.
/// `dispatch_error` returns to `pending`; everything else is terminal, because
/// a permission the user refused does not become granted by retrying.
pub async fn record_mail_delivery_outcome(
    pool: &SqlitePool,
    event_id: &str,
    outcome: &MailDeliveryOutcome,
) -> Result<(), String> {
    let ids = [event_id.to_string()];
    match outcome {
        MailDeliveryOutcome::Native => {
            mark_mail_notification_delivered_with_note(pool, &ids, None).await
        }
        MailDeliveryOutcome::Fallback(note) => {
            mark_mail_notification_delivered_with_note(pool, &ids, Some(note)).await
        }
        MailDeliveryOutcome::Suppressed(note) if note.starts_with(reason::DISPATCH_ERROR) => {
            mark_mail_notification_failed(pool, event_id, note).await
        }
        MailDeliveryOutcome::Suppressed(note) => {
            mark_mail_notification_suppressed(pool, event_id, note).await
        }
    }
}

/// Reconcile the acknowledgements the headless Android worker sends back.
///
/// Each entry is one `showMail` answer — `{"eventId": …, "shown": …,
/// "reason": …}` — read by the same [`mobile_delivery_outcome`] the
/// foreground plugin path uses. The worker used to send bare event ids and
/// acknowledge every one of them, which marked a notification Android never
/// posted as delivered.
pub async fn record_android_worker_outcomes(
    pool: &SqlitePool,
    acknowledgements: &[serde_json::Value],
) -> Result<(), String> {
    for entry in acknowledgements {
        let Some(event_id) = entry.get("eventId").and_then(serde_json::Value::as_str) else {
            return Err("Android acknowledgement without an eventId".to_string());
        };
        record_mail_delivery_outcome(pool, event_id, &mobile_delivery_outcome(entry)).await?;
    }
    Ok(())
}

/// Category the mail actions hang off. Must match what the frontend registers.
pub const MAIL_ACTION_TYPE: &str = "satchel.mail";
/// Group key so a morning's mail stacks instead of filling the shade.
pub const MAIL_GROUP: &str = "satchel.mail.incoming";
/// Freedesktop notification servers read the body as markup (the summary is
/// plain text), and the plugin passes it through unescaped.
fn notification_body(text: &str) -> String {
    if cfg!(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "netbsd",
        target_os = "openbsd"
    )) {
        escape_body_markup(text)
    } else {
        text.to_string()
    }
}

fn escape_body_markup(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

pub fn show_notification(app: &AppHandle, title: &str, body: &str) {
    if let Err(err) = show_notification_with_id(app, title, body, None) {
        tracing::warn!(target: "notify", "failed: {err}");
    }
}

/// Like [`show_notification`]; a given `id` replaces an earlier notification with it.
pub fn show_notification_with_id(
    app: &AppHandle,
    title: &str,
    body: &str,
    id: Option<i32>,
) -> Result<(), String> {
    let title = decode_html_entities(title);
    let body = notification_body(&decode_html_entities(body));
    let mut builder = app.notification().builder().title(&title).body(&body);
    if let Some(id) = id {
        builder = builder.id(id);
    }
    builder.show().map_err(|err| err.to_string())
}

/// What became of a calendar reminder's notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderDelivery {
    /// The system accepted it.
    Shown,
    /// The user refused notification permission: only the window can carry it.
    PermissionDenied,
}

/// One calendar reminder as the platforms post it; each reads its own subset.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ReminderNotification {
    /// Names the request on phones: a pending one with this id is replaced.
    pub id: String,
    /// The same for the desktop backends, which want a number.
    pub numeric_id: i32,
    pub title: String,
    pub body: String,
    pub event_id: String,
    pub starts_at: String,
}

/// Show a calendar reminder now. A click comes back with the event on macOS
/// (bundled app), Android and iOS; elsewhere the in-app toast opens it. An
/// `Err` is retryable: the caller must not mark the reminder delivered.
pub async fn show_calendar_reminder(
    app: &AppHandle,
    notification: &ReminderNotification,
) -> Result<ReminderDelivery, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let response =
            crate::commands::mobile_notifications::show_calendar_reminder(app, notification)
                .await?;
        match mobile_delivery_outcome(&response) {
            MailDeliveryOutcome::Suppressed(note)
                if note.starts_with(reason::PERMISSION_DENIED) =>
            {
                Ok(ReminderDelivery::PermissionDenied)
            }
            MailDeliveryOutcome::Suppressed(note) => Err(note),
            _ => Ok(ReminderDelivery::Shown),
        }
    }
    #[cfg(target_os = "macos")]
    {
        use crate::utils::mac_notify::NativeDelivery;
        let title = decode_html_entities(&notification.title);
        match crate::utils::mac_notify::deliver_calendar_reminder(
            notification.numeric_id,
            &title,
            &notification.body,
            &notification.event_id,
            &notification.starts_at,
        )
        .await?
        {
            NativeDelivery::Delivered => return Ok(ReminderDelivery::Shown),
            NativeDelivery::PermissionDenied => return Ok(ReminderDelivery::PermissionDenied),
            // Dev build without a bundle: the plugin shows it, without click routing.
            NativeDelivery::NotBundled | NativeDelivery::Unavailable => {}
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        send_to_notification_daemon(&notification.title, &notification.body)
            .await
            .map(|()| ReminderDelivery::Shown)
    }
    // Windows, and an unbundled macOS build: dispatched, nothing confirms it.
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "linux")))]
    {
        show_notification_with_id(
            app,
            &notification.title,
            &notification.body,
            Some(notification.numeric_id),
        )?;
        Ok(ReminderDelivery::Shown)
    }
}

/// The plugin sends in the background and drops the answer, so talk to the
/// daemon here: the id it returns means it accepted the notification. Whether
/// it draws it (do not disturb) is not reported.
#[cfg(target_os = "linux")]
async fn send_to_notification_daemon(title: &str, body: &str) -> Result<(), String> {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    // Some servers close a notification when the connection that sent it drops.
    static OPEN: Mutex<VecDeque<notify_rust::NotificationHandle>> = Mutex::new(VecDeque::new());
    let handle = notify_rust::Notification::new()
        .summary(&decode_html_entities(title))
        .body(&notification_body(&decode_html_entities(body)))
        .auto_icon()
        .show_async()
        .await
        .map_err(|error| reason_note(reason::DISPATCH_ERROR, error))?;
    let mut open = OPEN.lock().unwrap_or_else(|error| error.into_inner());
    open.push_back(handle);
    if open.len() > 16 {
        open.pop_front();
    }
    Ok(())
}

/// Deliver an OTP notification through the desktop D-Bus notification daemon
/// with a "Copy code" action button.
#[cfg(target_os = "linux")]
async fn send_linux_otp_notification(
    app: &AppHandle,
    title: &str,
    body: &str,
    thread_id: &str,
    otp_code: &str,
    archive_on_copy: bool,
) -> Result<(), String> {
    let copy_label = crate::commands::ui_strings::current().notification_copy_code;
    let handle = notify_rust::Notification::new()
        .summary(&decode_html_entities(title))
        .body(&notification_body(&decode_html_entities(body)))
        .action("copy_otp", &copy_label)
        .auto_icon()
        .show_async()
        .await
        .map_err(|error| reason_note(reason::DISPATCH_ERROR, error))?;

    let app = app.clone();
    let thread_id = thread_id.to_string();
    let otp_code = otp_code.to_string();
    tokio::task::spawn_blocking(move || {
        handle.wait_for_action(|action| {
            if action != "copy_otp" {
                return;
            }
            use tauri_plugin_clipboard_manager::ClipboardExt;
            if let Err(err) = app.clipboard().write_text(otp_code.clone()) {
                tracing::warn!(target: "notify", %err, "linux OTP copy failed");
                return;
            }
            if !archive_on_copy {
                return;
            }
            let app_handle = app.clone();
            let tid = thread_id.clone();
            tauri::async_runtime::spawn(async move {
                use tauri::Manager;
                let pool = app_handle.state::<SqlitePool>();
                let state = app_handle.state::<crate::AppState>();
                if let Ok(outcome) = crate::commands::threads::archive_threads_inner(
                    pool.inner(),
                    state.inner(),
                    crate::commands::threads::ThreadIdsInput {
                        thread_ids: vec![tid],
                    },
                )
                .await
                {
                    let changes = crate::commands::threads::committed_changes(&outcome.committed);
                    if !changes.is_empty() {
                        state
                            .events
                            .publish(crate::events::bus::AppEvent::ThreadsChanged(changes));
                    }
                }
            });
        });
    });
    Ok(())
}

/// Show a notification for a new mail that navigates to `thread_id` when clicked.
///
/// On macOS the native `UserNotifications` path carries the thread id in the
/// notification's `userInfo`, so the click lands on the right conversation no
/// matter how many notifications are pending or how much later it arrives — see
/// `utils::mac_notify`. Everywhere else (and in unbundled dev builds, where the
/// framework is unavailable) this falls back to `tauri-plugin-notification`,
/// which cannot report clicks at all.
pub async fn show_mail_notification(
    app: &AppHandle,
    event_id: &str,
    account_id: &str,
    account_label: &str,
    sender: &str,
    subject: &str,
    preview: &str,
    thread_id: &str,
    sound: bool,
) -> Result<MailDeliveryOutcome, String> {
    use tauri::Manager;
    let pool = app.state::<SqlitePool>();
    let otp = satchel_core::db::messages::message_otp(pool.inner(), event_id)
        .await
        .ok()
        .flatten();
    // A one-time code breaks through a resting account: someone is waiting
    // for it right now. Everything else from that account stays quiet.
    if otp.is_none()
        && !crate::db::account_visibility::is_visible(pool.inner(), account_id)
            .await
            .map_err(|error| error.to_string())?
    {
        return Ok(MailDeliveryOutcome::Suppressed(
            reason::FILTER_ACCOUNT_RESTING.into(),
        ));
    }
    let sender = decode_html_entities(sender);
    let subject = decode_html_entities(subject);
    let preview = decode_html_entities(preview);

    let prefs = load_preferences(pool.inner()).await;

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let auto_copied = if let Some(ref otp) = otp {
        if prefs.otp_auto_copy {
            use tauri_plugin_clipboard_manager::ClipboardExt;
            match app.clipboard().write_text(otp.code.clone()) {
                Ok(()) => true,
                Err(err) => {
                    tracing::warn!(target: "notify", %err, "auto-copying OTP to clipboard failed");
                    false
                }
            }
        } else {
            false
        }
    } else {
        false
    };
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let auto_copied = false;

    let display_sender = match &otp {
        Some(otp) => format!("{} · {}", otp.display, sender),
        None => sender,
    };
    let display_subject = if auto_copied {
        let copied = crate::commands::ui_strings::current().notification_code_copied;
        if subject.is_empty() {
            copied
        } else {
            format!("{copied} · {subject}")
        }
    } else {
        subject
    };

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        // Handing the mail over can succeed while the mobile OS still shows nothing.
        // The answer says which of the two happened.
        #[cfg(target_os = "android")]
        let (reply, reply_target) = {
            // Android replies are sent without the app's unlocked keys.
            let profile = crate::utils::profile_dir(app)?;
            let (reply, target) = crate::commands::notification_reply::announce_reply(
                pool.inner(),
                crate::commands::notification_reply::KeyHost::Headless(&profile),
                event_id,
                &mut 1,
            )
            .await;
            (reply.as_android(), target)
        };
        #[cfg(not(target_os = "android"))]
        let (reply, reply_target) = ("composer", None::<String>);
        #[cfg(target_os = "android")]
        let avatar = sender_avatar(pool.inner(), event_id).await;
        #[cfg(not(target_os = "android"))]
        let avatar = None::<String>;
        let response = crate::commands::mobile_notifications::show_mobile_mail_notification(
            app,
            event_id,
            account_id,
            account_label,
            &display_sender,
            &display_subject,
            &preview,
            thread_id,
            sound,
            reply,
            reply_target.as_deref(),
            otp.as_ref().map(|code| code.code.as_str()),
            prefs.otp_archive_on_copy,
            avatar.as_deref(),
        )
        .await?;
        return Ok(mobile_delivery_outcome(&response));
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let body = format!("{display_subject}\n{preview}");

        #[cfg(not(target_os = "macos"))]
        let fallback_reason: Option<String> = None;

        #[cfg(target_os = "macos")]
        let fallback_reason: Option<String> = {
            use crate::utils::mac_notify::NativeDelivery;
            // Chosen now, from what the message is: text input only where a
            // direct reply is safe (see `notification_reply::banner_reply`).
            let state = app.state::<crate::AppState>();
            let (reply, reply_target) = crate::commands::notification_reply::announce_reply(
                pool.inner(),
                crate::commands::notification_reply::KeyHost::App(app, state.inner()),
                event_id,
                &mut 1,
            )
            .await;
            match crate::utils::mac_notify::deliver(
                event_id,
                &display_sender,
                &body,
                thread_id,
                account_id,
                account_label,
                sound,
                reply,
                reply_target.as_deref(),
                otp.as_ref().map(|code| code.code.as_str()),
            )
            .await?
            {
                NativeDelivery::Delivered => return Ok(MailDeliveryOutcome::Native),
                NativeDelivery::PermissionDenied => {
                    return Ok(MailDeliveryOutcome::Suppressed(mac_permission_denied()))
                }
                NativeDelivery::NotBundled => Some(reason_note(
                    reason::NOT_BUNDLED_FALLBACK,
                    "no .app bundle — click and quick actions are inert",
                )),
                NativeDelivery::Unavailable => Some(reason_note(
                    reason::NOT_BUNDLED_FALLBACK,
                    "UNUserNotificationCenter unavailable — click and quick actions are inert",
                )),
            }
        };

        #[cfg(target_os = "linux")]
        if let Some(ref otp) = otp {
            if send_linux_otp_notification(
                app,
                &display_sender,
                &body,
                thread_id,
                &otp.code,
                prefs.otp_archive_on_copy,
            )
            .await
            .is_ok()
            {
                return Ok(MailDeliveryOutcome::Native);
            }
        }

        let body = notification_body(&body);
        // The category the frontend registered its actions under, the thread id the
        // action needs to act on, and a group so the system stacks a morning's mail
        // instead of listing it. Ignored by backends that do not support them.
        let mut builder = app
            .notification()
            .builder()
            .title(&display_sender)
            .body(&body)
            .large_body(&body)
            .action_type_id(MAIL_ACTION_TYPE)
            .group(MAIL_GROUP)
            .extra("threadId", thread_id)
            .auto_cancel();
        if sound {
            builder = builder.sound("default");
        }
        builder
            .show()
            .map_err(|error| format!("show mail notification: {error}"))?;

        let _ = (event_id, account_id, account_label);
        Ok(match fallback_reason {
            Some(note) => MailDeliveryOutcome::Fallback(note),
            None => MailDeliveryOutcome::Native,
        })
    }
}

/// The sender's picture for an Android notification. A failed lookup posts
/// the notification without one.
#[cfg(target_os = "android")]
pub(crate) async fn sender_avatar(pool: &SqlitePool, event_id: &str) -> Option<String> {
    satchel_core::db::contacts::ContactRepository::new(pool)
        .sender_avatar_for_message(event_id)
        .await
        .inspect_err(
            |error| tracing::debug!(target: "notify", %error, "sender avatar lookup failed"),
        )
        .ok()
        .flatten()
}

/// The reason code written to the row for each way a banner is dropped.
fn dismissal_code(kind: DismissalReason) -> &'static str {
    match kind {
        DismissalReason::AccountResting => reason::FILTER_ACCOUNT_RESTING,
        DismissalReason::MessageGone => reason::FILTER_MESSAGE_GONE,
        DismissalReason::AccountInactive => reason::FILTER_ACCOUNT_INACTIVE,
        DismissalReason::NotInbox => reason::FILTER_NOT_INBOX,
        DismissalReason::OwnSent => reason::FILTER_OWN_SENT,
        DismissalReason::AlreadyRead => reason::FILTER_ALREADY_READ,
        DismissalReason::MutedThread => reason::FILTER_MUTED_THREAD,
        DismissalReason::MutedSender => reason::FILTER_MUTED_SENDER,
        DismissalReason::SpamMoved => reason::FILTER_SPAM_MOVED,
    }
}

/// Dismiss the pending rows of resting accounts, except mail that carries a
/// one-time code: that one still gets its banner and auto-copy. Returns the
/// threads that took quiet mail, so the lists can still pick it up.
async fn dismiss_resting(
    pool: &SqlitePool,
    now: &str,
    message_id: Option<&str>,
) -> Result<Vec<String>, String> {
    let resting = outbox::pending_resting(pool, message_id)
        .await
        .map_err(|error| format!("load mail of resting accounts: {error}"))?;
    let mut quiet = Vec::new();
    let mut threads = Vec::new();
    for (id, thread_id) in resting {
        // A failed lookup counts as no code: the account rests as before.
        let has_code = satchel_core::db::messages::message_otp(pool, &id)
            .await
            .ok()
            .flatten()
            .is_some();
        if !has_code {
            quiet.push(id);
            threads.push(thread_id);
        }
    }
    if quiet.is_empty() {
        return Ok(Vec::new());
    }
    let ids = serde_json::to_string(&quiet).map_err(|error| error.to_string())?;
    let dismissal = DismissalReason::AccountResting;
    let code = dismissal_code(dismissal);
    let affected = outbox::dismiss_listed(pool, now, &ids, dismissal, code)
        .await
        .map_err(|error| format!("dismiss notification intents ({code}): {error}"))?;
    if affected > 0 {
        tracing::debug!(
            target: "notify",
            reason = code,
            dismissed = affected,
            "mail notifications suppressed"
        );
    }
    threads.sort_unstable();
    threads.dedup();
    Ok(threads)
}

/// Dismiss every still-pending row the reason matches, recording its reason.
async fn dismiss_with_reason(
    pool: &SqlitePool,
    now: &str,
    message_id: Option<&str>,
    dismissal: DismissalReason,
) -> Result<u64, String> {
    let code = dismissal_code(dismissal);
    let affected = outbox::dismiss(pool, now, message_id, dismissal, code)
        .await
        .map_err(|error| format!("dismiss notification intents ({code}): {error}"))?;
    if affected > 0 {
        tracing::debug!(
            target: "notify",
            reason = code,
            dismissed = affected,
            "mail notifications suppressed"
        );
    }
    Ok(affected)
}

/// How long rows may wait for an unreadable notification policy.
pub const POLICY_RETENTION_HOURS: i64 = 24;

/// Prefix of the note a claim leaves on rows it handed back because the
/// policy could not be read; the timestamp after it is when that started.
const POLICY_ERROR_PREFIX: &str = "load notification policy";
const POLICY_SINCE_PREFIX: &str = "policy_unavailable: since ";

/// Rows that have waited longer than the retention for a readable policy are
/// dismissed instead of piling up behind a database that stays broken.
async fn expire_policy_backlog(pool: &SqlitePool, now: &str) -> Result<u64, String> {
    outbox::expire_policy_backlog(
        pool,
        now,
        &reason_note(
            reason::POLICY_UNAVAILABLE,
            format!("unreadable for more than {POLICY_RETENTION_HOURS} hours"),
        ),
        POLICY_SINCE_PREFIX,
        POLICY_RETENTION_HOURS,
    )
    .await
    .map_err(|error| format!("expire unreadable-policy notifications: {error}"))
}

/// Hand claimed rows back after a failed policy read. The first failure stamps
/// the row; later ones keep that stamp, which is what the retention counts from.
async fn release_for_policy_failure(pool: &SqlitePool, dispatch_token: &str, error: &str) {
    let note = reason_note(
        reason::POLICY_UNAVAILABLE,
        format!(
            "since {}; {error}",
            notification_cutoff_at(chrono::Utc::now())
        ),
    );
    let _ =
        outbox::release_for_policy_failure(pool, dispatch_token, POLICY_SINCE_PREFIX, &note).await;
}

/// Bound the outbox. Runs only on a full pass — a per-message call happens once
/// per ingested message, and a backfill would turn this into a quadratic scan.
async fn trim_notification_outbox(pool: &SqlitePool) {
    let _ = outbox::trim_settled(pool).await;
    // A ring buffer for the Diagnose pane: enough history to explain a morning
    // of missing notifications, not enough to grow with the mailbox.
    let _ = outbox::trim_dismissed_history(pool).await;
}

/// INTERNALDATE has second precision; overlap within that second is idempotent.
pub(crate) fn notification_cutoff_at(started_at: chrono::DateTime<chrono::Utc>) -> String {
    started_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// Captured before workers start, so opening the app cannot replay offline mail.
/// Kept in memory: a persisted sync watermark describes the previous session.
pub fn notification_session_started_at() -> &'static str {
    static STARTED_AT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STARTED_AT.get_or_init(|| notification_cutoff_at(chrono::Utc::now()))
}

/// Return durable notification intents that still match the current mailbox
/// state. Reading or filing a message on another client before delivery makes
/// its pending row dismissible instead of producing a stale alert.
///
/// Every row this function drops keeps its reason code in `last_error`; see the
/// module docs for the full list.
async fn pending_mail_notifications(
    pool: &SqlitePool,
    message_id: Option<&str>,
) -> Result<MailClaim, String> {
    let start = notification_session_started_at();
    let cutoff = if cfg!(target_os = "android") {
        SessionCutoff::Skip(start)
    } else {
        SessionCutoff::Dismiss(start)
    };
    claim_mail_with_quiet_threads(pool, message_id, cutoff).await
}

/// Headless workers use the persisted Inbox cutoff without a foreground session.
pub async fn pending_headless_mail_notifications(
    pool: &SqlitePool,
) -> Result<Vec<PendingMailNotification>, String> {
    let claimed = claim_mail_notifications(pool, None, SessionCutoff::None).await?;
    // No event bridge runs here, so the preferences are applied on the spot.
    let mut wanted = Vec::with_capacity(claimed.len());
    for row in claimed {
        match row.suppressed.clone() {
            Some(note) => mark_mail_notification_suppressed(pool, &row.event_id, &note).await?,
            None => wanted.push(row),
        }
    }
    Ok(wanted)
}

enum SessionCutoff<'a> {
    None,
    /// Android's separate worker owns catch-up delivery. Do not clear its
    /// eligible rows or revoke an in-flight claim just because the UI opens.
    Skip(&'a str),
    Dismiss(&'a str),
}

async fn claim_mail_notifications(
    pool: &SqlitePool,
    message_id: Option<&str>,
    cutoff: SessionCutoff<'_>,
) -> Result<Vec<PendingMailNotification>, String> {
    claim_mail_with_quiet_threads(pool, message_id, cutoff)
        .await
        .map(|claim| claim.rows)
}

/// What one claim pass found: rows for a banner (or a declined one), and the
/// threads that took mail no banner is wanted for because the account rests.
struct MailClaim {
    rows: Vec<PendingMailNotification>,
    quiet_threads: Vec<String>,
}

async fn claim_mail_with_quiet_threads(
    pool: &SqlitePool,
    message_id: Option<&str>,
    cutoff: SessionCutoff<'_>,
) -> Result<MailClaim, String> {
    let now = chrono::Utc::now().to_rfc3339();
    if message_id.is_none() {
        trim_notification_outbox(pool).await;
    }
    expire_policy_backlog(pool, &now).await?;
    // With notifications off nothing may wait for a later banner, so the rows a
    // session cutoff would skip are claimed now and settled as declined.
    let preferences = load_preferences(pool).await;
    let cutoff = match cutoff {
        SessionCutoff::Skip(_)
            if !preferences.enabled || preferences.scope.eq_ignore_ascii_case("off") =>
        {
            SessionCutoff::None
        }
        other => other,
    };
    if let SessionCutoff::Dismiss(session_started_at) = cutoff {
        outbox::dismiss_before_session(
            pool,
            &now,
            &reason_note(reason::FILTER_BEFORE_SESSION, session_started_at),
            message_id,
            session_started_at,
        )
        .await
        .map_err(|error| format!("dismiss mail from before this session: {error}"))?;
    }

    // A claim that was never acknowledged: the process died between claiming and
    // showing, or the event bus dropped the event under load. Re-pend it, but
    // leave the reason on the row — a repeating `dispatch_timeout` is the only
    // trace that delivery, not filtering, is what swallows the notifications.
    let timed_out = outbox::recover_timed_out_claims(
        pool,
        &reason_note(
            reason::DISPATCH_TIMEOUT,
            "claimed but never acknowledged within 10 minutes",
        ),
    )
    .await
    .map_err(|error| format!("recover interrupted notification delivery: {error}"))?;
    if timed_out > 0 {
        tracing::debug!(
            target: "notify",
            reason = reason::DISPATCH_TIMEOUT,
            recovered = timed_out,
            "mail notification claims returned to pending"
        );
    }

    let quiet_threads = dismiss_resting(pool, &now, message_id).await?;
    for dismissal in DismissalReason::IN_ORDER {
        dismiss_with_reason(pool, &now, message_id, dismissal).await?;
    }

    let skip_before = match cutoff {
        SessionCutoff::Skip(start) => Some(start),
        SessionCutoff::None | SessionCutoff::Dismiss(_) => None,
    };
    let dispatch_token = uuid::Uuid::new_v4().to_string();
    let claimed_ids = outbox::claim_pending(pool, &dispatch_token, &now, message_id, skip_before)
        .await
        .map_err(|error| format!("claim pending mail notifications: {error}"))?;
    if claimed_ids.is_empty() {
        return Ok(MailClaim {
            rows: Vec::new(),
            quiet_threads,
        });
    }

    // A failure from here on must not strand the rows as claimed until the
    // ten-minute timeout: hand them back at once, still pending.
    match load_claimed(pool, &dispatch_token).await {
        Ok(rows) => Ok(MailClaim {
            rows,
            quiet_threads,
        }),
        Err(error) => {
            if error.starts_with(POLICY_ERROR_PREFIX) {
                release_for_policy_failure(pool, &dispatch_token, &error).await;
            } else {
                let _ = outbox::release_claim(pool, &dispatch_token).await;
            }
            Err(error)
        }
    }
}

/// The rows a claim took, with their notification verdicts. Every row is
/// returned, including those the preferences silence: the mail still happened
/// (webhooks, plugins), only the banner is declined. One policy load serves
/// the whole batch.
async fn load_claimed(
    pool: &SqlitePool,
    dispatch_token: &str,
) -> Result<Vec<PendingMailNotification>, String> {
    let rows = outbox::claimed_rows(pool, dispatch_token)
        .await
        .map_err(|error| format!("load pending mail notifications: {error}"))?;

    let policy = satchel_core::db::notification_settings::PolicySnapshot::load(pool)
        .await
        .map_err(|error| format!("{POLICY_ERROR_PREFIX}: {error}"))?;
    Ok(rows
        .into_iter()
        .map(
            |(
                event_id,
                thread_id,
                account_id,
                account_label,
                from_name,
                from_address,
                subject,
                preview,
            )| {
                let (sound, suppressed) = match policy.verdict(&account_id, &from_address) {
                    NotifyVerdict::Notify { sound } => (sound, None),
                    NotifyVerdict::Suppress { code, detail } => {
                        (false, Some(reason_note(code, detail)))
                    }
                };
                PendingMailNotification {
                    event_id,
                    thread_id,
                    account_id,
                    account_label,
                    from_name,
                    from_address,
                    subject: subject.unwrap_or_default(),
                    preview: preview.unwrap_or_default(),
                    sound,
                    suppressed,
                }
            },
        )
        .collect())
}

/// Reconcile the OS's active message alerts against the latest local mailbox
/// projection. Only IDs supplied by our native mail renderer are candidates.
/// An unread sibling is not a reason to keep the now-read message's alert.
#[cfg(any(test, target_os = "android", target_os = "ios", target_os = "macos"))]
pub(crate) async fn stale_mail_notification_ids(
    pool: &SqlitePool,
    active_ids: &[String],
) -> Result<Vec<String>, String> {
    let mut stale = Vec::new();
    for batch in active_ids.chunks(500) {
        let ids = serde_json::to_string(batch).map_err(|error| error.to_string())?;
        let mut batch = outbox::stale_alert_ids(pool, &ids)
            .await
            .map_err(|error| format!("reconcile active mail notifications: {error}"))?;
        stale.append(&mut batch);
    }
    Ok(stale)
}

pub async fn publish_pending_mail_notifications(
    pool: &SqlitePool,
    events: &EventBus,
    message_id: Option<&str>,
) -> Result<usize, String> {
    let MailClaim {
        rows: pending,
        quiet_threads,
    } = pending_mail_notifications(pool, message_id).await?;
    if !quiet_threads.is_empty() {
        events.publish(AppEvent::QuietMail(quiet_threads));
    }
    let count = pending.len();
    for notification in pending {
        events.publish(AppEvent::NewMail {
            event_id: notification.event_id,
            account_id: notification.account_id,
            from_name: notification.from_name,
            from_address: notification.from_address,
            subject: notification.subject,
            preview: notification.preview,
            thread_id: notification.thread_id,
            sound: notification.sound,
            declined: notification.suppressed,
        });
    }
    Ok(count)
}

pub async fn mark_mail_notification_delivered(
    pool: &SqlitePool,
    event_ids: &[String],
) -> Result<(), String> {
    mark_mail_notification_delivered_with_note(pool, event_ids, None).await
}

/// Acknowledge delivery. `note` records that the banner went out on a degraded
/// path — `not_bundled_fallback` means it was shown but clicking it does
/// nothing, which looks like a broken notification from the outside.
pub async fn mark_mail_notification_delivered_with_note(
    pool: &SqlitePool,
    event_ids: &[String],
    note: Option<&str>,
) -> Result<(), String> {
    if event_ids.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now().to_rfc3339();
    for event_id in event_ids {
        outbox::mark_delivered(pool, event_id, &now, note)
            .await
            .map_err(|error| format!("acknowledge mail notification: {error}"))?;
    }
    Ok(())
}

/// Record that delivery of a claimed row was refused outright. Nothing was
/// shown, so the row ends `dismissed` rather than `delivered`.
pub async fn mark_mail_notification_suppressed(
    pool: &SqlitePool,
    event_id: &str,
    note: &str,
) -> Result<(), String> {
    tracing::debug!(target: "notify", %event_id, %note, "mail notification suppressed");
    outbox::mark_dismissed(pool, event_id, &chrono::Utc::now().to_rfc3339(), note)
        .await
        .map_err(|error| format!("suppress mail notification: {error}"))?;
    Ok(())
}

/// Record a failed delivery attempt and return the row to `pending` so the next
/// sync retries it. The reason survives the retry: the claim no longer clears
/// `last_error`.
pub async fn mark_mail_notification_failed(
    pool: &SqlitePool,
    event_id: &str,
    note: &str,
) -> Result<(), String> {
    tracing::debug!(target: "notify", %event_id, %note, "mail notification could not be shown");
    outbox::mark_failed(pool, event_id, note)
        .await
        .map_err(|error| format!("record mail notification failure: {error}"))?;
    Ok(())
}

/// Window label for a composer popout. Unique per window; which draft a popout
/// holds is tracked in `draft_editors`, not in the label.
///
/// The `compose-` prefix is the one `capabilities/compose.json` matches on. A
/// label outside it leaves the window without any permission, and the failure
/// is silent: `onCloseRequested` never registers and the draft dies with the
/// window.
#[cfg(desktop)]
pub(crate) fn compose_window_label() -> String {
    format!("compose-{}", uuid::Uuid::new_v4().simple())
}

/// Route of a composer popout; the draft id is encoded, it comes from the
/// database and may hold any character.
#[cfg(desktop)]
fn compose_window_path(draft_id: Option<&str>) -> String {
    let mut url = reqwest::Url::parse("http://localhost/compose").expect("static URL");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("standalone", "1");
        if let Some(id) = draft_id {
            query.append_pair("draftId", id);
        }
    }
    format!("/compose?{}", url.query().unwrap_or_default())
}

#[cfg(desktop)]
pub(crate) fn build_compose_window(
    app: &AppHandle,
    caller: Option<&str>,
    draft_id: Option<String>,
) -> CommandResult<()> {
    use crate::commands::draft_editors::{editors, focus_window, window_is_live};
    use tauri::{WebviewUrl, WebviewWindowBuilder};
    let caller = caller.unwrap_or_default();
    let label = compose_window_label();
    let mut caller_held = false;
    if let Some(id) = draft_id.as_deref() {
        // One window per draft: a popout for an open draft brings that one up.
        // The claim moves before the build, so the new window's own claim finds it.
        let mut editors = editors()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(owner) = editors.owner_besides(id, caller, window_is_live(app)) {
            drop(editors);
            focus_window(app, &owner);
            return Ok(());
        }
        caller_held = editors.reserve_handoff(caller, &label, id);
    }
    let url = WebviewUrl::App(compose_window_path(draft_id.as_deref()).into());
    let strings = crate::commands::ui_strings::current();
    let built = crate::utils::navigation::guard(WebviewWindowBuilder::new(app, &label, url), app)
        .title(&strings.compose_window_title)
        .inner_size(900.0, 700.0)
        .resizable(true)
        .build();
    if let Some(id) = draft_id.as_deref() {
        editors()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .finish_handoff(&label, id, built.is_err(), caller_held.then_some(caller));
    }
    built.map(|_| ()).map_err(|error| error.to_string().into())
}

/// Opens a composer in a window of its own, or focuses the window that already
/// has the draft.
///
/// Desktop only: a phone or tablet has one window, and the frontend routes to
/// `/compose` in place there. Refusing beats an `Ok(())` that opens nothing.
#[tauri::command]
pub async fn open_compose_window(
    app: AppHandle,
    window: tauri::WebviewWindow,
    draft_id: Option<String>,
) -> CommandResult<()> {
    #[cfg(desktop)]
    return build_compose_window(&app, Some(window.label()), draft_id);
    #[cfg(mobile)]
    {
        let _ = (app, window, draft_id);
        Err(crate::commands::error::CommandError::new(
            "backend.errors.composeWindowUnsupported",
        ))
    }
}

#[tauri::command]
pub async fn get_notification_preferences(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<NotificationPreferences> {
    load_editable_preferences(pool.inner().as_ref()).await
}

async fn load_editable_preferences(pool: &SqlitePool) -> CommandResult<NotificationPreferences> {
    let values = read_preferences(pool)
        .await
        .map_err(CommandError::unexpected)?;
    Ok(decode_preferences(&values))
}

#[tauri::command]
pub async fn set_notification_preferences(
    pool: tauri::State<'_, SqlitePool>,
    preferences: NotificationPreferencesPatch,
) -> CommandResult<()> {
    save_preferences(pool.inner(), preferences)
        .await
        .map_err(CommandError::unexpected)
}

async fn save_preferences(
    pool: &SqlitePool,
    preferences: NotificationPreferencesPatch,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let now = chrono::Utc::now().to_rfc3339();
    let settings = [
        (ENABLED, preferences.enabled.map(|value| value.to_string())),
        (SCOPE, preferences.scope),
        (SOUND, preferences.sound.map(|value| value.to_string())),
        (
            UNDO_SEND,
            preferences
                .undo_send_seconds
                .map(|seconds| seconds.clamp(0, MAX_UNDO_SECONDS).to_string()),
        ),
        (
            trash::RETENTION_KEY,
            preferences
                .trash_auto_delete_days
                .map(|days| days.clamp(0, trash::MAX_RETENTION_DAYS).to_string()),
        ),
        (
            RECEIPTS,
            preferences
                .send_read_receipts
                .map(|value| value.to_string()),
        ),
        (
            OTP_AUTO_COPY,
            preferences.otp_auto_copy.map(|value| value.to_string()),
        ),
        (
            OTP_ARCHIVE_ON_COPY,
            preferences
                .otp_archive_on_copy
                .map(|value| value.to_string()),
        ),
    ];
    for (key, value) in settings {
        if let Some(value) = value {
            app_settings::set(&mut *tx, key, &value, &now).await?;
        }
    }
    if let Some(days) = preferences.body_window_days {
        body_window::set_days_in_transaction(&mut tx, days, default_body_window_days()).await?;
    }
    tx.commit().await
}

/// Overrides per account (or other notification subject); NULL fields inherit.
#[tauri::command]
pub async fn get_notification_overrides(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<satchel_core::db::notification_settings::NotificationOverride>> {
    satchel_core::db::notification_settings::list_overrides(pool.inner().as_ref())
        .await
        .map_err(CommandError::unexpected)
}

#[tauri::command]
pub async fn set_notification_override(
    pool: tauri::State<'_, SqlitePool>,
    value: satchel_core::db::notification_settings::NotificationOverride,
) -> CommandResult<()> {
    Ok(satchel_core::db::notification_settings::save_override(pool.inner(), &value).await?)
}

#[tauri::command]
pub async fn list_vip_senders(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<String>> {
    satchel_core::db::notification_settings::list_vips(pool.inner().as_ref())
        .await
        .map_err(CommandError::unexpected)
}

#[tauri::command]
pub async fn set_vip_sender(
    pool: tauri::State<'_, SqlitePool>,
    email: String,
    is_vip: bool,
) -> CommandResult<()> {
    Ok(satchel_core::db::notification_settings::set_vip(pool.inner(), &email, is_vip).await?)
}

/// Runtime consumers retain their defaults when settings cannot be read. The
/// settings editor uses the fallible path so fallback values never become edits.
pub async fn load_preferences(pool: &SqlitePool) -> NotificationPreferences {
    match read_preferences(pool).await {
        Ok(values) => decode_preferences(&values),
        Err(_) => NotificationPreferences::default(),
    }
}

async fn read_preferences(pool: &SqlitePool) -> Result<HashMap<String, String>, sqlx::Error> {
    app_settings::get_many(
        pool,
        &[
            ENABLED,
            SCOPE,
            SOUND,
            UNDO_SEND,
            trash::RETENTION_KEY,
            RECEIPTS,
            BODY_WINDOW,
            OTP_AUTO_COPY,
            OTP_ARCHIVE_ON_COPY,
        ],
    )
    .await
}

fn decode_preferences(values: &HashMap<String, String>) -> NotificationPreferences {
    let defaults = NotificationPreferences::default();
    let flag = |key: &str, default| {
        values.get(key).map_or(default, |raw| {
            matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
    };
    let number = |key: &str, default, max| {
        values
            .get(key)
            .and_then(|raw| raw.parse::<i64>().ok())
            .map_or(default, |value| value.clamp(0, max))
    };
    NotificationPreferences {
        enabled: flag(ENABLED, defaults.enabled),
        scope: values.get(SCOPE).cloned().unwrap_or(defaults.scope),
        sound: flag(SOUND, defaults.sound),
        undo_send_seconds: number(UNDO_SEND, defaults.undo_send_seconds, MAX_UNDO_SECONDS),
        // Match maintenance: a malformed value suspends cleanup. Only the
        // absence of an explicit preference enables the default retention.
        trash_auto_delete_days: values
            .get(trash::RETENTION_KEY)
            .map_or(defaults.trash_auto_delete_days, |raw| {
                trash::parse_retention_days(raw).unwrap_or(0)
            }),
        send_read_receipts: flag(RECEIPTS, defaults.send_read_receipts),
        body_window_days: number(BODY_WINDOW, defaults.body_window_days, 3650),
        otp_auto_copy: flag(OTP_AUTO_COPY, defaults.otp_auto_copy),
        otp_archive_on_copy: flag(OTP_ARCHIVE_ON_COPY, defaults.otp_archive_on_copy),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(desktop)]
    #[test]
    fn compose_window_path_encodes_the_draft_id() {
        assert_eq!(compose_window_path(None), "/compose?standalone=1");
        assert_eq!(
            compose_window_path(Some("d-1")),
            "/compose?standalone=1&draftId=d-1"
        );
        let path = compose_window_path(Some("a&standalone=0#x y"));
        assert_eq!(
            path,
            "/compose?standalone=1&draftId=a%26standalone%3D0%23x+y"
        );
    }

    #[test]
    fn notification_body_markup_is_escaped_after_entity_decoding() {
        let decoded = super::decode_html_entities("&lt;a href=x&gt;Tom &amp; Jerry&lt;/a&gt;");
        assert_eq!(
            super::escape_body_markup(&decoded),
            "&lt;a href=x&gt;Tom &amp; Jerry&lt;/a&gt;"
        );
        assert_eq!(super::escape_body_markup("Größe 5 € "), "Größe 5 € ");
        #[cfg(target_os = "linux")]
        assert_eq!(super::notification_body("<b>x</b>"), "&lt;b&gt;x&lt;/b&gt;");
        #[cfg(target_os = "macos")]
        assert_eq!(super::notification_body("<b>x</b>"), "<b>x</b>");
    }

    use super::*;
    use satchel_core::db::blocked_senders::BlockedSenderRepository;
    use sqlx::sqlite::SqlitePoolOptions;

    #[tokio::test]
    async fn preference_patches_leave_unedited_retention_and_undo_settings_intact() {
        let pool = notification_pool(None).await;
        setting(&pool, trash::RETENTION_KEY, "0").await;
        setting(&pool, UNDO_SEND, "30").await;
        save_preferences(
            &pool,
            NotificationPreferencesPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let prefs = load_editable_preferences(&pool).await.unwrap();
        assert!(!prefs.enabled);
        assert_eq!(prefs.trash_auto_delete_days, 0);
        assert_eq!(prefs.undo_send_seconds, 30);
    }

    #[tokio::test]
    async fn invalid_retention_does_not_mask_other_preferences_or_block_repair() {
        let pool = notification_pool(None).await;
        setting(&pool, ENABLED, "true").await;
        setting(&pool, OTP_ARCHIVE_ON_COPY, "false").await;
        setting(&pool, trash::RETENTION_KEY, "invalid").await;
        setting(&pool, UNDO_SEND, "invalid").await;
        let prefs = load_editable_preferences(&pool).await.unwrap();
        assert!(prefs.enabled);
        assert!(!prefs.otp_archive_on_copy);
        assert_eq!(prefs.trash_auto_delete_days, 0);
        assert_eq!(
            prefs.undo_send_seconds,
            NotificationPreferences::default().undo_send_seconds
        );

        save_preferences(
            &pool,
            NotificationPreferencesPatch {
                trash_auto_delete_days: Some(90),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(
            load_editable_preferences(&pool)
                .await
                .unwrap()
                .trash_auto_delete_days,
            90
        );
    }

    #[tokio::test]
    async fn unreadable_preferences_cannot_be_edited() {
        let pool = notification_pool(None).await;
        exec(
            &pool,
            "ALTER TABLE app_settings RENAME TO unreadable_settings",
        )
        .await;
        assert!(load_editable_preferences(&pool).await.is_err());
    }

    // These tests model an app that stayed open throughout the sync gap.
    // Reopening tests below pass a fresh session boundary explicitly.
    async fn pending_mail_notifications(
        pool: &SqlitePool,
        message_id: Option<&str>,
    ) -> Result<Vec<PendingMailNotification>, String> {
        claim_mail_notifications(
            pool,
            message_id,
            SessionCutoff::Dismiss("2000-01-01T00:00:00Z"),
        )
        .await
    }

    async fn claim_with_quiet_threads(pool: &SqlitePool) -> MailClaim {
        claim_mail_with_quiet_threads(pool, None, SessionCutoff::Dismiss("2000-01-01T00:00:00Z"))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn resting_accounts_dismiss_mail_without_catchup_when_shown_again() {
        let pool = notification_pool(None).await;
        insert_message(&pool, "resting", &fresh()).await;
        setting(&pool, "account.visibility.account", r#"{"mode":"manual"}"#).await;
        let claim = claim_with_quiet_threads(&pool).await;
        assert!(claim.rows.is_empty());
        // No banner, but the lists still learn about the mail.
        assert_eq!(claim.quiet_threads, vec!["thread".to_string()]);
        let row = outbox(&pool, "resting").await.unwrap();
        assert_eq!(row.0, "dismissed");
        assert!(row.1.unwrap().starts_with("filter_account_resting"));
        assert!(claim_with_quiet_threads(&pool)
            .await
            .quiet_threads
            .is_empty());
        setting(&pool, "account.visibility.account", r#"{"mode":"always"}"#).await;
        assert!(pending_mail_notifications(&pool, None)
            .await
            .unwrap()
            .is_empty());
        insert_message(&pool, "awake", &fresh()).await;
        assert_eq!(
            pending_mail_notifications(&pool, None).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn one_time_codes_break_through_a_resting_account() {
        let pool = notification_pool(None).await;
        insert_message(&pool, "code", &fresh()).await;
        insert_message(&pool, "newsletter", &fresh()).await;
        sqlx::query(
            "UPDATE messages SET subject = 'Hinge: 106930 is your Verification Code'
             WHERE id = 'code'",
        )
        .execute(&pool)
        .await
        .unwrap();
        setting(&pool, "account.visibility.account", r#"{"mode":"manual"}"#).await;

        let claim = claim_with_quiet_threads(&pool).await;
        assert_eq!(
            claim
                .rows
                .iter()
                .map(|row| row.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["code"]
        );
        assert!(claim.rows[0].suppressed.is_none());
        assert_eq!(claim.quiet_threads, vec!["thread".to_string()]);
        assert_eq!(outbox(&pool, "code").await.unwrap().0, "dispatching");
        let quiet = outbox(&pool, "newsletter").await.unwrap();
        assert_eq!(quiet.0, "dismissed");
        assert!(quiet.1.unwrap().starts_with("filter_account_resting"));
    }

    #[tokio::test]
    async fn a_code_from_a_resting_account_still_obeys_the_other_filters() {
        let pool = notification_pool(None).await;
        insert_message(&pool, "code", &fresh()).await;
        sqlx::query(
            "UPDATE messages SET subject = 'Hinge: 106930 is your Verification Code',
                                 is_read = 1
             WHERE id = 'code'",
        )
        .execute(&pool)
        .await
        .unwrap();
        setting(&pool, "account.visibility.account", r#"{"mode":"manual"}"#).await;

        let claim = claim_with_quiet_threads(&pool).await;
        assert!(claim.rows.is_empty());
        assert!(claim.quiet_threads.is_empty());
        assert!(outbox(&pool, "code")
            .await
            .unwrap()
            .1
            .unwrap()
            .starts_with("filter_already_read"));
    }

    async fn notification_pool(last_sync_at: Option<&str>) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref,
              last_sync_at, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'gmail', '{}', '', ?, ?, ?)",
        )
        .bind(last_sync_at)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'Inbox', 'INBOX', 'inbox', 'INBOX', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");
        sqlx::query(
            "INSERT INTO threads
             (id, account_id, subject, last_message_date, message_count, unread_count,
              workflow_state, created_at, updated_at)
             VALUES ('thread', 'account', 'Subject', ?, 0, 0, 'inbox', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("thread");
        pool
    }

    async fn insert_message(pool: &SqlitePool, id: &str, date: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, from_name,
              to_addresses, subject, date, snippet, is_read, is_sent, is_draft,
              created_at, updated_at)
             VALUES (?, 'account', 'inbox', 'thread', 'sender@example.com', 'Sender',
                     '[]', 'Subject', ?, 'Preview', 0, 0, 0, ?, ?)",
        )
        .bind(id)
        .bind(date)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
        .expect("message");
    }

    #[tokio::test]
    async fn headless_delivery_keeps_mail_received_before_the_worker_started() {
        let pool = notification_pool(None).await;
        let date = (chrono::Utc::now() - chrono::TimeDelta::minutes(1)).to_rfc3339();
        insert_message(&pool, "headless", &date).await;
        let pending = super::pending_headless_mail_notifications(&pool)
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event_id, "headless");
    }

    #[tokio::test]
    async fn android_reopening_defers_unread_catchup_without_replaying_it_in_the_ui() {
        let start = "2026-10-12T10:00:00Z";
        let pool = notification_pool(Some("2026-10-12T09:00:00Z")).await;
        insert_message(&pool, "catchup", "2026-10-12T09:59:59Z").await;
        insert_message(&pool, "read-elsewhere", "2026-10-12T09:59:59Z").await;
        sqlx::query("UPDATE messages SET is_read = 1 WHERE id = 'read-elsewhere'")
            .execute(&pool)
            .await
            .unwrap();
        insert_message(&pool, "live", start).await;

        let foreground = claim_mail_notifications(&pool, None, SessionCutoff::Skip(start))
            .await
            .unwrap();
        assert_eq!(foreground.len(), 1);
        assert_eq!(foreground[0].event_id, "live");
        assert_eq!(outbox(&pool, "catchup").await.unwrap().0, "pending");
        assert_eq!(
            reason_of(&pool, "read-elsewhere").await,
            reason::FILTER_ALREADY_READ
        );

        let background = super::pending_headless_mail_notifications(&pool)
            .await
            .unwrap();
        assert_eq!(background.len(), 1);
        assert_eq!(background[0].event_id, "catchup");
        mark_mail_notification_delivered(&pool, &["catchup".into()])
            .await
            .unwrap();
        assert!(super::pending_headless_mail_notifications(&pool)
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn mail_arriving_while_notifications_are_off_is_never_posted_later() {
        let pool = notification_pool(None).await;
        setting(&pool, "notifications.enabled", "false").await;
        let date = (chrono::Utc::now() - chrono::TimeDelta::minutes(1)).to_rfc3339();
        insert_message(&pool, "cold", &date).await;
        // The headless worker claims the row (webhooks need it) and settles it.
        let shown = super::pending_headless_mail_notifications(&pool)
            .await
            .unwrap();
        assert!(shown.is_empty(), "no banner while off");
        assert_eq!(reason_of(&pool, "cold").await, reason::SETTING_DISABLED);

        setting(&pool, "notifications.enabled", "true").await;
        assert!(super::pending_headless_mail_notifications(&pool)
            .await
            .unwrap()
            .is_empty());
        let (left,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM notification_outbox WHERE state IN ('pending', 'dispatching')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(left, 0, "nothing waits for a later banner");
    }

    #[tokio::test]
    async fn foreground_reconciliation_claims_the_catchup_the_cutoff_skips_while_off() {
        let start = "2026-10-12T10:00:00Z";
        let pool = notification_pool(Some("2026-10-12T09:00:00Z")).await;
        insert_message(&pool, "catchup", "2026-10-12T09:59:59Z").await;
        setting(&pool, "notifications.scope", "off").await;
        let claimed = claim_mail_notifications(&pool, None, SessionCutoff::Skip(start))
            .await
            .unwrap();
        assert_eq!(claimed.len(), 1, "published to automations");
        assert!(claimed[0].suppressed.is_some(), "but without a banner");
    }

    #[tokio::test]
    async fn android_reopening_does_not_cancel_a_background_delivery_in_progress() {
        let start = "2026-10-12T10:00:00Z";
        let pool = notification_pool(Some("2026-10-12T09:00:00Z")).await;
        insert_message(&pool, "claimed", "2026-10-12T09:59:59Z").await;
        assert_eq!(
            super::pending_headless_mail_notifications(&pool)
                .await
                .unwrap()
                .len(),
            1
        );

        assert!(
            claim_mail_notifications(&pool, Some("claimed"), SessionCutoff::Skip(start))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(outbox(&pool, "claimed").await.unwrap().0, "dispatching");
        mark_mail_notification_delivered(&pool, &["claimed".into()])
            .await
            .unwrap();
        assert_eq!(outbox(&pool, "claimed").await.unwrap().0, "delivered");
    }

    #[tokio::test]
    async fn active_notifications_follow_individual_mail_state_after_sync() {
        let pool = notification_pool(None).await;
        for id in ["unread-sibling", "read-elsewhere", "moved", "deleted"] {
            insert_message(&pool, id, &fresh()).await;
        }

        // Simulate provider changes learned by the receiving device. Moving an
        // unread message or deleting it must not dismiss its unread sibling.
        sqlx::query("UPDATE messages SET is_read = 1 WHERE id = 'read-elsewhere'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
             VALUES ('archive', 'account', 'Archive', 'Archive', 'archive', datetime('now'), datetime('now'))",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE messages SET folder_id = 'archive' WHERE id = 'moved'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM messages WHERE id = 'deleted'")
            .execute(&pool)
            .await
            .unwrap();
        let ids = ["unread-sibling", "read-elsewhere", "moved", "deleted"].map(str::to_string);
        let mut stale = stale_mail_notification_ids(&pool, &ids).await.unwrap();
        stale.sort();
        assert_eq!(stale, ["deleted", "moved", "read-elsewhere"]);

        sqlx::query("UPDATE threads SET workflow_state = 'done' WHERE id = 'thread'")
            .execute(&pool)
            .await
            .unwrap();
        let stale = stale_mail_notification_ids(&pool, &["unread-sibling".into()])
            .await
            .unwrap();
        assert_eq!(stale, ["unread-sibling"]);
    }

    #[tokio::test]
    async fn an_arrival_in_the_session_start_second_is_deliverable() {
        let pool = notification_pool(Some("2026-10-12T09:59:59Z")).await;
        insert_message(&pool, "same-second", "2026-10-12T10:00:00Z").await;
        let start = chrono::DateTime::parse_from_rfc3339("2026-10-12T10:00:00.500Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let cutoff = super::notification_cutoff_at(start);
        let pending = claim_mail_notifications(&pool, None, SessionCutoff::Dismiss(&cutoff))
            .await
            .unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event_id, "same-second");
    }

    /// Same as `insert_message`, with the columns the filters look at exposed.
    async fn insert_message_with(
        pool: &SqlitePool,
        id: &str,
        date: &str,
        folder_id: &str,
        from_address: &str,
        flags: (i64, i64, i64),
    ) {
        let now = chrono::Utc::now().to_rfc3339();
        let (is_read, is_sent, is_draft) = flags;
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, from_name,
              to_addresses, subject, date, snippet, is_read, is_sent, is_draft,
              created_at, updated_at)
             VALUES (?, 'account', ?, 'thread', ?, 'Sender',
                     '[]', 'Subject', ?, 'Preview', ?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(folder_id)
        .bind(from_address)
        .bind(date)
        .bind(is_read)
        .bind(is_sent)
        .bind(is_draft)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
        .expect("message");
    }

    async fn outbox(pool: &SqlitePool, id: &str) -> Option<(String, Option<String>)> {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT state, last_error FROM notification_outbox WHERE message_id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("outbox row")
    }

    async fn reason_of(pool: &SqlitePool, id: &str) -> String {
        let (state, note) = outbox(pool, id).await.expect("row exists");
        assert_eq!(state, "dismissed", "{id}: state");
        let note = note.expect("reason note");
        let (code, detail) = note.split_once(':').expect("`code: detail` format");
        assert!(
            !detail.trim().is_empty(),
            "{id}: detail missing in {note:?}"
        );
        code.to_string()
    }

    async fn exec(pool: &SqlitePool, sql: &str) {
        sqlx::query(sql).execute(pool).await.expect(sql);
    }

    async fn setting(pool: &SqlitePool, key: &str, value: &str) {
        app_settings::set(pool, key, value, "").await.expect(key);
    }

    fn fresh() -> String {
        (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339()
    }

    /// The Android plugin answers for a dropped notification as well. Reading
    /// that answer as a delivery is what let the Diagnose page claim "zugestellt"
    /// for mail the user never saw.
    #[test]
    fn android_answer_separates_a_posted_mail_from_a_dropped_one() {
        assert_eq!(
            mobile_delivery_outcome(&serde_json::json!({ "shown": true })),
            MailDeliveryOutcome::Native
        );

        let refused = mobile_delivery_outcome(
            &serde_json::json!({ "shown": false, "reason": "permission_denied" }),
        );
        let MailDeliveryOutcome::Suppressed(note) = refused else {
            panic!("a refused permission is not a delivery: {refused:?}");
        };
        // Same code macOS records for the same refusal — the Diagnose page reads
        // one label, not one per platform.
        assert!(note.starts_with(reason::PERMISSION_DENIED), "{note}");

        // An unexplained drop is still not a delivery, but it is not a refused
        // permission either.
        let unexplained = mobile_delivery_outcome(&serde_json::json!({ "shown": false }));
        let MailDeliveryOutcome::Suppressed(note) = unexplained else {
            panic!("a dropped notification is not a delivery: {unexplained:?}");
        };
        assert!(note.starts_with(reason::DISPATCH_ERROR), "{note}");
    }

    /// A plugin build from before the answer existed reports nothing. Reading
    /// that as a suppression would mark every delivered mail as missing.
    #[test]
    fn android_answer_without_the_field_still_counts_as_delivered() {
        assert_eq!(
            mobile_delivery_outcome(&serde_json::json!({})),
            MailDeliveryOutcome::Native
        );
    }

    /// The headless worker used to acknowledge every event id it was handed.
    /// Its answers now settle the rows through the same routing the foreground
    /// bridge uses, so a refusal reads `permission_denied` on both paths.
    #[tokio::test]
    async fn android_worker_acknowledgements_settle_each_row_by_what_happened() {
        let pool = notification_pool(Some(&fresh())).await;
        for id in ["posted", "refused", "unexplained"] {
            insert_message(&pool, id, &fresh()).await;
        }
        assert_eq!(
            pending_mail_notifications(&pool, None).await.unwrap().len(),
            3
        );

        record_android_worker_outcomes(
            &pool,
            &[
                serde_json::json!({ "eventId": "posted", "shown": true }),
                serde_json::json!({
                    "eventId": "refused",
                    "shown": false,
                    "reason": reason::PERMISSION_DENIED,
                }),
                serde_json::json!({ "eventId": "unexplained", "shown": false }),
            ],
        )
        .await
        .unwrap();

        assert_eq!(
            outbox(&pool, "posted").await,
            Some(("delivered".into(), None))
        );
        let (state, note) = outbox(&pool, "refused").await.unwrap();
        assert_eq!(state, "dismissed", "a refused permission is not delivered");
        assert!(note.unwrap().starts_with(reason::PERMISSION_DENIED));
        // An unexplained drop may be transient, so it goes back in the queue.
        let (state, note) = outbox(&pool, "unexplained").await.unwrap();
        assert_eq!(state, "pending");
        assert!(note.unwrap().starts_with(reason::DISPATCH_ERROR));
    }

    #[tokio::test]
    async fn android_worker_acknowledgement_without_an_event_id_is_refused() {
        let pool = notification_pool(Some(&fresh())).await;
        assert!(
            record_android_worker_outcomes(&pool, &[serde_json::json!({ "shown": true })])
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn trigger_records_a_reason_for_every_filtered_message() {
        let now = chrono::Utc::now();
        let last_sync = (now - chrono::Duration::hours(2)).to_rfc3339();
        let pool = notification_pool(Some(&last_sync)).await;
        exec(
            &pool,
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('archive', 'account', 'Archiv', 'Archiv', 'archive', 'Archiv', '', '')",
        )
        .await;

        insert_message_with(&pool, "sent", &fresh(), "inbox", "x@example.com", (0, 1, 0)).await;
        assert_eq!(reason_of(&pool, "sent").await, reason::FILTER_OWN_SENT);

        insert_message_with(
            &pool,
            "draft",
            &fresh(),
            "inbox",
            "x@example.com",
            (0, 0, 1),
        )
        .await;
        assert_eq!(reason_of(&pool, "draft").await, reason::FILTER_OWN_SENT);

        insert_message_with(
            &pool,
            "self",
            &fresh(),
            "inbox",
            "Me@Example.com",
            (0, 0, 0),
        )
        .await;
        assert_eq!(reason_of(&pool, "self").await, reason::FILTER_OWN_SENT);

        insert_message_with(
            &pool,
            "archived",
            &fresh(),
            "archive",
            "x@example.com",
            (0, 0, 0),
        )
        .await;
        assert_eq!(reason_of(&pool, "archived").await, reason::FILTER_NOT_INBOX);
        assert_eq!(
            outbox(&pool, "archived").await.unwrap().1.as_deref(),
            Some("filter_not_inbox: archive")
        );

        insert_message_with(
            &pool,
            "unparseable",
            "gestern",
            "inbox",
            "x@example.com",
            (0, 0, 0),
        )
        .await;
        assert_eq!(
            reason_of(&pool, "unparseable").await,
            reason::FILTER_NO_DATE
        );

        let slightly_old = (now - chrono::Duration::hours(3)).to_rfc3339();
        insert_message_with(
            &pool,
            "late",
            &slightly_old,
            "inbox",
            "x@example.com",
            (0, 0, 0),
        )
        .await;
        assert_eq!(reason_of(&pool, "late").await, reason::FILTER_TOO_OLD);

        let backfill = (now - chrono::Duration::days(3)).to_rfc3339();
        insert_message_with(
            &pool,
            "backfill",
            &backfill,
            "inbox",
            "x@example.com",
            (0, 0, 0),
        )
        .await;
        assert!(
            outbox(&pool, "backfill").await.is_none(),
            "backfill writes no row"
        );

        setting(&pool, "notifications.enabled", "false").await;
        insert_message_with(
            &pool,
            "disabled",
            &fresh(),
            "inbox",
            "x@example.com",
            (0, 0, 0),
        )
        .await;
        // Written anyway: webhooks hear the mail, only the banner is declined.
        assert_eq!(outbox(&pool, "disabled").await.unwrap().0, "pending");
        exec(
            &pool,
            "UPDATE app_settings SET value = 'true' WHERE key = 'notifications.enabled'",
        )
        .await;

        setting(&pool, "notifications.scope", "off").await;
        insert_message_with(
            &pool,
            "scope-off",
            &fresh(),
            "inbox",
            "x@example.com",
            (0, 0, 0),
        )
        .await;
        assert_eq!(outbox(&pool, "scope-off").await.unwrap().0, "pending");
        exec(
            &pool,
            "DELETE FROM app_settings WHERE key = 'notifications.scope'",
        )
        .await;

        exec(
            &pool,
            "UPDATE accounts SET is_active = 0 WHERE id = 'account'",
        )
        .await;
        insert_message_with(
            &pool,
            "inactive",
            &fresh(),
            "inbox",
            "x@example.com",
            (0, 0, 0),
        )
        .await;
        assert_eq!(
            reason_of(&pool, "inactive").await,
            reason::FILTER_ACCOUNT_INACTIVE
        );
        exec(
            &pool,
            "UPDATE accounts SET is_active = 1 WHERE id = 'account'",
        )
        .await;

        insert_message_with(&pool, "ok", &fresh(), "inbox", "x@example.com", (0, 0, 0)).await;
        assert_eq!(outbox(&pool, "ok").await, Some(("pending".into(), None)));
    }

    /// One pending row per dispatcher rule; the mailbox changes after ingestion.
    #[tokio::test]
    async fn dispatcher_records_a_reason_for_every_dismissed_row() {
        let pool = notification_pool(Some(&fresh())).await;
        exec(
            &pool,
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('archive', 'account', 'Archiv', 'Archiv', 'archive', 'Archiv', '', '')",
        )
        .await;
        exec(
            &pool,
            "INSERT INTO threads
             (id, account_id, subject, last_message_date, message_count, unread_count,
              workflow_state, is_muted, created_at, updated_at)
             VALUES ('muted', 'account', 'S', '', 0, 0, 'inbox', 1, '', '')",
        )
        .await;
        exec(
            &pool,
            "INSERT INTO blocked_senders (id, account_id, pattern, pattern_type, created_at)
             VALUES ('b1', NULL, 'spam.example.com', 'domain', '')",
        )
        .await;

        for id in [
            "read", "moved", "sent", "muted", "blocked", "spam", "marked", "gone", "kept",
        ] {
            insert_message(&pool, id, &fresh()).await;
            assert_eq!(outbox(&pool, id).await.unwrap().0, "pending", "{id}");
        }
        exec(
            &pool,
            "INSERT INTO spam_verdicts (message_id, score, verdict, moved_at, classified_at)
             VALUES ('spam', 0.995, 'spam', '2026-01-01', ''), ('marked', 0.95, 'spam', NULL, '')",
        )
        .await;
        exec(&pool, "UPDATE messages SET is_read = 1 WHERE id = 'read'").await;
        exec(
            &pool,
            "UPDATE messages SET folder_id = 'archive' WHERE id = 'moved'",
        )
        .await;
        exec(&pool, "UPDATE messages SET is_sent = 1 WHERE id = 'sent'").await;
        exec(
            &pool,
            "UPDATE messages SET thread_id = 'muted' WHERE id = 'muted'",
        )
        .await;
        exec(
            &pool,
            "UPDATE messages SET from_address = 'x@spam.example.com' WHERE id = 'blocked'",
        )
        .await;
        // FK cascade removes the outbox row with the message; the rule exists
        // for databases opened without `foreign_keys`, so simulate that.
        exec(&pool, "PRAGMA foreign_keys = OFF").await;
        exec(&pool, "DELETE FROM messages WHERE id = 'gone'").await;
        exec(&pool, "PRAGMA foreign_keys = ON").await;

        let claimed = pending_mail_notifications(&pool, None)
            .await
            .expect("claim");
        assert_eq!(
            claimed
                .iter()
                .map(|n| n.event_id.as_str())
                .collect::<Vec<_>>(),
            // Likely spam the filter only marked still notifies.
            vec!["marked", "kept"]
        );

        assert_eq!(reason_of(&pool, "read").await, reason::FILTER_ALREADY_READ);
        assert_eq!(reason_of(&pool, "moved").await, reason::FILTER_NOT_INBOX);
        assert_eq!(reason_of(&pool, "sent").await, reason::FILTER_OWN_SENT);
        assert_eq!(reason_of(&pool, "muted").await, reason::FILTER_MUTED_THREAD);
        assert_eq!(
            reason_of(&pool, "blocked").await,
            reason::FILTER_MUTED_SENDER
        );
        assert_eq!(reason_of(&pool, "spam").await, reason::FILTER_SPAM_MOVED);
        assert_eq!(reason_of(&pool, "gone").await, reason::FILTER_MESSAGE_GONE);
    }

    #[tokio::test]
    async fn muted_sender_sql_matches_repository_scope_and_exactness() {
        let pool = notification_pool(Some(&fresh())).await;
        let cases = [
            (
                "global-address",
                "global@example.com",
                "address",
                None,
                "global@example.com",
            ),
            (
                "global-domain",
                "*@spam.example.com",
                "domain",
                None,
                "alice@spam.example.com",
            ),
            (
                "account-address",
                "accounted@example.com",
                "address",
                Some("account"),
                "accounted@example.com",
            ),
            (
                "account-domain",
                "local.example.com",
                "domain",
                Some("account"),
                "alice@local.example.com",
            ),
            (
                "domain-suffix",
                "suffix.example.com",
                "domain",
                None,
                "alice@notsuffix.example.com",
            ),
            (
                "internal-marker",
                "sp*m.example.com",
                "domain",
                None,
                "alice@sp*m.example.com",
            ),
            (
                "internal-marker-mismatch",
                "we*ird.example",
                "domain",
                None,
                "alice@weird.example",
            ),
            ("missing-at", "example.net", "domain", None, "example.net"),
        ];
        for (id, pattern, pattern_type, account_id, from_address) in cases {
            let account_sql = if account_id.is_some() { "?" } else { "NULL" };
            let sql = format!(
                "INSERT INTO blocked_senders (id, account_id, pattern, pattern_type, created_at)
                 VALUES (?, {account_sql}, ?, ?, '')"
            );
            let mut query = sqlx::query(&sql).bind(id).bind(pattern).bind(pattern_type);
            if let Some(account_id) = account_id {
                query = sqlx::query(&sql)
                    .bind(id)
                    .bind(account_id)
                    .bind(pattern)
                    .bind(pattern_type);
            }
            query.execute(&pool).await.expect("blocked sender rule");
            insert_message_with(&pool, id, &fresh(), "inbox", from_address, (0, 0, 0)).await;
        }

        let repository = BlockedSenderRepository::new(&pool);
        let claimed = pending_mail_notifications(&pool, None)
            .await
            .expect("claim notifications");
        let claimed_ids = claimed
            .iter()
            .map(|notification| notification.event_id.as_str())
            .collect::<Vec<_>>();

        for (id, _pattern, _pattern_type, _account_id, from_address) in cases {
            let expected = repository
                .is_blocked("account", from_address)
                .await
                .expect("repository match");
            assert_eq!(
                !claimed_ids.contains(&id),
                expected,
                "notification SQL disagrees for {id}"
            );
        }
    }

    #[tokio::test]
    async fn dispatcher_dismisses_with_a_reason_when_the_account_is_deactivated() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "m", &fresh()).await;
        exec(&pool, "UPDATE accounts SET is_active = 0").await;
        assert!(pending_mail_notifications(&pool, None)
            .await
            .unwrap()
            .is_empty());
        assert_eq!(reason_of(&pool, "m").await, reason::FILTER_ACCOUNT_INACTIVE);
    }

    #[tokio::test]
    async fn switched_off_notifications_still_publish_the_mail_without_a_banner() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "m", &fresh()).await;
        setting(&pool, "notifications.scope", "off").await;
        // Claimed like any other mail, so webhooks hear it; the verdict only
        // declines the banner. No session cutoff: the test does not own the
        // process-wide session start.
        let claimed = claim_mail_notifications(&pool, None, SessionCutoff::None)
            .await
            .unwrap();
        assert_eq!(claimed.len(), 1, "automations still hear the mail");
        assert_eq!(
            claimed[0].suppressed.as_deref(),
            Some("setting_disabled: notifications.scope=off")
        );
        assert_eq!(outbox(&pool, "m").await.unwrap().0, "dispatching");
    }

    /// The claim still publishes mail the preferences silence, so webhooks and
    /// plugins see it; only the banner is declined, with the note on the row.
    #[tokio::test]
    async fn a_muted_account_is_still_claimed_but_marked_for_no_banner() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "m", &fresh()).await;
        exec(
            &pool,
            "INSERT INTO notification_overrides (subject_id, enabled, updated_at)
             VALUES ('account', 0, '')",
        )
        .await;
        let pending = pending_mail_notifications(&pool, None).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].suppressed.as_deref(),
            Some("setting_disabled: account.enabled")
        );
        assert_eq!(outbox(&pool, "m").await.unwrap().0, "dispatching");
    }

    #[tokio::test]
    async fn a_vip_only_account_marks_strangers_and_keeps_vips_with_their_sound() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "stranger", &fresh()).await;
        insert_message_with(
            &pool,
            "vip",
            &fresh(),
            "inbox",
            "boss@example.com",
            (0, 0, 0),
        )
        .await;
        exec(
            &pool,
            "INSERT INTO notification_overrides (subject_id, scope, sound, updated_at)
             VALUES ('account', 'vip', 0, '')",
        )
        .await;
        exec(
            &pool,
            "INSERT INTO vip_senders (sender_email, created_at) VALUES ('boss@example.com', '')",
        )
        .await;
        let pending = pending_mail_notifications(&pool, None).await.unwrap();
        assert_eq!(pending.len(), 2, "both are published");
        let by_id = |id: &str| pending.iter().find(|row| row.event_id == id).unwrap();
        assert!(by_id("vip").suppressed.is_none());
        assert!(!by_id("vip").sound, "the account's sound override applies");
        assert_eq!(
            by_id("stranger").suppressed.as_deref(),
            Some("filter_not_vip: scope=vip")
        );
    }

    #[tokio::test]
    async fn the_headless_worker_applies_the_preferences_itself() {
        let pool = notification_pool(None).await;
        let date = (chrono::Utc::now() - chrono::TimeDelta::minutes(1)).to_rfc3339();
        insert_message(&pool, "stranger", &date).await;
        insert_message_with(&pool, "vip", &date, "inbox", "boss@example.com", (0, 0, 0)).await;
        exec(
            &pool,
            "INSERT INTO notification_overrides (subject_id, scope, updated_at)
             VALUES ('account', 'vip', '')",
        )
        .await;
        exec(
            &pool,
            "INSERT INTO vip_senders (sender_email, created_at) VALUES ('boss@example.com', '')",
        )
        .await;
        let rows = pending_headless_mail_notifications(&pool).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].event_id, "vip");
        assert_eq!(reason_of(&pool, "stranger").await, reason::FILTER_NOT_VIP);
    }

    /// An unreadable policy must neither let muted mail through nor drop a
    /// VIP alert for good: the claim fails and its rows go back to pending.
    #[tokio::test]
    async fn an_unreadable_policy_leaves_the_rows_retryable() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "m", &fresh()).await;
        exec(&pool, "DROP TABLE vip_senders").await;
        assert!(pending_mail_notifications(&pool, None).await.is_err());
        assert_eq!(outbox(&pool, "m").await.unwrap().0, "pending");
        assert!(resolve_mail_notification(&pool, "account", "a@b.c")
            .await
            .is_err());
    }

    /// A policy that stays unreadable must not build an unbounded backlog: rows
    /// wait, keep the time of the first failure, and are dismissed after the
    /// retention. Pruning of old rows keeps working meanwhile.
    #[tokio::test]
    async fn a_persistently_unreadable_policy_expires_its_backlog() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "m", &fresh()).await;
        exec(&pool, "DROP TABLE vip_senders").await;
        exec(&pool, "PRAGMA foreign_keys = OFF").await;
        exec(
            &pool,
            "INSERT INTO notification_outbox (message_id, state, created_at, delivered_at)
             VALUES ('ancient', 'delivered', datetime('now', '-30 days'), datetime('now', '-30 days'))",
        )
        .await;
        exec(&pool, "PRAGMA foreign_keys = ON").await;

        assert!(pending_mail_notifications(&pool, None).await.is_err());
        let (state, note) = outbox(&pool, "m").await.unwrap();
        assert_eq!(state, "pending");
        let first = note.unwrap();
        assert!(first.starts_with("policy_unavailable: since "), "{first}");
        assert!(
            outbox(&pool, "ancient").await.is_none(),
            "pruning still runs"
        );

        // The second failure keeps the first stamp.
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        assert!(pending_mail_notifications(&pool, None).await.is_err());
        assert_eq!(outbox(&pool, "m").await.unwrap().1.unwrap(), first);

        // Past the retention the row is dismissed and the claim no longer fails.
        let old = notification_cutoff_at(chrono::Utc::now() - chrono::TimeDelta::hours(25));
        exec(
            &pool,
            &format!(
                "UPDATE notification_outbox SET last_error = 'policy_unavailable: since {old}; x'
                 WHERE message_id = 'm'"
            ),
        )
        .await;
        let claimed = pending_mail_notifications(&pool, None).await;
        let (state, note) = outbox(&pool, "m").await.unwrap();
        assert_eq!(state, "dismissed");
        assert_eq!(
            reason_of(&pool, "m").await,
            reason::POLICY_UNAVAILABLE,
            "{note:?}"
        );
        assert!(claimed.is_ok(), "nothing is left to claim");
    }

    #[tokio::test]
    async fn stale_claims_return_to_pending_and_keep_the_timeout_reason() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "m", &fresh()).await;
        let claimed = pending_mail_notifications(&pool, None).await.unwrap();
        assert_eq!(claimed.len(), 1);
        exec(
            &pool,
            "UPDATE notification_outbox SET dispatch_at = datetime('now', '-11 minutes')",
        )
        .await;

        let again = pending_mail_notifications(&pool, None).await.unwrap();
        assert_eq!(again.len(), 1, "re-claimed after the timeout");
        let (state, note) = outbox(&pool, "m").await.unwrap();
        assert_eq!(state, "dispatching");
        assert!(note.unwrap().starts_with(reason::DISPATCH_TIMEOUT));
    }

    #[test]
    fn a_burst_is_coalesced_past_the_limit_and_counting_restarts_after_the_window() {
        let start = std::time::Instant::now();
        let second = std::time::Duration::from_secs(1);
        let mut coalescer = BurstCoalescer::default();

        for index in 0..BURST_LIMIT {
            assert_eq!(
                coalescer.decide(start + second * index as u32),
                BurstDecision::Deliver,
                "mail {index} is within the limit"
            );
        }
        assert_eq!(
            coalescer.decide(start + second * 5),
            BurstDecision::Coalesce { count: 1 }
        );
        assert_eq!(
            coalescer.decide(start + second * 6),
            BurstDecision::Coalesce { count: 2 }
        );

        // Quiet for a whole window: the next mail starts a new burst.
        let later = start + second * 6 + BURST_WINDOW;
        assert_eq!(coalescer.decide(later), BurstDecision::Deliver);
    }

    #[tokio::test]
    async fn a_coalesced_mail_is_dismissed_with_its_own_reason() {
        let pool = notification_pool(Some(&fresh())).await;
        insert_message(&pool, "burst", &fresh()).await;
        assert_eq!(
            pending_mail_notifications(&pool, None).await.unwrap().len(),
            1
        );

        let note = reason_note(reason::FILTER_COALESCED, "burst; shown in a summary of 1");
        mark_mail_notification_suppressed(&pool, "burst", &note)
            .await
            .unwrap();

        assert_eq!(reason_of(&pool, "burst").await, reason::FILTER_COALESCED);
        assert_eq!(outbox(&pool, "burst").await.unwrap().0, "dismissed");
    }

    #[tokio::test]
    async fn delivery_outcomes_land_on_the_row() {
        let pool = notification_pool(Some(&fresh())).await;
        for id in ["native", "fallback", "denied", "errored"] {
            insert_message(&pool, id, &fresh()).await;
        }
        assert_eq!(
            pending_mail_notifications(&pool, None).await.unwrap().len(),
            4
        );

        mark_mail_notification_delivered(&pool, &["native".into()])
            .await
            .unwrap();
        assert_eq!(
            outbox(&pool, "native").await,
            Some(("delivered".into(), None))
        );

        let fallback = reason_note(reason::NOT_BUNDLED_FALLBACK, "dev");
        mark_mail_notification_delivered_with_note(&pool, &["fallback".into()], Some(&fallback))
            .await
            .unwrap();
        assert_eq!(
            outbox(&pool, "fallback").await,
            Some(("delivered".into(), Some(fallback)))
        );

        let denied = reason_note(reason::PERMISSION_DENIED, "refused");
        mark_mail_notification_suppressed(&pool, "denied", &denied)
            .await
            .unwrap();
        assert_eq!(reason_of(&pool, "denied").await, reason::PERMISSION_DENIED);

        let errored = reason_note(reason::DISPATCH_ERROR, "boom");
        mark_mail_notification_failed(&pool, "errored", &errored)
            .await
            .unwrap();
        assert_eq!(
            outbox(&pool, "errored").await,
            Some(("pending".into(), Some(errored.clone())))
        );
        // The retry claim keeps the reason until delivery overwrites it.
        let retried = pending_mail_notifications(&pool, None).await.unwrap();
        assert_eq!(retried.len(), 1);
        assert_eq!(outbox(&pool, "errored").await.unwrap().1, Some(errored));
    }

    #[tokio::test]
    async fn reopening_dismisses_catchup_but_delivers_mail_arriving_in_this_session() {
        let now = chrono::Utc::now();
        let pool = notification_pool(Some(&(now - chrono::Duration::days(4)).to_rfc3339())).await;
        insert_message(
            &pool,
            "catchup",
            &(now - chrono::Duration::days(2)).to_rfc3339(),
        )
        .await;
        insert_message(
            &pool,
            "just-before-opening",
            &(now - chrono::Duration::seconds(1)).to_rfc3339(),
        )
        .await;
        insert_message(
            &pool,
            "live",
            &(now + chrono::Duration::seconds(1)).to_rfc3339(),
        )
        .await;

        let claimed =
            claim_mail_notifications(&pool, None, SessionCutoff::Dismiss(&now.to_rfc3339()))
                .await
                .unwrap();
        assert_eq!(
            claimed
                .iter()
                .map(|row| row.event_id.as_str())
                .collect::<Vec<_>>(),
            vec!["live"]
        );
        assert_eq!(reason_of(&pool, "catchup").await, "filter_before_session");
        assert_eq!(
            reason_of(&pool, "just-before-opening").await,
            "filter_before_session"
        );
    }

    #[tokio::test]
    async fn reopening_dismisses_an_unacknowledged_delivery_from_the_previous_session() {
        let now = chrono::Utc::now();
        let pool = notification_pool(Some(&(now - chrono::Duration::hours(2)).to_rfc3339())).await;
        insert_message(
            &pool,
            "retry",
            &(now - chrono::Duration::minutes(1)).to_rfc3339(),
        )
        .await;
        assert_eq!(
            pending_mail_notifications(&pool, Some("retry"))
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(outbox(&pool, "retry").await.unwrap().0, "dispatching");

        assert!(claim_mail_notifications(
            &pool,
            Some("retry"),
            SessionCutoff::Dismiss(&now.to_rfc3339())
        )
        .await
        .unwrap()
        .is_empty());
        assert_eq!(
            reason_of(&pool, "retry").await,
            reason::FILTER_BEFORE_SESSION
        );
    }

    #[tokio::test]
    async fn durable_outbox_keeps_delayed_mail_while_the_app_stays_open() {
        let now = chrono::Utc::now();
        let last_sync = (now - chrono::Duration::days(4)).to_rfc3339();
        let pool = notification_pool(Some(&last_sync)).await;

        insert_message(
            &pool,
            "closed",
            &(now - chrono::Duration::days(3)).to_rfc3339(),
        )
        .await;
        insert_message(
            &pool,
            "comment",
            &(now - chrono::Duration::hours(1)).to_rfc3339(),
        )
        .await;
        insert_message(
            &pool,
            "old-backfill",
            &(now - chrono::Duration::days(5)).to_rfc3339(),
        )
        .await;

        let pending: Vec<String> = sqlx::query_scalar(
            "SELECT message_id FROM notification_outbox WHERE state = 'pending' ORDER BY message_id",
        )
        .fetch_all(&pool)
        .await
        .expect("pending");
        assert_eq!(pending, vec!["closed", "comment"]);

        let claimed = pending_mail_notifications(&pool, None)
            .await
            .expect("claim");
        assert_eq!(claimed.len(), 2);
        assert!(pending_mail_notifications(&pool, None)
            .await
            .expect("second claim")
            .is_empty());
        mark_mail_notification_delivered(
            &pool,
            &claimed
                .iter()
                .map(|notification| notification.event_id.clone())
                .collect::<Vec<_>>(),
        )
        .await
        .expect("acknowledge");
        let delivered: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM notification_outbox WHERE state = 'delivered'",
        )
        .fetch_one(&pool)
        .await
        .expect("delivered");
        assert_eq!(delivered, 2);
    }

    #[tokio::test]
    async fn initial_backfill_stays_quiet_and_read_pending_mail_is_dismissed() {
        let now = chrono::Utc::now();
        let pool = notification_pool(None).await;
        // Without a watermark the first sync notifies only the last 15 minutes.
        // Two hours back is close enough to keep a (dismissed) row; days back
        // is backfill and writes none.
        insert_message(
            &pool,
            "recent-backfill",
            &(now - chrono::Duration::hours(2)).to_rfc3339(),
        )
        .await;
        assert_eq!(
            reason_of(&pool, "recent-backfill").await,
            reason::FILTER_TOO_OLD
        );
        insert_message(
            &pool,
            "backfill",
            &(now - chrono::Duration::days(30)).to_rfc3339(),
        )
        .await;
        assert!(outbox(&pool, "backfill").await.is_none());
        let pending: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM notification_outbox WHERE state = 'pending'")
                .fetch_one(&pool)
                .await
                .expect("pending count");
        assert_eq!(pending, 0);

        insert_message(
            &pool,
            "fresh",
            &(now - chrono::Duration::minutes(1)).to_rfc3339(),
        )
        .await;
        sqlx::query("UPDATE messages SET is_read = 1 WHERE id = 'fresh'")
            .execute(&pool)
            .await
            .expect("read");
        assert!(pending_mail_notifications(&pool, None)
            .await
            .expect("pending")
            .is_empty());
        let state: String =
            sqlx::query_scalar("SELECT state FROM notification_outbox WHERE message_id = 'fresh'")
                .fetch_one(&pool)
                .await
                .expect("state");
        assert_eq!(state, "dismissed");
    }
}
