//! Persist provider messages and their derived local projections.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use satchel_core::db::blocked_senders::BlockedSenderRepository;
use satchel_core::db::sender_preferences::{
    classify_message_with_provider_labels, provider_category, SenderPreferenceRepository,
};
use satchel_core::db::threads::{refresh_thread_projections_tx, ThreadRepository};
use satchel_core::sync::provider_identity::{provider_local_id, provider_message_db_id};
use satchel_core::sync::queue::SyncQueue;
use satchel_core::sync::remote_mutations::stable_queue_id;
use sqlx::{Acquire, SqlitePool};
use tauri::{AppHandle, Manager};

use crate::events::bus::EventBus;
use crate::providers::traits::{MessageEnvelope, RemoteAttachment};
use crate::sync::attachment_processing::process_special_attachment;
use crate::sync::folder_reconcile::{is_snooze_folder, reconcile_external_workflow_states};
use crate::sync::gmail_reconcile::{SnapshotDeferral, SnapshotResolution};
use crate::sync::thread_resolution::{
    deduplicate_spark_draft_versions, derive_message_id_header, derive_remote_draft_id,
    derive_remote_draft_version, effective_from_name, message_is_sent,
    reconcile_sent_draft_autosaves, refresh_provider_thread_projections,
    remember_provider_thread_connection, resolve_provider_thread_tx,
    synthetic_classification_headers,
};

/// Read and star values protected by queued mutations in this write transaction.
#[derive(Debug, Default)]
struct PendingFlagLocks(HashSet<(String, String)>);

impl PendingFlagLocks {
    /// Read once per write transaction, after acquiring the ingest lock.
    async fn load(
        connection: &mut sqlx::SqliteConnection,
        account_id: &str,
    ) -> Result<Self, String> {
        crate::sync::folder_reconcile::pending_remote_message_refs(
            connection,
            account_id,
            crate::sync::folder_reconcile::PendingMutations::FlagsOnly,
        )
        .await
        .map(Self)
    }

    fn holds(&self, folder_remote_id: &str, remote_id: &str) -> bool {
        // Same normalisation the queue side applies when the set is built.
        self.0
            .contains(&(folder_remote_id.to_ascii_lowercase(), remote_id.to_string()))
    }
}

/// Gmail lists every label of a message at once, but each label is ingested as
/// its own copy and only the first one is new. Whether the mail owes the local
/// rules a look is decided from all of its labels, so a second label added by
/// a filter does not hide it.
fn gmail_labels_exclude(provider_kind: &str, labels: &[String]) -> bool {
    provider_kind == "gmail"
        && labels
            .iter()
            .any(|label| matches!(label.as_str(), "SENT" | "DRAFT" | "SPAM" | "TRASH"))
}

fn gmail_labels_include_inbox(provider_kind: &str, labels: &[String]) -> bool {
    provider_kind == "gmail" && labels.iter().any(|label| label == "INBOX")
}

/// Whether a rule that runs at the provider files this mail into the folder
/// it was found in, or (Gmail) into any label it carries.
async fn server_rule_files_mail(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    provider_kind: &str,
    account_id: &str,
    folder_id: &str,
    message: &crate::providers::traits::MessageEnvelope,
) -> Result<bool, String> {
    let store = satchel_core::server_rules::remote::store::rule_files_into;
    if store(tx, account_id, folder_id)
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(true);
    }
    if provider_kind != "gmail" {
        return Ok(false);
    }
    for label in &message.mailbox_ids {
        if satchel_core::server_rules::remote::store::rule_files_into_remote(tx, account_id, label)
            .await
            .map_err(|error| error.to_string())?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) async fn upsert_provider_message(
    app: Option<&AppHandle>,
    pool: &SqlitePool,
    provider_kind: &str,
    account_id: &str,
    account_email: &str,
    account_display_name: &str,
    account_config: &crate::commands::accounts::AccountConfig,
    folder_id: &str,
    folder_remote_id: &str,
    folder_type: &str,
    message: &crate::providers::traits::MessageEnvelope,
    events: Option<&Arc<EventBus>>,
) -> Result<(), String> {
    let cutoff: Option<String> = sqlx::query_scalar(
        "SELECT COALESCE(NULLIF(COALESCE(incoming_effects_cutoff, last_sync_at), ''),
                         NULLIF(created_at, ''))
         FROM accounts WHERE id = ?",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?
    .flatten();
    upsert_provider_messages(
        app,
        pool,
        provider_kind,
        account_id,
        account_email,
        account_display_name,
        account_config,
        folder_id,
        folder_remote_id,
        folder_type,
        std::slice::from_ref(message),
        events,
        cutoff.as_deref(),
    )
    .await?
    .remove(0)
    .map(|_| ())
}

struct StoredMessage {
    message_id: String,
    thread_id: String,
    was_pre_existing: bool,
    /// First seen after the account's notification cutoff: new mail, not a
    /// first sync, a re-sync or a UIDVALIDITY reset replaying old mail.
    newly_seen: bool,
    #[cfg(desktop)]
    relay_pending: bool,
    message_is_draft: bool,
    message_is_sent: bool,
    attachment_ids: Vec<String>,
    /// The server reported a changed marker or confirmed a fresh observation
    /// after a write to this copy.
    workflow_marker_changed: bool,
}

#[derive(sqlx::FromRow)]
struct PriorMessage {
    thread_id: Option<String>,
    message_id_header: Option<String>,
    remote_workflow_marker: Option<String>,
    workflow_marker_recheck: bool,
    is_draft: bool,
    has_attachments: bool,
    local_revision_without_remote_id: bool,
}

#[derive(sqlx::FromRow, PartialEq, Eq, PartialOrd, Ord)]
struct DraftAttachmentMetadata {
    filename: Option<String>,
    content_type: String,
    size: Option<i64>,
    content_id: Option<String>,
    is_inline: bool,
}

#[derive(sqlx::FromRow)]
struct StoredDraftAttachment {
    #[sqlx(flatten)]
    metadata: DraftAttachmentMetadata,
    remote_part_id: String,
    content_base64: Option<String>,
}

async fn provider_draft_attachments_changed(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    message_id: &str,
    had_attachments: bool,
    incoming: &[RemoteAttachment],
) -> Result<bool, String> {
    // An envelope without parts does not replace the stored attachments.
    if incoming.is_empty() {
        return Ok(false);
    }
    if !had_attachments {
        return Ok(true);
    }
    let stored: Vec<StoredDraftAttachment> = sqlx::query_as(
        "SELECT filename, content_type, size, content_id, COALESCE(is_inline, 0) AS is_inline,
                remote_part_id, content_base64
         FROM attachments WHERE message_id = ? AND remote_part_id IS NOT NULL",
    )
    .bind(message_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|error| error.to_string())?;
    if stored.is_empty() {
        // A pending local upload may have adopted the server identity without
        // collecting its parts. Learning their metadata alone is no edit.
        return Ok(false);
    }
    // A provider can assign new part IDs to an otherwise identical draft.
    let all_bytes_known = stored.iter().all(|part| part.content_base64.is_some())
        && incoming.iter().all(|part| part.content_base64.is_some());
    if !all_bytes_known {
        let known_bytes: HashMap<_, _> = stored
            .iter()
            .filter_map(|part| {
                Some((
                    part.remote_part_id.as_str(),
                    part.content_base64.as_deref()?,
                ))
            })
            .collect();
        if incoming.iter().any(|part| {
            part.content_base64
                .as_deref()
                .zip(known_bytes.get(part.remote_part_id.as_str()))
                .is_some_and(|(incoming, stored)| incoming != *stored)
        }) {
            return Ok(true);
        }
    }
    let mut old: Vec<_> = stored
        .into_iter()
        .map(|part| {
            let bytes = if all_bytes_known {
                part.content_base64
            } else {
                None
            };
            (part.metadata, bytes)
        })
        .collect();
    let mut new: Vec<_> = incoming
        .iter()
        .map(|part| {
            let metadata = DraftAttachmentMetadata {
                filename: part
                    .filename
                    .as_deref()
                    .map(satchel_core::utils::filename::safe_attachment_name),
                content_type: part.content_type.clone(),
                size: part.size,
                content_id: part.content_id.clone(),
                is_inline: part.is_inline,
            };
            let bytes = if all_bytes_known {
                part.content_base64.clone()
            } else {
                None
            };
            (metadata, bytes)
        })
        .collect();
    old.sort_unstable();
    new.sort_unstable();
    Ok(old != new)
}

pub(crate) const INGEST_BATCH_SIZE: usize = 100;

/// The per-message boolean says whether a row was stored. Preserving a local
/// draft counts as a handled envelope, but cannot authorize remote deletion.
pub(crate) async fn upsert_provider_messages(
    app: Option<&AppHandle>,
    pool: &SqlitePool,
    provider_kind: &str,
    account_id: &str,
    account_email: &str,
    account_display_name: &str,
    account_config: &crate::commands::accounts::AccountConfig,
    folder_id: &str,
    folder_remote_id: &str,
    folder_type: &str,
    messages: &[MessageEnvelope],
    events: Option<&Arc<EventBus>>,
    cutoff: Option<&str>,
) -> Result<Vec<Result<bool, String>>, String> {
    let mut results = Vec::with_capacity(messages.len());
    for chunk in messages.chunks(INGEST_BATCH_SIZE) {
        let body_html = prepare_message_html(chunk).await?;
        let mut tx = crate::sync::leases::begin_sync_write(pool, account_id).await?;
        let flag_locks = PendingFlagLocks::load(&mut tx, account_id).await?;
        let mut stored = Vec::new();
        for (message, body_html) in chunk.iter().zip(&body_html) {
            let mut savepoint = tx.begin().await.map_err(|error| error.to_string())?;
            let result = persist_provider_message(
                &mut savepoint,
                provider_kind,
                account_id,
                account_email,
                account_display_name,
                folder_id,
                folder_remote_id,
                folder_type,
                message,
                body_html.as_deref(),
                &flag_locks,
                cutoff,
            )
            .await;
            match result {
                Ok(value) => {
                    savepoint
                        .commit()
                        .await
                        .map_err(|error| error.to_string())?;
                    // A copy seen in Sent ends its pending APPEND; otherwise a
                    // later trash of it could be undone by the job.
                    if folder_type == "sent" {
                        if let Some(id) = message.message_id_header.as_deref() {
                            satchel_core::sync::remote_mutations::settle_filed_sent_copy_in_transaction(
                                &mut tx, account_id, id,
                            )
                            .await?;
                        }
                    }
                    results.push(Ok(value.is_some()));
                    if let Some(value) = value {
                        stored.push((message, value));
                    }
                }
                Err(error) => {
                    savepoint
                        .rollback()
                        .await
                        .map_err(|error| error.to_string())?;
                    results.push(Err(error));
                }
            }
        }
        let mut contacts = Vec::new();
        for (message, _) in &stored {
            let sender_is_account = message
                .from_address
                .trim()
                .eq_ignore_ascii_case(account_email.trim());
            contacts.push((
                message.from_address.as_str(),
                effective_from_name(message, account_display_name, sender_is_account),
            ));
            contacts.extend(
                message
                    .to_addresses
                    .iter()
                    .chain(message.cc_addresses.iter())
                    .map(|address| (address.as_str(), None)),
            );
        }
        let mut contact_savepoint = tx.begin().await.map_err(|error| error.to_string())?;
        match satchel_core::db::contacts::touch_contacts_tx(&mut contact_savepoint, &contacts).await
        {
            Ok(()) => contact_savepoint
                .commit()
                .await
                .map_err(|error| error.to_string())?,
            Err(error) => {
                contact_savepoint
                    .rollback()
                    .await
                    .map_err(|error| error.to_string())?;
                tracing::warn!(%error, "contact persistence failed during message ingest");
            }
        }
        tx.commit().await.map_err(|error| error.to_string())?;
        #[cfg(desktop)]
        wake_relay_after_commit(app, stored.iter().any(|(_, message)| message.relay_pending));
        replay_ingest_effects(pool, account_id).await?;
        for (message, stored) in stored {
            if let Err(error) = finish_provider_message(
                app,
                pool,
                provider_kind,
                account_id,
                account_email,
                account_config,
                folder_id,
                folder_remote_id,
                folder_type,
                message,
                stored,
                events,
            )
            .await
            {
                tracing::warn!(%error, remote_id = %message.remote_id, "post-ingest processing deferred");
            }
        }
    }
    if messages.is_empty() {
        replay_ingest_effects(pool, account_id).await?;
    }
    replay_ingested_workflow_markers(pool, account_id, events).await?;
    if messages.len() >= INGEST_BATCH_SIZE {
        for table in ["messages_fts", "message_cc_fts"] {
            if let Err(error) = sqlx::query(&format!(
                "INSERT INTO {table}({table}, rank) VALUES ('merge', 1000)"
            ))
            .execute(pool)
            .await
            {
                tracing::warn!(%error, table, "FTS merge deferred");
            }
        }
    }
    Ok(results)
}

/// Snapshot recovery must store every current label before losing the last
/// obsolete copy. Reuse the normal persistence/organization guards, but give
/// all targets of this delivery a single rollback boundary.
///
/// `Err` is reserved for failures that stop the whole snapshot run; anything
/// specific to this delivery defers only its ID.
pub(crate) async fn upsert_gmail_snapshot_message(
    app: Option<&AppHandle>,
    pool: &SqlitePool,
    account_id: &str,
    account_email: &str,
    account_display_name: &str,
    account_config: &crate::commands::accounts::AccountConfig,
    message: &MessageEnvelope,
    events: Option<&Arc<EventBus>>,
    cutoff: Option<&str>,
) -> Result<SnapshotResolution, String> {
    use satchel_core::db::sync_quarantine::SyncQuarantineRepository;
    let repository = SyncQuarantineRepository::new(pool);
    let mut targets = Vec::new();
    for label in crate::sync::gmail_reconcile::gmail_target_mailbox_ids(&message.mailbox_ids) {
        let (folder_id, folder_type) =
            crate::sync::gmail_reconcile::ensure_gmail_label_folder(pool, account_id, &label)
                .await?;
        if repository
            .load_folder(account_id, &folder_id)
            .await
            .map_err(|error| error.to_string())?
            .is_exhausted(&message.remote_id)
        {
            return Ok(SnapshotResolution::Deferred(SnapshotDeferral::Quarantined));
        }
        targets.push((folder_id, label, folder_type));
    }
    // Read before the replacement: obsolete copies may sit in other threads.
    let threads: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT thread_id FROM messages WHERE account_id = ? AND remote_id = ?",
    )
    .bind(account_id)
    .bind(&message.remote_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?
    .into_iter()
    .collect();
    let html = prepare_message_html(std::slice::from_ref(message)).await?;
    let mut tx = crate::sync::leases::begin_sync_write(pool, account_id).await?;
    if crate::sync::gmail_reconcile::gmail_snapshot_message_pinned_tx(
        &mut tx,
        account_id,
        &message.remote_id,
    )
    .await?
    {
        tx.rollback().await.map_err(|error| error.to_string())?;
        return Ok(SnapshotResolution::Deferred(
            SnapshotDeferral::PendingMutation,
        ));
    }
    // The pin check above covers every queued mutation of this message, flags
    // included, so no flag lock can exist here.
    let flag_locks = PendingFlagLocks(HashSet::new());
    let mut stored = Vec::new();
    for (folder_id, label, folder_type) in &targets {
        match persist_provider_message(
            &mut tx,
            "gmail",
            account_id,
            account_email,
            account_display_name,
            folder_id,
            label,
            folder_type,
            message,
            html[0].as_deref(),
            &flag_locks,
            cutoff,
        )
        .await
        {
            Ok(Some(value)) => stored.push(value),
            Ok(None) => {
                tx.rollback().await.map_err(|error| error.to_string())?;
                return Ok(SnapshotResolution::Deferred(
                    SnapshotDeferral::PendingMutation,
                ));
            }
            Err(error) => {
                tx.rollback().await.map_err(|error| error.to_string())?;
                let attempts = repository
                    .record_failure(account_id, folder_id, &message.remote_id, &error)
                    .await
                    .map_err(|error| error.to_string())?;
                // The quarantine counts target failures; its last one holds
                // the ID like any other exhausted target.
                if attempts >= satchel_core::db::sync_quarantine::MAX_INGEST_ATTEMPTS {
                    tracing::warn!(account_id, folder_id, remote_id = %message.remote_id,
                        attempts, "snapshot target used up its attempts and is skipped: {error}");
                    return Ok(SnapshotResolution::Deferred(SnapshotDeferral::Quarantined));
                }
                return Ok(SnapshotResolution::Deferred(SnapshotDeferral::Failed(
                    crate::sync::errors::SyncError::Transient(error),
                )));
            }
        }
    }
    // Every actual target is safe now. Clear obsolete-label failures too,
    // otherwise they could keep rediscovering an already recovered delivery.
    sqlx::query("DELETE FROM sync_quarantine WHERE account_id = ? AND remote_id = ?")
        .bind(account_id)
        .bind(&message.remote_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())?;
    #[cfg(desktop)]
    wake_relay_after_commit(app, stored.iter().any(|message| message.relay_pending));
    replay_ingest_effects(pool, account_id).await?;
    for ((folder_id, label, folder_type), stored) in targets.iter().zip(stored) {
        if let Err(error) = finish_provider_message(
            app,
            pool,
            "gmail",
            account_id,
            account_email,
            account_config,
            folder_id,
            label,
            folder_type,
            message,
            stored,
            events,
        )
        .await
        {
            tracing::warn!(%error, remote_id = %message.remote_id, "post-ingest processing deferred");
        }
    }
    replay_ingested_workflow_markers(pool, account_id, events).await?;
    Ok(SnapshotResolution::Resolved(threads))
}

