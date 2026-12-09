//! Periodic maintenance worker:
//! - Deletes trashed threads older than `maintenance.trash_auto_delete_days`.
//! - Runs `VACUUM` on desktop once a week so the file shrinks after big purges.
//! - Cleans up orphaned attachment cache files.
//!
//! Cleanup runs every six hours; checkpoints have an independent hourly loop.

use std::time::Duration;

use satchel_core::db::followups::FollowUpRepository;
use satchel_core::sync::queue::SyncQueue;
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Manager};
use tracing::{info, warn};

use crate::db::topics::TopicRepository;

const RUN_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const VACUUM_INTERVAL_HOURS: i64 = 24 * 7;
const CLEANUP_INTERVAL_HOURS: i64 = 24;
/// Google and Outlook contacts behind `known_senders`. Their avatar sync only
/// runs when asked; a daily read keeps a new contact from waiting for that.
const ADDRESS_BOOK_INTERVAL_HOURS: i64 = 24;

pub fn spawn_maintenance_worker(pool: SqlitePool, checkpoint_pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        // Delay first run by 30s so it doesn't compete with startup sync.
        tokio::time::sleep(Duration::from_secs(30)).await;
        // A failed pass waits for the next one. Retrying it within the minute
        // repeated whatever failed, VACUUM included, for as long as it kept
        // failing; the steps' own `last_*_at` markers decide what reruns.
        loop {
            if let Err(err) = run_once(&pool, &checkpoint_pool, &app).await {
                warn!(target: "satchel::maintenance", %err, "maintenance pass failed");
            }
            tokio::time::sleep(RUN_INTERVAL).await;
        }
    });
}

/// Independent of cleanup failures and slow network maintenance.
pub fn spawn_checkpoint_worker(pool: SqlitePool) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        loop {
            let result = satchel_core::db::maintenance::checkpoint(&pool).await;
            match &result {
                Ok(row) => {
                    info!(target: "satchel::maintenance", busy = row.busy, log = row.log, checkpointed = row.checkpointed, "WAL checkpoint returned")
                }
                Err(err) => warn!(target: "satchel::maintenance", %err, "WAL checkpoint failed"),
            }
            tokio::time::sleep(satchel_core::db::maintenance::checkpoint_delay(&result)).await;
        }
    });
}

/// Data repairs a migration left a marker for, run after startup instead of
/// inside it. See `satchel_core::db::data_repairs` for the pattern.
///
/// A few seconds in, so the first frame and the first sync are not competing
/// with a table rewrite; the UI hears `data-repair:progress` while it runs.
pub(crate) async fn run_startup_data_repairs(pool: &SqlitePool, app: &AppHandle) {
    if let Err(err) = run_data_repairs(pool, |progress| {
        let _ = app.emit("data-repair:progress", progress);
    })
    .await
    {
        warn!(target: "satchel::maintenance", %err, "startup data repairs failed");
    }
}

pub(crate) fn spawn_data_repair_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        loop {
            satchel_core::sync::worker::retry_with_backoff(
                "data repairs",
                Duration::from_secs(1),
                Duration::from_secs(60),
                || {
                    run_data_repairs(&pool, |progress| {
                        let _ = app.emit("data-repair:progress", progress);
                    })
                },
            )
            .await;
            if let Err(err) = run_pending_fts_check(&pool).await {
                warn!(target: "satchel::maintenance", %err, "requested search index check failed");
            }
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
}

#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/sync/maintenance/"))]
struct DataRepairProgress {
    name: &'static str,
    running: bool,
    blocks: u64,
}

async fn run_data_repairs(
    pool: &SqlitePool,
    report: impl FnMut(DataRepairProgress),
) -> Result<(), String> {
    run_data_repairs_at(pool, chrono::Utc::now(), report).await
}

async fn run_data_repairs_at(
    pool: &SqlitePool,
    now: chrono::DateTime<chrono::Utc>,
    mut report: impl FnMut(DataRepairProgress),
) -> Result<(), String> {
    let mut failure = satchel_core::db::body_window::schedule_due(
        pool,
        crate::commands::notifications::default_body_window_days(),
        now,
    )
    .await
    .err();
    if let Some(err) = &failure {
        warn!(target: "satchel::maintenance", %err, "body retention scheduling failed");
    }
    use satchel_core::db::data_repairs::{
        is_pending, registered_repairs, run_repair, DEFAULT_BLOCK_SIZE,
    };
    for repair in registered_repairs() {
        match is_pending(pool, repair).await {
            Ok(true) => {}
            Ok(false) => continue,
            Err(err) => {
                warn!(target: "satchel::maintenance", repair = repair.name, "repair marker unreadable: {err}");
                failure = Some(err);
                continue;
            }
        }
        report(DataRepairProgress {
            name: repair.name,
            running: true,
            blocks: 0,
        });
        let result = run_repair(pool, repair, DEFAULT_BLOCK_SIZE, None, |blocks| {
            report(DataRepairProgress {
                name: repair.name,
                running: true,
                blocks,
            });
        })
        .await;
        // The marker keeps the cursor: a failed block is retried from there on
        // the next start, not from the beginning.
        let blocks = match result {
            Ok(outcome) => {
                info!(target: "satchel::maintenance", repair = repair.name, ?outcome, "data repair ran");
                match outcome {
                    satchel_core::db::data_repairs::RepairRun::Completed { blocks }
                    | satchel_core::db::data_repairs::RepairRun::Paused { blocks } => blocks,
                    satchel_core::db::data_repairs::RepairRun::NotPending => 0,
                }
            }
            Err(err) => {
                warn!(target: "satchel::maintenance", repair = repair.name, "data repair stopped: {err}");
                failure = Some(err);
                0
            }
        };
        report(DataRepairProgress {
            name: repair.name,
            running: false,
            blocks,
        });
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if let Err(error) = satchel_core::db::storage::maintain_mobile_budget(pool).await {
        warn!(target: "satchel::maintenance", %error, "storage budget pass failed");
        failure = Some(error);
    }
    match failure {
        Some(error) => Err(error.to_string()),
        None => Ok(()),
    }
}

/// The workflow scheduler: wakes due snoozes every minute and runs the
/// recurring sender sweeps every [`SWEEP_EVERY_TICKS`] minutes.
pub fn spawn_snooze_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        let mut tick: u64 = 0;
        loop {
            interval.tick().await;
            let queue = app.state::<crate::AppState>().queue.clone();
            match wake_due_snoozes(&pool, &queue).await {
                Ok(thread_ids) if !thread_ids.is_empty() => {
                    let _ = app.emit(
                        "snooze:released",
                        serde_json::json!({ "thread_ids": thread_ids }),
                    );
                }
                Ok(_) => {}
                Err(err) => warn!(target: "satchel::maintenance", "snooze wake failed: {err}"),
            }
            // Off this loop: a long pass must not make snoozes wake late.
            if sweep_due(tick) {
                let (pool, app) = (pool.clone(), app.clone());
                tauri::async_runtime::spawn(async move { run_sender_sweeps(&pool, &app).await });
            }
            tick = tick.wrapping_add(1);
        }
    });
}

/// Sweep rules run every quarter of an hour. The first run waits two minutes,
/// so it does not compete with the startup sync for the write lock.
const SWEEP_EVERY_TICKS: u64 = 15;
const SWEEP_FIRST_TICK: u64 = 2;

