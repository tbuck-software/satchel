//! Tauri adapters for the Core queue scheduler and its notifications.
use crate::sync::{
    leases::{try_mutation_permit, MailboxMutationPermit},
    outbox::{execute_send_action, ACTION_SEND_MESSAGE},
    remote_mutations::{RemoteMutationPayload, ACTION_REMOTE_MUTATION},
    workflow_executor::execute_queued_remote_mutation,
};
use crate::{events::bus::AppEvent, AppState};
use async_trait::async_trait;
use satchel_core::drafts::execute_queued_draft_sync;
use satchel_core::sync::{
    errors::SyncResult,
    queue::{QueuedAction, SyncQueue, ACTION_SYNC_DRAFT},
    worker::{ActionExecutor, Outcome, QueueWorker},
};
use sqlx::SqlitePool;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

/// The queue the worker waits on, for code that enqueues without an
/// `AppState` at hand (the rule run inside a sync). Before the worker starts,
/// and in tests, a fresh queue: its rows are found by the worker's next poll.
pub fn app_queue() -> SyncQueue {
    APP_QUEUE.get().cloned().unwrap_or_default()
}

static APP_QUEUE: std::sync::OnceLock<SyncQueue> = std::sync::OnceLock::new();

pub fn spawn_queue_worker(state: AppState, pool: SqlitePool, app: AppHandle) {
    let _ = APP_QUEUE.set(state.queue.as_ref().clone());
    tauri::async_runtime::spawn(async move {
        satchel_core::sync::worker::retry_with_backoff(
            "queue recovery",
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(60),
            || state.queue.reset_sending(&pool),
        )
        .await;
        satchel_core::sync::worker::retry_with_backoff(
            "transient queue recovery",
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(60),
            || state.queue.requeue_failed_transient(&pool),
        )
        .await;
        let repaired = satchel_core::sync::worker::retry_with_backoff(
            "POP3 move recovery",
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(60),
            || satchel_core::mail_actions::reconcile_all_legacy_pop3_moves(&pool),
        )
        .await;
        if repaired > 0 {
            tracing::info!(repaired, "reconciled legacy POP3 moves");
            state.events.publish(AppEvent::SyncCompleted);
        }
        // Periodic connection-state emitter: every 10s publish current pending/failed counts
        let pool_for_ticker = pool.clone();
        let app_for_ticker = app.clone();
        let activity_for_ticker = state.sync_activity.clone();
        tauri::async_runtime::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(10));
            loop {
                interval.tick().await;
                crate::commands::tray::refresh_account_visibility(
                    &app_for_ticker,
                    &pool_for_ticker,
                )
                .await;
                let snapshot = crate::connection_state::database_snapshot(&pool_for_ticker).await;
                let unread = crate::commands::tray::open_unread_count(&pool_for_ticker)
                    .await
                    .unwrap_or(0);
                let _ = app_for_ticker.emit(
                    "connection:state",
                    serde_json::json!({
                        "online": null,
                        "syncing": activity_for_ticker.is_syncing(),
                        "last_sync_at": snapshot.last_sync_at,
                        "pending_outbox": snapshot.pending_outbox,
                        "pending_sends": snapshot.pending_sends,
                        "failed_outbox": snapshot.failed_outbox,
                        "failed_sends": snapshot.failed_sends,
                        "failed_remote_mutations": snapshot.failed_remote_mutations,
                        "sync_progress": snapshot.sync_progress,
                        "unread_count": unread,
                    }),
                );
            }
        });

        let executor = Arc::new(TauriExecutor {
            pool: pool.clone(),
            state: state.clone(),
            app,
        });
        QueueWorker::new(
            pool,
            state.queue.clone(),
            executor,
            if cfg!(mobile) { 2 } else { 4 },
        )
        .run()
        .await;
    });
}

struct TauriExecutor {
    pool: SqlitePool,
    state: AppState,
    app: AppHandle,
}

#[async_trait]
impl ActionExecutor for TauriExecutor {
    type Permit = Option<MailboxMutationPermit>;

    async fn try_acquire(&self, action: &QueuedAction) -> Result<Option<Self::Permit>, String> {
        try_acquire_for(&self.pool, action).await
    }