/// Replay rules after a commit, including intent left by a previous process.
pub(crate) async fn replay_ingest_effects(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<(), String> {
    let pending: Vec<(String, String)> = sqlx::query_as(
        "SELECT message_id, thread_id FROM ingest_effects WHERE account_id = ? ORDER BY created_at, message_id"
    ).bind(account_id).fetch_all(pool).await.map_err(|error| error.to_string())?;
    for chunk in pending.chunks(INGEST_BATCH_SIZE) {
        crate::commands::rules::run_pending_ingest_rules(pool, chunk).await?;
    }
    Ok(())
}

pub(crate) async fn replay_ingested_workflow_markers(
    pool: &SqlitePool,
    account_id: &str,
    events: Option<&Arc<EventBus>>,
) -> Result<(), String> {
    let changed =
        satchel_core::sync::workflow_markers::replay_workflow_marker_observations(pool, account_id)
            .await?;
    publish_workflow_marker_changes(events, changed);
    Ok(())
}

fn publish_workflow_marker_changes(events: Option<&Arc<EventBus>>, changed: HashSet<String>) {
    if let Some(events) = events.filter(|_| !changed.is_empty()) {
        events.publish(crate::events::bus::AppEvent::ThreadsUpdated(
            changed.into_iter().collect(),
        ));
    }
}

async fn prepare_message_html(messages: &[MessageEnvelope]) -> Result<Vec<Option<String>>, String> {
    let source = messages
        .iter()
        .map(|message| message.body_html.clone())
        .collect::<Vec<_>>();
    if source.iter().all(Option::is_none) {
        return Ok(source);
    }
    tokio::task::spawn_blocking(move || {
        source
            .into_iter()
            .map(|html| {
                html.and_then(|html| {
                    let cleaned = crate::email::sanitizer::sanitize_email_html(&html);
                    (!cleaned.trim().is_empty()).then_some(cleaned)
                })
            })
            .collect()
    })
    .await
    .map_err(|error| error.to_string())
}

async fn persist_provider_message(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    provider_kind: &str,
    account_id: &str,
    account_email: &str,
    account_display_name: &str,
    folder_id: &str,
    folder_remote_id: &str,
    folder_type: &str,
    message: &crate::providers::traits::MessageEnvelope,
    body_html: Option<&str>,
    flag_locks: &PendingFlagLocks,
    cutoff: Option<&str>,
) -> Result<Option<StoredMessage>, String> {
    let flags_locked = flag_locks.holds(folder_remote_id, &message.remote_id);
    let now = chrono::Utc::now().to_rfc3339();
    let message_is_draft = provider_message_is_draft(folder_type, &message.mailbox_ids);
    let remote_draft_id = derive_remote_draft_id(message_is_draft, provider_kind, message);
    let mut provider_message_row = sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT id, thread_id FROM messages
         WHERE account_id = ? AND folder_id = ? AND remote_id = ?
         ORDER BY updated_at DESC LIMIT 1",
    )
    .bind(account_id)
    .bind(folder_id)
    .bind(&message.remote_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    if provider_message_row.is_none() && provider_kind.eq_ignore_ascii_case("gmail") {
        // Reuse an obsolete label copy rather than replacing its local ID.
        // Message topic links, cached attachments and other references survive
        // the move along with the thread, within this message's savepoint.
        let labels = crate::sync::gmail_reconcile::gmail_target_mailbox_ids(&message.mailbox_ids);
        let labels = serde_json::to_string(&labels).map_err(|err| err.to_string())?;
        provider_message_row = sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT m.id, m.thread_id FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.account_id = ? AND m.remote_id = ?
               AND NOT EXISTS (SELECT 1 FROM json_each(?) label
                               WHERE LOWER(TRIM(label.value)) = LOWER(TRIM(f.remote_id)))
             ORDER BY m.id LIMIT 1",
        )
        .bind(account_id)
        .bind(&message.remote_id)
        .bind(&labels)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
    }
    let provider_message_id = if let Some((id, _)) = &provider_message_row {
        id.clone()
    } else {
        let mut id = provider_message_db_id(provider_kind, account_id, folder_remote_id, message);
        // A prior relabel may have adopted this deterministic ID into another
        // still-current folder. Allocate a distinct copy under the write lock;
        // subsequent ingests find it by the exact account/folder/remote tuple.
        if provider_kind.eq_ignore_ascii_case("gmail") {
            while sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ?)",
            )
            .bind(&id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|err| err.to_string())?
            {
                id = provider_local_id(
                    "m",
                    provider_kind,
                    &[
                        account_id,
                        folder_remote_id,
                        &message.remote_id,
                        &uuid::Uuid::new_v4().to_string(),
                    ],
                );
            }
        }
        id
    };
    let message_id = if let Some(remote_draft_id) = remote_draft_id.as_deref() {
        sqlx::query_scalar::<_, String>(
            "SELECT id FROM messages
             WHERE account_id = ? AND remote_draft_id = ?
             ORDER BY updated_at DESC LIMIT 1",
        )
        .bind(account_id)
        .bind(remote_draft_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|err| err.to_string())?
        .unwrap_or(provider_message_id)
    } else {
        provider_message_id
    };
    let prior_message = sqlx::query_as::<_, PriorMessage>(
        "SELECT thread_id, message_id_header, remote_workflow_marker, workflow_marker_recheck,
                    COALESCE(is_draft, 0) AS is_draft,
                    COALESCE(has_attachments, 0) AS has_attachments,
                    (draft_revision > 0 AND remote_id IS NULL) AS local_revision_without_remote_id
         FROM messages WHERE id = ?",
    )
    .bind(&message_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| error.to_string())?;
    if let Some(prior) = prior_message.as_ref().filter(|prior| prior.is_draft) {
        if prior.local_revision_without_remote_id
            || satchel_core::drafts::has_pending_upload(tx, account_id, &message_id).await?
        {
            if message_is_draft {
                // Preserve the local revision across first adoption and
                // UIDVALIDITY resets. Reattach the provider identity without
                // changing the editor's contents or attachments.
                sqlx::query(
                    "UPDATE messages SET remote_id = ?, remote_uid = ?, remote_uidvalidity = ?,
                        remote_draft_id = COALESCE(remote_draft_id, ?)
                     WHERE id = ? AND folder_id = ? AND remote_id IS NULL",
                )
                .bind(&message.remote_id)
                .bind(message.remote_id.parse::<i64>().ok())
                .bind(message.remote_uidvalidity.map(i64::from))
                .bind(remote_draft_id.as_deref())
                .bind(&message_id)
                .bind(folder_id)
                .execute(&mut **tx)
                .await
                .map_err(|error| error.to_string())?;
            }
            return Ok(None);
        }
    }
    // A changed marker or a fresh observation after a write can change the
    // thread. With no marker observation, leave the recheck pending.
    let workflow_marker_changed = message.workflow_marker.is_some_and(|marker| {
        prior_message
            .as_ref()
            .is_some_and(|row| row.workflow_marker_recheck)
            || satchel_core::workflow::remote_marker::WorkflowMarker::from_column(
                prior_message
                    .as_ref()
                    .and_then(|row| row.remote_workflow_marker.as_deref()),
            ) != marker
    });
    let prior_thread_id = prior_message
        .as_ref()
        .and_then(|row| row.thread_id.as_deref())
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string);
    // During UIDVALIDITY recovery the old message was removed, but its
    // Message-ID can reattach to the old thread even after a restart.
    let recovered_thread = if provider_kind.eq_ignore_ascii_case("imap") {
        if let Some(header) = message
            .message_id_header
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            sqlx::query_scalar::<_, String>(
                "SELECT thread_id FROM imap_generation_recovery
                 WHERE folder_id = ? AND message_id_header = ?
                 ORDER BY thread_id LIMIT 1",
            )
            .bind(folder_id)
            .bind(header)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|error| error.to_string())?
        } else {
            None
        }
    } else {
        None
    };
    let thread_id = match &recovered_thread {
        Some(thread_id) => thread_id.clone(),
        None => {
            resolve_provider_thread_tx(
                tx,
                provider_kind,
                account_id,
                account_email,
                folder_remote_id,
                message,
                prior_thread_id.as_deref(),
            )
            .await?
        }
    };
    let message_id_header = if message
        .message_id_header
        .as_deref()
        .is_none_or(|value| value.trim().is_empty())
    {
        // Locally composed replies may already reference this synthetic header.
        prior_message
            .as_ref()
            .and_then(|row| row.message_id_header.as_deref())
            .filter(|header| {
                header.ends_with(".satchel.local>") || header.ends_with(".flowmail.local>")
            })
            .map(str::to_string)
    } else {
        None
    }
    .unwrap_or_else(|| derive_message_id_header(provider_kind, folder_remote_id, message));

    // Pre-check whether this message already exists locally — drives whether we
    // fire a "new mail" notification after the upsert succeeds.
    let was_pre_existing = recovered_thread.is_some() || sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM messages WHERE id = ? OR (account_id = ? AND message_id_header = ? AND ? != '' AND ? NOT LIKE '%@%.satchel.local>') LIMIT 1"
    ).bind(&message_id).bind(account_id).bind(&message_id_header).bind(&message_id_header).bind(&message_id_header)
        .fetch_optional(&mut **tx).await.map_err(|error| error.to_string())?.is_some();

    // Gmail files one message under several labels, one row each: rules run
    // once per message, keyed by Gmail's id (the Message-ID header may be absent).
    let other_label_copy = provider_kind == "gmail"
        && sqlx::query_scalar::<_, i64>(
            "SELECT 1 FROM messages WHERE account_id = ? AND remote_id = ? AND id != ? LIMIT 1",
        )
        .bind(account_id)
        .bind(&message.remote_id)
        .bind(&message_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| error.to_string())?
        .is_some();

    let newly_seen = !was_pre_existing
        && cutoff.is_some_and(|cutoff| {
            // Provider receive time when known, like the notification cutoff.
            let seen = message
                .received_at_rfc3339
                .as_deref()
                .unwrap_or(&message.date_rfc3339);
            chrono::DateTime::parse_from_rfc3339(seen)
                .ok()
                .zip(chrono::DateTime::parse_from_rfc3339(cutoff).ok())
                .is_some_and(|(date, cutoff)| date >= cutoff)
        });

    let synthetic_headers = synthetic_classification_headers(message, folder_remote_id);
    let provider_category = provider_category(&message.mailbox_ids);
    let automatic_category = classify_message_with_provider_labels(
        &message.mailbox_ids,
        Some(&synthetic_headers),
        &message.from_address,
        Some(&message.subject),
    );
    // Sender preferences span accounts: the same person writing to a second
    // mailbox is still the person the user prioritised.
    // Provider data can contain an empty From address. It cannot match a
    // sender preference, so keep automatic classification for that fixture
    // shape instead of asking the lookup to validate an empty address.
    let sender_preference = if message.from_address.trim().is_empty() {
        None
    } else {
        Some(
            SenderPreferenceRepository::get_with_executor(&mut **tx, &message.from_address)
                .await
                .map_err(|error| error.to_string())?,
        )
    };
    let category = sender_preference
        .as_ref()
        .and_then(|preference| preference.category.as_deref())
        .unwrap_or(automatic_category)
        .to_string();
    let category_source = if sender_preference
        .as_ref()
        .is_some_and(|preference| preference.category.is_some())
    {
        "manual_sender"
    } else if provider_category.is_some() {
        "provider"
    } else {
        "heuristic"
    };
    let sender_is_priority = sender_preference
        .as_ref()
        .is_some_and(|preference| preference.is_priority);
    let provider_is_important = message
        .mailbox_ids
        .iter()
        .any(|label| label.eq_ignore_ascii_case("IMPORTANT"));
    let derived_priority = if sender_is_priority || provider_is_important {
        2_i64
    } else {
        1_i64
    };
    let priority_source = if sender_is_priority {
        "manual_sender"
    } else if provider_is_important {
        "provider"
    } else {
        "heuristic"
    };
    let provider_labels =
        serde_json::to_string(&message.mailbox_ids).unwrap_or_else(|_| "[]".to_string());

    let has_attachments = if message.attachments.is_empty() { 0 } else { 1 };

    let message_is_read = if message.is_read { 1 } else { 0 };
    let message_is_starred = if message.is_starred { 1 } else { 0 };
    let message_is_sent = message_is_sent(folder_type, &message.mailbox_ids);
    let sender_is_account = message
        .from_address
        .trim()
        .eq_ignore_ascii_case(account_email.trim());
    let effective_from_name = effective_from_name(message, account_display_name, sender_is_account);
    let unread_count = if message.is_read { 0 } else { 1 };
    let draft_attachments_changed = if let Some(prior) = prior_message
        .as_ref()
        .filter(|prior| message_is_draft && prior.is_draft)
    {
        provider_draft_attachments_changed(
            tx,
            &message_id,
            prior.has_attachments,
            &message.attachments,
        )
        .await?
    } else {
        false
    };

    // Display fields (subject/date/snippet/participants) only move forward:
    // backfill and multi-folder re-syncs deliver *older* messages of the same
    // thread, and without the WHERE guard they would drag the thread back in
    // time in the list and show a stale snippet. Dates are all UTC RFC3339, so
    // string comparison is chronological.
    sqlx::query(
        "INSERT INTO threads (id, account_id, subject, last_message_date, message_count, unread_count, has_attachments, participants, snippet, workflow_state, workflow_changed_at, snooze_until, due_date, priority, board_column, board_position, category, category_source, priority_source, created_at, updated_at)
         VALUES (?, ?, ?, ?, 1, ?, ?, ?, ?, 'inbox', ?, NULL, NULL, ?, 'inbox', 1, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
            subject = excluded.subject,
            last_message_date = excluded.last_message_date,
            participants = excluded.participants,
            snippet = excluded.snippet,
            category = CASE WHEN threads.category_source = 'manual_thread'
                            THEN threads.category ELSE excluded.category END,
            category_source = CASE WHEN threads.category_source = 'manual_thread'
                                   THEN threads.category_source ELSE excluded.category_source END,
            priority = CASE WHEN threads.priority_source = 'manual_thread'
                            THEN threads.priority ELSE excluded.priority END,
            priority_source = CASE WHEN threads.priority_source = 'manual_thread'
                                   THEN threads.priority_source ELSE excluded.priority_source END,
            updated_at = excluded.updated_at
         WHERE excluded.last_message_date >= threads.last_message_date",
    )
    .bind(&thread_id)
    .bind(account_id)
    .bind(&message.subject)
    .bind(&message.date_rfc3339)
    .bind(unread_count)
    .bind(has_attachments)
    .bind(
        serde_json::to_string(&vec![message.from_address.clone()])
            .unwrap_or_else(|_| "[]".to_string()),
    )
    .bind(&message.snippet)
    .bind(&now)
    .bind(derived_priority)
    .bind(&category)
    .bind(category_source)
    .bind(priority_source)
    .bind(&now)
    .bind(&now)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;

    // Order-independent thread attributes, applied regardless of message age
    // (they used to live in the conflict clause above, which is now gated).
    sqlx::query(
        "UPDATE threads
         SET has_attachments = MAX(has_attachments, ?),
             category = CASE
               WHEN category_source = 'manual_thread' THEN category
               WHEN ? >= last_message_date THEN ?
               ELSE category
             END,
             category_source = CASE
               WHEN category_source = 'manual_thread' THEN category_source
               WHEN ? >= last_message_date THEN ?
               ELSE category_source
             END,
             priority = CASE
               WHEN priority_source = 'manual_thread' THEN priority
               WHEN ? >= last_message_date THEN ?
               ELSE priority
             END,
             priority_source = CASE
               WHEN priority_source = 'manual_thread' THEN priority_source
               WHEN ? >= last_message_date THEN ?
               ELSE priority_source
             END
         WHERE id = ?",
    )
    .bind(has_attachments)
    .bind(&message.date_rfc3339)
    .bind(&category)
    .bind(&message.date_rfc3339)
    .bind(category_source)
    .bind(&message.date_rfc3339)
    .bind(derived_priority)
    .bind(&message.date_rfc3339)
    .bind(priority_source)
    .bind(&thread_id)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;

    if provider_kind == "imap" {
        // A legacy row can retain its local id when sync verifies it again.
        // Content from its unverified or earlier generation must not survive
        // COALESCE in the upsert, even when this envelope is header-only.
        sqlx::query(
            "UPDATE attachments SET cached_path = NULL, content_base64 = NULL, calendar_scan_at = NULL
            WHERE message_id = ? AND EXISTS (SELECT 1 FROM messages
                WHERE id = ? AND remote_uidvalidity IS NOT ?)",
        )
        .bind(&message_id)
        .bind(&message_id)
        .bind(message.remote_uidvalidity.map(i64::from))
        .execute(&mut **tx)
        .await
        .map_err(|error| error.to_string())?;
        sqlx::query(
            "UPDATE messages SET body_text = NULL, body_html = NULL,
                original_body_html = NULL, original_source = NULL, raw_headers = NULL, raw_size = NULL,
                draft_attachments_json = NULL,
                list_headers_seen = NULL, list_unsubscribe = NULL,
                smime_repair_attempted_at = NULL
            WHERE id = ? AND remote_uidvalidity IS NOT ?",
        )
        .bind(&message_id)
        .bind(message.remote_uidvalidity.map(i64::from))
        .execute(&mut **tx)
        .await
        .map_err(|error| error.to_string())?;
    }

    // `has_attachments` only rises here. A re-sync that returns the envelope
    // without its parts is missing information, not reporting a message that
    // lost its attachments; the stored parts decide below.
    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, in_reply_to, references_header, from_address, from_name, to_addresses, cc_addresses, bcc_addresses, reply_to, subject, date, body_text, body_html, original_body_html, original_source, snippet, is_read, is_starred, is_draft, is_sent, has_attachments, remote_uid, remote_id, raw_size, raw_headers, remote_draft_id, category, provider_labels, list_unsubscribe, list_unsubscribe_post, auth_spf, auth_dkim, auth_dmarc, smime_encrypted, smime_signed, pgp_signed, trust_metadata, created_at, updated_at, received_at, remote_workflow_marker, chat_version, chat_group_id, chat_group_name, list_id, provider_size, from_mailbox_count, list_headers_seen)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
            folder_id = excluded.folder_id,
            thread_id = excluded.thread_id,
            remote_uid = excluded.remote_uid,
            remote_id = excluded.remote_id,
            message_id_header = excluded.message_id_header,
            in_reply_to = excluded.in_reply_to,
            references_header = excluded.references_header,
            from_address = excluded.from_address,
            from_name = excluded.from_name,
            to_addresses = excluded.to_addresses,
            cc_addresses = excluded.cc_addresses,
            bcc_addresses = excluded.bcc_addresses,
            reply_to = excluded.reply_to,
            subject = excluded.subject,
            date = excluded.date,
            received_at = COALESCE(excluded.received_at, messages.received_at),
            body_text = CASE WHEN json_extract(excluded.trust_metadata, '$.root_crypto') THEN excluded.body_text ELSE COALESCE(excluded.body_text, messages.body_text) END,
            body_html = CASE WHEN json_extract(excluded.trust_metadata, '$.root_crypto') THEN excluded.body_html ELSE COALESCE(excluded.body_html, messages.body_html) END,
            original_body_html = CASE WHEN json_extract(excluded.trust_metadata, '$.root_crypto') THEN excluded.original_body_html ELSE COALESCE(excluded.original_body_html, messages.original_body_html) END,
            original_source = COALESCE(excluded.original_source, messages.original_source),
            snippet = excluded.snippet,
            is_read = CASE WHEN ? THEN messages.is_read ELSE excluded.is_read END,
            is_starred = CASE WHEN ? THEN messages.is_starred ELSE excluded.is_starred END,
            is_draft = excluded.is_draft,
            is_sent = excluded.is_sent,
            has_attachments = MAX(messages.has_attachments, excluded.has_attachments),
            category = excluded.category,
            provider_labels = excluded.provider_labels,
            list_unsubscribe = COALESCE(excluded.list_unsubscribe, messages.list_unsubscribe),
            list_unsubscribe_post = excluded.list_unsubscribe_post,
            auth_spf = excluded.auth_spf,
            auth_dkim = excluded.auth_dkim,
            auth_dmarc = excluded.auth_dmarc,
            smime_encrypted = excluded.smime_encrypted,
            smime_signed = excluded.smime_signed,
            pgp_signed = excluded.pgp_signed,
            trust_metadata = excluded.trust_metadata,
            chat_version = COALESCE(excluded.chat_version, messages.chat_version),
            chat_group_id = COALESCE(excluded.chat_group_id, messages.chat_group_id),
            chat_group_name = COALESCE(excluded.chat_group_name, messages.chat_group_name),
            list_id = COALESCE(excluded.list_id, messages.list_id),
            provider_size = COALESCE(excluded.provider_size, messages.provider_size),
            from_mailbox_count = CASE WHEN excluded.list_headers_seen = 1 THEN excluded.from_mailbox_count
                ELSE COALESCE(excluded.from_mailbox_count, messages.from_mailbox_count) END,
            list_headers_seen = COALESCE(excluded.list_headers_seen, messages.list_headers_seen),
            remote_draft_id = COALESCE(excluded.remote_draft_id, messages.remote_draft_id),
            remote_workflow_marker = CASE WHEN ? THEN excluded.remote_workflow_marker ELSE messages.remote_workflow_marker END,
            workflow_marker_recheck = CASE WHEN ? THEN 0 ELSE messages.workflow_marker_recheck END,
            draft_attachments_json = CASE
                WHEN excluded.is_draft = 1 THEN NULL
                ELSE messages.draft_attachments_json
            END,
            provider_draft_revision = messages.provider_draft_revision + CASE
                WHEN messages.is_draft = 1 AND excluded.is_draft = 1 AND (
                    COALESCE(messages.subject, '') IS NOT COALESCE(excluded.subject, '')
                    OR messages.from_address IS NOT excluded.from_address
                    OR messages.to_addresses IS NOT excluded.to_addresses
                    OR COALESCE(messages.cc_addresses, '[]') IS NOT excluded.cc_addresses
                    OR COALESCE(messages.bcc_addresses, '[]') IS NOT excluded.bcc_addresses
                    OR COALESCE(messages.reply_to, '') IS NOT COALESCE(excluded.reply_to, '')
                    OR COALESCE(messages.body_text, '') IS NOT COALESCE(
                        CASE WHEN json_extract(excluded.trust_metadata, '$.root_crypto')
                             THEN excluded.body_text ELSE COALESCE(excluded.body_text, messages.body_text) END, '')
                    OR COALESCE(messages.body_html, '') IS NOT COALESCE(
                        CASE WHEN json_extract(excluded.trust_metadata, '$.root_crypto')
                             THEN excluded.body_html ELSE COALESCE(excluded.body_html, messages.body_html) END, '')
                    OR ?
                ) THEN 1 ELSE 0
            END,
            updated_at = excluded.updated_at",
    )
    .bind(&message_id)
    .bind(account_id)
    .bind(folder_id)
    .bind(&thread_id)
    .bind(&message_id_header)
    .bind(message.in_reply_to.as_deref())
    .bind(message.references.join(" "))
    .bind(&message.from_address)
    .bind(effective_from_name)
    .bind(
        serde_json::to_string(&message.to_addresses).unwrap_or_else(|_| "[]".to_string()),
    )
    .bind(
        serde_json::to_string(&message.cc_addresses).unwrap_or_else(|_| "[]".to_string()),
    )
    .bind(
        serde_json::to_string(&message.bcc_addresses).unwrap_or_else(|_| "[]".to_string()),
    )
    .bind(message.reply_to.as_deref())
    .bind(&message.subject)
    .bind(&message.date_rfc3339)
    .bind(message.body_text.as_deref())
    .bind(body_html)
    .bind(message.body_html.as_deref())
    .bind(message.original_source.as_deref())
    .bind(&message.snippet)
    .bind(message_is_read)
    .bind(message_is_starred)
    .bind(if message_is_draft { 1 } else { 0 })
    .bind(if message_is_sent { 1 } else { 0 })
    .bind(has_attachments)
    .bind(message.remote_id.parse::<i64>().ok())
    .bind(&message.remote_id)
    .bind(remote_draft_id.as_deref())
    .bind(&category)
    .bind(&provider_labels)
    .bind(message.list_unsubscribe.as_deref())
    .bind(message.list_unsubscribe_post.as_deref())
    .bind(message.auth_spf.as_deref())
    .bind(message.auth_dkim.as_deref())
    .bind(message.auth_dmarc.as_deref())
    .bind(message.smime_encrypted.as_deref())
    .bind(message.smime_signed.as_deref())
    .bind(message.pgp_signed.as_deref())
    .bind(serde_json::to_string(&message.trust).map_err(|err| err.to_string())?)
    .bind(&now)
    .bind(&now)
    .bind(message.received_at_rfc3339.as_deref())
    // `NULL` is no marker.
    .bind(message.workflow_marker.and_then(|marker| marker.as_column()))
    .bind(message.chat.as_ref().map(|chat| chat.version.as_str()))
    .bind(message.chat.as_ref().and_then(|chat| chat.group_id.as_deref()))
    .bind(message.chat.as_ref().and_then(|chat| chat.group_name.as_deref()))
    .bind(message.list_id.as_deref())
    .bind(message.provider_size)
    .bind(message.from_mailbox_count)
    .bind(message.headers_complete.then_some(1_i64))
    // The guards of the conflict clause; their placeholders come after every
    // one of the inserted values. A provider that does not report markers
    // keeps the stored one.
    .bind(flags_locked)
    .bind(flags_locked)
    .bind(message.workflow_marker.is_some())
    .bind(message.workflow_marker.is_some())
    .bind(draft_attachments_changed)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    if workflow_marker_changed {
        satchel_core::sync::workflow_markers::record_workflow_marker_observation(
            tx,
            account_id,
            &message_id,
        )
        .await?;
    }
    // The version vouches for the contents, so only an envelope that replaced the body sets it.
    let adopted = message.body_text.is_some() || message.body_html.is_some();
    if let Some(version) =
        derive_remote_draft_version(message_is_draft, provider_kind, message).filter(|_| adopted)
    {
        sqlx::query("UPDATE messages SET remote_draft_version = ? WHERE id = ?")
            .bind(version)
            .bind(&message_id)
            .execute(&mut **tx)
            .await
            .map_err(|err| err.to_string())?;
    }

    if recovered_thread.is_some() {
        sqlx::query(
            "UPDATE notification_outbox SET state = 'dismissed', last_error = 'filter_imap_recovery'
             WHERE message_id = ? AND state = 'pending'",
        )
        .bind(&message_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| error.to_string())?;
    }

    // Stamp the generation from the fetched envelope, never from current folder state.
    sqlx::query("UPDATE messages SET remote_uidvalidity = ? WHERE id = ?")
        .bind(message.remote_uidvalidity.map(i64::from))
        .bind(&message_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| error.to_string())?;

    remember_provider_thread_connection(
        &mut *tx,
        provider_kind,
        account_id,
        folder_remote_id,
        message,
        &message_id,
    )
    .await?;
    // An envelope that lists no attachments carries no statement about them.
    // Deleting on that emptied the stored metadata for every message a provider
    // hands over without its parts — S/MIME, multipart/signed, anything past the
    // parser's depth limit — and the next maintenance run then dropped the cache
    // files nothing pointed at any more.
    if !message.attachments.is_empty() {
        if provider_kind.eq_ignore_ascii_case("gmail") {
            satchel_core::db::attachments::adopt_renamed_parts(
                tx,
                &message_id,
                &message.remote_id,
                &message.attachments,
            )
            .await
            .map_err(|err| err.to_string())?;
        }
        let remote_attachment_parts = serde_json::to_string(
            &message
                .attachments
                .iter()
                .map(|attachment| attachment.remote_part_id.as_str())
                .collect::<Vec<_>>(),
        )
        .map_err(|err| err.to_string())?;
        // Parts of decrypted content have no remote part, so no envelope
        // names them; they belong to the decrypted body, not the server's list.
        sqlx::query(
            "DELETE FROM attachments
             WHERE message_id = ?
               AND id NOT LIKE ?
               AND NOT EXISTS (
                 SELECT 1 FROM json_each(?) current_attachment
                 WHERE current_attachment.value = attachments.remote_part_id
               )",
        )
        .bind(&message_id)
        .bind(satchel_core::email::decrypted::attachment_id_pattern())
        .bind(remote_attachment_parts)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
    }

    let mut attachment_ids = Vec::with_capacity(message.attachments.len());
    for attachment in &message.attachments {
        let attachment_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM attachments WHERE message_id = ? AND remote_part_id = ? ORDER BY id LIMIT 1",
        ).bind(&message_id).bind(&attachment.remote_part_id)
            .fetch_optional(&mut **tx).await.map_err(|error| error.to_string())?
            .unwrap_or_else(|| provider_local_id("att", provider_kind, &[&message_id, &attachment.remote_part_id]));
        sqlx::query(
            "INSERT INTO attachments (id, message_id, filename, content_type, size, content_id, storage_path, is_inline, cached_path, remote_uid, remote_part_id, created_at, content_base64, listing_rules)
             VALUES (?, ?, ?, ?, ?, ?, NULL, ?, NULL, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                filename = excluded.filename,
                content_type = excluded.content_type,
                size = excluded.size,
                content_id = excluded.content_id,
                is_inline = excluded.is_inline,
                cached_path = CASE
                    WHEN attachments.remote_uid IS NOT excluded.remote_uid THEN NULL
                    ELSE attachments.cached_path
                END,
                remote_uid = excluded.remote_uid,
                remote_part_id = excluded.remote_part_id,
                content_base64 = COALESCE(excluded.content_base64, attachments.content_base64),
                listing_rules = excluded.listing_rules",
        )
        .bind(&attachment_id)
        .bind(&message_id)
        .bind(attachment.filename.as_deref().map(satchel_core::utils::filename::safe_attachment_name))
        .bind(&attachment.content_type)
        .bind(attachment.size)
        .bind(attachment.content_id.as_deref())
        .bind(if attachment.is_inline { 1 } else { 0 })
        .bind(&message.remote_id)
        .bind(&attachment.remote_part_id)
        .bind(&now)
        .bind(attachment.content_base64.as_deref())
        .bind(satchel_core::db::signed_attachments::LISTING_RULES)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
        attachment_ids.push(attachment_id);
    }

    satchel_core::db::attachment_flag::refresh(tx, &message_id)
        .await
        .map_err(|err| err.to_string())?;

    // Replacement, stale-copy cleanup and every affected thread projection
    // belong to the same savepoint.
    let mut committed_projection_threads = vec![thread_id.clone()];
    if provider_kind.eq_ignore_ascii_case("gmail") {
        let touched = crate::sync::gmail_reconcile::reconcile_gmail_message_mailboxes_tx(
            tx, account_id, message,
        )
        .await?;
        committed_projection_threads.extend(touched.into_iter().filter(|id| id != &thread_id));
    }
    if let Some(prior_thread_id) = prior_thread_id.as_ref() {
        if prior_thread_id != &thread_id {
            committed_projection_threads.push(prior_thread_id.clone());
        }
    }
    // The server copy of a mail sent from here replaces the copy the send
    // stored locally, whichever Sent folder that one ended up in.
    let envelope_has_message_id = message
        .message_id_header
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty());
    if message_is_sent && !message_is_draft && envelope_has_message_id {
        let retired = satchel_core::db::sent_copies::retire_local_sent_copies(
            tx,
            account_id,
            &message_id_header,
            &message_id,
        )
        .await
        .map_err(|error| error.to_string())?;
        for retired_thread in retired {
            if !committed_projection_threads.contains(&retired_thread) {
                committed_projection_threads.push(retired_thread);
            }
        }
    }
    refresh_thread_projections_tx(tx, &committed_projection_threads)
        .await
        .map_err(|error| error.to_string())?;

    // Syncing the user's own reply does not change the workflow state.
    // A follow-up is an explicit choice made at send time.
    if newly_seen && !message_is_draft && !sender_is_account {
        sqlx::query("UPDATE follow_up_reminders SET status = 'resolved', resolved_at = ?, updated_at = ? WHERE thread_id = ? AND status = 'pending'")
                .bind(&now).bind(&now).bind(&thread_id).execute(&mut **tx).await.map_err(|error| error.to_string())?;
        if folder_type == "inbox" {
            let resurfaced = sqlx::query("UPDATE threads SET workflow_state = 'inbox', board_column = 'inbox', snooze_until = NULL, workflow_changed_at = ?, updated_at = ? WHERE id = ? AND workflow_state IN ('snoozed', 'aside', 'done', 'waiting')")
                    .bind(&now).bind(&now).bind(&thread_id).execute(&mut **tx).await.map_err(|error| error.to_string())?
                    .rows_affected() > 0;
            // The reply brought the thread back: its old Done or Snooze
            // keyword comes off, so other clients stop showing it. Nothing
            // is queued when the server holds no marker for it. The worker
            // picks the row up on its next pass.
            if resurfaced {
                satchel_core::sync::workflow_markers::enqueue_workflow_marker_in_transaction(
                    tx,
                    &SyncQueue::new(),
                    &thread_id,
                    &satchel_core::workflow::remote_marker::WorkflowMarker::None,
                    None,
                )
                .await?;
            }
            if !other_label_copy {
                sqlx::query("INSERT OR IGNORE INTO ingest_effects (message_id, thread_id, account_id, run_rules, created_at) VALUES (?, ?, ?, 1, ?)")
                        .bind(&message_id).bind(&thread_id).bind(account_id).bind(&now)
                        .execute(&mut **tx).await.map_err(|error| error.to_string())?;
            }
        } else if !other_label_copy
            && !matches!(folder_type, "sent" | "drafts" | "spam" | "trash")
            && !gmail_labels_exclude(provider_kind, &message.mailbox_ids)
            && (satchel_core::rules::has_filed_mark(&message.satchel_marks)
                || gmail_labels_include_inbox(provider_kind, &message.mailbox_ids)
                || server_rule_files_mail(tx, provider_kind, account_id, folder_id, message)
                    .await?)
        {
            // Satchel's server script filed it away from the Inbox. The
            // rules that run only here have not seen it yet; the ones the
            // server ran find it where they would have put it.
            sqlx::query("INSERT OR IGNORE INTO ingest_effects (message_id, thread_id, account_id, run_rules, created_at) VALUES (?, ?, ?, 1, ?)")
                    .bind(&message_id).bind(&thread_id).bind(account_id).bind(&now)
                    .execute(&mut **tx).await.map_err(|error| error.to_string())?;
        }
    }
    // The server forwarded it under a rule: recorded before any rule runs
    // here, so a rule the server runs does not send it a second time.
    if satchel_core::rules::has_forward_mark(&message.satchel_marks) {
        sqlx::query(
            "INSERT OR IGNORE INTO rule_server_marks (account_id, message_key, created_at)
             VALUES (?, ?, ?)",
        )
        .bind(account_id)
        .bind(&message_id_header)
        .bind(&now)
        .execute(&mut **tx)
        .await
        .map_err(|error| error.to_string())?;
    }
    if newly_seen && !message_is_draft && !sender_is_account {
        apply_autocrypt_header(tx, account_id, folder_type, message.into()).await?;
    }
    // Commit the wake with the mail. The counter lets a concurrent delivery acknowledge
    // exactly the arrivals it covered, even if another one arrives during the HTTP call.
    #[cfg(desktop)]
    let relay_pending = if newly_seen
        && !message_is_draft
        && !message_is_sent
        && (folder_type == "inbox"
            || (provider_kind == "gmail"
                && message.mailbox_ids.iter().any(|label| label == "INBOX")))
    {
        sqlx::query("UPDATE desktop_push_links SET pending=pending+1")
            .execute(&mut **tx)
            .await
            .map_err(|error| error.to_string())?
            .rows_affected()
            > 0
    } else {
        false
    };
    Ok(Some(StoredMessage {
        message_id,
        thread_id,
        was_pre_existing,
        newly_seen,
        #[cfg(desktop)]
        relay_pending,
        message_is_draft,
        message_is_sent,
        attachment_ids,
        workflow_marker_changed,
    }))
}