fn sweep_due(tick: u64) -> bool {
    tick % SWEEP_EVERY_TICKS == SWEEP_FIRST_TICK
}

async fn run_sender_sweeps(pool: &SqlitePool, app: &AppHandle) {
    let state = app.state::<crate::AppState>();
    let gate = app.state::<satchel_core::mail_actions::sweep::SweepGate>();
    // `None`: a rule's first run holds the gate; this pass comes again soon.
    let Some(result) = gate.run_pass(pool, &state.queue, chrono::Utc::now()).await else {
        return;
    };
    match result {
        Ok(outcomes) => {
            let swept: Vec<String> = outcomes
                .into_iter()
                .flat_map(|outcome| outcome.swept)
                .collect();
            if !swept.is_empty() {
                info!(target: "satchel::maintenance", swept = swept.len(), "sender sweeps filed threads");
            }
            crate::commands::sender_sweep::emit_swept(app, swept);
        }
        Err(err) => warn!(target: "satchel::maintenance", "sender sweeps failed: {err}"),
    }
}

/// Finish or undo "this and following" changes that were interrupted (ADR 0028),
/// the first pass right at startup.
pub fn spawn_calendar_split_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match satchel_core::calendar::split::resume_pending(&pool, chrono::Utc::now()).await {
                Ok(0) => {}
                Ok(_) => {
                    let _ = app.emit("calendar:split-settled", ());
                }
                Err(err) => {
                    warn!(target: "satchel::maintenance", "series split resume failed: {err}")
                }
            }
        }
    });
}

pub fn spawn_followup_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match FollowUpRepository::new(&pool).claim_due().await {
                Ok(items) if !items.is_empty() => {
                    let thread_ids = items
                        .iter()
                        .map(|item| item.thread_id.clone())
                        .collect::<Vec<_>>();
                    let _ = app.emit(
                        "followup:due",
                        serde_json::json!({ "thread_ids": thread_ids, "count": items.len() }),
                    );
                    for item in items {
                        let strings = crate::commands::ui_strings::current();
                        let subject = item
                            .subject
                            .unwrap_or_else(|| strings.notification_no_subject.clone());
                        crate::commands::notifications::show_notification(
                            &app,
                            &strings.notification_follow_up_due,
                            &subject,
                        );
                    }
                }
                Ok(_) => {}
                Err(err) => warn!(target: "satchel::maintenance", "follow-up wake failed: {err}"),
            }
        }
    });
}

/// Task reminders, through the same notification path as follow-ups.
pub fn spawn_task_reminder_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
            match satchel_core::tasks::TaskRepository::new(&pool)
                .claim_due_reminders(&now)
                .await
            {
                Ok(items) if !items.is_empty() => {
                    let strings = crate::commands::ui_strings::current();
                    for item in items {
                        crate::commands::notifications::show_notification(
                            &app,
                            &strings.notification_task_due,
                            &item.title,
                        );
                    }
                }
                Ok(_) => {}
                Err(err) => warn!(target: "satchel::maintenance", "task reminders failed: {err}"),
            }
        }
    });
}

/// Event reminders: a local notification (on macOS its click opens the event),
/// plus `calendar:reminder` for the window, whose toast opens it elsewhere.
pub fn spawn_calendar_reminder_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        loop {
            interval.tick().await;
            match satchel_core::calendar::due::claim_due(&pool, chrono::Utc::now()).await {
                Ok(due) => {
                    for reminder in due {
                        // A notification that did not go out stays claimed and
                        // is offered again; only a delivered one is confirmed.
                        let shown = crate::commands::notifications::show_calendar_reminder(
                            &app,
                            stable_notification_id(&reminder),
                            &reminder.title,
                            &calendar_reminder_body(&reminder),
                            &reminder.event_id,
                            &reminder.starts_at,
                        )
                        .await;
                        if let Err(err) = &shown {
                            warn!(target: "satchel::maintenance", "calendar reminder not shown, will retry: {err}");
                            continue;
                        }
                        if let Err(err) = app.emit(
                            "calendar:reminder",
                            serde_json::json!({
                                "event_id": reminder.event_id,
                                "title": reminder.title,
                                "starts_at": reminder.starts_at,
                                "ends_at": reminder.ends_at,
                                "all_day": reminder.all_day,
                                "location": reminder.location,
                                "minutes": reminder.minutes,
                            }),
                        ) {
                            warn!(target: "satchel::maintenance", "calendar reminder event failed: {err}");
                        }
                        if let Err(err) = satchel_core::calendar::due::mark_delivered(
                            &pool,
                            &reminder,
                            chrono::Utc::now(),
                        )
                        .await
                        {
                            warn!(target: "satchel::maintenance", "calendar reminder not confirmed: {err}");
                        }
                    }
                }
                Err(err) => {
                    warn!(target: "satchel::maintenance", "calendar reminders failed: {err}")
                }
            }
        }
    });
}

/// The same reminder always gets the same id, so showing it again after a
/// crash replaces the earlier notification instead of stacking a second.
fn stable_notification_id(reminder: &satchel_core::calendar::due::DueReminder) -> i32 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&reminder.event_id, &reminder.starts_at).hash(&mut hasher);
    (hasher.finish() & 0x7fff_ffff) as i32
}