    async fn execute(&self, action: &QueuedAction) -> SyncResult<()> {
        let _work = self.state.sync_activity.start_work();
        match action.action_type.as_str() {
            ACTION_SEND_MESSAGE => {
                let sent = execute_send_action(&self.pool, &self.app, &self.state, action).await?;
                announce_sent_thread(&self.state.events, sent.thread_id);
                // The send deleted the draft it came from; Reply picks drafts
                // from the frontend's list and would reopen the gone one.
                let _ = self.app.emit("drafts:changed", ());
                Ok(())
            }
            ACTION_REMOTE_MUTATION => {
                if action.payload["kind"] == "rename_folder" {
                    return satchel_core::sync::remote_mutations::execute_queued_folder_rename(
                        &self.pool, action,
                    )
                    .await;
                }
                execute_queued_remote_mutation(&self.pool, Some(&self.app), &self.state, action)
                    .await
            }
            ACTION_SYNC_DRAFT => {
                execute_queued_draft_sync(&self.pool, &self.state.queue, action).await
            }
            satchel_core::contact_cards::writeback::ACTION_CONTACT_WRITE => {
                let result = satchel_core::contact_cards::writeback::execute_contact_write(
                    &self.pool,
                    &satchel_core::contact_cards::writeback::Endpoints::default(),
                    action,
                )
                .await;
                let _ = self.app.emit("contacts:changed", ());
                result
            }
            satchel_core::sync::queue::ACTION_RULE_FORWARD => {
                crate::sync::rule_forward::execute_rule_forward(
                    &self.pool,
                    &self.state.queue,
                    action,
                )
                .await
            }
            satchel_core::sync::queue::ACTION_SERVER_RULES_SYNC => {
                let result =
                    satchel_core::server_rules::remote::sync::execute(&self.pool, action).await;
                // The open settings screen reads the outcome, a failure included.
                let _ = self.app.emit("server-rules:changed", ());
                result
            }
            other => Err(format!("unknown action_type `{other}`").into()),
        }
    }

    #[cfg(target_os = "android")]
    fn lease_owner(&self, permit: &Self::Permit) -> Option<String> {
        permit
            .as_ref()
            .and_then(|permit| permit.lease_owner_token())
    }

    async fn execute_held(&self, permit: &Self::Permit, action: &QueuedAction) -> SyncResult<()> {
        match permit {
            Some(permit) => permit.guard(self.execute(action)).await,
            None => self.execute(action).await,
        }
    }