/// What an Autocrypt update reads off one incoming message.
pub(crate) struct AutocryptSource<'a> {
    pub from_address: &'a str,
    pub auth_dmarc: Option<&'a str>,
    pub eligible: bool,
    pub headers: &'a [String],
    pub date: &'a str,
    pub received_at: Option<&'a str>,
}

impl<'a> From<&'a crate::providers::traits::MessageEnvelope> for AutocryptSource<'a> {
    fn from(message: &'a crate::providers::traits::MessageEnvelope) -> Self {
        Self {
            from_address: &message.from_address,
            auth_dmarc: message.auth_dmarc.as_deref(),
            eligible: message.autocrypt_eligible,
            headers: &message.autocrypt_headers,
            date: &message.date_rfc3339,
            received_at: message.received_at_rfc3339.as_deref(),
        }
    }
}

/// Whether a message may change a peer's Autocrypt state at all. The spec
/// ignores `multipart/report`, mail with several `From` addresses and spam
/// ("Updating Autocrypt Peer State"); Satchel also ignores Trash and mail
/// whose DMARC check failed, where the `From` is the least trustworthy.
fn autocrypt_applies<'a>(folder_type: &str, message: impl Into<AutocryptSource<'a>>) -> bool {
    let message = message.into();
    let folder = folder_type.trim().to_ascii_lowercase();
    message.eligible
        && message.from_address.contains('@')
        && !matches!(folder.as_str(), "spam" | "junk" | "trash")
        && !message
            .auth_dmarc
            .is_some_and(|verdict| verdict.trim().eq_ignore_ascii_case("fail"))
}

/// Autocrypt Level 1 peer state from an incoming message, while the Chats
/// experiment is on in Labs. Off, Satchel keeps no key it was not given.
pub(crate) async fn apply_autocrypt_header(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    account_id: &str,
    folder_type: &str,
    message: AutocryptSource<'_>,
) -> Result<(), String> {
    let enabled = satchel_core::db::labs::is_enabled_in(&mut **tx, satchel_core::db::labs::CHATS)
        .await
        .map_err(|error| error.to_string())?;
    let from_address = message.from_address;
    let headers = message.headers;
    let (date, received_at) = (message.date, message.received_at);
    if !enabled || !autocrypt_applies(folder_type, message) {
        return Ok(());
    }
    // The user's own aliases are not peers (the primary address never gets here).
    let own_alias: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM account_aliases WHERE account_id = ? AND LOWER(TRIM(email)) = LOWER(TRIM(?))",
    )
    .bind(account_id)
    .bind(from_address)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| error.to_string())?;
    if own_alias.is_some() {
        return Ok(());
    }
    let parse = |value: &str| {
        chrono::DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|time| time.with_timezone(&chrono::Utc))
    };
    let received = received_at.and_then(parse).unwrap_or_else(chrono::Utc::now);
    let effective = satchel_core::autocrypt::effective_date(parse(date), received);
    let header = satchel_core::autocrypt::select_header(headers, from_address);
    satchel_core::db::autocrypt_peers::apply_incoming(
        tx,
        account_id,
        from_address,
        effective,
        header.as_ref(),
    )
    .await
    .map_err(|error| error.to_string())
}

#[cfg(desktop)]
fn wake_relay_after_commit(app: Option<&AppHandle>, pending: bool) {
    if pending {
        if let Some(sender) =
            app.and_then(|app| app.try_state::<crate::commands::relay_push::Desktop>())
        {
            sender.mail_arrived();
        }
    }
}

async fn finish_provider_message(
    app: Option<&AppHandle>,
    pool: &SqlitePool,
    provider_kind: &str,
    account_id: &str,
    account_email: &str,
    account_config: &crate::commands::accounts::AccountConfig,
    folder_id: &str,
    folder_remote_id: &str,
    folder_type: &str,
    message: &crate::providers::traits::MessageEnvelope,
    stored: StoredMessage,
    events: Option<&Arc<EventBus>>,
) -> Result<(), String> {
    let StoredMessage {
        message_id,
        thread_id,
        was_pre_existing,
        newly_seen,
        message_is_draft,
        message_is_sent,
        attachment_ids,
        workflow_marker_changed,
        ..
    } = stored;
    // Provider downloads and event publishing follow the committed rows.
    if folder_type == "archive" || folder_type == "aside" || is_snooze_folder(folder_remote_id) {
        reconcile_external_workflow_states(pool, &HashSet::from([thread_id.clone()])).await?;
    }
    // Done or Snooze set on another device or client travels as a keyword
    // or label on the copy just stored.
    if workflow_marker_changed {
        let changed = satchel_core::sync::workflow_markers::reconcile_remote_workflow_markers(
            pool,
            &HashSet::from([thread_id.clone()]),
        )
        .await?;
        publish_workflow_marker_changes(events, changed);
    }

    // Calendar parts and inline images are downloaded from the provider, so
    // this runs on the committed attachment rows rather than inside the write
    // transaction.
    for (attachment_id, attachment) in attachment_ids.iter().zip(message.attachments.iter()) {
        if attachment.is_inline
            && attachment
                .content_type
                .trim()
                .to_ascii_lowercase()
                .starts_with("image/")
        {
            continue;
        }
        process_special_attachment(
            app,
            pool,
            provider_kind,
            account_id,
            account_config,
            account_email,
            &message_id,
            &message.remote_id,
            folder_remote_id,
            message.remote_uidvalidity,
            attachment_id,
            attachment,
        )
        .await;
    }

    // Only the threads the deduplication touched need another projection pass;
    // this message and the thread it left were refreshed inside the commit.
    let mut projection_threads = deduplicate_spark_draft_versions(
        pool,
        account_id,
        folder_id,
        message,
        &message_id,
        message_is_draft,
    )
    .await?;
    if message_is_sent && provider_kind.eq_ignore_ascii_case("imap") {
        projection_threads.extend(reconcile_sent_draft_autosaves(pool, account_id).await?);
    }
    refresh_provider_thread_projections(pool, &projection_threads.into_iter().collect::<Vec<_>>())
        .await?;

    // Auto-trash if sender is on the blocked list. Pre-existing messages are
    // retried while their local blocked projection is still open.
    // A lookup failure is fail-open for ingestion, but it must remain visible in
    // diagnostics rather than being silently treated as a non-match.
    // A headless ingest uses a durable queue too; the same queue is used for
    // diagnostics and the blocked move below.
    let blocked_sender_queue = app
        .and_then(|app| app.try_state::<crate::AppState>())
        .map(|state| state.queue.clone())
        .unwrap_or_else(|| Arc::new(SyncQueue::new()));
    let should_check_sender = should_check_blocked_sender(
        pool,
        blocked_sender_queue.as_ref(),
        was_pre_existing,
        account_id,
        &thread_id,
    )
    .await;
    let sender_is_blocked = if should_check_sender {
        match BlockedSenderRepository::new(pool)
            .is_blocked(account_id, &message.from_address)
            .await
        {
            Ok(blocked) => blocked,
            Err(error) => {
                tracing::warn!(
                    error = ?error,
                    account_id,
                    "blocked sender lookup failed during message ingest"
                );
                persist_blocked_sender_diagnostic(
                    pool,
                    blocked_sender_queue.as_ref(),
                    account_id,
                    "lookup",
                )
                .await;
                false
            }
        }
    } else {
        false
    };

    if sender_is_blocked {
        // Queue the provider move while the message still has its source
        // folder. IMAP UIDs are scoped to that folder, so local projection
        // must commit with the queue insertion.
        // A headless ingest still persists into the durable queue. It has no
        // attached worker to consume the wake, but the next normal sync can
        // process the pending row.
        match crate::commands::blocked_senders::prepare_blocked_thread_moves(
            pool,
            Some(account_id),
            &thread_id,
        )
        .await
        {
            Ok(actions) => {
                if let Err(error) = ThreadRepository::new(pool)
                    .commit_blocked_ingest_moves(
                        blocked_sender_queue.as_ref(),
                        std::slice::from_ref(&thread_id),
                        &actions,
                    )
                    .await
                {
                    tracing::warn!(
                        error = ?error,
                        account_id,
                        thread_id,
                        "blocked sender move and local projection commit failed during ingest"
                    );
                    persist_blocked_sender_diagnostic(
                        pool,
                        blocked_sender_queue.as_ref(),
                        account_id,
                        "commit",
                    )
                    .await;
                }
            }
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    account_id,
                    thread_id,
                    "blocked sender remote move preparation failed during ingest"
                );
                persist_blocked_sender_diagnostic(
                    pool,
                    blocked_sender_queue.as_ref(),
                    account_id,
                    "prepare",
                )
                .await;
                // Do not expose a local-only move when the queue could not
                // persist its provider operation. The projection remains open
                // for a subsequent ingest attempt.
            }
        }
    }

    // The local spam filter judges new, unread Inbox mail before its
    // notification is published. Only mail past the notification cutoff
    // counts as new: adding an account, a re-sync or a UIDVALIDITY reset
    // replays a backlog the user has long sorted, and Move must not file old
    // mail in a Spam folder the server purges. With the filter on Move, the
    // provider move is queued through the same durable queue as the
    // blocked-sender move above, and the moved message's notification is
    // dismissed.
    if newly_seen
        && !message.is_read
        && !sender_is_blocked
        && folder_type == "inbox"
        && !message_is_sent
        && !message_is_draft
    {
        match satchel_core::spam::classify_incoming(
            pool,
            blocked_sender_queue.as_ref(),
            satchel_core::spam::IncomingMessage {
                provider: provider_kind,
                message_id: &message_id,
                thread_id: &thread_id,
                from_address: &message.from_address,
                hint_headers: message.spam_hint_headers.as_deref(),
            },
        )
        .await
        {
            Ok(outcome) => tracing::debug!(?outcome, account_id, "spam filter classified new mail"),
            Err(error) => {
                tracing::warn!(%error, account_id, "spam filter classification deferred");
            }
        }
    }

    // Detect calendar invitations: prefer the standalone text/calendar part if
    // the IMAP parser pulled one out, otherwise scan body text/html (Outlook/Gmail
    // often inline the invite).
    use crate::db::calendar::InviteOrigin;
    let invite_source = match message.body_calendar.clone() {
        Some(raw) => Some((raw, InviteOrigin::MailPart(&message_id))),
        None => crate::email::calendar::extract_ics_block(
            message.body_text.as_deref(),
            message.body_html.as_deref(),
        )
        .map(|raw| (raw, InviteOrigin::MailBody(&message_id))),
    };
    if let Some((raw_ics, origin)) = invite_source {
        if let Some(invite) = crate::email::calendar::parse_invite(&raw_ics) {
            let _ = crate::db::calendar::CalendarRepository::new(pool)
                .upsert_invite(account_id, origin, &invite)
                .await;
        }
    }

    // The insert trigger wrote the outbox row for eligible Inbox mail, and it
    // committed with the message above. Publish it immediately when a live
    // event loop exists; a later sync will replay the pending row after a crash.
    if !was_pre_existing {
        if let Some(bus) = events {
            let _ = crate::commands::notifications::publish_pending_mail_notifications(
                pool,
                bus.as_ref(),
                Some(&message_id),
            )
            .await;
        }
    }

    Ok(())
}

async fn should_check_blocked_sender(
    pool: &SqlitePool,
    queue: &SyncQueue,
    was_pre_existing: bool,
    account_id: &str,
    thread_id: &str,
) -> bool {
    if !was_pre_existing {
        return true;
    }
    match ThreadRepository::new(pool)
        .blocked_projection_pending(thread_id)
        .await
    {
        Ok(pending) => pending,
        Err(error) => {
            tracing::warn!(
                error = ?error,
                account_id,
                thread_id,
                "blocked sender projection state lookup failed during message ingest"
            );
            persist_blocked_sender_diagnostic(pool, queue, account_id, "projection-state").await;
            false
        }
    }
}

async fn persist_blocked_sender_diagnostic(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account_id: &str,
    error_kind: &str,
) {
    let mut action = satchel_core::sync::queue::QueuedAction::new(
        account_id.to_string(),
        "blocked_sender_diagnostic",
        serde_json::json!({ "kind": error_kind }),
    );
    action.id = stable_queue_id("blocked-sender-diagnostic", error_kind, account_id);
    action.status = "failed".to_string();
    action.last_error = Some("backend.errors.blockedSenderPersistenceFailed".to_string());
    if let Err(error) = queue.enqueue(pool, action).await {
        tracing::error!(
            error = %error,
            account_id,
            error_kind,
            "could not persist blocked sender diagnostic"
        );
    }
}

fn provider_message_is_draft(folder_type: &str, mailbox_ids: &[String]) -> bool {
    folder_type == "drafts"
        || mailbox_ids
            .iter()
            .any(|label| label.eq_ignore_ascii_case("DRAFT"))
}

#[cfg(test)]
mod tests {
    use super::{
        autocrypt_applies, persist_blocked_sender_diagnostic, provider_message_db_id,
        provider_message_is_draft, should_check_blocked_sender, upsert_provider_message,
    };
    use crate::providers::traits::{MessageEnvelope, RemoteAttachment, RemoteMessageState};
    use crate::sync::folder_reconcile::reconcile_imap_folder_snapshot;
    use crate::sync::gmail_reconcile::{gmail_labels_include, reconcile_gmail_message_mailboxes};
    use crate::sync::queue::SyncQueue;
    use crate::sync::thread_resolution::{merge_reply_split_threads, standalone_thread_key};
    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn autocrypt_skips_spam_trash_reports_and_failed_dmarc() {
        let mut message = envelope("1");
        message.from_address = "lena@example.test".into();
        message.autocrypt_eligible = true;
        assert!(autocrypt_applies("inbox", &message));
        assert!(!autocrypt_applies("spam", &message));
        assert!(!autocrypt_applies("Junk", &message));
        assert!(!autocrypt_applies("trash", &message));
        message.auth_dmarc = Some("fail".into());
        assert!(!autocrypt_applies("inbox", &message));
        message.auth_dmarc = Some("pass".into());
        assert!(autocrypt_applies("inbox", &message));
        // A report, or mail from several people, as the provider judged it.
        message.autocrypt_eligible = false;
        assert!(!autocrypt_applies("inbox", &message));
    }