/// The notification text: when the event is, and where.
fn calendar_reminder_body(reminder: &satchel_core::calendar::due::DueReminder) -> String {
    let when = if reminder.all_day {
        reminder.starts_at.get(..10).unwrap_or_default().to_string()
    } else {
        chrono::DateTime::parse_from_rfc3339(&reminder.starts_at)
            .map(|start| {
                start
                    .with_timezone(&chrono::Local)
                    .format("%H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    };
    match reminder
        .location
        .as_deref()
        .filter(|place| !place.is_empty())
    {
        Some(place) => format!("{when} · {place}"),
        None => when,
    }
}

pub fn spawn_webhook_worker(pool: SqlitePool) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        let mut ticks = 0_u32;
        loop {
            interval.tick().await;
            if let Err(err) = deliver_due_webhooks(&pool).await {
                warn!(target: "satchel::maintenance", "webhook delivery failed: {err}");
            }
            // Hourly: old delivery history is not worth keeping.
            ticks = ticks.wrapping_add(1);
            if ticks % 240 == 1 {
                let _ = crate::db::webhooks::WebhookRepository::new(&pool)
                    .prune()
                    .await;
            }
        }
    });
}

async fn run_once(
    pool: &SqlitePool,
    checkpoint_pool: &SqlitePool,
    app: &AppHandle,
) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = checkpoint_pool;
    if should_run("maintenance.last_cleanup_at", CLEANUP_INTERVAL_HOURS, pool).await {
        let removed = prune_then_clean_trash(pool).await?;
        satchel_core::db::tasks::TaskRepository::new(pool)
            .prune_deleted()
            .await
            .map_err(|error| error.to_string())?;
        if removed > 0 {
            info!(
                target: "satchel::maintenance",
                removed, "deleted aged trash threads"
            );
        }
        purge_orphan_attachments(pool, app).await.ok();
        match satchel_core::rules::prune_forward_records(pool, chrono::Utc::now()).await {
            Ok(removed) if removed > 0 => info!(
                target: "satchel::maintenance",
                removed, "dropped aged rule forward records"
            ),
            Ok(_) => {}
            Err(err) => {
                warn!(target: "satchel::maintenance", %err, "rule forward records not pruned")
            }
        }
        match satchel_core::sync::sent_copy_jobs::expire_unverifiable_sent_copies(
            pool,
            chrono::Utc::now(),
        )
        .await
        {
            Ok(removed) if removed > 0 => info!(
                target: "satchel::maintenance",
                removed, "dropped aged unverifiable Sent copy jobs"
            ),
            Ok(_) => {}
            Err(err) => {
                warn!(target: "satchel::maintenance", %err, "Sent copy jobs not expired")
            }
        }
        // Topic links have no FK on item_id (polymorphic); sweep the ones
        // whose thread/message has been deleted meanwhile. The timeline
        // already hides them, this keeps the table from growing stale.
        // A reply that synced before its parent starts its own thread; the
        // merge stitches those back together once both sides exist.
        match crate::sync::thread_resolution::merge_reply_split_threads(pool).await {
            Ok(moved) if moved > 0 => info!(
                target: "satchel::maintenance",
                moved, "merged reply-split threads"
            ),
            Ok(_) => {}
            Err(err) => info!(
                target: "satchel::maintenance",
                error = %err, "reply-thread merge skipped"
            ),
        }
        match TopicRepository::new(pool).cleanup_orphaned_items().await {
            Ok(removed) if removed > 0 => info!(
                target: "satchel::maintenance",
                removed, "removed orphaned topic links"
            ),
            Ok(_) => {}
            Err(err) => info!(
                target: "satchel::maintenance",
                error = %err, "topic link cleanup skipped"
            ),
        }
        // Refresh the query planner's statistics. There are fourteen indexes on
        // `messages` alone, several with overlapping `thread_id` prefixes, and
        // nothing had ever run ANALYZE — so the planner chose between them on
        // built-in guesses. `optimize` only does work when it judges it worth
        // doing, which is why it belongs on this pass rather than at startup.
        if let Err(err) = sqlx::query("PRAGMA optimize").execute(pool).await {
            warn!(
                target: "satchel::maintenance",
                error = %err, "PRAGMA optimize skipped"
            );
        }
        record_setting(pool, "maintenance.last_cleanup_at").await;
    }

    if should_run(
        "maintenance.last_address_book_sync_at",
        ADDRESS_BOOK_INTERVAL_HOURS,
        pool,
    )
    .await
    {
        // Recorded either way: an account without network or permission waits
        // a day instead of being asked on every pass.
        record_setting(pool, "maintenance.last_address_book_sync_at").await;
        match crate::commands::contacts::sync_provider_address_books(pool).await {
            Ok(refreshed) => info!(
                target: "satchel::maintenance",
                refreshed, "refreshed provider address books"
            ),
            Err(err) => info!(
                target: "satchel::maintenance",
                error = %err, "address book refresh skipped"
            ),
        }
    }

    // A full SQLite VACUUM builds a second copy of the database. On Android a
    // large mailbox repeatedly exhausted the process address space here; the
    // native abort also killed the foreground service and therefore IMAP IDLE.
    // Keep the cheap WAL checkpoint and row/file cleanup above on mobile, but
    // reserve full compaction for desktop where the process has enough headroom.
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if should_run("maintenance.last_vacuum_at", VACUUM_INTERVAL_HOURS, pool).await
        && satchel_core::db::maintenance::needs_vacuum(pool)
            .await
            .map_err(|err| err.to_string())?
    {
        let db_path = db_path(app);
        let pre = db_path.as_deref().and_then(file_size).unwrap_or(0);
        let free = db_path.as_deref().and_then(free_disk_bytes);
        if !vacuum_fits(pre, free) {
            // Not recorded: the next pass checks the disk again.
            warn!(
                target: "satchel::maintenance",
                pre, ?free, "VACUUM skipped: less free disk space than the database needs"
            );
            return Ok(());
        }
        // Recorded before the attempt. A VACUUM that fails (SQLITE_FULL, a
        // lock) then waits its week like one that succeeded, instead of
        // rewriting the whole file under an exclusive lock on every pass.
        record_setting(pool, "maintenance.last_vacuum_at").await;
        // SQLite preserves rowids for indexed tables; messages has its primary-key index.
        // The gap-preservation regression pins this against the linked SQLite version.
        sqlx::query("VACUUM")
            .execute(pool)
            .await
            .map_err(|err| err.to_string())?;
        let post = db_path.as_deref().and_then(file_size).unwrap_or(0);
        info!(
            target: "satchel::maintenance",
            pre, post, "VACUUM done"
        );
        let result = satchel_core::db::maintenance::checkpoint(checkpoint_pool).await;
        if !result.as_ref().is_ok_and(|row| row.complete()) {
            info!(
                target: "satchel::maintenance",
                ?result, "post-VACUUM checkpoint deferred to the checkpoint worker"
            );
        }
    }

    Ok(())
}

/// How long one endpoint may hold the maintenance loop.
const WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);

/// The client every webhook delivery uses.
///
/// Redirects are not followed: a 302 to a foreign host would otherwise carry
/// the payload there, past the https check that runs when the webhook is
/// saved. A redirect is a failed delivery, and is recorded as one.
fn webhook_client(timeout: Duration) -> Result<reqwest::Client, String> {
    satchel_core::utils::http::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|err| err.to_string())
}