    async fn observe(&self, action: &QueuedAction, outcome: Result<Outcome, String>) {
        match outcome {
            Ok(Outcome::Completed) => {
                self.state.events.publish(AppEvent::SyncCompleted);
                if action.action_type == ACTION_SEND_MESSAGE {
                    let _ = self.app.emit("outbox:sent", serde_json::json!({"queued_id": action.id, "action_type": action.action_type}));
                } else if action.action_type == ACTION_REMOTE_MUTATION {
                    if action.payload["kind"] == "rename_folder"
                        && action.payload["imap_rename"].is_object()
                    {
                        let _ = self.app.emit("mail:resync", ());
                        crate::commands::rules::spawn_server_rules_push(self.pool.clone());
                    }
                    if action.payload["kind"] == "delete_folder"
                        && action.payload["uidvalidity"].is_u64()
                    {
                        crate::commands::rules::spawn_server_rules_push(self.pool.clone());
                        crate::commands::folders::spawn_folder_refresh(
                            &self.pool,
                            &self.app,
                            &action.account_id,
                        );
                    }
                    if let Some(id) = action
                        .id
                        .strip_prefix(satchel_core::mail_actions::IMAP_TRASH_DELETE_ID_PREFIX)
                    {
                        self.state
                            .events
                            .publish(AppEvent::ThreadsUpdated(vec![id.into()]));
                    }
                    if action.payload["discard_revision"].is_i64() {
                        let _ = self.app.emit("drafts:changed", ());
                    }
                }
            }
            Ok(Outcome::Retry {
                retry_count,
                next_at,
                error,
            }) => {
                let _ = self.app.emit("outbox:retry", serde_json::json!({"queued_id": action.id, "retry_count": retry_count, "next_retry_at": next_at.to_rfc3339(), "error": error}));
            }
            Ok(Outcome::Failed { error }) => {
                if action.action_type == ACTION_REMOTE_MUTATION
                    && action.payload["kind"] == "delete_folder"
                    && satchel_core::providers::imap::folder_delete_requires_confirmation(&error)
                {
                    crate::commands::folders::spawn_folder_refresh(
                        &self.pool,
                        &self.app,
                        &action.account_id,
                    );
                }
                if matches!(
                    error.as_str(),
                    satchel_core::sync::errors::IMAP_UID_EXPUNGE_UNSUPPORTED
                        | satchel_core::sync::errors::IMAP_MOVE_COPY_REFUSED
                        | satchel_core::sync::errors::IMAP_MOVE_COPY_NEEDS_REVIEW
                ) {
                    if let Some(id) = action.payload["workflow_thread_id"].as_str() {
                        self.state
                            .events
                            .publish(AppEvent::ThreadsUpdated(vec![id.into()]));
                    }
                }
                let discard = action.payload["local_draft_id"]
                    .as_str()
                    .zip(action.payload["discard_revision"].as_i64())
                    .filter(|_| {
                        action.action_type == ACTION_REMOTE_MUTATION
                            && action.payload["kind"] == "delete_draft"
                    });
                if let Some((draft_id, revision)) = discard {
                    let restored = sqlx::query_scalar::<_, Option<String>>(
                        "SELECT m.thread_id FROM messages m
                         JOIN sync_queue q ON q.id = ? AND q.status = 'failed'
                         WHERE m.id = ? AND m.account_id = ? AND m.is_draft = 1
                           AND m.draft_revision + m.provider_draft_revision = ?",
                    )
                    .bind(&action.id)
                    .bind(draft_id)
                    .bind(&action.account_id)
                    .bind(revision)
                    .fetch_optional(&self.pool)
                    .await;
                    // If the user already replaced, manually retried, or
                    // removed that revision, don't announce its rollback.
                    match restored {
                        Ok(None) => {}
                        result => {
                            let thread_id = result.unwrap_or_else(|lookup_error| {
                                tracing::warn!(%lookup_error, %draft_id, "could not find restored draft thread");
                                Some(None)
                            }).flatten();
                            let _ = self.app.emit(
                                "drafts:changed",
                                serde_json::json!({"discard_error": error, "thread_id": thread_id}),
                            );
                        }
                    }
                } else if should_notify_failure(&action.action_type, &error) {
                    let send = action.action_type == ACTION_SEND_MESSAGE;
                    let strings = crate::commands::ui_strings::current();
                    self.state.events.publish(AppEvent::Notification {
                        title: if send {
                            crate::events::bus::NotificationTitle::SendFailed
                        } else {
                            crate::events::bus::NotificationTitle::SyncFailed
                        },
                        body: if send {
                            strings.notification_send_failed
                        } else {
                            strings.notification_sync_failed
                        },
                    });
                }
                let _ = self.app.emit("outbox:failed", serde_json::json!({"queued_id": action.id, "action_type": action.action_type, "error": error}));
            }
            Ok(Outcome::Delivered { error }) => {
                let _ = self.app.emit("outbox:failed", serde_json::json!({"queued_id": action.id, "action_type": action.action_type, "status": "delivered", "error": error}));
            }
            // Reported like a failure so the outbox shows it, but the status
            // says the send may have gone out — the user decides, not a retry.
            Ok(Outcome::DeliveryUnknown { error }) => {
                let strings = crate::commands::ui_strings::current();
                self.state.events.publish(AppEvent::Notification {
                    title: crate::events::bus::NotificationTitle::SendFailed,
                    body: strings.notification_send_failed,
                });
                let _ = self.app.emit("outbox:failed", serde_json::json!({"queued_id": action.id, "action_type": action.action_type, "status": "delivery_unknown", "error": error}));
            }
            Ok(Outcome::DeliveryUnrecorded {
                error,
                marker_error,
            }) => {
                self.state
                    .delivery_reconciler
                    .enqueue(action.id.clone(), error, marker_error);
            }
            Err(error) => tracing::error!(%error, action = %action.id, "queue bookkeeping failed"),
        }
    }
}

/// Tell the mailbox window that a confirmed send changed its conversation,
/// even if the composer lives in a separate webview that is about to close.
pub(crate) fn announce_sent_thread(events: &crate::events::bus::EventBus, thread_id: String) {
    events.publish(AppEvent::ThreadsUpdated(vec![thread_id]));
}