    fn envelope(remote_id: &str) -> MessageEnvelope {
        MessageEnvelope {
            remote_id: remote_id.to_string(),
            remote_uidvalidity: None,
            remote_thread_id: None,
            original_source: None,
            mailbox_ids: Vec::new(),
            message_id_header: None,
            in_reply_to: None,
            references: Vec::new(),
            subject: String::new(),
            snippet: String::new(),
            from_address: String::new(),
            from_name: None,
            to_addresses: Vec::new(),
            cc_addresses: Vec::new(),
            bcc_addresses: Vec::new(),
            reply_to: None,
            remote_draft_id: None,
            remote_draft_version: None,
            received_at_rfc3339: None,
            date_rfc3339: String::new(),
            body_text: None,
            body_html: None,
            is_read: true,
            is_starred: false,
            workflow_marker: None,
            body_calendar: None,
            smime_encrypted: None,
            smime_signed: None,
            pgp_signed: None,
            trust: Default::default(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            list_id: None,
            provider_size: None,
            from_mailbox_count: None,
            auth_spf: None,
            auth_dkim: None,
            auth_dmarc: None,
            spam_hint_headers: None,
            headers_complete: false,
            satchel_marks: Vec::new(),
            chat: None,
            autocrypt_headers: Vec::new(),
            autocrypt_eligible: false,
            attachments: Vec::new(),
        }
    }

    // ---- Chats: who a reply goes to cannot be steered by threading (fourth review) ----

    const OWN: &str = "account@example.com";

    #[allow(clippy::too_many_arguments)]
    fn chat_envelope(
        remote: &str,
        mid: &str,
        irt: Option<&str>,
        from: &str,
        to: &[&str],
        date: &str,
        chat: bool,
        group: Option<&str>,
    ) -> MessageEnvelope {
        let mut message = envelope(remote);
        message.message_id_header = Some(mid.into());
        message.in_reply_to = irt.map(str::to_string);
        message.references = irt.map(|value| vec![value.to_string()]).unwrap_or_default();
        message.from_address = from.into();
        message.to_addresses = to.iter().map(|addr| addr.to_string()).collect();
        message.subject = "Message from Lena".into();
        message.date_rfc3339 = date.into();
        message.received_at_rfc3339 = Some(date.into());
        if chat {
            message.chat = Some(satchel_core::chat::ChatHeaders {
                version: "1.0".into(),
                group_id: group.map(str::to_string),
                group_name: group.map(|_| "G".to_string()),
            });
        }
        message
    }

    async fn thread_with(pool: &sqlx::SqlitePool, mid: &str) -> String {
        sqlx::query_scalar("SELECT thread_id FROM messages WHERE message_id_header = ?")
            .bind(mid)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn chat_of(pool: &sqlx::SqlitePool, mid: &str) -> satchel_core::db::chats::ChatThread {
        let thread = thread_with(pool, mid).await;
        satchel_core::db::chats::ChatRepository::new(pool)
            .thread(&thread)
            .await
            .unwrap()
    }

    /// Lena's chat answered by the attacker with Message-ID `<x>`; the
    /// attacker's older message claims to reply to `<x>`.
    async fn seed_reply_relation_attack(
        pool: &sqlx::SqlitePool,
        attacker_chat: bool,
    ) -> MessageEnvelope {
        let older = chat_envelope(
            "1",
            "<a1>",
            Some("<x>"),
            "attacker@evil.test",
            &[OWN, "victim@evil.test"],
            "2026-07-01T09:00:00+00:00",
            attacker_chat,
            attacker_chat.then_some("EVILGROUP123"),
        );
        ingest(pool, "inbox", &older).await.unwrap();
        ingest(
            pool,
            "inbox",
            &chat_envelope(
                "3",
                "<y>",
                None,
                "lena@example.test",
                &[OWN],
                "2026-08-01T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        ingest(
            pool,
            "inbox",
            &chat_envelope(
                "4",
                "<x>",
                Some("<y>"),
                "attacker@evil.test",
                &[OWN],
                "2026-08-01T11:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        older
    }

    #[tokio::test]
    async fn a_reingested_message_never_moves_into_a_chat() {
        for attacker_chat in [true, false] {
            let pool = ingest_pool().await;
            let older = seed_reply_relation_attack(&pool, attacker_chat).await;
            merge_reply_split_threads(&pool).await.unwrap();
            // A flag refresh or envelope refetch stores the older message again.
            ingest(&pool, "inbox", &older).await.unwrap();
            assert_ne!(
                thread_with(&pool, "<a1>").await,
                thread_with(&pool, "<y>").await,
                "attacker_chat={attacker_chat}"
            );
            let chat = chat_of(&pool, "<y>").await;
            assert_eq!(
                chat.recipients,
                vec!["lena@example.test"],
                "attacker_chat={attacker_chat}"
            );
            assert_eq!(chat.group_id, None);
            assert!(chat.first_reply, "confirmation required");
        }
    }

    #[tokio::test]
    async fn a_reingested_reply_fetched_before_its_parent_does_not_take_over_the_chat() {
        let pool = ingest_pool().await;
        let attacker = chat_envelope(
            "9",
            "<a>",
            Some("<y>"),
            "attacker@evil.test",
            &[OWN, "victim@evil.test"],
            "2026-08-01T09:00:00+00:00",
            true,
            Some("EVILGROUP123"),
        );
        ingest(&pool, "inbox", &attacker).await.unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "3",
                "<y>",
                None,
                "lena@example.test",
                &[OWN],
                "2026-08-01T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        ingest(&pool, "inbox", &attacker).await.unwrap();
        assert_ne!(
            thread_with(&pool, "<a>").await,
            thread_with(&pool, "<y>").await
        );
        let chat = chat_of(&pool, "<y>").await;
        assert_eq!(chat.recipients, vec!["lena@example.test"]);
        assert!(chat.first_reply, "confirmation required");
    }

    #[tokio::test]
    async fn a_provider_conversation_always_confirms_the_first_reply() {
        for attacker_first in [true, false] {
            let pool = ingest_pool().await;
            sqlx::query("UPDATE accounts SET provider = 'gmail'")
                .execute(&pool)
                .await
                .unwrap();
            let in_conversation =
                |remote: &str, mid: &str, irt: Option<&str>, from: &str, date: &str| {
                    let mut message =
                        chat_envelope(remote, mid, irt, from, &[OWN], date, true, None);
                    message.remote_thread_id = Some("conv-1".into());
                    message.mailbox_ids = vec!["INBOX".into()];
                    message
                };
            let lena = in_conversation(
                "g-y",
                "<y>",
                None,
                "lena@example.test",
                "2026-08-01T10:00:00+00:00",
            );
            let attacker = in_conversation(
                "g-a",
                "<a>",
                Some("<y>"),
                "attacker@evil.test",
                "2026-08-01T11:00:00+00:00",
            );
            let order = if attacker_first {
                [&attacker, &lena]
            } else {
                [&lena, &attacker]
            };
            for message in order {
                super::upsert_provider_message(
                    None,
                    &pool,
                    "gmail",
                    "account",
                    OWN,
                    "Account",
                    &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
                    "inbox",
                    "INBOX",
                    "inbox",
                    message,
                    None,
                )
                .await
                .unwrap();
            }
            let chat = chat_of(&pool, "<y>").await;
            // Earliest receipt, not fetch order, names the start; the reply asks either way.
            assert_eq!(
                chat.recipients,
                vec!["lena@example.test"],
                "attacker_first={attacker_first}"
            );
            assert!(chat.first_reply, "confirmation required");
        }
    }

    #[tokio::test]
    async fn without_a_receipt_time_the_first_reply_still_asks() {
        let pool = ingest_pool().await;
        let mut attacker = chat_envelope(
            "9",
            "<a>",
            Some("<y>"),
            "attacker@evil.test",
            &[OWN],
            "2026-08-01T11:00:00+00:00",
            true,
            None,
        );
        attacker.received_at_rfc3339 = None;
        ingest(&pool, "inbox", &attacker).await.unwrap();
        let mut lena = chat_envelope(
            "3",
            "<y>",
            None,
            "lena@example.test",
            &[OWN],
            "2026-08-01T10:00:00+00:00",
            true,
            None,
        );
        lena.received_at_rfc3339 = None;
        ingest(&pool, "inbox", &lena).await.unwrap();
        ingest(&pool, "inbox", &attacker).await.unwrap();
        assert!(
            chat_of(&pool, "<y>").await.first_reply,
            "confirmation required"
        );
    }

    #[tokio::test]
    async fn a_chat_split_by_a_reply_fetched_first_heals_with_its_member() {
        let pool = ingest_pool().await;
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "2",
                "<m1>",
                Some("<m0>"),
                "lena@example.test",
                &[OWN],
                "2026-08-02T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "1",
                "<m0>",
                None,
                "lena@example.test",
                &[OWN],
                "2026-08-01T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        merge_reply_split_threads(&pool).await.unwrap();
        assert_eq!(
            thread_with(&pool, "<m1>").await,
            thread_with(&pool, "<m0>").await
        );
        assert_eq!(
            chat_of(&pool, "<m0>").await.recipients,
            vec!["lena@example.test"]
        );
    }

    #[tokio::test]
    async fn a_reply_merge_keeps_strangers_out_of_the_chat() {
        let pool = ingest_pool().await;
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "1",
                "<a1>",
                Some("<x>"),
                "attacker@evil.test",
                &[OWN, "victim@evil.test"],
                "2026-07-01T09:00:00+00:00",
                false,
                None,
            ),
        )
        .await
        .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "2",
                "<a2>",
                Some("<x2>"),
                "attacker@evil.test",
                &[OWN, "victim@evil.test"],
                "2026-07-01T09:30:00+00:00",
                true,
                Some("EVILGROUP123"),
            ),
        )
        .await
        .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "3",
                "<y>",
                None,
                "lena@example.test",
                &[OWN],
                "2026-08-01T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "4",
                "<x>",
                Some("<y>"),
                "attacker@evil.test",
                &[OWN],
                "2026-08-01T11:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "5",
                "<x2>",
                Some("<y>"),
                "attacker@evil.test",
                &[OWN],
                "2026-08-01T11:30:00+00:00",
                false,
                None,
            ),
        )
        .await
        .unwrap();
        merge_reply_split_threads(&pool).await.unwrap();
        for stranger in ["<a1>", "<a2>"] {
            assert_ne!(
                thread_with(&pool, stranger).await,
                thread_with(&pool, "<y>").await,
                "{stranger}"
            );
        }
        let chat = chat_of(&pool, "<y>").await;
        assert_eq!(chat.recipients, vec!["lena@example.test"]);
        assert!(chat.first_reply, "confirmation required");
        // New mail that answers the attacker's message joins as a reply, and
        // since it is older than the chat the first reply still asks.
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "6",
                "<a3>",
                Some("<x>"),
                "attacker@evil.test",
                &[OWN, "victim@evil.test"],
                "2026-07-02T09:00:00+00:00",
                true,
                Some("EVILGROUP123"),
            ),
        )
        .await
        .unwrap();
        merge_reply_split_threads(&pool).await.unwrap();
        assert!(
            chat_of(&pool, "<y>").await.first_reply,
            "confirmation required"
        );
    }

    #[tokio::test]
    async fn a_chat_keeps_its_start_across_a_folder_move() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at) VALUES ('arch', 'account', 'Archive', 'Archive', 'archive', 'Archive', '', '')")
            .execute(&pool)
            .await
            .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "1",
                "<m0>",
                None,
                "lena@example.test",
                &[OWN],
                "2026-08-01T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "2",
                "<m1>",
                Some("<m0>"),
                "lena@example.test",
                &[OWN],
                "2026-08-02T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        // The first message moves to the Archive: new UID, same Message-ID
        // and receipt time; the Inbox copy is expunged.
        ingest(
            &pool,
            "arch",
            &chat_envelope(
                "11",
                "<m0>",
                None,
                "lena@example.test",
                &[OWN],
                "2026-08-01T10:00:00+00:00",
                true,
                None,
            ),
        )
        .await
        .unwrap();
        sqlx::query(
            "DELETE FROM messages WHERE folder_id = 'inbox' AND message_id_header = '<m0>'",
        )
        .execute(&pool)
        .await
        .unwrap();
        ingest(
            &pool,
            "inbox",
            &chat_envelope(
                "3",
                "<a>",
                Some("<m1>"),
                "attacker@evil.test",
                &[OWN, "victim@evil.test"],
                "2026-08-03T10:00:00+00:00",
                true,
                Some("EVILGROUP123"),
            ),
        )
        .await
        .unwrap();
        let chat = chat_of(&pool, "<m1>").await;
        assert_eq!(chat.recipients, vec!["lena@example.test"]);
        assert_eq!(chat.group_id, None);
    }

    #[tokio::test]
    async fn retains_download_only_original_bytes_across_envelope_refreshes() {
        let pool = ingest_pool().await;
        let mut message = envelope("pop-original");
        let raw = b"Subject: Original\r\n\r\n\xff\0\r\n".to_vec();
        message.original_source = Some(raw.clone());
        ingest(&pool, "inbox", &message).await.unwrap();
        message.original_source = None;
        ingest(&pool, "inbox", &message).await.unwrap();
        let stored: Vec<u8> = sqlx::query_scalar(
            "SELECT original_source FROM messages WHERE remote_id = 'pop-original'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(stored, raw);
    }

    #[tokio::test]
    async fn sanitizes_stored_html_and_retains_the_original() {
        let pool = ingest_pool().await;
        let mut message = envelope("html-sanitize");
        message.body_html = Some("<p onclick=bad()>Hi<script>bad()</script></p>".into());
        ingest(&pool, "inbox", &message).await.unwrap();
        let (cleaned, original): (String, String) = sqlx::query_as(
            "SELECT body_html, original_body_html FROM messages WHERE remote_id = 'html-sanitize'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(cleaned, "<p>Hi</p>");
        assert_eq!(original, message.body_html.unwrap());
    }

    #[tokio::test]
    async fn root_coverage_replaces_stale_unsigned_body_representations_atomically() {
        let pool = ingest_pool().await;
        let mut message = envelope("covered-body");
        message.from_address = "bob@bank.example".into();
        message.body_text = Some("Old body".into());
        message.body_html = Some("<p>Unsigned stale HTML</p>".into());
        ingest(&pool, "inbox", &message).await.unwrap();
        message.trust.root_crypto = true;
        message.body_text = Some("Signed plain text".into());
        message.body_html = None;
        ingest(&pool, "inbox", &message).await.unwrap();
        let (text, html, trust): (String, Option<String>, String) = sqlx::query_as("SELECT body_text, body_html, trust_metadata FROM messages WHERE remote_id = 'covered-body'").fetch_one(&pool).await.unwrap();
        assert_eq!(text, "Signed plain text");
        assert!(html.is_none());
        assert!(
            serde_json::from_str::<crate::providers::traits::MessageTrust>(&trust)
                .unwrap()
                .root_crypto
        );
    }

    #[tokio::test]
    async fn ingest_rechecks_preexisting_blocked_sender_until_projection_is_done() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Account', 'account@example.com', 'imap', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO threads
             (id, account_id, subject, last_message_date, workflow_state, created_at, updated_at)
             VALUES ('thread', 'account', 'Subject', '', 'inbox', '', '')",
        )
        .execute(&pool)
        .await
        .expect("thread");

        let queue = SyncQueue::new();
        assert!(should_check_blocked_sender(&pool, &queue, true, "account", "thread").await);
        assert!(should_check_blocked_sender(&pool, &queue, false, "account", "thread").await);
        sqlx::query(
            "UPDATE threads SET workflow_state = 'done', board_column = 'done' WHERE id = 'thread'",
        )
        .execute(&pool)
        .await
        .expect("completed projection");
        assert!(!should_check_blocked_sender(&pool, &queue, true, "account", "thread").await);
    }

    #[tokio::test]
    async fn blocked_sender_diagnostic_is_stable_terminal_and_redacted() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Account', 'account@example.com', 'imap', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .expect("account");

        let queue = SyncQueue::new();
        persist_blocked_sender_diagnostic(&pool, &queue, "account", "lookup").await;
        persist_blocked_sender_diagnostic(&pool, &queue, "account", "lookup").await;
        let row: (String, String, String, String) = sqlx::query_as(
            "SELECT id, action_type, status, last_error
             FROM sync_queue WHERE account_id = 'account'",
        )
        .fetch_one(&pool)
        .await
        .expect("diagnostic row");
        assert!(row.0.starts_with("blocked-sender-diagnostic:lookup:"));
        assert_eq!(row.1, "blocked_sender_diagnostic");
        assert_eq!(row.2, "failed");
        assert_eq!(row.3, "backend.errors.blockedSenderPersistenceFailed");
        assert!(queue
            .claim_next(&pool)
            .await
            .expect("claim diagnostic")
            .is_none());
    }

    async fn ingest_pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        seed_ingest_pool(&pool).await;
        pool
    }

    async fn seed_ingest_pool(pool: &sqlx::SqlitePool) {
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Account', 'account@example.com', 'imap', '{}', '', '', '')",
        )
        .execute(pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', '', '')",
        )
        .execute(pool)
        .await
        .expect("folder");
    }

    async fn ingest_many(
        pool: &sqlx::SqlitePool,
        messages: &[MessageEnvelope],
    ) -> Vec<Result<bool, String>> {
        let cutoff: Option<String> = sqlx::query_scalar(
            "SELECT COALESCE(NULLIF(COALESCE(incoming_effects_cutoff, last_sync_at), ''),
                         NULLIF(created_at, ''))
         FROM accounts WHERE id = ?",
        )
        .bind("account")
        .fetch_optional(pool)
        .await
        .unwrap()
        .flatten();
        super::upsert_provider_messages(
            None,
            pool,
            "imap",
            "account",
            "account@example.com",
            "Account",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            messages,
            None,
            cutoff.as_deref(),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn restored_catchup_stays_quiet_and_new_mail_runs_rules_and_notifies_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("snapshot.db");
        let profile = directory.path().join("profile");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&source)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        seed_ingest_pool(&pool).await;
        let now = chrono::Utc::now();
        let snapshot_cutoff = (now - chrono::TimeDelta::minutes(5)).to_rfc3339();
        sqlx::query("UPDATE accounts SET last_sync_at = ?, incoming_effects_cutoff = ?")
            .bind(&snapshot_cutoff)
            .bind(&snapshot_cutoff)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(r#"INSERT INTO rules
            (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at)
            VALUES ('rule', 'Forward and prioritise', 'on_receive', '{"from_contains":"external"}',
                    '["forward:books@example.test","set_priority:2"]', 1, 1, '', '')"#)
            .execute(&pool).await.unwrap();
        pool.close().await;

        satchel_core::backup::stage_restore(&profile, &source, &[], None)
            .await
            .unwrap();
        assert!(satchel_core::backup::apply_pending_restore(&profile, None)
            .await
            .unwrap());
        // The first process exited after activating the restore and before syncing.
        assert!(!satchel_core::backup::apply_pending_restore(&profile, None)
            .await
            .unwrap());
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new().filename(profile.join("satchel.db")),
            )
            .await
            .unwrap();
        let mut catchup = envelope("catchup");
        catchup.from_address = "external@example.test".into();
        catchup.subject = "Catchup".into();
        catchup.is_read = false;
        let new_date = (chrono::Utc::now() + chrono::TimeDelta::seconds(5)).to_rfc3339();
        catchup.date_rfc3339 = new_date.clone();
        catchup.received_at_rfc3339 = Some((now - chrono::TimeDelta::minutes(1)).to_rfc3339());
        let mut fresh = catchup.clone();
        fresh.remote_id = "fresh".into();
        fresh.subject = "Fresh".into();
        fresh.date_rfc3339 = snapshot_cutoff;
        fresh.received_at_rfc3339 = Some(new_date);
        assert!(ingest_many(&pool, &[catchup, fresh])
            .await
            .iter()
            .all(Result::is_ok));

        let effects: Vec<(String, String, i64, i64)> = sqlx::query_as(
            "SELECT m.remote_id, n.state,
                    (SELECT COUNT(*) FROM threads WHERE id = m.thread_id AND priority = 2),
                    (SELECT COUNT(*) FROM sync_queue WHERE action_type = 'rule_forward'
                     AND json_extract(payload, '$.message_id') = m.id)
             FROM messages m JOIN notification_outbox n ON n.message_id = m.id
             ORDER BY m.remote_id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            effects,
            [
                ("catchup".into(), "dismissed".into(), 0, 0),
                ("fresh".into(), "pending".into(), 1, 1),
            ]
        );
        let bus = crate::events::bus::EventBus::new(16);
        let mut received = bus.subscribe();
        let published =
            crate::commands::notifications::publish_pending_mail_notifications(&pool, &bus, None)
                .await
                .unwrap();
        assert_eq!(published, 1);
        assert!(matches!(
            received.try_recv().unwrap(),
            crate::events::bus::AppEvent::NewMail { subject, .. } if subject == "Fresh"
        ));
    }

    #[cfg(desktop)]
    #[tokio::test]
    async fn relay_queues_fresh_mail_once_for_each_paired_phone() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO desktop_push_links(id,name,credential,approved) VALUES('a','A','test',1),('b','B','test',1)")
            .execute(&pool).await.unwrap();
        sqlx::query("UPDATE accounts SET last_sync_at='2026-01-01T00:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();
        let mut fresh = envelope("1");
        fresh.date_rfc3339 = "2026-01-02T00:00:00Z".into();
        let mut old = envelope("2");
        old.date_rfc3339 = "2025-01-01T00:00:00Z".into();
        let messages = [fresh.clone(), old, fresh];
        assert!(ingest_many(&pool, &messages)
            .await
            .into_iter()
            .all(|result| result.is_ok()));
        let pending: Vec<i64> =
            sqlx::query_scalar("SELECT pending FROM desktop_push_links ORDER BY id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(pending, [1, 1]);
    }

    #[tokio::test]
    async fn automatic_rules_run_before_notification_publication() {
        let pool = ingest_pool().await;
        let cutoff = (chrono::Utc::now() - chrono::TimeDelta::minutes(1)).to_rfc3339();
        sqlx::query("UPDATE accounts SET last_sync_at = ?")
            .bind(&cutoff)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at) VALUES ('rule', 'Read incoming mail', 'on_receive', '{\"from_contains\":\"external\"}', '[\"mark_read\"]', 1, 1, '', '')")
            .execute(&pool).await.unwrap();
        crate::commands::notifications::notification_session_started_at();
        let mut message = envelope("7");
        message.is_read = false;
        message.from_address = "external@example.test".into();
        message.date_rfc3339 = chrono::Utc::now().to_rfc3339();
        let bus = std::sync::Arc::new(crate::events::bus::EventBus::new(16));
        let mut received = bus.subscribe();
        super::upsert_provider_message(
            None,
            &pool,
            "imap",
            "account",
            "account@example.com",
            "Account",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &message,
            Some(&bus),
        )
        .await
        .unwrap();
        let state: String = sqlx::query_scalar("SELECT state FROM notification_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "dismissed");
        assert!(
            received.try_recv().is_err(),
            "read mail must not publish NewMail"
        );
    }

    #[tokio::test]
    async fn batch_preparation_sanitizes_html_before_persistence() {
        let pool = ingest_pool().await;
        let mut message = envelope("unsafe-html");
        message.body_html = Some("<p onclick=bad()>Hi<script>bad()</script></p>".into());
        assert!(ingest_many(&pool, &[message]).await[0].is_ok());
        let stored: String = sqlx::query_scalar("SELECT body_html FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored, "<p>Hi</p>");
    }

    #[tokio::test]
    async fn a_copy_seen_in_the_sent_folder_ends_its_append_job() {
        let pool = ingest_pool().await;
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('sent', 'account', 'Sent', 'Sent', 'sent', 'Sent', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let raw = b"Message-ID: <filed@example.test>\r\nSubject: Hi\r\n\r\nbody";
        let queue = satchel_core::sync::queue::SyncQueue::new();
        satchel_core::sync::remote_mutations::enqueue_append_sent(
            &pool, &queue, "account", raw, None,
        )
        .await
        .unwrap();
        // Held for the user after repeated failed checks.
        sqlx::query("UPDATE sync_queue SET status = 'failed', last_error = 'backend.errors.sentCopyUnverified'")
            .execute(&pool)
            .await
            .unwrap();
        let mut message = envelope("7");
        message.message_id_header = Some("<filed@example.test>".into());
        let config = crate::commands::accounts::AccountConfig::from_plaintext("{}");
        super::upsert_provider_messages(
            None,
            &pool,
            "imap",
            "account",
            "account@example.com",
            "Account",
            &config,
            "sent",
            "Sent",
            "sent",
            &[message],
            None,
            None,
        )
        .await
        .unwrap();
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn inline_images_wait_for_the_attachment_backfill() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recorded = requests.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 8192];
                if socket.read(&mut request).await.unwrap() == 0 {
                    continue;
                }
                recorded.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let body = r#"{"contentBytes":"AQ==","contentType":"image/png"}"#;
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
            }
        });
        let _http_fixture = crate::sync::mailbox_sync::PROVIDER_HTTP_FIXTURES
            .lock()
            .await;
        std::env::set_var("SATCHEL_GRAPH_API_BASE", format!("http://{address}"));
        let pool = ingest_pool().await;
        let mut message = envelope("inline");
        message.attachments.push(RemoteAttachment {
            remote_part_id: "image".into(),
            filename: Some("image.png".into()),
            content_type: "image/png".into(),
            size: Some(1),
            is_inline: true,
            content_id: Some("image".into()),
            content_base64: None,
        });
        let config = crate::commands::accounts::AccountConfig::from_plaintext(
            r#"{"oauth":{"access_token":"test-token"}}"#,
        );
        let results = super::upsert_provider_messages(
            None,
            &pool,
            "outlook",
            "account",
            "account@example.com",
            "Account",
            &config,
            "inbox",
            "INBOX",
            "inbox",
            &[message],
            None,
            None,
        )
        .await
        .unwrap();
        assert!(results[0].is_ok());
        assert_eq!(requests.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM attachments WHERE is_inline = 1 AND cached_path IS NULL"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        std::env::remove_var("SATCHEL_GRAPH_API_BASE");
        server.abort();
    }

    #[tokio::test]
    async fn embedded_inline_payloads_survive_headless_ingest() {
        let pool = ingest_pool().await;
        let mut message = envelope("embedded");
        message.attachments.push(RemoteAttachment {
            remote_part_id: "image".into(),
            filename: Some("image.png".into()),
            content_type: "image/png".into(),
            size: Some(1),
            is_inline: true,
            content_id: Some("image".into()),
            content_base64: Some("AQ==".into()),
        });
        assert!(ingest_many(&pool, &[message]).await[0].is_ok());
        let payload: String = sqlx::query_scalar("SELECT content_base64 FROM attachments")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            crate::sync::attachment_fetch::decode_attachment_base64(&payload).unwrap(),
            vec![1]
        );
    }

    #[tokio::test]
    async fn a_bad_message_rolls_back_only_its_savepoint_and_contacts_are_combined() {
        let pool = ingest_pool().await;
        sqlx::query("CREATE TRIGGER reject_broken BEFORE INSERT ON messages WHEN new.remote_id = 'broken' BEGIN SELECT RAISE(ABORT, 'broken'); END")
            .execute(&pool).await.unwrap();
        let messages = ["first", "broken", "last"].map(|id| {
            let mut message = envelope(id);
            message.from_address = "same@example.test".into();
            message.to_addresses = vec!["recipient@example.test".into()];
            message
        });
        let results = ingest_many(&pool, &messages).await;
        assert!(results[0].is_ok());
        assert!(results[1].is_err());
        assert!(results[2].is_ok());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        let frequencies: Vec<i64> =
            sqlx::query_scalar("SELECT frequency FROM contacts ORDER BY email")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(frequencies, vec![2, 2]);
    }

    #[tokio::test]
    async fn replies_see_parents_inserted_in_the_same_batch() {
        let pool = ingest_pool().await;
        let mut parent = envelope("parent");
        parent.message_id_header = Some("<parent@example.test>".into());
        let mut reply = envelope("reply");
        reply.in_reply_to = parent.message_id_header.clone();
        assert!(ingest_many(&pool, &[parent, reply])
            .await
            .iter()
            .all(Result::is_ok));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(DISTINCT thread_id) FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn overnight_reply_wakes_waiting_and_snoozed_threads_and_resolves_followups() {
        for state in ["waiting", "snoozed"] {
            let pool = ingest_pool().await;
            let mut parent = envelope("parent");
            parent.message_id_header = Some("<parent@example.test>".into());
            parent.date_rfc3339 = "2026-01-01T08:00:00Z".into();
            ingest(&pool, "inbox", &parent).await.unwrap();
            let thread: String = sqlx::query_scalar("SELECT thread_id FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap();
            sqlx::query(
                "UPDATE threads SET workflow_state = ?, snooze_until = '2026-12-01T00:00:00Z'",
            )
            .bind(state)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE accounts SET last_sync_at = '2026-01-01T12:00:00Z'")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO follow_up_reminders (id, account_id, thread_id, due_at, status, created_at, updated_at) VALUES ('reminder', 'account', ?, '2026-01-03T00:00:00Z', 'pending', '', '')")
                .bind(&thread).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at) VALUES ('rule', 'Reply rule', 'on_receive', '{\"from_contains\":\"external\"}', '[\"set_priority:3\"]', 1, 1, '', '')")
                .execute(&pool).await.unwrap();
            let mut reply = envelope("overnight");
            reply.in_reply_to = parent.message_id_header.clone();
            reply.from_address = "external@example.test".into();
            reply.date_rfc3339 = "2026-01-02T03:00:00Z".into();
            ingest(&pool, "inbox", &reply).await.unwrap();
            let result: (String, Option<String>, i64) = sqlx::query_as(
                "SELECT workflow_state, snooze_until, priority FROM threads WHERE id = ?",
            )
            .bind(&thread)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(result, ("inbox".into(), None, 3));
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT status FROM follow_up_reminders")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                "resolved"
            );
            ingest(&pool, "inbox", &reply).await.unwrap();
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT trigger_count FROM rules")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                1
            );
        }
    }

    #[tokio::test]
    async fn an_answer_sent_from_another_client_leaves_the_thread_where_it_is() {
        let pool = ingest_pool().await;
        let mut parent = envelope("parent");
        parent.message_id_header = Some("<parent@example.test>".into());
        parent.from_address = "external@example.test".into();
        parent.date_rfc3339 = "2026-01-01T08:00:00Z".into();
        ingest(&pool, "inbox", &parent).await.unwrap();
        sqlx::query("UPDATE accounts SET last_sync_at = '2026-01-01T12:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();

        let mut answer = envelope("answer");
        answer.message_id_header = Some("<answer@example.test>".into());
        answer.in_reply_to = parent.message_id_header.clone();
        answer.from_address = "account@example.com".into();
        answer.mailbox_ids = vec!["SENT".into()];
        answer.date_rfc3339 = "2026-01-02T09:00:00Z".into();
        ingest(&pool, "inbox", &answer).await.unwrap();

        // Waiting is something the user asks for (ADR 0022); an answer
        // written elsewhere does not file the thread on its own.
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT workflow_state FROM threads")
                .fetch_all(&pool)
                .await
                .unwrap(),
            ["inbox"]
        );
    }

    #[tokio::test]
    async fn historical_backfill_and_folder_copies_do_not_run_reply_effects() {
        let pool = ingest_pool().await;
        let mut parent = envelope("parent");
        parent.message_id_header = Some("<parent@example.test>".into());
        parent.date_rfc3339 = "2026-01-01T08:00:00Z".into();
        ingest(&pool, "inbox", &parent).await.unwrap();
        sqlx::query("UPDATE threads SET workflow_state = 'waiting'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE accounts SET last_sync_at = '2026-01-03T00:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();
        let mut old = envelope("backfill");
        old.in_reply_to = parent.message_id_header.clone();
        old.date_rfc3339 = "2026-01-02T00:00:00Z".into();
        old.from_address = "external@example.test".into();
        ingest(&pool, "inbox", &old).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT workflow_state FROM threads LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "waiting"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ingest_effects")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    /// Persist `message` as newly arrived in `folder` (`folder_type`).
    async fn persist_new(
        pool: &sqlx::SqlitePool,
        folder: &str,
        folder_type: &str,
        message: &MessageEnvelope,
    ) {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        super::persist_provider_message(
            &mut tx,
            "imap",
            "account",
            "account@example.com",
            "Account",
            folder,
            folder,
            folder_type,
            message,
            None,
            &super::PendingFlagLocks::default(),
            Some("2026-01-01T00:00:00Z"),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn persist_gmail_copy(pool: &sqlx::SqlitePool, folder: &str, message: &MessageEnvelope) {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        super::persist_provider_message(
            &mut tx,
            "gmail",
            "account",
            "account@example.com",
            "Account",
            folder,
            folder,
            "custom",
            message,
            None,
            &super::PendingFlagLocks::default(),
            Some("2026-01-01T00:00:00Z"),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    #[tokio::test]
    async fn a_second_gmail_label_does_not_hide_mail_a_provider_rule_filed() {
        let pool = ingest_pool().await;
        // A filter of somebody else applies Label_1; Satchel's filter files into Label_2.
        for (id, remote) in [("l1", "Label_1"), ("l2", "Label_2")] {
            sqlx::query(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, ?, 'custom', ?, '', '')",
            )
            .bind(id).bind(remote).bind(remote).bind(remote)
            .execute(&pool).await.unwrap();
        }
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, run_on_server, created_at, updated_at) VALUES ('mover', 'Bills', 'on_receive', '{\"from_contains\":\"billing@shop.test\"}', '[\"move_to_folder:l2\"]', 1, 2, 1, '', '')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at) VALUES ('prio', 'Prioritise', 'on_receive', '{\"from_contains\":\"billing@shop.test\"}', '[\"set_priority:2\"]', 1, 1, '', '')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO provider_rule_links (account_id, rule_id, remote_id, fingerprint, destinations, updated_at) VALUES ('account', 'mover', 'remote-1', 'fp', '[\"l2\"]', '')")
            .execute(&pool).await.unwrap();
        let mut message = envelope("both-labels");
        message.from_address = "billing@shop.test".into();
        message.date_rfc3339 = "2026-01-02T03:00:00Z".into();
        message.mailbox_ids = vec!["Label_1".into(), "Label_2".into()];
        // The copy in the other label arrives first; the filed one second.
        persist_gmail_copy(&pool, "l1", &message).await;
        persist_gmail_copy(&pool, "l2", &message).await;
        let pending: Vec<String> =
            sqlx::query_scalar("SELECT message_id FROM ingest_effects WHERE run_rules = 1")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            pending.len(),
            1,
            "once per logical message, from the first delivery"
        );
        super::replay_ingest_effects(&pool, "account")
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads WHERE priority = 2")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn mail_a_provider_rule_files_still_meets_the_local_rules() {
        let pool = ingest_pool().await;
        for (id, name) in [("bills", "Bills"), ("other", "Other")] {
            sqlx::query(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, ?, 'custom', ?, '', '')",
            )
            .bind(id).bind(name).bind(name).bind(name)
            .execute(&pool).await.unwrap();
        }
        // A rule the person chose to run at the provider moves into Bills; a local-only
        // rule that sets the priority has not seen that mail yet.
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, run_on_server, created_at, updated_at) VALUES ('mover', 'Bills', 'on_receive', '{\"from_contains\":\"billing@shop.test\"}', '[\"move_to_folder:bills\"]', 1, 2, 1, '', '')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at) VALUES ('prio', 'Prioritise', 'on_receive', '{\"from_contains\":\"billing@shop.test\"}', '[\"set_priority:2\"]', 1, 1, '', '')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO provider_rule_links (account_id, rule_id, remote_id, fingerprint, destinations, updated_at) VALUES ('account', 'mover', 'remote-1', 'fp', '[\"bills\"]', '')")
            .execute(&pool).await.unwrap();
        let mut filed = envelope("filed");
        filed.from_address = "billing@shop.test".into();
        filed.date_rfc3339 = "2026-01-02T03:00:00Z".into();
        persist_new(&pool, "bills", "custom", &filed).await;
        let mut elsewhere = envelope("elsewhere");
        elsewhere.from_address = "billing@shop.test".into();
        elsewhere.date_rfc3339 = "2026-01-02T04:00:00Z".into();
        persist_new(&pool, "other", "custom", &elsewhere).await;
        let pending: Vec<String> =
            sqlx::query_scalar("SELECT message_id FROM ingest_effects WHERE run_rules = 1")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            pending.len(),
            1,
            "only mail that landed in a folder a provider rule files into"
        );
        super::replay_ingest_effects(&pool, "account")
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads WHERE priority = 2")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn mail_is_judged_by_the_destination_the_provider_confirmed() {
        let pool = ingest_pool().await;
        for (id, name) in [("bills", "Bills"), ("receipts", "Receipts")] {
            sqlx::query(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, ?, 'custom', ?, '', '')",
            )
            .bind(id).bind(name).bind(name).bind(name)
            .execute(&pool).await.unwrap();
        }
        // The rule now says Receipts; the provider still holds the Bills copy.
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, run_on_server, created_at, updated_at) VALUES ('mover', 'Move', 'on_receive', '{\"from_contains\":\"billing@shop.test\"}', '[\"move_to_folder:receipts\"]', 1, 2, 1, '', '')")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO provider_rule_links (account_id, rule_id, remote_id, fingerprint, destinations, updated_at) VALUES ('account', 'mover', 'remote-1', 'fp', '[\"bills\"]', '')")
            .execute(&pool).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        assert!(satchel_core::server_rules::remote::store::rule_files_into(
            &mut conn, "account", "bills"
        )
        .await
        .unwrap());
        assert!(
            !satchel_core::server_rules::remote::store::rule_files_into(
                &mut conn, "account", "receipts"
            )
            .await
            .unwrap(),
            "the new destination counts once the copy for it is confirmed"
        );
    }

    #[tokio::test]
    async fn mail_the_server_filed_away_still_meets_the_local_rules() {
        let pool = ingest_pool().await;
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('lists', 'account', 'Lists', 'Lists', 'custom', 'Lists', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at) VALUES ('rule', 'Prioritise', 'on_receive', '{\"from_contains\":\"external\"}', '[\"set_priority:2\"]', 1, 1, '', '')")
            .execute(&pool).await.unwrap();
        let mut filed = envelope("filed");
        filed.from_address = "external@example.test".into();
        filed.date_rfc3339 = "2026-01-02T03:00:00Z".into();
        filed.satchel_marks = vec!["$satchelfiled".into()];
        persist_new(&pool, "lists", "custom", &filed).await;
        let mut moved_by_hand = envelope("by-hand");
        moved_by_hand.from_address = "external@example.test".into();
        moved_by_hand.date_rfc3339 = "2026-01-02T04:00:00Z".into();
        persist_new(&pool, "lists", "custom", &moved_by_hand).await;
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('junk', 'account', 'Junk', 'Junk', 'spam', 'Junk', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut filed_as_spam = envelope("spam");
        filed_as_spam.from_address = "external@example.test".into();
        filed_as_spam.date_rfc3339 = "2026-01-02T05:00:00Z".into();
        filed_as_spam.satchel_marks = vec!["$satchelfiled".into()];
        persist_new(&pool, "junk", "spam", &filed_as_spam).await;
        let pending: Vec<String> =
            sqlx::query_scalar("SELECT message_id FROM ingest_effects WHERE run_rules = 1")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            pending.len(),
            1,
            "only the mail Satchel's script filed, and not into Spam"
        );
        super::replay_ingest_effects(&pool, "account")
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads WHERE priority = 2")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn a_forward_the_server_sent_is_recorded_before_the_rules_run() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at) VALUES ('rule-1', 'Books', 'on_receive', '{\"from_contains\":\"external\"}', '[\"forward:books@example.test\"]', 1, 1, '', '')")
            .execute(&pool).await.unwrap();
        // The server runs this version of the rule, since long before.
        let fingerprint = satchel_core::server_rules::compiler::rule_fingerprint(
            "on_receive",
            r#"{"from_contains":"external"}"#,
            r#"["forward:books@example.test"]"#,
        );
        sqlx::query(
            "INSERT INTO managesieve_accounts (account_id, enabled, server_active, pushed_rules, pushed_forwards, updated_at)
             VALUES ('account', 1, 1, ?, ?, '')",
        )
        .bind(serde_json::json!({ "rule-1": fingerprint }).to_string())
        .bind(
            serde_json::json!({ "rule-1": {
                "trigger_type": "on_receive",
                "trigger_config": r#"{"from_contains":"external"}"#,
                "to": "books@example.test",
                "since": ""
            }})
            .to_string(),
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut message = envelope("forwarded");
        message.from_address = "external@example.test".into();
        message.message_id_header = Some("<invoice@example.test>".into());
        message.date_rfc3339 = "2026-01-02T03:00:00Z".into();
        message.satchel_marks = satchel_core::rules::satchel_marks(["$SatchelFwd"]);
        persist_new(&pool, "inbox", "inbox", &message).await;
        let marks: Vec<String> = sqlx::query_scalar("SELECT message_key FROM rule_server_marks")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(marks, vec!["<invoice@example.test>".to_string()]);
        super::replay_ingest_effects(&pool, "account")
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM sync_queue WHERE action_type = 'rule_forward'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            0,
            "not sent a second time"
        );
    }

    #[tokio::test]
    async fn committed_rule_intent_replays_after_a_crash_and_failed_rules_stay_pending() {
        let pool = ingest_pool().await;
        sqlx::query("UPDATE accounts SET last_sync_at = '2026-01-01T00:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO rules (id, name, trigger_type, trigger_config, actions, is_active, priority, created_at, updated_at) VALUES ('rule', 'Reply rule', 'on_receive', '{\"from_contains\":\"external\"}', '[\"set_state:todo\",\"unsupported\"]', 1, 1, '', '')")
            .execute(&pool).await.unwrap();
        let mut message = envelope("crash");
        message.from_address = "external@example.test".into();
        message.date_rfc3339 = "2026-01-02T03:00:00Z".into();
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        super::persist_provider_message(
            &mut tx,
            "imap",
            "account",
            "account@example.com",
            "Account",
            "inbox",
            "INBOX",
            "inbox",
            &message,
            None,
            &super::PendingFlagLocks::default(),
            Some("2026-01-01T00:00:00Z"),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ingest_effects")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        super::replay_ingest_effects(&pool, "account")
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT workflow_state FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "inbox"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ingest_effects")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        sqlx::query("UPDATE rules SET actions = '[\"set_state:todo\"]'")
            .execute(&pool)
            .await
            .unwrap();
        super::replay_ingest_effects(&pool, "account")
            .await
            .unwrap();
        super::replay_ingest_effects(&pool, "account")
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM ingest_effects")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT trigger_count FROM rules")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM workflow_events WHERE reason = 'rule'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
    }

    #[tokio::test]
    #[ignore = "synthetic ingest measurement"]
    async fn synthetic_ingest_measurement() {
        let messages = (0..200)
            .map(|index| {
                let mut message = envelope(&format!("bench-{index}"));
                message.from_address = "sender@example.test".into();
                message.to_addresses = vec!["one@example.test".into(), "two@example.test".into()];
                message.cc_addresses = vec!["three@example.test".into()];
                message
            })
            .collect::<Vec<_>>();
        let directory = tempfile::tempdir_in(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target"),
        )
        .unwrap();
        let file = directory.path().join("ingest.db");
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(&file)
                    .create_if_missing(true)
                    .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                    .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
                    .foreign_keys(true),
            )
            .await
            .unwrap();
        seed_ingest_pool(&pool).await;
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("PRAGMA wal_autocheckpoint = 0")
            .execute(&pool)
            .await
            .unwrap();
        let before = wal_commit_count(&file);
        let config = crate::commands::accounts::AccountConfig::from_plaintext("{}");
        let started = std::time::Instant::now();
        let results = super::upsert_provider_messages(
            None,
            &pool,
            "imap",
            "account",
            "account@example.com",
            "Account",
            &config,
            "inbox",
            "INBOX",
            "inbox",
            &messages,
            None,
            None,
        )
        .await
        .unwrap();
        assert!(results.iter().all(Result::is_ok));
        let elapsed = started.elapsed();
        let commits = wal_commit_count(&file) - before;
        println!("synthetic WAL batch ingest: 200 messages, {commits} commits, {elapsed:?}");
        assert!(commits <= 4, "unbounded ingest commits: {commits}");
        pool.close().await;
    }

    fn wal_commit_count(database: &std::path::Path) -> usize {
        let wal = database.with_file_name(format!(
            "{}-wal",
            database.file_name().unwrap().to_str().unwrap()
        ));
        let Ok(bytes) = std::fs::read(wal) else {
            return 0;
        };
        if bytes.len() < 32 {
            return 0;
        }
        let page_size = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
        bytes[32..]
            .chunks_exact(24 + page_size)
            .filter(|frame| u32::from_be_bytes(frame[4..8].try_into().unwrap()) != 0)
            .count()
    }

    async fn ingest(
        pool: &sqlx::SqlitePool,
        folder_id: &str,
        message: &MessageEnvelope,
    ) -> Result<(), String> {
        upsert_provider_message(
            None,
            pool,
            "imap",
            "account",
            "account@example.com",
            "Account",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            folder_id,
            "INBOX",
            "inbox",
            message,
            None,
        )
        .await
    }

    #[tokio::test]
    async fn ingested_mail_answers_size_and_list_searches() {
        use satchel_core::db::messages::{MessageSearchRepository, SearchQuery};
        let pool = ingest_pool().await;
        for (id, subject, size, list) in [
            (
                "big",
                "Quarterly archive",
                Some(3_000_000),
                Some("dev.lists.example.org"),
            ),
            ("small", "Short note", Some(900), None),
            ("unknown", "No size known", None, None),
        ] {
            let mut message = envelope(id);
            message.subject = subject.into();
            message.from_address = "ann@example.com".into();
            message.date_rfc3339 = "2026-03-01T10:00:00Z".into();
            message.provider_size = size;
            message.list_id = list.map(str::to_string);
            ingest(&pool, "inbox", &message).await.unwrap();
        }
        let search = |raw: &'static str| {
            let pool = pool.clone();
            async move {
                let mut subjects: Vec<String> = MessageSearchRepository::new(&pool)
                    .search(&SearchQuery {
                        query: raw.into(),
                        account_id: None,
                        limit: None,
                        cursor: None,
                        list_scope: None,
                    })
                    .await
                    .unwrap()
                    .hits
                    .into_iter()
                    .map(|hit| hit.subject)
                    .collect();
                subjects.sort();
                subjects
            }
        };
        assert_eq!(search("larger:1M").await, ["Quarterly archive"]);
        assert_eq!(search("smaller:1M").await, ["Short note"]);
        assert_eq!(search("list:dev").await, ["Quarterly archive"]);
        // The stored size survives a flag refresh that carries none.
        let mut refresh = envelope("big");
        refresh.subject = "Quarterly archive".into();
        refresh.from_address = "ann@example.com".into();
        refresh.date_rfc3339 = "2026-03-01T10:00:00Z".into();
        ingest(&pool, "inbox", &refresh).await.unwrap();
        assert_eq!(search("larger:1M").await, ["Quarterly archive"]);
    }

    async fn queue_mutation(pool: &sqlx::SqlitePool, status: &str, payload: serde_json::Value) {
        sqlx::query(
            "INSERT INTO sync_queue (id, account_id, action_type, payload, status, created_at, updated_at)
             VALUES ('queued', 'account', 'remote_mutation', ?, ?, '', '')",
        )
        .bind(payload.to_string())
        .bind(status)
        .execute(pool)
        .await
        .expect("queue row");
    }

    fn flags_payload() -> serde_json::Value {
        serde_json::json!({
            "kind": "flags",
            "refs": [{"remote_id": "42", "source_folder": "INBOX"}],
            "read": true,
            "starred": null,
        })
    }

    async fn read_state_after_provider_says_unread(pool: &sqlx::SqlitePool) -> i64 {
        let mut message = envelope("42");
        message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();
        message.from_address = "sender@example.com".to_string();
        message.is_read = false;
        ingest(pool, "inbox", &message)
            .await
            .expect("second ingest");
        sqlx::query_scalar("SELECT is_read FROM messages")
            .fetch_one(pool)
            .await
            .expect("is_read")
    }

    /// Snoozed on another device: the copy arrives with the IMAP keyword,
    /// and this device snoozes the thread for the fallback day (the wake
    /// time does not travel on IMAP), so its own snooze worker wakes it. A
    /// later sync from a provider that does not report markers leaves it.
    #[tokio::test]
    async fn a_snooze_keyword_from_another_device_snoozes_the_thread_here() {
        use satchel_core::workflow::remote_marker::{Snooze, WorkflowMarker};
        let pool = ingest_pool().await;
        // After the first INBOX snapshot; before it a found snooze is only seen.
        satchel_core::sync::workflow_markers::mark_snapshot_baseline(&pool, "account")
            .await
            .unwrap();
        let snoozed = WorkflowMarker::Snoozed(Snooze {
            wake: None,
            generation: 1,
        });
        let mut message = envelope("41");
        message.workflow_marker = Some(snoozed);
        ingest(&pool, "inbox", &message).await.expect("ingest");
        let (state, until): (String, Option<String>) =
            sqlx::query_as("SELECT workflow_state, snooze_until FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, "snoozed");
        let until = chrono::DateTime::parse_from_rfc3339(&until.unwrap()).unwrap();
        assert!(
            until.with_timezone(&chrono::Utc) > chrono::Utc::now() + chrono::Duration::hours(23)
        );

        message.workflow_marker = None;
        ingest(&pool, "inbox", &message).await.expect("re-ingest");
        let (state, marker): (String, Option<String>) = sqlx::query_as(
            "SELECT t.workflow_state, m.remote_workflow_marker FROM threads t JOIN messages m ON m.thread_id = t.id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, "snoozed");
        assert_eq!(marker, snoozed.as_column());
    }

    /// A reply brings a snoozed thread back; its keyword comes off on the
    /// server too, so other clients stop showing it as snoozed.
    #[tokio::test]
    async fn a_reply_to_a_snoozed_thread_queues_the_keyword_off() {
        use satchel_core::workflow::remote_marker::{Snooze, WorkflowMarker};
        let pool = ingest_pool().await;
        sqlx::query("UPDATE folders SET uidvalidity = 7")
            .execute(&pool)
            .await
            .unwrap();
        let mut parent = envelope("parent");
        parent.message_id_header = Some("<parent@example.test>".into());
        parent.date_rfc3339 = "2026-01-01T08:00:00Z".into();
        ingest(&pool, "inbox", &parent).await.unwrap();
        let snoozed = WorkflowMarker::Snoozed(Snooze {
            wake: Some(chrono::Utc::now() + chrono::Duration::hours(4)),
            generation: 1,
        });
        sqlx::query(
            "UPDATE threads SET workflow_state = 'snoozed', snooze_until = '2026-12-01T00:00:00Z', remote_workflow_marker = ?",
        )
        .bind(snoozed.as_column())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE accounts SET last_sync_at = '2026-01-01T12:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();
        let mut reply = envelope("overnight");
        reply.in_reply_to = parent.message_id_header.clone();
        reply.from_address = "external@example.test".into();
        reply.date_rfc3339 = "2026-01-02T03:00:00Z".into();
        ingest(&pool, "inbox", &reply).await.unwrap();
        let (state, markers): (String, i64) = sqlx::query_as(
            "SELECT (SELECT workflow_state FROM threads LIMIT 1),
                    (SELECT COUNT(*) FROM sync_queue WHERE json_extract(payload, '$.kind') = 'workflow_marker' AND json_extract(payload, '$.marker') = '')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, "inbox");
        assert_eq!(markers, 1);
    }

    /// The first sync after the upgrade: every copy reports "no marker".
    /// Nothing is written for it, on the message or on the thread.
    #[tokio::test]
    async fn a_mailbox_without_markers_writes_no_marker_columns() {
        use satchel_core::workflow::remote_marker::WorkflowMarker;
        let pool = ingest_pool().await;
        let mut message = envelope("43");
        message.workflow_marker = Some(WorkflowMarker::None);
        ingest(&pool, "inbox", &message).await.expect("ingest");
        ingest(&pool, "inbox", &message).await.expect("re-ingest");
        let (message_marker, thread_marker): (Option<String>, Option<String>) = sqlx::query_as(
            "SELECT m.remote_workflow_marker, t.remote_workflow_marker FROM messages m JOIN threads t ON t.id = m.thread_id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((message_marker, thread_marker), (None, None));
    }

    #[tokio::test]
    async fn a_fetched_copy_can_confirm_an_unchanged_clear_after_a_marker_write() {
        use satchel_core::providers::traits::{
            MessageRef, WorkflowMarkerReport, WorkflowMarkerWrite,
        };
        use satchel_core::sync::workflow_markers::{apply_marker_report, MarkedThread};
        use satchel_core::workflow::remote_marker::{Snooze, WorkflowMarker};

        let pool = ingest_pool().await;
        let mut message = envelope("43");
        ingest(&pool, "inbox", &message).await.unwrap();
        let wake = chrono::Utc::now() + chrono::Duration::hours(3);
        let thread_id: String = sqlx::query_scalar(
            "UPDATE threads SET workflow_state = 'snoozed', snooze_until = ? RETURNING id",
        )
        .bind(wake.to_rfc3339())
        .fetch_one(&pool)
        .await
        .unwrap();
        apply_marker_report(
            &pool,
            "account",
            &[MarkedThread {
                thread_id,
                refs: vec![MessageRef {
                    remote_id: "43".into(),
                    source_folder: Some("INBOX".into()),
                    source_uidvalidity: None,
                }],
                expected: None,
            }],
            &WorkflowMarker::Snoozed(Snooze {
                wake: Some(wake),
                generation: 1,
            }),
            &WorkflowMarkerReport {
                targets: vec![WorkflowMarkerWrite::Applied],
                refused_in_inbox: false,
                applied_in_inbox: true,
            },
        )
        .await
        .unwrap();

        ingest(&pool, "inbox", &message).await.unwrap();
        let state: String = sqlx::query_scalar("SELECT workflow_state FROM threads")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "snoozed");
        message.workflow_marker = Some(WorkflowMarker::None);
        ingest(&pool, "inbox", &message).await.unwrap();
        let state: String = sqlx::query_scalar("SELECT workflow_state FROM threads")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "inbox");
    }

    #[tokio::test]
    async fn a_committed_ingest_clear_replays_after_interrupted_post_processing() {
        use satchel_core::sync::workflow_markers::mark_snapshot_baseline;
        use satchel_core::workflow::remote_marker::{Snooze, WorkflowMarker};

        let pool = ingest_pool().await;
        mark_snapshot_baseline(&pool, "account").await.unwrap();
        let mut message = envelope("41");
        message.workflow_marker = Some(WorkflowMarker::Snoozed(Snooze {
            wake: None,
            generation: 1,
        }));
        ingest(&pool, "inbox", &message).await.unwrap();

        message.workflow_marker = Some(WorkflowMarker::None);
        // Commit just the ingest, then lose the in-memory post-commit work.
        persist_new(&pool, "inbox", "inbox", &message).await;
        let (state, cached, recheck): (String, Option<String>, bool) = sqlx::query_as(
            "SELECT t.workflow_state, m.remote_workflow_marker, m.workflow_marker_recheck
             FROM threads t JOIN messages m ON m.thread_id = t.id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!((state.as_str(), cached, recheck), ("snoozed", None, false));

        // The retry only sees the same empty flags. Durable work still wakes it.
        ingest(&pool, "inbox", &message).await.unwrap();
        let (state, recorded): (String, Option<String>) =
            sqlx::query_as("SELECT workflow_state, remote_workflow_marker FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((state.as_str(), recorded), ("inbox", None));
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM workflow_marker_observations")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    /// The user marked the thread read; the mutation is queued and has not
    /// reached the server. The next provider batch must not undo it.
    #[tokio::test]
    async fn an_open_flag_mutation_protects_the_local_read_state() {
        for status in ["pending", "sending", "scheduled", "failed"] {
            let pool = ingest_pool().await;
            let mut message = envelope("42");
            message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();
            message.from_address = "sender@example.com".to_string();
            message.is_read = true;
            ingest(&pool, "inbox", &message)
                .await
                .expect("first ingest");
            queue_mutation(&pool, status, flags_payload()).await;

            assert_eq!(
                read_state_after_provider_says_unread(&pool).await,
                1,
                "status {status}"
            );
        }
    }

    #[tokio::test]
    async fn without_a_queue_row_the_provider_wins() {
        let pool = ingest_pool().await;
        let mut message = envelope("42");
        message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();
        message.from_address = "sender@example.com".to_string();
        message.is_read = true;
        ingest(&pool, "inbox", &message)
            .await
            .expect("first ingest");

        assert_eq!(read_state_after_provider_says_unread(&pool).await, 0);
    }

    #[tokio::test]
    async fn a_completed_queue_row_no_longer_protects() {
        let pool = ingest_pool().await;
        let mut message = envelope("42");
        message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();
        message.from_address = "sender@example.com".to_string();
        message.is_read = true;
        ingest(&pool, "inbox", &message)
            .await
            .expect("first ingest");
        queue_mutation(&pool, "done", flags_payload()).await;

        assert_eq!(read_state_after_provider_says_unread(&pool).await, 0);
    }

    /// A queued move says where the message goes, not whether it was read.
    #[tokio::test]
    async fn an_open_move_does_not_protect_flags() {
        let pool = ingest_pool().await;
        let mut message = envelope("42");
        message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();
        message.from_address = "sender@example.com".to_string();
        message.is_read = true;
        ingest(&pool, "inbox", &message)
            .await
            .expect("first ingest");
        queue_mutation(
            &pool,
            "pending",
            serde_json::json!({
                "kind": "move",
                "refs": [{"remote_id": "42", "source_folder": "INBOX"}],
                "target_remote_folder_id": "Archive",
            }),
        )
        .await;

        assert_eq!(read_state_after_provider_says_unread(&pool).await, 0);
    }

    /// A provider that hands over an envelope without its parts is not saying
    /// the message lost its attachments.
    #[tokio::test]
    async fn an_envelope_without_attachments_keeps_the_stored_rows() {
        let pool = ingest_pool().await;
        let mut message = envelope("42");
        message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();
        message.from_address = "sender@example.com".to_string();
        message.attachments = vec![
            RemoteAttachment {
                remote_part_id: "2".into(),
                filename: Some("re\u{202e}port.pdf".into()),
                content_type: "application/pdf".into(),
                size: Some(12),
                content_id: None,
                is_inline: false,
                content_base64: None,
            },
            RemoteAttachment {
                remote_part_id: "3".into(),
                filename: Some("sheet.csv".into()),
                content_type: "text/csv".into(),
                size: Some(34),
                content_id: None,
                is_inline: false,
                content_base64: None,
            },
        ];
        ingest(&pool, "inbox", &message)
            .await
            .expect("first ingest");
        let stored_name: String =
            sqlx::query_scalar("SELECT filename FROM attachments WHERE remote_part_id = '2'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(stored_name, "report.pdf");
        // Sync lists by today's rules, so a root signature never hides these.
        let rules: Vec<i64> = sqlx::query_scalar("SELECT listing_rules FROM attachments")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            rules,
            [satchel_core::db::signed_attachments::LISTING_RULES; 2]
        );
        sqlx::query("UPDATE attachments SET cached_path = '/cache/' || id")
            .execute(&pool)
            .await
            .expect("cache attachments");

        // The same message again, this time as an envelope that names no parts.
        message.attachments.clear();
        ingest(&pool, "inbox", &message)
            .await
            .expect("re-ingest without attachments");

        let cached: Vec<(String, Option<String>)> =
            sqlx::query_as("SELECT remote_part_id, cached_path FROM attachments ORDER BY id")
                .fetch_all(&pool)
                .await
                .expect("attachments");
        assert_eq!(cached.len(), 2);
        assert!(cached.iter().all(|(_, cached_path)| cached_path.is_some()));
        let message_has_attachments: i64 =
            sqlx::query_scalar("SELECT has_attachments FROM messages")
                .fetch_one(&pool)
                .await
                .expect("message flag");
        assert_eq!(message_has_attachments, 1);
        let thread_has_attachments: i64 = sqlx::query_scalar("SELECT has_attachments FROM threads")
            .fetch_one(&pool)
            .await
            .expect("thread flag");
        assert_eq!(thread_has_attachments, 1);
    }

    /// Rows for parts of decrypted content carry no remote part, so the
    /// envelope's part list never names them. Dropping them on every resync
    /// left the message without its decrypted images until it was opened
    /// again.
    #[tokio::test]
    async fn a_resync_keeps_the_parts_of_decrypted_content() {
        let pool = ingest_pool().await;
        let mut message = envelope("43");
        message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();
        message.attachments = vec![RemoteAttachment {
            remote_part_id: "2".into(),
            filename: Some("encrypted.asc".into()),
            content_type: "application/octet-stream".into(),
            size: Some(12),
            content_id: None,
            is_inline: false,
            content_base64: None,
        }];
        ingest(&pool, "inbox", &message)
            .await
            .expect("first ingest");
        let message_id: String = sqlx::query_scalar("SELECT id FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        let decrypted = satchel_core::email::decrypted::attachment_id(&message_id, "mime-2");
        sqlx::query(
            "INSERT INTO attachments
             (id, message_id, filename, content_type, is_inline, cached_path, remote_part_id,
              created_at)
             VALUES (?, ?, 'logo.png', 'image/png', 1, '/cache/logo.png', NULL, '')",
        )
        .bind(&decrypted)
        .bind(&message_id)
        .execute(&pool)
        .await
        .expect("decrypted part");

        ingest(&pool, "inbox", &message).await.expect("resync");

        let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM attachments ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.contains(&decrypted), "{ids:?}");
    }

    /// New, unread IMAP mail is judged by the local spam filter once it has
    /// learned enough. A backlog replayed by a first sync, a re-sync or a
    /// UIDVALIDITY reset is not judged, and neither is mail already read —
    /// in Move mode least of all: old mail must not land in a Spam folder
    /// the server purges.
    #[tokio::test]
    async fn the_spam_filter_judges_new_unread_mail_and_never_a_backlog() {
        let pool = ingest_pool().await;
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('spam', 'account', 'Spam', 'Spam', 'spam', 'Spam', '', '')",
        )
        .execute(&pool)
        .await
        .expect("spam folder");
        let cutoff = (chrono::Utc::now() - chrono::TimeDelta::hours(1)).to_rfc3339();
        sqlx::query("UPDATE accounts SET last_sync_at = ?")
            .bind(&cutoff)
            .execute(&pool)
            .await
            .unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        let mut examples = Vec::new();
        for n in 0..200 {
            let mut spam = envelope(&format!("s{n}"));
            spam.from_address = format!("winner{n}@lottery{}.example", n % 7);
            spam.subject = format!("You won the lottery jackpot {n}");
            spam.body_text = Some("Claim your jackpot prize, wire the processing fee".into());
            spam.date_rfc3339 = now.clone();
            examples.push(spam);
            let mut ham = envelope(&format!("h{n}"));
            ham.from_address = format!("colleague{n}@work{}.example", n % 5);
            ham.subject = format!("Agenda for the project meeting {n}");
            ham.body_text = Some("Please review the agenda and the minutes".into());
            ham.date_rfc3339 = now.clone();
            examples.push(ham);
        }
        for result in ingest_many(&pool, &examples).await {
            result.expect("example");
        }
        let examples: Vec<(String, String)> =
            sqlx::query_as("SELECT id, from_address FROM messages")
                .fetch_all(&pool)
                .await
                .unwrap();
        for (id, from) in examples {
            let label = if from.contains("lottery") {
                satchel_core::spam::Label::Spam
            } else {
                satchel_core::spam::Label::Ham
            };
            satchel_core::spam::train_messages(
                &pool,
                &[id],
                label,
                satchel_core::spam::Signal::Explicit,
                None,
            )
            .await
            .unwrap();
        }
        sqlx::query("DELETE FROM app_settings WHERE key = 'data_repair.spam_bootstrap'")
            .execute(&pool)
            .await
            .unwrap();

        let incoming = |id: &str, date: &str, read: bool| {
            let mut message = envelope(id);
            message.from_address = format!("boss-{id}@lottery3.example");
            message.subject = format!("Lottery jackpot winner {id}");
            message.body_text = Some("Claim your jackpot prize, wire the processing fee".into());
            message.spam_hint_headers = Some("X-Spam-Flag: YES".into());
            message.date_rfc3339 = date.to_string();
            message.received_at_rfc3339 = Some(date.to_string());
            message.is_read = read;
            message
        };
        ingest(&pool, "inbox", &incoming("new", &now, false))
            .await
            .expect("new mail");
        ingest(
            &pool,
            "inbox",
            &incoming("old", "2025-06-01T08:00:00Z", false),
        )
        .await
        .expect("backlog");
        ingest(&pool, "inbox", &incoming("read", &now, true))
            .await
            .expect("read mail");

        let verdict = |remote: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (String, Option<String>)>(
                    "SELECT v.verdict, v.hint_headers FROM spam_verdicts v
                     JOIN messages m ON m.id = v.message_id WHERE m.remote_id = ?",
                )
                .bind(remote)
                .fetch_optional(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(
            verdict("new").await,
            Some(("spam".to_string(), Some("X-Spam-Flag: YES".to_string())))
        );
        assert_eq!(verdict("old").await, None, "a backlog is never judged");
        assert_eq!(verdict("read").await, None, "read mail is never judged");
        // Mark is the default: the likely spam stays in the Inbox.
        let pending: Option<String> =
            sqlx::query_scalar("SELECT pending_folder_id FROM messages WHERE remote_id = 'new'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(pending, None);

        // Move: new unread mail goes to Spam, a backlog and read mail stay.
        satchel_core::spam::set_mode(&pool, satchel_core::spam::SpamFilterMode::Move)
            .await
            .unwrap();
        ingest(&pool, "inbox", &incoming("new-move", &now, false))
            .await
            .expect("new mail in Move mode");
        ingest(
            &pool,
            "inbox",
            &incoming("old-move", "2025-06-01T08:00:00Z", false),
        )
        .await
        .expect("backlog in Move mode");
        ingest(&pool, "inbox", &incoming("read-move", &now, true))
            .await
            .expect("read mail in Move mode");
        let pending = |remote: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Option<String>>(
                    "SELECT pending_folder_id FROM messages WHERE remote_id = ?",
                )
                .bind(remote)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(pending("new-move").await.as_deref(), Some("spam"));
        assert_eq!(pending("old-move").await, None, "a backlog is never moved");
        assert_eq!(pending("read-move").await, None, "read mail is never moved");
        assert_eq!(verdict("old-move").await, None);
    }

    /// A `Date` far in the future used to win the `last_message_date >= …`
    /// guard of the thread projection forever, so no later message could ever
    /// update the thread's subject or snippet again.
    #[tokio::test]
    async fn a_future_dated_message_does_not_freeze_its_thread() {
        let pool = ingest_pool().await;
        let now = chrono::Utc::now();

        let mut spam = envelope("1");
        spam.remote_thread_id = Some("conversation".into());
        spam.from_address = "spam@example.com".to_string();
        spam.subject = "Gewinnbenachrichtigung".to_string();
        spam.snippet = "Sie haben gewonnen".to_string();
        spam.date_rfc3339 = crate::providers::imap::parse_message_date(
            "Date: Fri, 1 Jan 2038 00:00:00 +0000\r\n",
            None,
            now,
        );
        assert_eq!(spam.date_rfc3339, now.to_rfc3339());
        ingest(&pool, "inbox", &spam).await.expect("spam");

        let mut later = envelope("2");
        later.remote_thread_id = Some("conversation".into());
        later.from_address = "kollege@example.com".to_string();
        later.subject = "Protokoll der Sitzung".to_string();
        later.snippet = "Anbei das Protokoll".to_string();
        later.date_rfc3339 = (now + chrono::TimeDelta::minutes(1)).to_rfc3339();
        ingest(&pool, "inbox", &later).await.expect("later");

        let thread: (String, String) =
            sqlx::query_as("SELECT subject, COALESCE(snippet, '') FROM threads")
                .fetch_one(&pool)
                .await
                .expect("thread");
        assert_eq!(
            thread,
            (
                "Protokoll der Sitzung".to_string(),
                "Anbei das Protokoll".to_string()
            )
        );
    }

    #[tokio::test]
    async fn a_failing_message_insert_rolls_back_the_thread_upsert() {
        let pool = ingest_pool().await;
        let mut message = envelope("42");
        message.date_rfc3339 = "2026-01-01T00:00:00Z".to_string();

        // The folder does not exist, so the message insert trips its foreign
        // key after the thread row has already been written.
        let error = ingest(&pool, "missing-folder", &message)
            .await
            .expect_err("foreign key violation");
        assert!(error.to_lowercase().contains("foreign key"), "{error}");

        let threads: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM threads")
            .fetch_one(&pool)
            .await
            .expect("threads");
        assert_eq!(threads, 0);
        let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("messages");
        assert_eq!(messages, 0);
    }

    /// The whole reply-threading story in one run: a reply that arrives before
    /// its parent splits off, the merge stitches the threads (moving topic
    /// links along), and later replies join the thread directly at upsert.
    #[tokio::test]
    async fn imap_replies_join_and_merge_into_one_thread() {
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
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'imap', '{}', '', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");

        let upsert = |message: crate::providers::traits::MessageEnvelope,
                      pool: sqlx::SqlitePool| async move {
            upsert_provider_message(
                None,
                &pool,
                "imap",
                "account",
                "me@example.com",
                "Me",
                &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
                "inbox",
                "INBOX",
                "inbox",
                &message,
                None,
            )
            .await
            .expect("upsert");
        };

        // The reply syncs first — its parent is unknown, so it starts alone.
        let mut reply = envelope("uid-2");
        reply.message_id_header = Some("<reply@example.com>".to_string());
        reply.in_reply_to = Some("<start@example.com>".to_string());
        reply.date_rfc3339 = now.clone();
        reply.pgp_signed = Some(b"signed MIME".to_vec());
        upsert(reply, pool.clone()).await;

        let stored_pgp_signed: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT pgp_signed FROM messages WHERE remote_id = 'uid-2'")
                .fetch_one(&pool)
                .await
                .expect("stored PGP signed MIME");
        assert_eq!(
            stored_pgp_signed.as_deref(),
            Some(b"signed MIME".as_slice())
        );

        let mut parent = envelope("uid-1");
        parent.message_id_header = Some("<start@example.com>".to_string());
        parent.date_rfc3339 = now.clone();
        upsert(parent, pool.clone()).await;

        let split: i64 = sqlx::query_scalar("SELECT COUNT(DISTINCT thread_id) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("split count");
        assert_eq!(split, 2, "reply-before-parent must split first");

        // A topic pinned to the reply's thread must survive the merge.
        let reply_thread: String = sqlx::query_scalar(
            "SELECT thread_id FROM messages WHERE message_id_header = '<reply@example.com>'",
        )
        .fetch_one(&pool)
        .await
        .expect("reply thread");
        sqlx::query(
            "INSERT INTO topics (id, name, created_at, updated_at) VALUES ('topic-1', 'T', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("topic");
        sqlx::query(
            "INSERT INTO topic_items (topic_id, item_type, item_id, added_at) VALUES ('topic-1', 'thread', ?, ?)",
        )
        .bind(&reply_thread)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("topic link");

        let moved = merge_reply_split_threads(&pool).await.expect("merge");
        assert!(moved >= 1);
        let merged: i64 = sqlx::query_scalar("SELECT COUNT(DISTINCT thread_id) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("merged count");
        assert_eq!(merged, 1, "merge must leave one conversation");

        let surviving: String = sqlx::query_scalar(
            "SELECT thread_id FROM messages WHERE message_id_header = '<start@example.com>'",
        )
        .fetch_one(&pool)
        .await
        .expect("surviving thread");
        let linked: String =
            sqlx::query_scalar("SELECT item_id FROM topic_items WHERE topic_id = 'topic-1'")
                .fetch_one(&pool)
                .await
                .expect("moved link");
        assert_eq!(linked, surviving, "topic link must follow the merge");

        // With both sides present, a later reply joins directly at upsert.
        let mut reply2 = envelope("uid-3");
        reply2.message_id_header = Some("<reply2@example.com>".to_string());
        reply2.in_reply_to = Some("<reply@example.com>".to_string());
        reply2.date_rfc3339 = now.clone();
        upsert(reply2, pool.clone()).await;
        let still_one: i64 = sqlx::query_scalar("SELECT COUNT(DISTINCT thread_id) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("direct join count");
        assert_eq!(still_one, 1, "a new reply must join the existing thread");
    }

    async fn subject_fallback_pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        for statement in [
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'imap', '{}', '', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("seed");
        }
        pool
    }

    async fn distinct_threads(pool: &sqlx::SqlitePool) -> i64 {
        sqlx::query_scalar("SELECT COUNT(DISTINCT thread_id) FROM messages")
            .fetch_one(pool)
            .await
            .expect("thread count")
    }

    /// Four characters were enough to join "Info", "Test" and "Termin" across
    /// unrelated correspondents.
    #[tokio::test]
    async fn imap_subject_fallback_keeps_generic_subjects_apart() {
        let pool = subject_fallback_pool().await;
        for (index, sender) in ["anna@example.com", "bernd@example.com"]
            .into_iter()
            .enumerate()
        {
            let mut message = envelope(&format!("{index}"));
            message.subject = "Termin".to_string();
            message.from_address = sender.to_string();
            message.to_addresses = vec!["me@example.com".to_string()];
            message.cc_addresses = vec!["liste@example.com".to_string()];
            message.date_rfc3339 = "2026-03-02T09:00:00Z".to_string();
            ingest(&pool, "inbox", &message).await.expect("ingest");
        }

        assert_eq!(distinct_threads(&pool).await, 2);
    }

    /// Twelve monthly invoices carry the same subject and the same sender;
    /// they are twelve conversations, not one.
    #[tokio::test]
    async fn imap_subject_fallback_ignores_candidates_outside_the_window() {
        let pool = subject_fallback_pool().await;
        for (index, date) in ["2026-01-02T09:00:00Z", "2026-04-02T09:00:00Z"]
            .into_iter()
            .enumerate()
        {
            let mut message = envelope(&format!("{index}"));
            message.subject = "Rechnung Nr. 4711".to_string();
            message.from_address = "buchhaltung@example.com".to_string();
            message.to_addresses = vec!["me@example.com".to_string()];
            message.date_rfc3339 = date.to_string();
            ingest(&pool, "inbox", &message).await.expect("ingest");
        }

        assert_eq!(distinct_threads(&pool).await, 2);
    }

    /// A shared distribution list in Cc is not a conversation.
    #[tokio::test]
    async fn imap_subject_fallback_ignores_a_shared_cc_only() {
        let pool = subject_fallback_pool().await;
        for (index, (sender, recipient)) in [
            ("anna@example.com", "carla@example.com"),
            ("bernd@example.com", "dora@example.com"),
        ]
        .into_iter()
        .enumerate()
        {
            let mut message = envelope(&format!("{index}"));
            message.subject = "Wartungsfenster am Samstag".to_string();
            message.from_address = sender.to_string();
            message.to_addresses = vec![recipient.to_string()];
            message.cc_addresses = vec!["liste@example.com".to_string()];
            message.date_rfc3339 = "2026-03-02T09:00:00Z".to_string();
            ingest(&pool, "inbox", &message).await.expect("ingest");
        }

        assert_eq!(distinct_threads(&pool).await, 2);
    }

    #[tokio::test]
    async fn imap_subject_fallback_groups_legacy_messages_by_participant() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        for statement in [
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'outlook', '{}', '', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('sent', 'account', 'Sent', 'Sent', 'sent', 'Sent', '2026-01-01', '2026-01-01')",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("seed");
        }

        let mut original = envelope("1");
        original.subject = "Messdaten Q3 2025".to_string();
        original.from_address = "tim@example.com".to_string();
        original.to_addresses = vec!["me@example.com".to_string()];
        original.date_rfc3339 = "2025-05-09T06:35:48Z".to_string();
        upsert_provider_message(
            None,
            &pool,
            "outlook",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &original,
            None,
        )
        .await
        .expect("original");

        let mut reply = envelope("2");
        reply.subject = "AW: Messdaten Q3 2025".to_string();
        reply.from_address = "me@example.com".to_string();
        reply.to_addresses = vec!["tim@example.com".to_string()];
        reply.date_rfc3339 = "2025-05-12T10:57:47Z".to_string();
        upsert_provider_message(
            None,
            &pool,
            "imap",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "sent",
            "Sent",
            "sent",
            &reply,
            None,
        )
        .await
        .expect("reply");

        let thread_count: i64 =
            sqlx::query_scalar("SELECT COUNT(DISTINCT thread_id) FROM messages")
                .fetch_one(&pool)
                .await
                .expect("thread count");
        assert_eq!(thread_count, 1);

        let mut independent = envelope("3");
        independent.message_id_header = Some("<new-root@example.com>".to_string());
        independent.subject = "Messdaten Q3 2025".to_string();
        independent.from_address = "tim@example.com".to_string();
        independent.to_addresses = vec!["me@example.com".to_string()];
        independent.date_rfc3339 = "2026-08-04T12:00:00Z".to_string();
        upsert_provider_message(
            None,
            &pool,
            "imap",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &independent,
            None,
        )
        .await
        .expect("independent root");
        let thread_count: i64 =
            sqlx::query_scalar("SELECT COUNT(DISTINCT thread_id) FROM messages")
                .fetch_one(&pool)
                .await
                .expect("thread count after independent root");
        assert_eq!(
            thread_count, 2,
            "a real root Message-ID starts a new thread"
        );
    }

    #[tokio::test]
    async fn spark_reply_autosaves_keep_only_the_newest_draft_in_the_parent_thread() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        for statement in [
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'imap', '{}', '', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'Drafts', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('sent', 'account', 'Sent', 'Sent', 'sent', 'Sent', '2026-01-01', '2026-01-01')",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("seed");
        }

        let mut parent = envelope("1");
        parent.message_id_header = Some("<parent@example.com>".to_string());
        parent.subject = "Messdaten".to_string();
        parent.from_address = "tim@example.com".to_string();
        parent.to_addresses = vec!["me@example.com".to_string()];
        parent.date_rfc3339 = "2026-08-04T18:00:00Z".to_string();
        upsert_provider_message(
            None,
            &pool,
            "imap",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &parent,
            None,
        )
        .await
        .expect("parent");

        for (remote_id, header, date, body) in [
            ("10", "<first@Spark>", "2026-08-04T19:00:00Z", "first"),
            ("11", "<second@Spark>", "2026-08-04T19:10:00Z", "latest"),
        ] {
            let mut draft = envelope(remote_id);
            draft.message_id_header = Some(header.to_string());
            draft.in_reply_to = Some("<parent@example.com>".to_string());
            draft.subject = "Re: Messdaten".to_string();
            draft.from_address = "me@example.com".to_string();
            draft.to_addresses = vec!["tim@example.com".to_string()];
            draft.date_rfc3339 = date.to_string();
            draft.body_text = Some(body.to_string());
            upsert_provider_message(
                None,
                &pool,
                "imap",
                "account",
                "me@example.com",
                "Me",
                &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
                "drafts",
                "Drafts",
                "drafts",
                &draft,
                None,
            )
            .await
            .expect("draft");
        }

        let drafts: Vec<(String, String)> =
            sqlx::query_as("SELECT body_text, thread_id FROM messages WHERE is_draft = 1")
                .fetch_all(&pool)
                .await
                .expect("draft rows");
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].0, "latest");
        let parent_thread: String = sqlx::query_scalar(
            "SELECT thread_id FROM messages WHERE message_id_header = '<parent@example.com>'",
        )
        .fetch_one(&pool)
        .await
        .expect("parent thread");
        assert_eq!(drafts[0].1, parent_thread);

        let mut sent = envelope("12");
        sent.message_id_header = Some("<sent@Spark>".to_string());
        sent.in_reply_to = Some("<parent@example.com>".to_string());
        sent.subject = "Re: Messdaten".to_string();
        sent.from_address = "me@example.com".to_string();
        sent.to_addresses = vec!["tim@example.com".to_string()];
        sent.date_rfc3339 = "2026-08-04T19:10:30Z".to_string();
        sent.body_text = Some("latest".to_string());
        upsert_provider_message(
            None,
            &pool,
            "imap",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "sent",
            "Sent",
            "sent",
            &sent,
            None,
        )
        .await
        .expect("sent copy");

        let remaining_drafts: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE is_draft = 1")
                .fetch_one(&pool)
                .await
                .expect("remaining drafts");
        assert_eq!(
            remaining_drafts, 0,
            "the sent copy supersedes its Spark autosave"
        );
    }

    /// The reported account: the local copy of a send sits in the legacy
    /// `Sent Messages`, the server copy arrives in `Sent`. The server copy
    /// replaces it; the old Apple Mail mail in the legacy folder stays.
    #[tokio::test]
    async fn a_synced_sent_copy_replaces_the_local_one_in_another_sent_folder() {
        let pool = ingest_pool().await;
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at) VALUES
             ('sent-legacy', 'account', 'INBOX.Sent Messages', 'INBOX.Sent Messages', 'sent', 'INBOX.Sent Messages', '', ''),
             ('sent-live', 'account', 'INBOX.Sent', 'INBOX.Sent', 'sent', 'INBOX.Sent', '', '');
             INSERT INTO threads (id, account_id, subject, last_message_date, message_count, unread_count, workflow_state, created_at, updated_at)
             VALUES ('th-local', 'account', 'Re: Hello', '2026-11-14T23:38:50Z', 1, 0, 'waiting', '', '');
             INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, from_address, to_addresses, subject, date, is_read, is_sent, created_at, updated_at) VALUES
             ('m-local', 'account', 'sent-legacy', 'th-local', '<reply@satchel.local>', 'account@example.com', '[\"friend@example.com\"]', 'Re: Hello', '2026-11-14T23:38:50Z', 1, 1, '', ''),
             ('m-apple', 'account', 'sent-legacy', 'th-local', '<apple@tbuck.de>', 'account@example.com', '[]', 'Old', '2025-03-27T10:23:02Z', 1, 1, '', '');
             UPDATE messages SET remote_uid = 4, remote_id = '4' WHERE id = 'm-apple';",
        )
        .execute(&pool)
        .await
        .expect("seed");

        let mut server = envelope("398");
        server.message_id_header = Some("<reply@satchel.local>".to_string());
        server.subject = "Re: Hello".to_string();
        server.from_address = "account@example.com".to_string();
        server.to_addresses = vec!["friend@example.com".to_string()];
        server.date_rfc3339 = "2026-11-14T23:38:50Z".to_string();
        upsert_provider_message(
            None,
            &pool,
            "imap",
            "account",
            "account@example.com",
            "Account",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "sent-live",
            "INBOX.Sent",
            "sent",
            &server,
            None,
        )
        .await
        .expect("server copy");

        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT folder_id, COALESCE(remote_id, '-') FROM messages ORDER BY folder_id, remote_id",
        )
        .fetch_all(&pool)
        .await
        .expect("rows");
        assert_eq!(
            rows,
            [
                ("sent-legacy".to_string(), "4".to_string()),
                ("sent-live".to_string(), "398".to_string()),
            ]
        );
    }

    /// IMAP identifies messages per folder: the same numeric id means different
    /// messages in different folders. An unscoped standalone key would merge
    /// unrelated mail into one thread.
    #[test]
    fn imap_scopes_a_standalone_thread_key_by_folder() {
        let mut message = envelope("1234");
        message.remote_uidvalidity = Some(77);
        assert_ne!(
            standalone_thread_key("imap", "INBOX", &message),
            standalone_thread_key("imap", "Archive", &message)
        );
        assert!(
            provider_message_db_id("imap", "account", "INBOX", &message).starts_with("m-imap-v2-")
        );
        // Account-wide ids need no scoping.
        assert_eq!(standalone_thread_key("gmail", "INBOX", &message), "1234");

        // The provider refuses a mailbox without a UIDVALIDITY, so the
        // generation slot is always filled — never dropped, which would let a
        // recycled UID alias onto the previous generation's key.
        let other_generation = envelope("1234");
        assert_ne!(
            standalone_thread_key("imap", "INBOX", &other_generation),
            standalone_thread_key("imap", "INBOX", &message)
        );
    }

    async fn ingest_identity_fixture(
        pool: &sqlx::SqlitePool,
        provider: &str,
        folder_id: &str,
        folder_remote_id: &str,
        message: &MessageEnvelope,
    ) {
        upsert_provider_message(
            None,
            pool,
            provider,
            "account",
            "account@example.com",
            "Account",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            folder_id,
            folder_remote_id,
            "inbox",
            message,
            None,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn punctuation_distinguishes_folders_threads_and_attachment_parts() {
        let pool = ingest_pool().await;
        for (folder, remote) in [
            ("project-slash", "Projects/2026"),
            ("project-dash", "Projects-2026"),
        ] {
            sqlx::query("INSERT INTO folders (id, account_id, name, full_path, remote_id, folder_type, created_at, updated_at) VALUES (?, 'account', ?, ?, ?, 'custom', '', '')")
                .bind(folder).bind(remote).bind(remote).bind(remote).execute(&pool).await.unwrap();
        }
        let mut message = envelope("42");
        message.remote_uidvalidity = Some(7);
        message.attachments = ["part.1", "part-1"]
            .into_iter()
            .map(|part| RemoteAttachment {
                remote_part_id: part.to_string(),
                filename: Some(format!("{part}.txt")),
                content_type: "text/plain".to_string(),
                size: Some(1),
                content_id: None,
                is_inline: false,
                content_base64: None,
            })
            .collect();
        for (folder, remote) in [
            ("project-slash", "Projects/2026"),
            ("project-dash", "Projects-2026"),
        ] {
            ingest_identity_fixture(&pool, "imap", folder, remote, &message).await;
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM attachments")
                .fetch_one(&pool)
                .await
                .unwrap(),
            4
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(DISTINCT message_id_header) FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );

        let pool = ingest_pool().await;
        for (remote, header) in [("42", "<a.b@example.com>"), ("43", "<a-b@example.com>")] {
            let mut message = envelope(remote);
            message.message_id_header = Some(header.to_string());
            ingest_identity_fixture(&pool, "imap", "inbox", "INBOX", &message).await;
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
    }

    #[tokio::test]
    async fn verifying_a_new_generation_discards_old_bodies_and_attachment_caches() {
        let pool = ingest_pool().await;
        let mut message = envelope("42");
        message.remote_uidvalidity = Some(7);
        message.body_text = Some("old body".into());
        message.attachments.push(RemoteAttachment {
            remote_part_id: "part.1".into(),
            filename: Some("file.bin".into()),
            content_type: "application/octet-stream".into(),
            size: Some(3),
            content_id: None,
            is_inline: false,
            content_base64: Some("b2xk".into()),
        });
        ingest_identity_fixture(&pool, "imap", "inbox", "INBOX", &message).await;
        let original_id: String = sqlx::query_scalar("SELECT id FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE attachments SET cached_path = '/cache/old', calendar_scan_at = 'old generation'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE messages SET raw_headers = 'old headers', raw_size = 99")
            .execute(&pool)
            .await
            .unwrap();
        message.remote_uidvalidity = Some(8);
        message.body_text = None;
        message.body_html = None;
        message.original_source = None;
        message.attachments.clear();
        ingest_identity_fixture(&pool, "imap", "inbox", "INBOX", &message).await;
        let (id, generation, body): (String, i64, Option<String>) =
            sqlx::query_as("SELECT id, remote_uidvalidity, body_text FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            id, original_id,
            "retaining a local id must still invalidate its content"
        );
        assert_eq!(generation, 8);
        assert_eq!(body, None);
        let source: (Option<String>, Option<i64>) =
            sqlx::query_as("SELECT raw_headers, raw_size FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(source, (None, None));
        let (path, payload, scan): (Option<String>, Option<String>, Option<String>) =
            sqlx::query_as("SELECT cached_path, content_base64, calendar_scan_at FROM attachments")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(path, None);
        assert_eq!(payload, None);
        assert_eq!(scan, None);
    }

    #[tokio::test]
    async fn legacy_ids_memberships_and_attachment_cache_survive_resync_and_folder_copies() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, category, category_source, priority, priority_source, created_at, updated_at) VALUES ('th-imap-legacy', 'account', 'Legacy', '', 'todo', 'todo', 'personal', 'manual_thread', 3, 'manual_thread', '', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, remote_id, from_address, to_addresses, date, created_at, updated_at) VALUES ('m-imap-legacy', 'account', 'inbox', 'th-imap-legacy', '<legacy@example.com>', '42', '', '[]', '', '', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO attachments (id, message_id, remote_part_id, remote_uid, content_type, cached_path, created_at) VALUES ('att-legacy', 'm-imap-legacy', 'part.1', '42', 'text/plain', '/legacy-cache', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO tags (id, name) VALUES ('tag', 'Tag')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO thread_tags (thread_id, tag_id) VALUES ('th-imap-legacy', 'tag')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO topics (id, name, created_at, updated_at) VALUES ('topic', 'Topic', '', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO topic_items (topic_id, item_type, item_id, added_at) VALUES ('topic', 'thread', 'th-imap-legacy', '')").execute(&pool).await.unwrap();
        let mut message = envelope("42");
        message.message_id_header = Some("<legacy@example.com>".to_string());
        message.attachments.push(RemoteAttachment {
            remote_part_id: "part.1".into(),
            filename: None,
            content_type: "text/plain".into(),
            size: Some(1),
            content_id: None,
            is_inline: false,
            content_base64: None,
        });
        ingest_identity_fixture(&pool, "imap", "inbox", "INBOX", &message).await;
        assert_eq!(
            sqlx::query_as::<_, (String, String)>("SELECT id, thread_id FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            ("m-imap-legacy".into(), "th-imap-legacy".into())
        );
        assert_eq!(
            sqlx::query_as::<_, (String, String)>("SELECT id, cached_path FROM attachments")
                .fetch_one(&pool)
                .await
                .unwrap(),
            ("att-legacy".into(), "/legacy-cache".into())
        );
        let state = sqlx::query_as::<_, (String, i64, String)>(
            "SELECT workflow_state, priority, category FROM threads",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(state, ("todo".into(), 3, "personal".into()));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM thread_tags WHERE thread_id = 'th-imap-legacy'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM topic_items WHERE item_id = 'th-imap-legacy'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        sqlx::query("INSERT INTO folders (id, account_id, name, full_path, remote_id, folder_type, created_at, updated_at) VALUES ('archive', 'account', 'Archive', 'Archive', 'Archive', 'archive', '', '')").execute(&pool).await.unwrap();
        message.remote_id = "99".into();
        ingest_identity_fixture(&pool, "imap", "archive", "Archive", &message).await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM messages WHERE thread_id = 'th-imap-legacy'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn a_legacy_synthetic_header_remains_a_valid_local_reply_reference() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO threads (id, account_id, last_message_date, created_at, updated_at) VALUES ('th-imap-legacy', 'account', '', '', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, remote_id, from_address, to_addresses, date, created_at, updated_at) VALUES ('m-imap-legacy', 'account', 'inbox', 'th-imap-legacy', '<INBOX-42@imap.flowmail.local>', '42', '', '[]', '', '', '')").execute(&pool).await.unwrap();
        ingest_identity_fixture(&pool, "imap", "inbox", "INBOX", &envelope("42")).await;
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT message_id_header FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "<INBOX-42@imap.flowmail.local>"
        );
    }

    fn gmail_part(id: &str, filename: Option<&str>, content_id: Option<&str>) -> RemoteAttachment {
        RemoteAttachment {
            remote_part_id: id.into(),
            filename: filename.map(str::to_string),
            content_type: "image/png".into(),
            size: Some(1),
            content_id: content_id.map(str::to_string),
            is_inline: content_id.is_some(),
            content_base64: None,
        }
    }

    /// `(remote_part_id, cached_path)` of every attachment, by part ID.
    async fn cached_parts(pool: &sqlx::SqlitePool) -> Vec<(String, Option<String>)> {
        sqlx::query_as("SELECT remote_part_id, cached_path FROM attachments ORDER BY 1")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// Gmail names the same parts anew on every read, so archiving a mail
    /// used to throw away the images and files already downloaded for it.
    #[tokio::test]
    async fn archiving_a_gmail_message_keeps_its_downloaded_attachments() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO folders (id, account_id, name, full_path, remote_id, folder_type, created_at, updated_at) VALUES ('archive', 'account', 'ARCHIVE', 'ARCHIVE', 'ARCHIVE', 'archive', '', '')")
            .execute(&pool).await.unwrap();
        let mut message = envelope("42");
        message.mailbox_ids = vec!["INBOX".into()];
        message.attachments = vec![
            gmail_part("read1-a", Some("logo.png"), Some("logo@x")),
            gmail_part("read1-b", None, Some("photo@x")),
        ];
        ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
        // What a download stores, including the name it gives a nameless part.
        sqlx::query(
            "UPDATE attachments SET cached_path = '/cache/' || remote_part_id, size = 2,
                    filename = COALESCE(filename, 'attachment')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let ids = "SELECT id FROM attachments ORDER BY id";
        let before: Vec<String> = sqlx::query_scalar(ids).fetch_all(&pool).await.unwrap();

        message.mailbox_ids.clear();
        message.attachments[0].remote_part_id = "read2-a".into();
        message.attachments[1].remote_part_id = "read2-b".into();
        ingest_identity_fixture(&pool, "gmail", "archive", "ARCHIVE", &message).await;

        assert_eq!(
            cached_parts(&pool).await,
            [
                ("read2-a".to_string(), Some("/cache/read1-a".to_string())),
                ("read2-b".to_string(), Some("/cache/read1-b".to_string())),
            ]
        );
        let after: Vec<String> = sqlx::query_scalar(ids).fetch_all(&pool).await.unwrap();
        assert_eq!(after, before);
    }

    /// Two parts that look alike cannot be told apart under new IDs, and rows
    /// from older listing rules may name a part outside the signed entity.
    #[tokio::test]
    async fn gmail_parts_that_cannot_be_matched_lose_their_cache() {
        for older_rules in [false, true] {
            let pool = ingest_pool().await;
            let mut message = envelope("42");
            message.mailbox_ids = vec!["INBOX".into()];
            message.attachments = vec![gmail_part("read1-a", Some("scan.png"), None)];
            if !older_rules {
                message
                    .attachments
                    .push(gmail_part("read1-b", Some("scan.png"), None));
            }
            ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
            sqlx::query("UPDATE attachments SET cached_path = '/cache/x', listing_rules = ?")
                .bind(if older_rules { 0 } else { 1 })
                .execute(&pool)
                .await
                .unwrap();

            for part in &mut message.attachments {
                part.remote_part_id = part.remote_part_id.replace("read1", "read2");
            }
            ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;

            let parts = cached_parts(&pool).await;
            assert_eq!(parts.len(), message.attachments.len());
            assert!(
                parts
                    .iter()
                    .all(|(id, cached)| id.starts_with("read2") && cached.is_none()),
                "{parts:?}"
            );
        }
    }

    #[tokio::test]
    async fn first_new_conversation_member_is_folded_into_the_later_resynced_legacy_thread() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at) VALUES ('th-gmail-legacy', 'account', 'Legacy', '', 'todo', 'todo', '', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, remote_id, from_address, to_addresses, date, created_at, updated_at) VALUES ('m-gmail-legacy', 'account', 'inbox', 'th-gmail-legacy', '<legacy@example.com>', '41', '', '[]', '', '', '')").execute(&pool).await.unwrap();
        let mut message = envelope("42");
        message.remote_thread_id = Some("conversation/raw-key".into());
        message.message_id_header = Some("<new@example.com>".into());
        ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
        sqlx::query("INSERT INTO tags (id, name) VALUES ('new-tag', 'New tag')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO thread_tags (thread_id, tag_id) SELECT thread_id, 'new-tag' FROM messages WHERE remote_id = '42'").execute(&pool).await.unwrap();
        message.remote_id = "41".into();
        message.message_id_header = Some("<legacy@example.com>".into());
        ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
        message.remote_id = "43".into();
        message.message_id_header = Some("<newer@example.com>".into());
        ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM thread_tags WHERE thread_id = 'th-gmail-legacy' AND tag_id = 'new-tag'").fetch_one(&pool).await.unwrap(), 1);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM messages WHERE thread_id = 'th-gmail-legacy'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            3
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT workflow_state FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "todo"
        );
    }

    #[tokio::test]
    async fn provider_thread_alias_survives_anchor_deletion_until_the_last_member_is_removed() {
        let pool = ingest_pool().await;
        sqlx::query("INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at) VALUES ('th-gmail-legacy', 'account', 'Legacy', '', 'todo', 'todo', '', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, remote_id, from_address, to_addresses, date, created_at, updated_at) VALUES ('m-gmail-legacy', 'account', 'inbox', 'th-gmail-legacy', '<legacy@example.com>', '41', '', '[]', '', '', '')").execute(&pool).await.unwrap();
        let mut message = envelope("41");
        message.remote_thread_id = Some("conversation/raw-key".into());
        message.message_id_header = Some("<legacy@example.com>".into());
        ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
        message.remote_id = "42".into();
        message.message_id_header = Some("<anchor@example.com>".into());
        ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
        let identity = crate::sync::thread_resolution::provider_thread_db_id(
            "gmail", "account", "INBOX", &message,
        );
        let anchor: String =
            sqlx::query_scalar("SELECT message_id FROM provider_thread_keys WHERE identity = ?")
                .bind(&identity)
                .fetch_one(&pool)
                .await
                .unwrap();
        let expected_anchor = provider_message_db_id("gmail", "account", "INBOX", &message);
        assert_eq!(anchor, expected_anchor);
        sqlx::query("DELETE FROM messages WHERE id = ?")
            .bind(&anchor)
            .execute(&pool)
            .await
            .unwrap();
        let replacement: String =
            sqlx::query_scalar("SELECT message_id FROM provider_thread_keys WHERE identity = ?")
                .bind(&identity)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(replacement, "m-gmail-legacy");

        // Neither the provider message ID nor its Message-ID has been seen.
        // Only the surviving conversation alias can recover the legacy thread.
        message.remote_id = "43".into();
        message.message_id_header = Some("<new-member@example.com>".into());
        ingest_identity_fixture(&pool, "gmail", "inbox", "INBOX", &message).await;
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM messages WHERE thread_id = 'th-gmail-legacy'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT workflow_state FROM threads")
                .fetch_one(&pool)
                .await
                .unwrap(),
            "todo"
        );

        // A bulk delete may reanchor repeatedly within the statement. Its last
        // member must still cascade the alias instead of leaving a dangling key.
        sqlx::query("DELETE FROM messages WHERE thread_id = 'th-gmail-legacy'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM provider_thread_keys WHERE identity = ?"
            )
            .bind(&identity)
            .fetch_one(&pool)
            .await
            .unwrap(),
            0
        );
    }

    #[test]
    fn provider_identity_keeps_uidvalidity_and_all_components() {
        let mut message = envelope("42");
        message.remote_uidvalidity = Some(9);
        let id = provider_message_db_id("imap", "account@example.com", "INBOX", &message);
        assert!(id.starts_with("m-imap-v2-"));
        message.remote_uidvalidity = Some(10);
        assert_ne!(
            id,
            provider_message_db_id("imap", "account@example.com", "INBOX", &message)
        );
        assert_ne!(
            provider_message_db_id("imap", "account@example.com", "Projects/2026", &message),
            provider_message_db_id("imap", "account@example.com", "Projects-2026", &message),
        );
    }

    #[test]
    fn gmail_history_messages_are_only_stored_in_current_labels() {
        let labels = vec!["SENT".to_string(), "CATEGORY_PERSONAL".to_string()];

        assert!(gmail_labels_include(&labels, "SENT"));
        assert!(gmail_labels_include(&labels, "category_personal"));
        assert!(!gmail_labels_include(&labels, "INBOX"));
        assert!(!provider_message_is_draft("sent", &labels));
        assert!(provider_message_is_draft("drafts", &[]));
        assert!(provider_message_is_draft("custom", &["DRAFT".to_string()]));
    }

    #[tokio::test]
    async fn gmail_provider_labels_drive_category_and_priority() {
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
             (id, display_name, email, provider, config, credentials_ref, is_active, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@example.com', 'gmail', '{}', '', 1, ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'acc', 'INBOX', 'INBOX', 'inbox', 'INBOX', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");

        let mut message = envelope("amazon-message");
        message.remote_thread_id = Some("amazon-thread".to_string());
        message.mailbox_ids = vec![
            "INBOX".to_string(),
            "CATEGORY_UPDATES".to_string(),
            "IMPORTANT".to_string(),
        ];
        message.subject = "Unterwegs zur Zustellung".to_string();
        message.snippet = "Dein Paket kommt heute".to_string();
        message.from_address = "shipment-tracking@amazon.de".to_string();
        message.from_name = Some("Amazon.de".to_string());
        message.to_addresses = vec!["me@example.com".to_string()];
        message.date_rfc3339 = now;
        message.list_unsubscribe = Some("<https://amazon.example/unsubscribe>".to_string());

        upsert_provider_message(
            None,
            &pool,
            "gmail",
            "acc",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &message,
            None,
        )
        .await
        .expect("upsert");

        let thread: (String, String, i64, String) = sqlx::query_as(
            "SELECT category, category_source, priority, priority_source
             FROM threads WHERE account_id = 'acc'",
        )
        .fetch_one(&pool)
        .await
        .expect("thread classification");
        assert_eq!(
            thread,
            ("updates".into(), "provider".into(), 2, "provider".into())
        );
        let labels: String = sqlx::query_scalar(
            "SELECT provider_labels FROM messages WHERE remote_id = 'amazon-message'",
        )
        .fetch_one(&pool)
        .await
        .expect("provider labels");
        assert!(labels.contains("CATEGORY_UPDATES"));
        assert!(labels.contains("IMPORTANT"));
    }

    #[tokio::test]
    async fn malformed_sender_address_does_not_abort_ingest_or_preference_policy() {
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
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'imap', '{}', '', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");

        let mut message = envelope("malformed-sender");
        message.from_address = "not-an-email".to_string();
        message.subject = "Status".to_string();
        message.snippet = "Sale invoice offer".to_string();
        message.date_rfc3339 = now;
        upsert_provider_message(
            None,
            &pool,
            "imap",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &message,
            None,
        )
        .await
        .expect("malformed sender must not abort ingest");

        let projection: (String, String) = sqlx::query_as(
            "SELECT threads.category, threads.category_source
             FROM threads JOIN messages ON messages.thread_id = threads.id
             WHERE messages.remote_id = 'malformed-sender'",
        )
        .fetch_one(&pool)
        .await
        .expect("thread projection");
        assert_eq!(projection, ("personal".into(), "heuristic".into()));
    }

    #[tokio::test]
    async fn gmail_archive_move_and_upsert_reuse_the_same_local_row() {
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
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'gmail', '{}', '', ?, ?)",
        )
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
        .expect("inbox");
        sqlx::query(
            "INSERT INTO rules
             (id, name, description, is_active, priority, trigger_type, trigger_config, actions,
              last_triggered, trigger_count, created_at, updated_at)
             VALUES ('rule', 'Priority', NULL, 1, 0, 'on_receive',
                     '{\"subject_contains\":\"subject\"}', '[\"set_priority:3\"]',
                     NULL, 0, ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("rule");
        let mut message = MessageEnvelope {
            remote_id: "gmail-message".to_string(),
            remote_uidvalidity: None,
            remote_thread_id: Some("gmail-thread".to_string()),
            original_source: None,
            mailbox_ids: vec!["INBOX".to_string()],
            message_id_header: Some("<gmail@example.com>".to_string()),
            in_reply_to: None,
            references: Vec::new(),
            subject: "Subject".to_string(),
            snippet: "Body".to_string(),
            from_address: "sender@example.com".to_string(),
            from_name: Some("Sender".to_string()),
            to_addresses: vec!["me@example.com".to_string()],
            cc_addresses: Vec::new(),
            bcc_addresses: Vec::new(),
            reply_to: None,
            remote_draft_id: None,
            remote_draft_version: None,
            received_at_rfc3339: None,
            date_rfc3339: now.clone(),
            body_text: Some("Body".to_string()),
            body_html: None,
            is_read: true,
            is_starred: false,
            workflow_marker: None,
            body_calendar: None,
            smime_encrypted: None,
            smime_signed: None,
            pgp_signed: None,
            trust: Default::default(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            list_id: None,
            provider_size: None,
            from_mailbox_count: None,
            auth_spf: None,
            auth_dkim: None,
            auth_dmarc: None,
            spam_hint_headers: None,
            headers_complete: false,
            satchel_marks: Vec::new(),
            chat: None,
            autocrypt_headers: Vec::new(),
            autocrypt_eligible: false,
            attachments: Vec::new(),
        };
        upsert_provider_message(
            None,
            &pool,
            "gmail",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &message,
            None,
        )
        .await
        .expect("inbox upsert");

        let priority: i64 = sqlx::query_scalar("SELECT priority FROM threads LIMIT 1")
            .fetch_one(&pool)
            .await
            .expect("priority");
        let trigger_count: i64 =
            sqlx::query_scalar("SELECT trigger_count FROM rules WHERE id = 'rule'")
                .fetch_one(&pool)
                .await
                .expect("trigger count");
        assert_eq!(priority, 3);
        assert_eq!(trigger_count, 1);

        upsert_provider_message(
            None,
            &pool,
            "gmail",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "INBOX",
            "inbox",
            &message,
            None,
        )
        .await
        .expect("repeat inbox upsert");
        let trigger_count: i64 =
            sqlx::query_scalar("SELECT trigger_count FROM rules WHERE id = 'rule'")
                .fetch_one(&pool)
                .await
                .expect("repeat trigger count");
        assert_eq!(trigger_count, 1);

        // Archived in Gmail Web: every real label is gone and only the
        // category view is left, which is what earns the synthetic ARCHIVE.
        message.mailbox_ids = vec!["CATEGORY_PERSONAL".to_string()];
        // Merely observing the relabel cannot remove the only stored copy.
        assert!(
            reconcile_gmail_message_mailboxes(&pool, "account", &message)
                .await
                .expect("defer archive cleanup")
                .is_empty()
        );
        let archive_folder_id =
            crate::sync::gmail_reconcile::ensure_gmail_archive_folder(&pool, "account")
                .await
                .expect("archive folder");
        upsert_provider_message(
            None,
            &pool,
            "gmail",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            &archive_folder_id,
            "ARCHIVE",
            "archive",
            &message,
            None,
        )
        .await
        .expect("archive upsert");

        let copies: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM messages m
             JOIN folders f ON f.id = m.folder_id
             WHERE m.account_id = 'account' AND m.remote_id = 'gmail-message'
               AND f.folder_type = 'archive'",
        )
        .fetch_one(&pool)
        .await
        .expect("archive copies");
        assert_eq!(copies, 1);
    }

    #[tokio::test]
    async fn outlook_delta_reuses_the_translated_legacy_row() {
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
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'outlook', '{}', '', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'account', 'Inbox', 'inbox', 'inbox', 'inbox', ?, ?)",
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
             VALUES ('legacy-thread', 'account', 'Subject', ?, 1, 0, 'inbox', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("thread");
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, message_id_header, from_address,
              to_addresses, subject, date, body_text, is_read, remote_id, created_at, updated_at)
             VALUES ('legacy-local-id', 'account', 'inbox', 'legacy-thread',
                     '<message@example.com>', 'sender@example.com', '[]', 'Subject', ?,
                     'Old body', 1, 'immutable-id', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("legacy message");
        let message = MessageEnvelope {
            remote_id: "immutable-id".to_string(),
            remote_uidvalidity: None,
            remote_thread_id: Some("conversation".to_string()),
            original_source: None,
            mailbox_ids: Vec::new(),
            message_id_header: Some("<message@example.com>".to_string()),
            in_reply_to: None,
            references: Vec::new(),
            subject: "Subject".to_string(),
            snippet: "New body".to_string(),
            from_address: "sender@example.com".to_string(),
            from_name: Some("Sender".to_string()),
            to_addresses: vec!["me@example.com".to_string()],
            cc_addresses: Vec::new(),
            bcc_addresses: Vec::new(),
            reply_to: None,
            remote_draft_id: None,
            remote_draft_version: None,
            received_at_rfc3339: None,
            date_rfc3339: now.clone(),
            body_text: Some("New body".to_string()),
            body_html: None,
            is_read: true,
            is_starred: false,
            workflow_marker: None,
            body_calendar: None,
            smime_encrypted: None,
            smime_signed: None,
            pgp_signed: None,
            trust: Default::default(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            list_id: None,
            provider_size: None,
            from_mailbox_count: None,
            auth_spf: None,
            auth_dkim: None,
            auth_dmarc: None,
            spam_hint_headers: None,
            headers_complete: false,
            satchel_marks: Vec::new(),
            chat: None,
            autocrypt_headers: Vec::new(),
            autocrypt_eligible: false,
            attachments: Vec::new(),
        };
        upsert_provider_message(
            None,
            &pool,
            "outlook",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "inbox",
            "inbox",
            "inbox",
            &message,
            None,
        )
        .await
        .expect("delta upsert");

        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT id, body_text FROM messages WHERE account_id = 'account'")
                .fetch_all(&pool)
                .await
                .expect("messages");
        assert_eq!(rows, vec![("legacy-local-id".into(), "New body".into())]);
    }

    #[tokio::test]
    async fn provider_upsert_persists_draft_identity_and_reply_metadata() {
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
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'gmail', '{}', '', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'DRAFT', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");
        let message = MessageEnvelope {
            remote_id: "remote-message".to_string(),
            remote_uidvalidity: None,
            remote_thread_id: Some("remote-thread".to_string()),
            original_source: None,
            mailbox_ids: vec!["DRAFT".to_string()],
            message_id_header: Some("<draft@example.com>".to_string()),
            in_reply_to: Some("<parent@example.com>".to_string()),
            references: vec!["<root@example.com>".to_string()],
            subject: "Draft".to_string(),
            snippet: "Body".to_string(),
            from_address: "me@example.com".to_string(),
            from_name: Some("Me".to_string()),
            to_addresses: vec!["recipient@example.com".to_string()],
            cc_addresses: Vec::new(),
            bcc_addresses: vec!["hidden@example.com".to_string()],
            reply_to: Some("replies@example.net".to_string()),
            remote_draft_id: Some("stable-draft".to_string()),
            remote_draft_version: None,
            received_at_rfc3339: None,
            date_rfc3339: now.clone(),
            body_text: Some("Body".to_string()),
            body_html: None,
            is_read: true,
            is_starred: false,
            workflow_marker: None,
            body_calendar: None,
            smime_encrypted: None,
            smime_signed: None,
            pgp_signed: None,
            trust: Default::default(),
            list_unsubscribe: None,
            list_unsubscribe_post: None,
            list_id: None,
            provider_size: None,
            from_mailbox_count: None,
            auth_spf: None,
            auth_dkim: None,
            auth_dmarc: None,
            spam_hint_headers: None,
            headers_complete: false,
            satchel_marks: Vec::new(),
            chat: None,
            autocrypt_headers: Vec::new(),
            autocrypt_eligible: false,
            attachments: vec![RemoteAttachment {
                remote_part_id: "mime-1".to_string(),
                filename: Some("note.txt".to_string()),
                content_type: "text/plain".to_string(),
                size: Some(8),
                content_id: None,
                is_inline: false,
                content_base64: Some("b2xkIGJvZHk=".to_string()),
            }],
        };
        upsert_provider_message(
            None,
            &pool,
            "gmail",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "drafts",
            "DRAFT",
            "drafts",
            &message,
            None,
        )
        .await
        .expect("upsert");

        let row: (i64, String, String, String) = sqlx::query_as(
            "SELECT is_draft, remote_draft_id, reply_to, bcc_addresses FROM messages LIMIT 1",
        )
        .fetch_one(&pool)
        .await
        .expect("message row");
        assert_eq!(row.0, 1);
        assert_eq!(row.1, "stable-draft");
        assert_eq!(row.2, "replies@example.net");
        assert_eq!(row.3, "[\"hidden@example.com\"]");
        sqlx::query("UPDATE attachments SET cached_path = '/tmp/stale-draft-cache'")
            .execute(&pool)
            .await
            .expect("seed stale cache");

        let mut replacement = message.clone();
        replacement.remote_id = "replacement-message".to_string();
        replacement.body_text = Some("Replaced body".to_string());
        upsert_provider_message(
            None,
            &pool,
            "gmail",
            "account",
            "me@example.com",
            "Me",
            &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
            "drafts",
            "DRAFT",
            "drafts",
            &replacement,
            None,
        )
        .await
        .expect("replace draft snapshot");

        let changes = reconcile_imap_folder_snapshot(
            &pool,
            "account",
            "drafts",
            "DRAFT",
            &[RemoteMessageState {
                remote_id: "replacement-message".to_string(),
                is_read: None,
                is_starred: None,
                workflow_marker: None,
            }],
            // Gmail: neither side names a generation.
            None,
        )
        .await
        .expect("draft snapshot reconciliation");
        assert!(changes.relocated_threads.is_empty());
        let replacement_row: (i64, String, String, String) = sqlx::query_as(
            "SELECT COUNT(*), remote_id, remote_draft_id, body_text
             FROM messages WHERE remote_draft_id = 'stable-draft'",
        )
        .fetch_one(&pool)
        .await
        .expect("replacement row");
        assert_eq!(replacement_row.0, 1);
        assert_eq!(replacement_row.1, "replacement-message");
        assert_eq!(replacement_row.2, "stable-draft");
        assert_eq!(replacement_row.3, "Replaced body");
        let attachment_state: (String, Option<String>) = sqlx::query_as(
            "SELECT remote_uid, cached_path FROM attachments WHERE message_id IN (
               SELECT id FROM messages WHERE remote_draft_id = 'stable-draft'
             )",
        )
        .fetch_one(&pool)
        .await
        .expect("replacement attachment");
        assert_eq!(attachment_state, ("replacement-message".into(), None));
    }

    /// A queued send saves its draft's identity. Ordinary sync then adopts the
    /// draft row for the server copy, before or after the enqueue, and assigns
    /// it a UID (first ingest) or a new one (autosave re-upload) in the same
    /// mailbox generation. Undo, scheduled-draft Edit and Discard must survive
    /// that for every provider; only a new UIDVALIDITY may refuse the snapshot.
    mod queued_draft_identity {
        use super::*;
        use satchel_core::drafts::{self, send_queue::build_send_action, DraftError};

        const SNAPSHOT_BODY: &str = "Queued text";

        async fn draft_pool(provider: &str) -> sqlx::SqlitePool {
            let pool = ingest_pool().await;
            sqlx::query("UPDATE accounts SET provider = ?")
                .bind(provider)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
                 VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', ?, ?, '', '')",
            )
            .bind(if provider == "gmail" { "DRAFT" } else { "Drafts" })
            .bind((provider == "imap").then_some(7_i64))
            .execute(&pool)
            .await
            .unwrap();
            pool
        }

        fn server_copy(provider: &str, version: u32, generation: u32) -> MessageEnvelope {
            let mut message = envelope(&match provider {
                "imap" => (40 + version).to_string(),
                "gmail" => format!("gmail-message-{version}"),
                // Outlook updates a draft in place; its id is the draft id.
                _ => "outlook-draft".to_string(),
            });
            message.remote_uidvalidity = (provider == "imap").then_some(generation);
            message.remote_draft_id = (provider != "outlook").then(|| "stable-draft".to_string());
            message.mailbox_ids = vec!["DRAFT".to_string()];
            message.message_id_header = Some("<draft@example.com>".to_string());
            message.subject = "Subject".to_string();
            message.body_text = Some(format!("Server copy {version}"));
            message.from_address = "account@example.com".to_string();
            message.date_rfc3339 = format!("2026-01-01T00:00:0{version}Z");
            message
        }

        async fn ingest(pool: &sqlx::SqlitePool, provider: &str, message: &MessageEnvelope) {
            upsert_provider_message(
                None,
                pool,
                provider,
                "account",
                "account@example.com",
                "Account",
                &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
                "drafts",
                if provider == "gmail" {
                    "DRAFT"
                } else {
                    "Drafts"
                },
                "drafts",
                message,
                None,
            )
            .await
            .unwrap();
        }

        async fn identity(pool: &sqlx::SqlitePool) -> (String, Option<String>, Option<i64>) {
            sqlx::query_as(
                "SELECT id, remote_id, remote_uidvalidity FROM messages WHERE is_draft = 1",
            )
            .fetch_one(pool)
            .await
            .unwrap()
        }

        #[tokio::test]
        async fn remote_draft_edits_invalidate_the_editor_revision_but_identical_ingests_do_not() {
            for provider in ["gmail", "imap", "outlook"] {
                let pool = draft_pool(provider).await;
                let queue = SyncQueue::new();
                let mut original = server_copy(provider, 1, 7);
                original.body_html = Some("<p>Original draft</p>".into());
                original.attachments.push(RemoteAttachment {
                    remote_part_id: "part-1".into(),
                    filename: Some("note.txt".into()),
                    content_type: "text/plain".into(),
                    size: Some(1),
                    content_id: None,
                    is_inline: false,
                    content_base64: Some("YQ==".into()),
                });
                ingest(&pool, provider, &original).await;
                let first = drafts::list(&pool).await.unwrap().remove(0);
                assert_eq!(first.revision, 0, "{provider}");

                let mut same = original.clone();
                same.remote_id = server_copy(provider, 2, 7).remote_id;
                same.is_starred = !same.is_starred;
                same.attachments[0].remote_part_id = "part-2".into();
                ingest(&pool, provider, &same).await;
                assert_eq!(
                    drafts::list(&pool).await.unwrap()[0].revision,
                    first.revision,
                    "{provider}"
                );

                let mut changed = same.clone();
                changed.body_text = Some("Edited elsewhere".into());
                changed.body_html = Some("<p>Edited elsewhere</p>".into());
                changed.to_addresses = vec!["different@example.test".into()];
                ingest(&pool, provider, &changed).await;
                let second = drafts::list(&pool).await.unwrap().remove(0);
                assert_eq!(second.id, first.id, "{provider}");
                assert_eq!(second.revision, first.revision + 1, "{provider}");
                assert_eq!(second.body, "Edited elsewhere", "{provider}");

                let mut header_only = changed.clone();
                header_only.body_text = None;
                header_only.body_html = None;
                header_only.attachments.clear();
                ingest(&pool, provider, &header_only).await;
                assert_eq!(
                    drafts::list(&pool).await.unwrap()[0].revision,
                    second.revision,
                    "{provider}"
                );

                changed.attachments[0].content_base64 = Some("Yg==".into());
                changed.attachments[0].remote_part_id = "part-3".into();
                ingest(&pool, provider, &changed).await;
                let third = drafts::list(&pool).await.unwrap().remove(0);
                assert_eq!(third.revision, second.revision + 1, "{provider}");
                let local_revision: i64 =
                    sqlx::query_scalar("SELECT draft_revision FROM messages WHERE id = ?")
                        .bind(&third.id)
                        .fetch_one(&pool)
                        .await
                        .unwrap();
                assert_eq!(local_revision, 0, "{provider}");

                let mut input: drafts::DraftInput = serde_json::from_value(serde_json::json!({
                    "id": &third.id, "account_id": "account", "body": "My edit",
                    "expected_revision": first.revision,
                }))
                .unwrap();
                assert!(matches!(
                    drafts::save(&pool, &queue, &input).await,
                    Err(DraftError::ChangedElsewhere)
                ));
                let action = build_send_action(
                    "account".into(),
                    serde_json::from_value(serde_json::json!({
                        "draft_id": &third.id, "to": ["other@example.test"], "subject": "Stale", "body": "Stale",
                    }))
                    .unwrap(),
                    None,
                )
                .unwrap();
                assert!(matches!(
                    drafts::enqueue_send_with_draft_revision(
                        &pool,
                        &queue,
                        &action,
                        Some(first.revision)
                    )
                    .await,
                    Err(DraftError::ChangedElsewhere)
                ));

                input.expected_revision = Some(third.revision);
                let (saved, _) = drafts::save(&pool, &queue, &input).await.unwrap();
                assert_eq!(saved.revision, third.revision + 1, "{provider}");
            }
        }

        #[tokio::test]
        async fn a_provider_refresh_preserves_a_pending_draft_edit_and_attachments() {
            for provider in ["gmail", "imap", "outlook"] {
                let pool = draft_pool(provider).await;
                let queue = SyncQueue::new();
                ingest(&pool, provider, &server_copy(provider, 1, 7)).await;
                let (draft_id, _, _) = identity(&pool).await;
                let input = serde_json::from_value(serde_json::json!({
                    "id": &draft_id, "account_id": "account", "to": ["new@example.test"],
                    "subject": "Edited subject", "body": "Edited text", "from_address": "account@example.com",
                })).unwrap();
                let (saved, _) = drafts::save(&pool, &queue, &input).await.unwrap();
                sqlx::query("UPDATE messages SET draft_attachments_json = '[{}]' WHERE id = ?")
                    .bind(&draft_id)
                    .execute(&pool)
                    .await
                    .unwrap();

                let mut stale = server_copy(provider, 2, 7);
                stale.to_addresses = vec!["old@example.test".into()];
                ingest(&pool, provider, &stale).await;

                let (body, to, attachments, rev, updated): (String, String, String, i64, String) =
                    sqlx::query_as("SELECT body_text, to_addresses, draft_attachments_json, draft_revision, updated_at FROM messages WHERE id = ?")
                        .bind(&draft_id).fetch_one(&pool).await.unwrap();
                assert_eq!(body, "Edited text", "{provider}");
                assert!(to.contains("new@example.test"), "{provider}");
                assert_eq!(attachments, "[{}]", "{provider}");
                assert_eq!(rev, saved.revision, "{provider}");
                assert_eq!(updated, saved.updated_at, "{provider}");
            }
        }

        #[tokio::test]
        async fn a_draft_reattaches_to_a_new_generation_without_overwriting_the_local_revision() {
            let pool = draft_pool("imap").await;
            let queue = SyncQueue::new();
            ingest(&pool, "imap", &server_copy("imap", 1, 7)).await;
            let (draft_id, _, _) = identity(&pool).await;
            let input = serde_json::from_value(serde_json::json!({
                "id": &draft_id, "account_id": "account", "body": "Local text",
            }))
            .unwrap();
            drafts::save(&pool, &queue, &input).await.unwrap();
            sqlx::query("DELETE FROM sync_queue WHERE action_type = 'sync_draft'")
                .execute(&pool)
                .await
                .unwrap();
            crate::sync::folder_reconcile::reset_local_provider_folder_with_generation(
                &pool, "account", "drafts", 8, "now",
            )
            .await
            .unwrap();

            ingest(&pool, "imap", &server_copy("imap", 2, 8)).await;
            assert_eq!(
                identity(&pool).await,
                (draft_id.clone(), Some("42".into()), Some(8))
            );
            let body: String = sqlx::query_scalar("SELECT body_text FROM messages WHERE id = ?")
                .bind(draft_id)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(body, "Local text");
        }

        /// A new mail's draft is filed in a thread of its own when it is saved.
        /// The provider copy leads back to that row, so ingest keeps the draft
        /// in that thread: the Drafts list never holds it twice or loses it.
        #[tokio::test]
        async fn the_server_copy_of_a_new_mail_draft_keeps_the_drafts_own_thread() {
            for provider in ["gmail", "imap", "outlook"] {
                let pool = draft_pool(provider).await;
                let queue = SyncQueue::new();
                let input: drafts::DraftInput = serde_json::from_value(serde_json::json!({
                    "id": "d1", "account_id": "account", "subject": "Subject", "body": "Local text",
                }))
                .unwrap();
                let (saved, _) = drafts::save(&pool, &queue, &input).await.unwrap();
                let own_thread = saved.thread_id.clone().expect("a thread of its own");
                let remote_draft_id = if provider == "outlook" {
                    "outlook-draft"
                } else {
                    "stable-draft"
                };
                sqlx::query("UPDATE messages SET remote_draft_id = ? WHERE id = 'd1'")
                    .bind(remote_draft_id)
                    .execute(&pool)
                    .await
                    .unwrap();
                let mut copy = server_copy(provider, 2, 7);
                copy.message_id_header = Some("<d1@satchel.draft>".into());
                if provider == "gmail" {
                    copy.remote_thread_id = Some("gmail-conversation".into());
                }

                // While the upload is pending, and once nothing is pending.
                ingest(&pool, provider, &copy).await;
                sqlx::query("DELETE FROM sync_queue")
                    .execute(&pool)
                    .await
                    .unwrap();
                ingest(&pool, provider, &copy).await;
                let mut changed = copy.clone();
                changed.body_text = Some("Edited elsewhere".into());
                ingest(&pool, provider, &changed).await;

                let rows: Vec<(String, Option<String>)> =
                    sqlx::query_as("SELECT id, thread_id FROM messages ORDER BY id")
                        .fetch_all(&pool)
                        .await
                        .unwrap();
                assert_eq!(
                    rows,
                    vec![("d1".to_string(), Some(own_thread.clone()))],
                    "{provider}"
                );
                let threads: Vec<String> = sqlx::query_scalar("SELECT id FROM threads")
                    .fetch_all(&pool)
                    .await
                    .unwrap();
                assert_eq!(threads, vec![own_thread.clone()], "{provider}");
                let listed = satchel_core::db::threads::ThreadRepository::new(&pool)
                    .list(satchel_core::db::threads::ThreadListRequest {
                        mailbox_kind: Some("section".into()),
                        mailbox_value: Some("drafts".into()),
                        ..Default::default()
                    })
                    .await
                    .unwrap()
                    .threads
                    .into_iter()
                    .map(|thread| thread.id)
                    .collect::<Vec<_>>();
                assert_eq!(listed, vec![own_thread], "{provider}");
            }
        }

        /// An upload without APPENDUID leaves no version. Learning the UID of a
        /// webmail replacement must not turn it into one.
        #[tokio::test]
        async fn a_replacement_whose_contents_were_not_adopted_survives_the_send_cleanup() {
            let pool = draft_pool("imap").await;
            let queue = SyncQueue::new();
            let input: drafts::DraftInput = serde_json::from_value(serde_json::json!({
                "id": "d1", "account_id": "account", "body": "Local text",
            }))
            .unwrap();
            let (saved, _) = drafts::save(&pool, &queue, &input).await.unwrap();
            sqlx::query("DELETE FROM sync_queue")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE messages SET remote_draft_id = 'stable-draft' WHERE id = 'd1'")
                .execute(&pool)
                .await
                .unwrap();

            ingest(&pool, "imap", &server_copy("imap", 2, 7)).await;
            let version = || async {
                sqlx::query_as::<_, (String, Option<i64>, Option<String>)>(
                    "SELECT body_text, remote_uid, remote_draft_version
                     FROM messages WHERE id = 'd1'",
                )
                .fetch_one(&pool)
                .await
                .unwrap()
            };
            assert_eq!(version().await, ("Local text".into(), Some(42), None));
            let mut header_only = server_copy("imap", 2, 7);
            header_only.body_text = None;
            ingest(&pool, "imap", &header_only).await;
            assert_eq!(version().await.2, None);

            let revision: i64 = sqlx::query_scalar(
                "SELECT draft_revision + provider_draft_revision FROM messages WHERE id = 'd1'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(revision >= saved.revision);
            let reference = satchel_core::db::remote_content::ContentReference::load(&pool, "d1")
                .await
                .unwrap();
            drafts::cleanup_sent_draft(
                &pool,
                &queue,
                "account",
                "d1",
                Some(&reference),
                Some(revision),
                None,
            )
            .await
            .unwrap();
            let left: (i64, i64) = sqlx::query_as(
                "SELECT (SELECT COUNT(*) FROM messages WHERE id = 'd1'),
                        (SELECT COUNT(*) FROM sync_queue WHERE action_type = 'remote_mutation')",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(left, (0, 0), "local draft gone, server draft kept");
        }

        /// Saves draft `d1`, records its provider id as an upload would, then
        /// queues a scheduled send of `SNAPSHOT_BODY` from it.
        async fn queue_send(
            pool: &sqlx::SqlitePool,
            queue: &SyncQueue,
            provider: &str,
            ingest_before: bool,
        ) -> String {
            let input: drafts::DraftInput = serde_json::from_value(serde_json::json!({
                "id": "d1", "account_id": "account", "to": ["you@example.test"],
                "subject": "Subject", "body": "Autosaved text", "from_address": "account@example.com",
            }))
            .unwrap();
            drafts::save(pool, queue, &input).await.unwrap();
            sqlx::query("UPDATE messages SET remote_draft_id = ? WHERE id = 'd1'")
                .bind(if provider == "outlook" {
                    "outlook-draft"
                } else {
                    "stable-draft"
                })
                .execute(pool)
                .await
                .unwrap();
            if ingest_before {
                ingest(pool, provider, &server_copy(provider, 1, 7)).await;
            }
            let outgoing = serde_json::from_value(serde_json::json!({
                "draft_id": "d1", "to": ["you@example.test"], "subject": "Subject",
                "body": SNAPSHOT_BODY, "from_address": "account@example.com",
            }))
            .unwrap();
            let action = build_send_action(
                "account".into(),
                outgoing,
                Some(chrono::Utc::now() + chrono::Duration::days(1)),
            )
            .unwrap();
            drafts::enqueue_send_with_draft(pool, queue, &action)
                .await
                .unwrap();
            action.id
        }

        async fn queued_sends(pool: &sqlx::SqlitePool) -> i64 {
            sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue WHERE action_type = 'send_message'")
                .fetch_one(pool)
                .await
                .unwrap()
        }

        #[tokio::test]
        async fn sync_adopting_the_server_copy_keeps_undo_edit_and_discard() {
            for provider in ["imap", "gmail", "outlook"] {
                for ordering in ["first_ingest_after_enqueue", "reupload_after_enqueue"] {
                    for operation in ["undo", "edit", "discard"] {
                        let case = format!("{provider}/{ordering}/{operation}");
                        let pool = draft_pool(provider).await;
                        let queue = SyncQueue::new();
                        let reupload = ordering == "reupload_after_enqueue";
                        let queued = queue_send(&pool, &queue, provider, reupload).await;
                        let before = identity(&pool).await;
                        ingest(
                            &pool,
                            provider,
                            &server_copy(provider, 1 + u32::from(reupload), 7),
                        )
                        .await;
                        let after = identity(&pool).await;
                        assert_eq!(after.0, "d1", "{case}: sync adopts the local draft row");
                        assert!(after.1.is_some(), "{case}");
                        if reupload && provider != "outlook" {
                            assert_ne!(before.1, after.1, "{case}: the re-upload replaces the UID");
                        } else if !reupload {
                            assert_eq!(before.1, None, "{case}: the draft was local when queued");
                        }
                        match operation {
                            "undo" | "edit" => {
                                let draft = if operation == "undo" {
                                    drafts::restore_queued_draft(&pool, &queue, &queued).await
                                } else {
                                    drafts::load(&pool, &pool, &queue, "d1")
                                        .await
                                        .map(|draft| draft.expect("draft"))
                                }
                                .unwrap_or_else(|error| panic!("{case}: {error:?}"));
                                assert_eq!(draft.id, "d1", "{case}");
                                assert_eq!(draft.body, SNAPSHOT_BODY, "{case}");
                            }
                            _ => {
                                let queued = drafts::discard(&pool, &queue, "d1")
                                    .await
                                    .unwrap_or_else(|error| panic!("{case}: {error:?}"));
                                assert_eq!(queued, provider == "imap", "{case}");
                                let remaining: i64 = sqlx::query_scalar(
                                    "SELECT COUNT(*) FROM messages WHERE id = 'd1'",
                                )
                                .fetch_one(&pool)
                                .await
                                .unwrap();
                                assert_eq!(remaining, i64::from(provider == "imap"), "{case}");
                            }
                        }
                        assert_eq!(queued_sends(&pool).await, 0, "{case}");
                    }
                }
            }
        }

        #[tokio::test]
        async fn a_new_mailbox_generation_still_refuses_the_queued_snapshot() {
            for ingest_before in [false, true] {
                for operation in ["undo", "edit"] {
                    let pool = draft_pool("imap").await;
                    let queue = SyncQueue::new();
                    let queued = queue_send(&pool, &queue, "imap", ingest_before).await;
                    // The server reset Drafts; sync adopts the same draft row
                    // under the new UIDVALIDITY.
                    sqlx::query("UPDATE folders SET uidvalidity = 8 WHERE id = 'drafts'")
                        .execute(&pool)
                        .await
                        .unwrap();
                    ingest(&pool, "imap", &server_copy("imap", 1, 8)).await;
                    assert_eq!(
                        identity(&pool).await,
                        ("d1".to_string(), Some("41".to_string()), Some(8))
                    );
                    let result = if operation == "undo" {
                        drafts::restore_queued_draft(&pool, &queue, &queued).await
                    } else {
                        drafts::load(&pool, &pool, &queue, "d1")
                            .await
                            .map(|draft| draft.expect("draft"))
                    };
                    if ingest_before {
                        assert!(
                            matches!(result, Err(DraftError::QueuedDraftNotRestorable)),
                            "{operation}: {result:?}"
                        );
                        let body: Option<String> =
                            sqlx::query_scalar("SELECT body_text FROM messages WHERE id = 'd1'")
                                .fetch_one(&pool)
                                .await
                                .unwrap();
                        assert_eq!(body.as_deref(), Some("Server copy 1"));
                        assert_eq!(queued_sends(&pool).await, 1);
                        // Discard needs no snapshot: it stops the send and removes the draft.
                        drafts::discard(&pool, &queue, "d1").await.unwrap();
                        assert_eq!(queued_sends(&pool).await, 0);
                    } else {
                        // Queued while still local, the snapshot never had a generation.
                        assert_eq!(result.unwrap().body, SNAPSHOT_BODY, "{operation}");
                    }
                }
            }
        }
    }
}