/// `HMAC-SHA256(secret, "<timestamp>.<body>")`, hex-encoded.
///
/// The timestamp is inside the signed content, so a captured request cannot be
/// replayed against a receiver that checks its age. Signed over the exact bytes
/// that go on the wire, so signature and body cannot drift apart.
fn webhook_signature(secret: &str, timestamp: i64, body: &str) -> String {
    use hmac::{KeyInit, Mac};
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts a key of any length");
    mac.update(format!("{timestamp}.").as_bytes());
    mac.update(body.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

async fn deliver_due_webhooks(pool: &SqlitePool) -> Result<(), String> {
    deliver_due_webhooks_with(pool, WEBHOOK_TIMEOUT).await
}

/// One signed POST. The error is a stable code for the UI: `http <status>`,
/// `timeout`, `connect` or `request` (reqwest's text can carry the URL).
pub(crate) async fn send_webhook_request(
    client: &reqwest::Client,
    url: &str,
    event_name: &str,
    idempotency_key: &str,
    payload_json: &str,
    secret: Option<&str>,
) -> Result<(), String> {
    let mut request = client
        .post(url)
        .header("content-type", "application/json")
        .header("x-satchel-event", event_name)
        .header("x-satchel-idempotency-key", idempotency_key)
        .body(payload_json.to_string());
    // Was `x-satchel-webhook-secret`, a bearer of the shared secret in the
    // clear. Receivers have to verify the signature instead.
    if let Some(secret) = secret.filter(|value| !value.trim().is_empty()) {
        let timestamp = chrono::Utc::now().timestamp();
        let signature = webhook_signature(secret, timestamp, payload_json);
        request = request
            .header("x-satchel-webhook-timestamp", timestamp.to_string())
            .header("x-satchel-webhook-signature", format!("sha256={signature}"));
    }
    match request.send().await {
        Ok(response) if response.status().is_success() => Ok(()),
        Ok(response) => Err(format!("http {}", response.status().as_u16())),
        Err(err) if err.is_timeout() => Err("timeout".into()),
        Err(err) if err.is_connect() => Err("connect".into()),
        Err(_) => Err("request".into()),
    }
}

/// A "send test" request: the same client, headers and signature as a real
/// delivery, once and without retries. The outcome lands in the history.
pub(crate) async fn send_test_webhook(pool: &SqlitePool, webhook_id: &str) -> Result<(), String> {
    let repository = crate::db::webhooks::WebhookRepository::new(pool);
    let (url, secret) = repository
        .target(webhook_id)
        .await
        .map_err(|err| err.to_string())?
        .ok_or_else(|| "webhook not found".to_string())?;
    let client = webhook_client(WEBHOOK_TIMEOUT)?;
    let outcome = send_webhook_request(
        &client,
        &url,
        "webhook.test",
        &format!("webhook.test:{}", uuid::Uuid::new_v4()),
        "{\"test\":true}",
        secret.as_deref(),
    )
    .await;
    repository
        .record_test(webhook_id, outcome.as_ref().err().map(String::as_str))
        .await
        .map_err(|err| err.to_string())?;
    outcome
}

async fn deliver_due_webhooks_with(pool: &SqlitePool, timeout: Duration) -> Result<(), String> {
    let repository = crate::db::webhooks::WebhookRepository::new(pool);
    let rows = repository.load_due().await.map_err(|err| err.to_string())?;
    let client = webhook_client(timeout)?;
    for due in rows {
        // The batch is a list of ids. Claiming re-reads the row and the
        // webhook, so an edit or delete since the load cancels the send.
        let Some(delivery) = repository
            .claim(&due.id)
            .await
            .map_err(|err| err.to_string())?
        else {
            continue;
        };
        let outcome = send_webhook_request(
            &client,
            &delivery.url,
            &delivery.event_name,
            &delivery.idempotency_key,
            &delivery.payload_json,
            delivery.secret.as_deref(),
        )
        .await;
        match outcome {
            Ok(()) => repository
                .mark_delivered(&delivery.id)
                .await
                .map_err(|err| err.to_string())?,
            Err(code) => repository
                .schedule_retry(&delivery.id, delivery.attempt_count, &code)
                .await
                .map_err(|err| err.to_string())?,
        }
    }
    Ok(())
}

/// The first steps of a cleanup pass. Pruning goes before the trash, whose
/// failure ends the pass: what left the device is kept for 30 days
/// (ADR 0016) even when the trash cannot be emptied, and a translation goes
/// when no body backs it any more.
async fn prune_then_clean_trash(pool: &SqlitePool) -> Result<u64, String> {
    prune_translation_records(pool).await;
    trash_cleanup(pool).await
}

/// DeepL translation was removed (ADR 0024); its leftovers are still pruned,
/// so the 30-day promise for what once left the device keeps holding.
async fn prune_translation_records(pool: &SqlitePool) {
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(30)).to_rfc3339();
    match sqlx::query("DELETE FROM outbound_request_log WHERE created_at < ?")
        .bind(&cutoff)
        .execute(pool)
        .await
    {
        Ok(done) if done.rows_affected() > 0 => info!(
            target: "satchel::maintenance",
            removed = done.rows_affected(), "pruned outbound request log"
        ),
        Ok(_) => {}
        Err(err) => warn!(
            target: "satchel::maintenance",
            error = %err, "outbound request log pruning skipped"
        ),
    }
    match sqlx::query(
        "DELETE FROM message_translations
         WHERE NOT EXISTS (
             SELECT 1 FROM messages m
             WHERE m.id = message_translations.message_id
               AND (NULLIF(m.body_text, '') IS NOT NULL OR NULLIF(m.body_html, '') IS NOT NULL)
         )",
    )
    .execute(pool)
    .await
    {
        Ok(done) if done.rows_affected() > 0 => info!(
            target: "satchel::maintenance",
            removed = done.rows_affected(), "removed translations without a body"
        ),
        Ok(_) => {}
        Err(err) => warn!(
            target: "satchel::maintenance",
            error = %err, "translation pruning skipped"
        ),
    }
    // Mail merge was removed too; finished jobs (recipients cascade) still expire.
    match sqlx::query(
        "DELETE FROM mail_merge_jobs
         WHERE status IN ('completed', 'cancelled')
           AND COALESCE(finished_at, updated_at) < ?",
    )
    .bind(&cutoff)
    .execute(pool)
    .await
    {
        Ok(done) if done.rows_affected() > 0 => info!(
            target: "satchel::maintenance",
            removed = done.rows_affected(), "expired finished mail merge jobs"
        ),
        Ok(_) => {}
        Err(err) => warn!(
            target: "satchel::maintenance",
            error = %err, "mail merge expiry skipped"
        ),
    }
}

async fn wake_due_snoozes(pool: &SqlitePool, queue: &SyncQueue) -> Result<Vec<String>, String> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let thread_ids: Vec<String> = sqlx::query_scalar(
        "SELECT id
         FROM threads
         WHERE workflow_state = 'snoozed'
           AND snooze_until IS NOT NULL
           AND snooze_until <= ?",
    )
    .bind(&now)
    .fetch_all(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;

    for thread_id in &thread_ids {
        sqlx::query(
            "UPDATE threads
             SET workflow_state = 'inbox',
                 board_column = 'inbox',
                 snooze_until = NULL,
                 workflow_changed_at = ?,
                 updated_at = ?
             WHERE id = ?",
        )
        .bind(&now)
        .bind(&now)
        .bind(thread_id)
        .execute(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
        // Compare-and-clear: only this device's own snooze, and only while
        // no other device replaced it. Every device already reads a passed
        // wake time as Inbox, so the clear is for other clients' sake.
        satchel_core::sync::workflow_markers::enqueue_wake_clear_in_transaction(
            &mut tx, queue, thread_id,
        )
        .await?;
    }

    tx.commit().await.map_err(|err| err.to_string())?;
    if !thread_ids.is_empty() {
        queue.wake_worker();
    }
    Ok(thread_ids)
}

async fn should_run(setting_key: &str, hours_between: i64, pool: &SqlitePool) -> bool {
    let last: Option<String> = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
        .bind(setting_key)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    let Some(last) = last.filter(|s| !s.trim().is_empty()) else {
        return true;
    };
    match chrono::DateTime::parse_from_rfc3339(&last) {
        Ok(dt) => {
            let elapsed = chrono::Utc::now().signed_duration_since(dt.with_timezone(&chrono::Utc));
            elapsed.num_hours() >= hours_between
        }
        Err(_) => true,
    }
}

async fn record_setting(pool: &SqlitePool, key: &str) {
    let now = chrono::Utc::now().to_rfc3339();
    let _ = sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(key)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await;
}

#[cfg(test)]
async fn body_window_cleanup(pool: &SqlitePool) -> Result<u64, String> {
    use satchel_core::db::{
        body_window::{schedule_due, BODY_WINDOW},
        data_repairs::run_repair,
    };
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE NULLIF(body_text, '') IS NOT NULL OR NULLIF(body_html, '') IS NOT NULL").fetch_one(pool).await.map_err(|err| err.to_string())?;
    schedule_due(pool, 0, chrono::Utc::now())
        .await
        .map_err(|err| err.to_string())?;
    run_repair(pool, &BODY_WINDOW, 1000, None, |_| {})
        .await
        .map_err(|err| err.to_string())?;
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE NULLIF(body_text, '') IS NOT NULL OR NULLIF(body_html, '') IS NOT NULL").fetch_one(pool).await.map_err(|err| err.to_string())?;
    Ok((before - after) as u64)
}

async fn run_pending_fts_check(pool: &SqlitePool) -> Result<(), String> {
    let key = satchel_core::db::maintenance::FTS_CHECK_PENDING;
    let pending: Option<String> =
        sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
            .bind(key)
            .fetch_optional(pool)
            .await
            .map_err(|err| err.to_string())?;
    if let Some(generation) = pending {
        satchel_core::db::verify_and_repair_message_index(pool).await?;
        // Keep the request after a crash, and do not consume a newer import's request.
        sqlx::query("DELETE FROM app_settings WHERE key = ? AND value = ?")
            .bind(key)
            .bind(generation)
            .execute(pool)
            .await
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

async fn trash_cleanup(pool: &SqlitePool) -> Result<u64, String> {
    let days_setting: Option<String> = sqlx::query_scalar(
        "SELECT value FROM app_settings WHERE key = 'maintenance.trash_auto_delete_days'",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let days = days_setting
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(30)
        .clamp(0, 3650);
    let removed = if days == 0 {
        0
    } else {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
        crate::db::threads::ThreadRepository::new(pool)
            .purge_trash_before(&cutoff)
            .await
            .map_err(|err| err.to_string())?
    };

    Ok(removed)
}

async fn purge_orphan_attachments(pool: &SqlitePool, app: &AppHandle) -> Result<(), String> {
    let cache_dir = match app
        .path()
        .resolve("satchel/attachments", tauri::path::BaseDirectory::AppData)
    {
        Ok(path) => path,
        Err(_) => return Ok(()),
    };
    if !cache_dir.exists() {
        return Ok(());
    }
    let known: std::collections::HashSet<String> = sqlx::query_scalar::<_, String>(
        "SELECT cached_path FROM attachments WHERE cached_path IS NOT NULL",
    )
    .fetch_all(pool)
    .await
    .map_err(|err| err.to_string())?
    .into_iter()
    .collect();

    let mut entries = match tokio::fs::read_dir(&cache_dir).await {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        let path_str = path.to_string_lossy().to_string();
        if !known.contains(&path_str) {
            let _ = tokio::fs::remove_file(&path).await;
        }
    }
    Ok(())
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn db_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path()
        .resolve("satchel/satchel.db", tauri::path::BaseDirectory::AppData)
        .ok()
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn file_size(path: &std::path::Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.len())
}

/// VACUUM writes a complete second copy of the database before it can drop
/// the first. With less free space than that it can only fail, and fail late.
/// An unknown amount of free space does not block it.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn vacuum_fits(db_size: u64, free: Option<u64>) -> bool {
    free.is_none_or(|free| free >= db_size)
}

/// Bytes available to this user on the file system holding `path`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn free_disk_bytes(path: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let directory = path.parent()?;
    let directory = std::ffi::CString::new(directory.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `directory` is NUL-terminated and outlives the call; `stats` is
    // only read after statvfs reported that it filled it in.
    let stats = unsafe {
        if libc::statvfs(directory.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        stats.assume_init()
    };
    // The field widths differ between Linux and macOS.
    #[allow(clippy::unnecessary_cast)]
    let free = (stats.f_bavail as u64).saturating_mul(stats.f_frsize as u64);
    Some(free)
}

#[cfg(all(
    not(any(target_os = "android", target_os = "ios")),
    not(any(target_os = "macos", target_os = "linux"))
))]
fn free_disk_bytes(_path: &std::path::Path) -> Option<u64> {
    None
}

#[cfg(all(test, not(any(target_os = "android", target_os = "ios"))))]
mod vacuum_tests {
    use super::vacuum_fits;

    #[test]
    fn sender_sweeps_run_every_quarter_hour_after_a_short_delay() {
        let due: Vec<u64> = (0..40).filter(|tick| super::sweep_due(*tick)).collect();
        assert_eq!(due, [2, 17, 32]);
    }

    #[test]
    fn vacuum_needs_room_for_a_second_copy() {
        assert!(vacuum_fits(2_000, Some(2_000)));
        assert!(!vacuum_fits(2_000, Some(1_999)));
        assert!(vacuum_fits(2_000, None));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn free_disk_space_is_read_for_the_database_directory() {
        let directory = tempfile::tempdir().expect("temp directory");
        let free = super::free_disk_bytes(&directory.path().join("satchel.db"));
        assert!(free.is_some_and(|bytes| bytes > 0), "{free:?}");
    }
}

#[cfg(test)]
mod body_window_tests {
    use sqlx::sqlite::SqlitePoolOptions;
    use sqlx::SqlitePool;

    async fn pool_with_messages() -> SqlitePool {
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
        let old = (chrono::Utc::now() - chrono::Duration::days(400)).to_rfc3339();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@example.com', 'imap', '{}', '', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, remote_id, folder_type, uidvalidity,
              created_at, updated_at)
             VALUES ('fld', 'acc', 'INBOX', 'INBOX', 'INBOX', 'inbox', 7, ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");

        for (id, date, remote, draft) in [
            ("old-remote", &old, Some("12"), 0),
            ("old-local", &old, None, 0),
            ("old-draft", &old, Some("13"), 1),
            ("recent", &now, Some("14"), 0),
        ] {
            sqlx::query(
                "INSERT INTO messages
                 (id, account_id, folder_id, from_address, to_addresses, date, body_text,
                  body_html, snippet, is_draft, remote_id, remote_uidvalidity,
                  created_at, updated_at)
                 VALUES (?, 'acc', 'fld', 'a@b.c', '[]', ?, 'Rumpf', '<p>Rumpf</p>',
                         'Vorschau', ?, ?, 7, ?, ?)",
            )
            .bind(id)
            .bind(date)
            .bind(draft)
            .bind(remote)
            .bind(&now)
            .bind(&now)
            .execute(&pool)
            .await
            .expect("message");
        }

        sqlx::query(
            "INSERT INTO app_settings (key, value, updated_at)
             VALUES ('sync.body_window_days', '90', ?)",
        )
        .bind(&now)
        .execute(&pool)
        .await
        .expect("setting");
        pool
    }

    async fn body_of(pool: &SqlitePool, id: &str) -> Option<String> {
        sqlx::query_scalar::<_, Option<String>>("SELECT body_text FROM messages WHERE id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("row")
    }

    #[tokio::test]
    async fn pruning_runs_even_when_the_trash_cleanup_fails() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        let old = (chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339();
        sqlx::query(
            "INSERT INTO outbound_request_log (created_at, feature, provider, units, unit, outcome)
             VALUES (?, 'translation', 'deepl', 1, 'characters', 'ok')",
        )
        .bind(&old)
        .execute(&pool)
        .await
        .unwrap();
        // The trash pass reads `threads`; without it, it fails.
        sqlx::query("ALTER TABLE threads RENAME TO threads_elsewhere")
            .execute(&pool)
            .await
            .unwrap();
        assert!(super::prune_then_clean_trash(&pool).await.is_err());
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM outbound_request_log")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0, "the log was pruned before the trash pass failed");
    }

    #[tokio::test]
    async fn finished_mail_merge_jobs_expire_after_thirty_days_with_their_recipients() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&pool)
            .await
            .unwrap();
        let old = (chrono::Utc::now() - chrono::Duration::days(31)).to_rfc3339();
        let recent = chrono::Utc::now().to_rfc3339();
        for (id, status, at) in [
            ("old-done", "completed", &old),
            ("old-paused", "paused", &old),
            ("new-done", "completed", &recent),
        ] {
            sqlx::query(
                "INSERT INTO mail_merge_jobs (id, account_id, status, subject, template, delay_seconds, created_at, updated_at, finished_at)
                 VALUES (?, 'acc', ?, '', '', 1, ?, ?, ?)",
            )
            .bind(id).bind(status).bind(at).bind(at).bind(at)
            .execute(&pool).await.unwrap();
            sqlx::query(
                "INSERT INTO mail_merge_recipients (id, job_id, position, email, fields, status, message_id_header, updated_at)
                 VALUES (?, ?, 0, 'a@b.c', '{}', 'sent', '<x@y>', ?)",
            )
            .bind(format!("r-{id}")).bind(id).bind(at)
            .execute(&pool).await.unwrap();
        }
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .unwrap();
        super::prune_translation_records(&pool).await;
        let left: Vec<String> = sqlx::query_scalar("SELECT id FROM mail_merge_jobs ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(left, ["new-done", "old-paused"]);
        let recipients: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mail_merge_recipients")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(recipients, 2);
    }

    #[tokio::test]
    async fn trash_cleanup_keeps_offline_actions_regardless_of_age_or_status() {
        let pool = pool_with_messages().await;
        let queue = satchel_core::sync::queue::SyncQueue::new();
        for status in ["pending", "failed", "scheduled", "delivery_unknown"] {
            let mut action = satchel_core::sync::queue::QueuedAction::new(
                "acc".into(),
                "remote_mutation",
                serde_json::json!({ "kind": "flags", "read": true, "refs": [] }),
            );
            action.id = status.into();
            action.status = status.into();
            action.created_at = "2000-01-01T00:00:00+00:00".into();
            action.updated_at = action.created_at.clone();
            queue.enqueue(&pool, action).await.unwrap();
        }
        let snapshot = || {
            sqlx::query_as::<_, (String, String, String, String)>(
                "SELECT id, status, payload, updated_at FROM sync_queue ORDER BY id",
            )
            .fetch_all(&pool)
        };
        let before = snapshot().await.unwrap();
        for trash_days in ["0", "30"] {
            sqlx::query("INSERT OR REPLACE INTO app_settings (key, value, updated_at) VALUES ('maintenance.trash_auto_delete_days', ?, '')")
                .bind(trash_days).execute(&pool).await.unwrap();
            super::trash_cleanup(&pool).await.unwrap();
            assert_eq!(
                snapshot().await.unwrap(),
                before,
                "trash retention must not expire durable sync intent"
            );
        }
    }

    #[tokio::test]
    async fn production_repairs_evict_newly_aged_bodies_without_a_setting_change() {
        let pool = pool_with_messages().await;
        let now = chrono::Utc::now();
        satchel_core::db::body_window::set_days(&pool, 1, 0)
            .await
            .unwrap();
        super::run_data_repairs_at(&pool, now, |_| {})
            .await
            .unwrap();
        assert!(body_of(&pool, "recent").await.is_some());
        super::run_data_repairs_at(&pool, now + chrono::Duration::days(2), |_| {})
            .await
            .unwrap();
        assert!(
            body_of(&pool, "recent").await.is_none(),
            "rolling retention must advance without another settings save"
        );
        assert!(body_of(&pool, "old-local").await.is_some());
        assert!(body_of(&pool, "old-draft").await.is_some());
    }

    #[tokio::test]
    async fn clears_old_bodies_that_can_be_fetched_again() {
        let pool = pool_with_messages().await;
        let cleared = super::body_window_cleanup(&pool).await.expect("cleanup");
        assert_eq!(cleared, 1);
        assert_eq!(body_of(&pool, "old-remote").await, None);
        // The preview line lives in its own column and is what keeps the list
        // looking the same after the body is gone.
        let snippet: Option<String> =
            sqlx::query_scalar("SELECT snippet FROM messages WHERE id = 'old-remote'")
                .fetch_one(&pool)
                .await
                .expect("snippet");
        assert_eq!(snippet.as_deref(), Some("Vorschau"));
    }

    /// Nothing else has a copy of these. Emptying them would be deletion.
    #[tokio::test]
    async fn spares_what_cannot_be_fetched_back() {
        let pool = pool_with_messages().await;
        super::body_window_cleanup(&pool).await.expect("cleanup");
        assert_eq!(body_of(&pool, "old-local").await.as_deref(), Some("Rumpf"));
        assert_eq!(body_of(&pool, "old-draft").await.as_deref(), Some("Rumpf"));
    }

    /// The cached file is what the space actually was. The row stays so the
    /// attachment is still listed and can be downloaded again.
    #[tokio::test]
    async fn releases_cached_files_for_pruned_mail() {
        let pool = pool_with_messages().await;
        let now = chrono::Utc::now().to_rfc3339();
        for (id, message) in [("att-old", "old-remote"), ("att-new", "recent")] {
            sqlx::query(
                "INSERT INTO attachments
                 (id, message_id, filename, content_type, size, cached_path, created_at)
                 VALUES (?, ?, 'bild.png', 'image/png', 10, '/cache/bild.png', ?)",
            )
            .bind(id)
            .bind(message)
            .bind(&now)
            .execute(&pool)
            .await
            .expect("attachment");
        }

        super::body_window_cleanup(&pool).await.expect("cleanup");

        let cached = |id: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Option<String>>(
                    "SELECT cached_path FROM attachments WHERE id = ?",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("row")
            }
        };
        assert_eq!(cached("att-old").await, None);
        assert_eq!(cached("att-new").await.as_deref(), Some("/cache/bild.png"));
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(rows, 2, "the attachment rows themselves must survive");
    }

    #[tokio::test]
    async fn leaves_mail_inside_the_window_alone() {
        let pool = pool_with_messages().await;
        super::body_window_cleanup(&pool).await.expect("cleanup");
        assert_eq!(body_of(&pool, "recent").await.as_deref(), Some("Rumpf"));
    }

    /// Zero is the user switching the limit off, not an instruction to empty
    /// every message in the database.
    #[tokio::test]
    async fn a_zero_window_clears_nothing() {
        let pool = pool_with_messages().await;
        sqlx::query("UPDATE app_settings SET value = '0' WHERE key = 'sync.body_window_days'")
            .execute(&pool)
            .await
            .expect("setting");
        assert_eq!(super::body_window_cleanup(&pool).await.expect("cleanup"), 0);
        assert_eq!(body_of(&pool, "old-remote").await.as_deref(), Some("Rumpf"));
    }

    /// A second run must find nothing left to do, or the pass rewrites the same
    /// rows every day and the WAL grows for no reason.
    #[tokio::test]
    async fn a_second_pass_touches_nothing() {
        let pool = pool_with_messages().await;
        super::body_window_cleanup(&pool).await.expect("first");
        assert_eq!(super::body_window_cleanup(&pool).await.expect("second"), 0);
    }

    async fn fts_hits(pool: &SqlitePool, term: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH ?")
            .bind(term)
            .fetch_one(pool)
            .await
            .expect("search")
    }

    /// The price of the body window, stated as a test rather than left to be
    /// discovered: the terms go with the body, and only subject and sender
    /// survive it. `body_window_cleanup`'s own doc comment says the same.
    #[tokio::test]
    async fn body_window_cleanup_drops_the_body_from_the_search_index() {
        let pool = pool_with_messages().await;
        let old = (chrono::Utc::now() - chrono::Duration::days(400)).to_rfc3339();
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, from_address, to_addresses, subject, date,
              body_text, body_html, snippet, is_draft, remote_id, remote_uidvalidity,
              created_at, updated_at)
             VALUES ('indexed', 'acc', 'fld', 'a@b.c', '[]', 'Quokka', ?,
                     'Zebrafisch', '<p>Zebrafisch</p>', 'Vorschau', 0, '99', 7, ?, ?)",
        )
        .bind(&old)
        .bind(&old)
        .bind(&old)
        .execute(&pool)
        .await
        .expect("message");

        assert_eq!(fts_hits(&pool, "Zebrafisch").await, 1);
        assert_eq!(fts_hits(&pool, "Quokka").await, 1);

        super::body_window_cleanup(&pool).await.expect("cleanup");

        assert_eq!(
            fts_hits(&pool, "Zebrafisch").await,
            0,
            "the body left the index with the column"
        );
        assert_eq!(
            fts_hits(&pool, "Quokka").await,
            1,
            "subject and sender stay searchable"
        );
    }

    /// Drift the triggers cannot see: a message written while the insert
    /// trigger was absent, which is what a manual `sqlite3` session or a
    /// foreign file amounts to.
    #[tokio::test]
    async fn a_corrupted_fts_index_is_detected_and_rebuilt() {
        let pool = pool_with_messages().await;
        assert!(satchel_core::db::message_index_intact(&pool)
            .await
            .expect("healthy index"));

        sqlx::query("DROP TRIGGER messages_ai")
            .execute(&pool)
            .await
            .expect("drop insert trigger");
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, from_address, to_addresses, subject, date,
              body_text, snippet, is_draft, remote_id, created_at, updated_at)
             VALUES ('unindexed', 'acc', 'fld', 'a@b.c', '[]', 'Narwal', ?,
                     'Narwal im Rumpf', 'Vorschau', 0, '77', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("unindexed message");

        assert!(!satchel_core::db::message_index_intact(&pool)
            .await
            .expect("check"));
        assert_eq!(fts_hits(&pool, "Narwal").await, 0);

        assert!(
            satchel_core::db::verify_and_repair_message_index(&pool)
                .await
                .expect("repair"),
            "the drift should have triggered a rebuild"
        );

        assert!(satchel_core::db::message_index_intact(&pool)
            .await
            .expect("repaired index"));
        assert_eq!(fts_hits(&pool, "Narwal").await, 1);
        let projected: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM message_search_projection WHERE message_id = 'unindexed'",
        )
        .fetch_one(&pool)
        .await
        .expect("projection");
        assert_eq!(projected, 1);
    }

    #[tokio::test]
    async fn same_count_content_drift_is_detected_and_repaired() {
        let pool = pool_with_messages().await;
        sqlx::query("UPDATE messages SET body_text = 'Oldterm' WHERE id = 'recent'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER messages_au")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE messages SET body_text = 'Newterm' WHERE id = 'recent'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO messages_fts(messages_fts) VALUES('integrity-check')")
            .execute(&pool)
            .await
            .unwrap();
        assert!(satchel_core::db::backup_search_index_intact(
            &pool,
            satchel_core::db::latest_migration_version()
        )
        .await
        .unwrap());
        assert_eq!(fts_hits(&pool, "Oldterm").await, 1);
        assert_eq!(fts_hits(&pool, "Newterm").await, 0);
        assert!(!satchel_core::db::message_index_intact(&pool).await.unwrap());
        assert!(satchel_core::db::verify_and_repair_message_index(&pool)
            .await
            .unwrap());
        assert_eq!(fts_hits(&pool, "Oldterm").await, 0);
        assert_eq!(fts_hits(&pool, "Newterm").await, 1);
        assert!(!satchel_core::db::verify_and_repair_message_index(&pool)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn missing_extra_and_misaligned_projection_rows_are_repaired() {
        let pool = pool_with_messages().await;
        for damage in [
            "DELETE FROM message_search_projection",
            "UPDATE message_search_projection SET message_id = 'wrong-id' WHERE message_id = 'recent'",
            "UPDATE message_search_projection SET thread_id = 'wrong-thread' WHERE message_id = 'recent'",
            "UPDATE message_search_projection SET account_id = 'wrong-account' WHERE message_id = 'recent'",
            "UPDATE message_search_projection SET date = '' WHERE message_id = 'recent'",
            "INSERT INTO message_search_projection VALUES (999, 'orphan', NULL, 'acc', '')",
        ] {
            sqlx::query(damage).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO messages_fts(messages_fts, rank) VALUES('integrity-check', 1)")
                .execute(&pool)
                .await
                .expect("the text index is intact");
            assert!(!satchel_core::db::message_index_intact(&pool).await.unwrap(), "{damage}");
            satchel_core::db::maintenance::request_fts_check(&pool)
                .await
                .unwrap();
            super::run_pending_fts_check(&pool).await.unwrap();
            assert!(satchel_core::db::message_index_intact(&pool).await.unwrap(), "{damage}");
        }
        let hits: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages_fts
             JOIN message_search_projection AS p ON p.message_rowid = messages_fts.rowid
             WHERE messages_fts MATCH 'Rumpf' AND p.message_id = 'recent'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(hits, 1);
    }

    #[tokio::test]
    async fn cc_repair_restores_documents_and_terms_without_touching_the_prefix_backfill() {
        let pool = pool_with_messages().await;
        sqlx::query(
            "UPDATE messages SET cc_addresses = '[\"Cécile@example.test\"]' WHERE id = 'recent'",
        )
        .execute(&pool)
        .await
        .unwrap();
        for damage in [
            "UPDATE message_cc_fts SET cc_addresses = 'wrongaddress@example.test'
                 WHERE rowid = (SELECT rowid FROM messages WHERE id = 'recent');",
            "DELETE FROM message_cc_fts WHERE rowid = (SELECT rowid FROM messages WHERE id = 'recent');
             INSERT INTO message_cc_fts (rowid, cc_addresses) VALUES (999, 'Cécile@example.test');",
            "INSERT INTO message_cc_fts(message_cc_fts) VALUES('delete-all');",
        ] {
            use sqlx::Executor;
            pool.execute(sqlx::raw_sql(damage)).await.unwrap();
            assert!(!satchel_core::db::message_index_intact(&pool).await.unwrap());
            assert!(satchel_core::db::verify_and_repair_message_index(&pool).await.unwrap());
            let hits: Vec<String> = sqlx::query_scalar(
                "SELECT m.id FROM message_cc_fts
                 JOIN messages AS m ON m.rowid = message_cc_fts.rowid
                 WHERE message_cc_fts MATCH 'cecile'",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert_eq!(hits, ["recent"]);
        }
        let prefix_docs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages_prefix_fts_docsize")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(prefix_docs, 4);
        assert!(!satchel_core::db::verify_and_repair_message_index(&pool)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn read_only_fts_check_is_an_error_not_a_corruption_verdict() {
        let pool = pool_with_messages().await;
        satchel_core::db::maintenance::request_fts_check(&pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA query_only = ON")
            .execute(&pool)
            .await
            .unwrap();
        assert!(satchel_core::db::message_index_intact(&pool).await.is_err());
        assert!(super::run_pending_fts_check(&pool).await.is_err());
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM app_settings WHERE key = 'maintenance.fts_check_pending'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, 1, "an operational failure must stay retryable");
        sqlx::query("PRAGMA query_only = OFF")
            .execute(&pool)
            .await
            .unwrap();
        super::run_pending_fts_check(&pool).await.unwrap();
        assert!(!satchel_core::db::verify_and_repair_message_index(&pool)
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn ordinary_launch_does_not_check_fts() {
        let pool = pool_with_messages().await;
        sqlx::query("INSERT INTO messages_fts(messages_fts) VALUES('delete-all')")
            .execute(&pool)
            .await
            .unwrap();
        super::run_pending_fts_check(&pool).await.unwrap();
        assert!(
            !satchel_core::db::message_index_intact(&pool).await.unwrap(),
            "unrequested index must be left alone"
        );
        satchel_core::db::maintenance::request_fts_check(&pool)
            .await
            .unwrap();
        super::run_pending_fts_check(&pool).await.unwrap();
        assert!(satchel_core::db::message_index_intact(&pool).await.unwrap());
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM app_settings WHERE key = 'maintenance.fts_check_pending'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, 0);
    }

    #[tokio::test]
    async fn a_failed_requested_fts_check_keeps_its_marker() {
        let pool = pool_with_messages().await;
        sqlx::query("INSERT INTO messages_fts(messages_fts) VALUES('delete-all')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DROP TABLE message_search_projection")
            .execute(&pool)
            .await
            .unwrap();
        satchel_core::db::maintenance::request_fts_check(&pool)
            .await
            .unwrap();
        assert!(super::run_pending_fts_check(&pool).await.is_err());
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM app_settings WHERE key = 'maintenance.fts_check_pending'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(pending, 1);
    }

    /// A healthy index must not be rebuilt on every pass.
    #[tokio::test]
    async fn a_healthy_fts_index_is_left_alone() {
        let pool = pool_with_messages().await;
        assert!(!satchel_core::db::verify_and_repair_message_index(&pool)
            .await
            .expect("check"));
    }
}

#[cfg(test)]
mod webhook_tests {
    use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
    use std::time::{Duration, Instant};
    use tokio::net::TcpListener;

    /// One pending delivery pointing at `url`, with a secret.
    async fn pool_with_due_delivery(url: &str) -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        let past = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
        sqlx::query(
            "INSERT INTO local_webhooks (id, url, events_json, enabled, secret, created_at, updated_at)
             VALUES ('hook', ?, '[\"mail.received\"]', 1, 'shhh', ?, ?)",
        )
        .bind(url)
        .bind(&past)
        .bind(&past)
        .execute(&pool)
        .await
        .expect("webhook");
        sqlx::query(
            "INSERT INTO webhook_deliveries
             (id, webhook_id, event_name, idempotency_key, payload_json, status,
              attempt_count, next_attempt_at, created_at, updated_at)
             VALUES ('delivery', 'hook', 'mail.received', 'key-1', '{\"a\":1}', 'pending',
                     0, ?, ?, ?)",
        )
        .bind(&past)
        .bind(&past)
        .bind(&past)
        .execute(&pool)
        .await
        .expect("delivery");
        pool
    }

    async fn delivery_state(pool: &SqlitePool) -> (String, i64, Option<String>) {
        sqlx::query_as("SELECT status, attempt_count, last_error FROM webhook_deliveries WHERE id = 'delivery'")
            .fetch_one(pool)
            .await
            .expect("delivery row")
    }

    /// The signature covers the timestamp, so the same body signed a second
    /// later is a different signature — a captured request cannot be replayed.
    #[test]
    fn the_signature_covers_the_timestamp_and_the_body() {
        let first = super::webhook_signature("shhh", 1_700_000_000, "{\"a\":1}");
        // Receivers verify this exact text; the value comes from Python's hmac.
        assert_eq!(
            first,
            "7b2ecedda8a16dee0c580efc4c8b36bda693b90ed68c32f346789c16faacf7bc"
        );
        assert_eq!(
            first,
            super::webhook_signature("shhh", 1_700_000_000, "{\"a\":1}")
        );
        assert_ne!(
            first,
            super::webhook_signature("shhh", 1_700_000_001, "{\"a\":1}")
        );
        assert_ne!(
            first,
            super::webhook_signature("shhh", 1_700_000_000, "{\"a\":2}")
        );
        assert_ne!(
            first,
            super::webhook_signature("other", 1_700_000_000, "{\"a\":1}")
        );
    }

    /// An endpoint that accepts the connection and never answers used to hold
    /// the maintenance loop for as long as it felt like.
    #[tokio::test]
    async fn a_hanging_endpoint_cannot_hold_the_loop() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let url = format!("http://{}/hook", listener.local_addr().expect("addr"));
        // Accept and then say nothing at all.
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        });

        let pool = pool_with_due_delivery(&url).await;
        let started = Instant::now();
        super::deliver_due_webhooks_with(&pool, Duration::from_millis(300))
            .await
            .expect("the loop returns rather than hanging");

        assert!(
            started.elapsed() < Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
        let (status, attempts, error) = delivery_state(&pool).await;
        assert_eq!((status.as_str(), attempts), ("pending", 1));
        assert!(error.is_some(), "the timeout must be recorded");
    }

    /// A 302 to somewhere else is a failed delivery, not a forward: following
    /// it would carry the payload past the https check made when saving.
    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("listener");
        let url = format!("http://{}/hook", listener.local_addr().expect("addr"));
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut stream, _)) = listener.accept().await {
                // Consume this fixture's complete POST before replying. Closing
                // with unread data can reset the connection and make Hyper
                // report UnexpectedMessage instead of the redirect response.
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n{\"a\":1}") {
                    assert_ne!(
                        stream
                            .read_buf(&mut request)
                            .await
                            .expect("read webhook POST"),
                        0,
                        "client closed before sending the complete webhook POST"
                    );
                }
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: http://198.51.100.7/steal\r\nContent-Length: 0\r\n\r\n",
                    )
                    .await;
                let _ = stream.flush().await;
            }
        });

        let pool = pool_with_due_delivery(&url).await;
        super::deliver_due_webhooks_with(&pool, Duration::from_secs(5))
            .await
            .expect("delivery attempt");

        let (status, _, error) = delivery_state(&pool).await;
        assert_eq!(status, "pending");
        assert_eq!(error.as_deref(), Some("http 302"));
    }
}