/// The permit step shared by the worker and the tests that drive it without a
/// window: `Some(None)` needs no lock, `None` means the account is busy.
async fn try_acquire_for(
    pool: &SqlitePool,
    action: &QueuedAction,
) -> Result<Option<Option<MailboxMutationPermit>>, String> {
    if !queued_action_needs_sync_permit(pool, action).await? {
        return Ok(Some(None));
    }
    Ok(
        try_mutation_permit(pool, &action.account_id, needs_cross_process_lease(action))
            .await?
            .map(Some),
    )
}

/// Android's other process (WorkManager) runs mailbox work too; what could
/// overwrite or race these rows takes the cross-process lease as well.
fn needs_cross_process_lease(action: &QueuedAction) -> bool {
    action.action_type == ACTION_SYNC_DRAFT
        || matches!(
            action.payload["kind"].as_str(),
            Some(
                "delete"
                    | "delete_draft"
                    | "delete_folder"
                    | "flags"
                    | "rename_folder"
                    | "workflow_marker"
            )
        )
}

/// Hold the account locks of the flag and marker rows among `ids`, for a caller
/// that executes and settles them itself (the notification actions). `None`:
/// the accounts stayed busy, and the rows are left for the queue worker.
#[cfg(target_os = "android")]
pub(crate) async fn acquire_notification_mutation_permits(
    pool: &SqlitePool,
    ids: &[String],
) -> Result<Option<Vec<MailboxMutationPermit>>, String> {
    let accounts = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT q.account_id
         FROM sync_queue q JOIN accounts a ON a.id = q.account_id
         WHERE q.id IN (SELECT value FROM json_each(?))
           AND q.action_type = ? AND a.is_active = 1
           AND ((json_extract(q.payload, '$.kind') = 'flags' AND lower(a.provider) = 'imap')
             OR (json_extract(q.payload, '$.kind') = 'workflow_marker'
                 AND lower(trim(a.provider)) IN ('imap', 'gmail')))
         ORDER BY q.account_id",
    )
    .bind(serde_json::to_string(ids).map_err(|error| error.to_string())?)
    .bind(ACTION_REMOTE_MUTATION)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let mut permits = Vec::new();
    for account in accounts {
        loop {
            if let Some(permit) = try_mutation_permit(pool, &account, true).await? {
                permits.push(permit);
                break;
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(None);
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
    Ok(Some(permits))
}

async fn queued_action_needs_sync_permit(
    pool: &SqlitePool,
    action: &crate::sync::queue::QueuedAction,
) -> Result<bool, String> {
    // Serialize the upload against the mailbox's fetch-and-ingest pass. An
    // envelope fetched before the upload must arrive while the queue still
    // owns the local revision.
    if action.action_type == ACTION_SYNC_DRAFT {
        return Ok(true);
    }
    if action.action_type != ACTION_REMOTE_MUTATION {
        return Ok(false);
    }
    // Both IMAP snapshots and Gmail history fetches can carry markers. The
    // worker holds the permit from before claim through provider settlement.
    let marker = action.payload["kind"] == "workflow_marker";
    if !marker
        && !matches!(
            serde_json::from_value::<RemoteMutationPayload>(action.payload.clone()),
            Ok(RemoteMutationPayload::WorkflowMove { .. })
                | Ok(RemoteMutationPayload::BlockedMove { .. })
                // A STORE finishing between a snapshot's read and its
                // reconcile would be overwritten with the stale server flags.
                | Ok(RemoteMutationPayload::Flags { .. })
                | Ok(RemoteMutationPayload::Delete { .. })
                | Ok(RemoteMutationPayload::DeleteFolder { .. })
                | Ok(RemoteMutationPayload::RenameFolder { .. })
                | Ok(RemoteMutationPayload::DeleteDraft {
                    discard_revision: Some(_),
                    ..
                })
        )
    {
        return Ok(false);
    }
    let provider = sqlx::query_scalar::<_, String>(
        "SELECT provider FROM accounts WHERE id = ? AND is_active = 1 LIMIT 1",
    )
    .bind(&action.account_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| err.to_string())?;
    Ok(provider.is_some_and(|provider| {
        if marker {
            satchel_core::sync::workflow_markers::provider_carries_markers(&provider)
        } else {
            provider.eq_ignore_ascii_case("imap")
        }
    }))
}

/// Autosave can queue another revision every few seconds. Keep persistent
/// IMAP draft failures visible in the outbox without repeating the OS alert.
fn should_notify_failure(action_type: &str, error: &str) -> bool {
    if action_type != ACTION_SYNC_DRAFT {
        return true;
    }
    let detail = serde_json::from_str::<serde_json::Value>(error).ok();
    let key = detail
        .as_ref()
        .and_then(|v| v["key"].as_str())
        .unwrap_or(error);
    !matches!(
        key,
        "backend.errors.imapDraftSyncUnsupported"
            | "backend.errors.imapDraftSyncNeedsReview"
            | "backend.errors.imapDraftSyncUnverified"
            | "backend.errors.imapDraftUidWithoutValidity"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sync::leases::sync_run_lock;

    /// `account` must be unique per test: the sync run lock is process-global,
    /// and parallel tests holding the same account's lock defer each other's rows.
    async fn queued(
        account: &str,
        kind: serde_json::Value,
        provider: &str,
    ) -> (SqlitePool, QueuedAction) {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES (?, 'Test', 'test@example.test', ?, '{}', '', '', '')",
        )
        .bind(account)
        .bind(provider)
        .execute(&pool)
        .await
        .unwrap();
        let action = QueuedAction::new(account.into(), ACTION_REMOTE_MUTATION, kind);
        (pool, action)
    }

    /// One IMAP INBOX message, already read locally.
    async fn inbox_message(pool: &SqlitePool, account: &str) {
        for statement in [
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('folder', ?, 'INBOX', 'INBOX', 'inbox', 'INBOX', 111, '', '')",
            "INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at)
             VALUES ('thread', ?, 's', '2026-01-01', '', '')",
            "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, remote_id,
                from_address, to_addresses, subject, date, is_read, created_at, updated_at)
             VALUES ('message', ?, 'folder', 'thread', '<m@example.test>', '1',
                'a@example.test', '[]', 's', '2026-01-01', 1, '', '')",
        ] {
            sqlx::query(statement).bind(account).execute(pool).await.unwrap();
        }
    }

    struct FlagExecutor {
        pool: SqlitePool,
        server_read: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl ActionExecutor for FlagExecutor {
        type Permit = Option<MailboxMutationPermit>;

        async fn try_acquire(&self, action: &QueuedAction) -> Result<Option<Self::Permit>, String> {
            try_acquire_for(&self.pool, action).await
        }

        async fn execute(&self, _action: &QueuedAction) -> SyncResult<()> {
            self.server_read
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        async fn observe(&self, _action: &QueuedAction, _outcome: Result<Outcome, String>) {}
    }

    /// The snapshot is read while the server still says unread; the user's
    /// mark-read must not be stored and settled before that snapshot lands.
    #[tokio::test]
    async fn a_flag_write_cannot_finish_inside_a_snapshot_pass() {
        use satchel_core::providers::traits::{MessageRef, RemoteMessageState};
        use std::sync::atomic::{AtomicBool, Ordering};

        const ACCOUNT: &str = "queue-snapshot-pass";
        let (pool, _) = queued(ACCOUNT, serde_json::json!({}), "imap").await;
        inbox_message(&pool, ACCOUNT).await;
        let queue = Arc::new(SyncQueue::new());
        queue
            .enqueue(
                &pool,
                QueuedAction::new(
                    ACCOUNT.into(),
                    ACTION_REMOTE_MUTATION,
                    serde_json::to_value(RemoteMutationPayload::Flags {
                        refs: vec![MessageRef {
                            remote_id: "1".into(),
                            source_folder: Some("INBOX".into()),
                            source_uidvalidity: Some(111),
                        }],
                        read: Some(true),
                        starred: None,
                        superseded: Vec::new(),
                    })
                    .unwrap(),
                ),
            )
            .await
            .unwrap();
        let server_read = Arc::new(AtomicBool::new(false));
        let mut worker = QueueWorker::new(
            pool.clone(),
            queue,
            Arc::new(FlagExecutor {
                pool: pool.clone(),
                server_read: server_read.clone(),
            }),
            2,
        );

        {
            // One sync run: it reads the snapshot first, reconciles later.
            let _run = sync_run_lock(ACCOUNT).lock_owned().await;
            let snapshot = vec![RemoteMessageState {
                remote_id: "1".into(),
                is_read: Some(server_read.load(Ordering::SeqCst)),
                is_starred: Some(false),
                workflow_marker: None,
            }];
            worker.dispatch_ready().await.unwrap();
            worker.wait_for_completion().await;
            crate::sync::folder_reconcile::reconcile_imap_folder_snapshot(
                &pool,
                ACCOUNT,
                "folder",
                "INBOX",
                &snapshot,
                Some(111),
            )
            .await
            .unwrap();
        }
        let read: i64 = sqlx::query_scalar("SELECT is_read FROM messages WHERE id = 'message'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(read, 1, "the stale snapshot overwrote the local mark-read");

        // Once the run is over, the row goes through.
        worker.dispatch_ready().await.unwrap();
        worker.wait_for_completion().await;
        assert!(server_read.load(Ordering::SeqCst));
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    struct MarkerExecutor(SqlitePool);

    #[async_trait]
    impl ActionExecutor for MarkerExecutor {
        type Permit = Option<MailboxMutationPermit>;

        async fn try_acquire(&self, action: &QueuedAction) -> Result<Option<Self::Permit>, String> {
            try_acquire_for(&self.0, action).await
        }

        async fn execute(&self, action: &QueuedAction) -> SyncResult<()> {
            use satchel_core::providers::traits::{WorkflowMarkerReport, WorkflowMarkerWrite};
            let RemoteMutationPayload::WorkflowMarker {
                threads, marker, ..
            } = serde_json::from_value(action.payload.clone()).unwrap()
            else {
                panic!("expected marker");
            };
            satchel_core::sync::workflow_markers::apply_marker_report(
                &self.0,
                &action.account_id,
                &threads,
                &marker,
                &WorkflowMarkerReport {
                    targets: vec![WorkflowMarkerWrite::Applied],
                    applied_in_inbox: true,
                    refused_in_inbox: false,
                },
            )
            .await?;
            Ok(())
        }

        async fn observe(&self, _: &QueuedAction, _: Result<Outcome, String>) {}
    }

    #[tokio::test]
    async fn a_snooze_acknowledgement_waits_for_an_older_mailbox_snapshot() {
        use satchel_core::providers::traits::{RemoteMessageState, WorkflowMarker};
        use satchel_core::sync::{
            folder_reconcile::reconcile_imap_folder_snapshot,
            workflow_markers::{
                enqueue_workflow_marker_in_transaction, reconcile_remote_workflow_markers,
            },
        };
        use satchel_core::workflow::remote_marker::Snooze;

        const ACCOUNT: &str = "queue-marker-snapshot";
        let (pool, _) = queued(ACCOUNT, serde_json::json!({}), "imap").await;
        inbox_message(&pool, ACCOUNT).await;
        let queue = Arc::new(SyncQueue::new());
        let mut worker = QueueWorker::new(
            pool.clone(),
            queue.clone(),
            Arc::new(MarkerExecutor(pool.clone())),
            1,
        );
        let snapshot = [RemoteMessageState {
            remote_id: "1".into(),
            is_read: Some(true),
            is_starred: Some(false),
            workflow_marker: Some(WorkflowMarker::None),
        }];
        let wake = chrono::Utc::now() + chrono::Duration::hours(3);
        {
            let _sync = sync_run_lock(ACCOUNT).lock_owned().await;
            // The snapshot already read None; the local snooze commits while
            // the snapshot is still waiting to be reconciled.
            let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::query("UPDATE threads SET workflow_state = 'snoozed', snooze_until = ?")
                .bind(wake.to_rfc3339())
                .execute(&mut *tx)
                .await
                .unwrap();
            enqueue_workflow_marker_in_transaction(
                &mut tx,
                &queue,
                "thread",
                &WorkflowMarker::Snoozed(Snooze {
                    wake: Some(wake),
                    generation: 1,
                }),
                None,
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();

            assert_eq!(worker.dispatch_ready().await.unwrap(), 0);
            let changes = reconcile_imap_folder_snapshot(
                &pool,
                ACCOUNT,
                "folder",
                "INBOX",
                &snapshot,
                Some(111),
            )
            .await
            .unwrap();
            assert!(
                reconcile_remote_workflow_markers(&pool, &changes.marker_threads)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(worker.dispatch_ready().await.unwrap(), 1);
        worker.wait_for_completion().await;
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
        let (state, recheck): (String, bool) = sqlx::query_as(
            "SELECT t.workflow_state, m.workflow_marker_recheck
             FROM threads t JOIN messages m ON m.thread_id = t.id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((state.as_str(), recheck), ("snoozed", true));

        // After the write, another device clears the marker. The next
        // observation is also None, but this time it is safe to apply.
        let _sync = sync_run_lock(ACCOUNT).lock_owned().await;
        let changes =
            reconcile_imap_folder_snapshot(&pool, ACCOUNT, "folder", "INBOX", &snapshot, Some(111))
                .await
                .unwrap();
        let changed = reconcile_remote_workflow_markers(&pool, &changes.marker_threads)
            .await
            .unwrap();
        assert!(changed.contains("thread"));
        let state: String = sqlx::query_scalar("SELECT workflow_state FROM threads")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "inbox");
    }

    #[tokio::test]
    async fn gmail_marker_writes_wait_for_the_account_sync_run() {
        let (pool, action) = queued(
            "queue-marker-gmail",
            serde_json::json!({"kind": "workflow_marker", "threads": [], "marker": "done"}),
            "gmail",
        )
        .await;
        let _sync = sync_run_lock(&action.account_id).lock_owned().await;
        assert!(try_acquire_for(&pool, &action).await.unwrap().is_none());
        assert!(needs_cross_process_lease(&action));
    }

    /// Android: the other process takes the account's lease while this
    /// worker's flag write is in flight. The write is dropped and the row
    /// waits for a retry; it is not recorded as done.
    struct LeaseLosingExecutor {
        pool: SqlitePool,
        heartbeat: std::time::Duration,
        /// The write finishes after the takeover (a snapshot of the successor
        /// runs in between) instead of hanging until it is cancelled.
        finish_after_snapshot: bool,
    }

    #[async_trait]
    impl ActionExecutor for LeaseLosingExecutor {
        type Permit = MailboxMutationPermit;

        async fn try_acquire(&self, action: &QueuedAction) -> Result<Option<Self::Permit>, String> {
            let local = sync_run_lock(&action.account_id).lock_owned().await;
            let lease = crate::sync::leases::CrossProcessSyncLease::acquire_with_heartbeat(
                &self.pool,
                &action.account_id,
                self.heartbeat,
            )
            .await?
            .ok_or("lease taken")?;
            Ok(Some(MailboxMutationPermit::with_lease(
                &action.account_id,
                local,
                lease,
            )))
        }

        async fn execute(&self, action: &QueuedAction) -> SyncResult<()> {
            sqlx::query("UPDATE account_sync_leases SET owner_token = 'successor'")
                .execute(&self.pool)
                .await
                .unwrap();
            if !self.finish_after_snapshot {
                return std::future::pending().await;
            }
            // The successor's snapshot sees the server before this STORE.
            use satchel_core::providers::traits::RemoteMessageState;
            let snapshot = vec![RemoteMessageState {
                remote_id: "1".into(),
                is_read: Some(false),
                is_starred: Some(false),
                workflow_marker: None,
            }];
            crate::sync::folder_reconcile::reconcile_imap_folder_snapshot(
                &self.pool,
                &action.account_id,
                "folder",
                "INBOX",
                &snapshot,
                Some(111),
            )
            .await
            .unwrap();
            Ok(())
        }

        fn lease_owner(&self, permit: &Self::Permit) -> Option<String> {
            permit.lease_owner_token()
        }

        async fn execute_held(
            &self,
            permit: &Self::Permit,
            action: &QueuedAction,
        ) -> SyncResult<()> {
            permit.guard(self.execute(action)).await
        }

        async fn observe(&self, _action: &QueuedAction, _outcome: Result<Outcome, String>) {}
    }

    #[tokio::test]
    async fn a_flag_row_whose_lease_is_taken_over_is_retried() {
        let (pool, action) = queued(
            "queue-lease-retry",
            serde_json::json!({"kind": "flags"}),
            "imap",
        )
        .await;
        let queue = Arc::new(SyncQueue::new());
        queue.enqueue(&pool, action.clone()).await.unwrap();
        let mut worker = QueueWorker::new(
            pool.clone(),
            queue,
            Arc::new(LeaseLosingExecutor {
                pool: pool.clone(),
                heartbeat: std::time::Duration::from_millis(10),
                finish_after_snapshot: false,
            }),
            1,
        );
        worker.dispatch_ready().await.unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            worker.wait_for_completion(),
        )
        .await
        .expect("the takeover must end the write");
        let (status, retries, error): (String, i64, Option<String>) =
            sqlx::query_as("SELECT status, retry_count, last_error FROM sync_queue WHERE id = ?")
                .bind(&action.id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(retries, 1);
        assert_ne!(status, "sending");
        assert!(error.unwrap().contains("lease lost"));
    }

    /// Takeover, then the successor's snapshot, then the old worker's STORE
    /// returns: its row must survive for the successor, and the snapshot must
    /// not have overwritten the local mark-read.
    #[tokio::test]
    async fn a_store_finishing_after_a_takeover_leaves_its_row() {
        use satchel_core::providers::traits::MessageRef;
        const ACCOUNT: &str = "queue-store-after-takeover";
        let (pool, _) = queued(ACCOUNT, serde_json::json!({}), "imap").await;
        inbox_message(&pool, ACCOUNT).await;
        let queue = Arc::new(SyncQueue::new());
        let action = QueuedAction::new(
            ACCOUNT.into(),
            ACTION_REMOTE_MUTATION,
            serde_json::to_value(RemoteMutationPayload::Flags {
                refs: vec![MessageRef {
                    remote_id: "1".into(),
                    source_folder: Some("INBOX".into()),
                    source_uidvalidity: Some(111),
                }],
                read: Some(true),
                starred: None,
                superseded: Vec::new(),
            })
            .unwrap(),
        );
        queue.enqueue(&pool, action.clone()).await.unwrap();
        let mut worker = QueueWorker::new(
            pool.clone(),
            queue,
            Arc::new(LeaseLosingExecutor {
                pool: pool.clone(),
                // No heartbeat sees the loss: only the settlement can.
                heartbeat: std::time::Duration::from_secs(3600),
                finish_after_snapshot: true,
            }),
            1,
        );
        worker.dispatch_ready().await.unwrap();
        worker.wait_for_completion().await;
        let (status, error): (String, Option<String>) =
            sqlx::query_as("SELECT status, last_error FROM sync_queue WHERE id = ?")
                .bind(&action.id)
                .fetch_one(&pool)
                .await
                .expect("the row must survive for the successor");
        assert_eq!(status, "pending");
        assert!(error.unwrap().contains("lease lost"));
        let read: i64 = sqlx::query_scalar("SELECT is_read FROM messages WHERE id = 'message'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(read, 1);
    }

    #[tokio::test]
    async fn imap_flag_writes_wait_for_the_account_sync_run() {
        let flags = serde_json::json!({"kind": "flags", "refs": [], "read": true});
        let (pool, action) = queued("queue-permit-imap", flags.clone(), "imap").await;
        assert!(queued_action_needs_sync_permit(&pool, &action)
            .await
            .unwrap());
        let (pool, action) = queued("queue-permit-gmail", flags, "gmail").await;
        assert!(!queued_action_needs_sync_permit(&pool, &action)
            .await
            .unwrap());
    }

    #[test]
    fn a_finished_send_names_its_thread_to_the_window() {
        let bus = crate::events::bus::EventBus::new(4);
        let mut received = bus.subscribe();

        announce_sent_thread(&bus, "thread-1".into());

        assert!(matches!(
            received.try_recv(),
            Ok(AppEvent::ThreadsUpdated(ids)) if ids == ["thread-1"]
        ));
    }

    #[test]
    fn autosave_only_quiets_persistent_draft_sync_errors() {
        for key in [
            "backend.errors.imapDraftSyncUnsupported",
            "backend.errors.imapDraftSyncNeedsReview",
            "backend.errors.imapDraftSyncUnverified",
            "backend.errors.imapDraftUidWithoutValidity",
        ] {
            let detail =
                serde_json::json!({"key": key, "params": {"folder": "Drafts"}}).to_string();
            assert!(!should_notify_failure(ACTION_SYNC_DRAFT, key));
            assert!(!should_notify_failure(ACTION_SYNC_DRAFT, &detail));
            assert!(should_notify_failure(ACTION_REMOTE_MUTATION, &detail));
        }
        assert!(should_notify_failure(
            ACTION_SYNC_DRAFT,
            "backend.errors.queueAuthentication"
        ));
        assert!(should_notify_failure(
            ACTION_SEND_MESSAGE,
            "backend.errors.queueRejected"
        ));
    }
}
