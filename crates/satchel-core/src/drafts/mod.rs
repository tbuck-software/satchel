//! Durable draft editing and provider synchronization, shared by app and headless callers.
//! Local writes and queue transitions commit together; provider I/O never delays saving.

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};
use std::sync::OnceLock;
use tokio::sync::Mutex;

use self::error::DraftResult;
use self::outgoing::{
    normalize_recipients, recipient_display_names, OutgoingAttachmentInput, OutgoingMessageInput,
};
#[cfg(test)]
use self::send_queue::build_send_action;
use self::send_queue::SendActionPayload;
mod error;
pub mod outgoing;
pub mod send_queue;
use crate::db::messages::SentMessageRepository;
use crate::db::remote_content::ContentReference;
use crate::db::signatures::SignatureRepository;
use crate::providers::{
    provider_for_stored_account,
    traits::{OutgoingAttachment, OutgoingMessage, UploadedDraft},
};
use crate::sync::queue::{QueuedAction, SyncQueue, ACTION_SYNC_DRAFT};
use crate::sync::remote_mutations::{
    DraftDeleteIntent, RemoteMutationPayload, ACTION_REMOTE_MUTATION,
};
pub use error::DraftError;

static REMOTE_DRAFT_SYNC_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Serialize, Deserialize)]
struct QueuedDraftSync {
    input: DraftInput,
    revision: UploadRevision,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum UploadRevision {
    Local(i64),
    LegacyTimestamp(String),
}

/// Whether the editor still owns this draft's contents. Use the write
/// transaction that would replace or delete the row so saving and ingest
/// cannot race past the check.
pub async fn has_pending_upload(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    draft_id: &str,
) -> Result<bool, String> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sync_queue
         WHERE account_id = ? AND action_type = ?
           AND status IN ('pending', 'scheduled', 'sending', 'failed')
           AND json_valid(payload) AND json_extract(payload, '$.input.id') = ?)
          OR EXISTS(SELECT 1 FROM sync_queue
         WHERE account_id = ? AND action_type = ?
           AND status IN ('pending', 'scheduled', 'sending', 'failed')
           AND json_valid(payload) AND json_extract(payload, '$.kind') = 'delete_draft'
           AND json_extract(payload, '$.discard_revision') IS NOT NULL
           AND json_extract(payload, '$.local_draft_id') = ?)",
    )
    .bind(account_id)
    .bind(ACTION_SYNC_DRAFT)
    .bind(draft_id)
    .bind(account_id)
    .bind(ACTION_REMOTE_MUTATION)
    .bind(draft_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| error.to_string())
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/drafts/"))]
pub struct DraftInput {
    /// Optional id; if provided, an existing draft is updated.
    pub id: Option<String>,
    pub account_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub body_html: Option<String>,
    #[serde(default)]
    pub from_address: Option<String>,
    #[serde(default)]
    pub from_name: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    /// RFC3339; for Send Later draft.
    #[serde(default)]
    pub scheduled_for: Option<String>,
    #[serde(default)]
    pub attachments: Vec<OutgoingAttachmentInput>,
    #[serde(default)]
    pub signature_id: Option<String>,
    #[serde(default)]
    pub signature_variant: Option<String>,
    /// Per-message edit of the resolved signature; None keeps the stored one.
    #[serde(default)]
    pub signature_override_text: Option<String>,
    #[serde(default)]
    pub signature_override_html: Option<String>,
    #[serde(default)]
    pub send_options: Option<serde_json::Value>,
    /// The `revision` this editor last saw. A mismatch means another window
    /// changed, sent or discarded the draft, and the save is refused.
    #[serde(default, skip_serializing)]
    pub expected_revision: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/drafts/"))]
pub struct DraftDto {
    pub id: String,
    pub account_id: String,
    pub thread_id: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub body: String,
    pub body_html: Option<String>,
    pub from_address: Option<String>,
    pub from_name: Option<String>,
    pub reply_to: Option<String>,
    pub scheduled_for: Option<String>,
    pub attachments: Vec<OutgoingAttachmentInput>,
    pub signature_id: Option<String>,
    pub signature_variant: Option<String>,
    pub signature_override_text: Option<String>,
    pub signature_override_html: Option<String>,
    pub updated_at: String,
    /// Bumped by every draft save; editors send it back as `expected_revision`.
    #[serde(default)]
    pub revision: i64,
    /// Set when the draft is on disk but the provider copy is not. The draft
    /// itself is valid — this only says the remote half has to wait.
    #[serde(default)]
    pub remote_error: Option<String>,
    /// Encoded recovery key and parameters when this row's content cannot be
    /// trusted. Only identifiers and timestamps remain; load still fails closed.
    #[serde(default)]
    pub content_error: Option<String>,
    #[serde(default)]
    pub send_cancelled: bool,
    #[serde(default)]
    pub send_options: Option<serde_json::Value>,
}

#[derive(Debug, FromRow)]
struct DraftRow {
    id: String,
    account_id: String,
    thread_id: Option<String>,
    to_addresses: Option<String>,
    cc_addresses: Option<String>,
    bcc_addresses: Option<String>,
    subject: Option<String>,
    body_text: Option<String>,
    body_html: Option<String>,
    from_address: Option<String>,
    from_name: Option<String>,
    reply_to: Option<String>,
    scheduled_for: Option<String>,
    draft_attachments_json: Option<String>,
    signature_id: Option<String>,
    signature_variant: Option<String>,
    signature_override_text: Option<String>,
    signature_override_html: Option<String>,
    updated_at: String,
    draft_send_options_json: Option<String>,
    draft_revision: i64,
    provider_draft_revision: i64,
}

#[derive(Debug, FromRow)]
struct ReferencedDraftRow {
    #[sqlx(flatten)]
    draft: DraftRow,
    #[sqlx(flatten)]
    reference: ContentReference,
}

#[derive(Debug, FromRow)]
struct ImportedDraftAttachmentRow {
    id: String,
    filename: Option<String>,
    content_type: String,
    content_id: Option<String>,
    is_inline: i64,
    cached_path: Option<String>,
    remote_part_id: Option<String>,
    provider: String,
    account_id: String,
    account_email: String,
    config: String,
}

impl From<DraftRow> for DraftDto {
    fn from(row: DraftRow) -> Self {
        Self {
            id: row.id,
            account_id: row.account_id,
            thread_id: row.thread_id,
            to: parse_json_array(row.to_addresses.as_deref()),
            cc: parse_json_array(row.cc_addresses.as_deref()),
            bcc: parse_json_array(row.bcc_addresses.as_deref()),
            subject: row.subject.unwrap_or_default(),
            body: row.body_text.unwrap_or_default(),
            body_html: row.body_html,
            from_address: row.from_address,
            from_name: row.from_name,
            reply_to: row.reply_to,
            scheduled_for: row.scheduled_for,
            attachments: row
                .draft_attachments_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default(),
            signature_id: row.signature_id,
            signature_variant: row.signature_variant,
            signature_override_text: row.signature_override_text,
            signature_override_html: row.signature_override_html,
            updated_at: row.updated_at,
            revision: row.draft_revision + row.provider_draft_revision,
            send_options: row
                .draft_send_options_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok()),
            remote_error: None,
            content_error: None,
            send_cancelled: false,
        }
    }
}

fn parse_json_array(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default()
}

async fn ensure_drafts_folder(
    connection: &mut sqlx::SqliteConnection,
    account_id: &str,
    now: &str,
) -> Result<String, String> {
    // The same folder the APPEND targets (`push_draft_to_remote`).
    let existing =
        crate::db::folders::preferred_folder_of_type(&mut *connection, account_id, "drafts")
            .await
            .map_err(|err| err.to_string())?;
    if let Some(folder) = existing {
        return Ok(folder.id);
    }
    let id = crate::db::folders::resolve_provider_folder_id(&mut *connection, account_id, "Drafts")
        .await
        .map_err(|err| err.to_string())?;
    sqlx::query(
        "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, message_count, unread_count, sync_enabled, sort_order, created_at, updated_at)
         VALUES (?, ?, 'Drafts', 'Drafts', 'drafts', 'Drafts', NULL, 0, 0, 1, 0, ?, ?)
         ON CONFLICT DO NOTHING",
    )
    .bind(&id)
    .bind(account_id)
    .bind(now)
    .bind(now)
    .execute(&mut *connection)
    .await
    .map_err(|err| err.to_string())?;
    Ok(id)
}

pub async fn save(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: &DraftInput,
) -> DraftResult<(DraftDto, String)> {
    if let Some(variant) = input.signature_variant.as_deref() {
        if !matches!(variant, "auto" | "long" | "short" | "none") {
            return Err(DraftError::SignatureVariantInvalid);
        }
    }
    if let Some(signature_id) = input.signature_id.as_deref() {
        let owned = SignatureRepository::new(pool)
            .contains_owned(signature_id, &input.account_id)
            .await
            .map_err(DraftError::Signature)?;
        if !owned {
            return Err(DraftError::SignatureNotFound);
        }
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(DraftError::unexpected)?;
    if let (Some(id), Some(expected)) = (input.id.as_deref(), input.expected_revision) {
        ensure_draft_revision(&mut tx, id, expected).await?;
    }
    let cancelled = if let Some(id) = input.id.as_deref() {
        ensure_draft_not_queued(&mut tx, id).await?
    } else {
        false
    };
    let mut result = save_draft_in_transaction(&mut tx, queue, input).await?;
    result.0.send_cancelled = cancelled;
    tx.commit().await.map_err(DraftError::unexpected)?;
    queue.wake_worker();
    Ok(result)
}

async fn save_draft_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    input: &DraftInput,
) -> DraftResult<(DraftDto, String)> {
    let now = chrono::Utc::now().to_rfc3339();
    let id = input
        .id
        .clone()
        .unwrap_or_else(|| format!("draft-{}", uuid::Uuid::new_v4()));
    // A concurrent composer or send must not replace the identity that an
    // in-flight IMAP discard is about to remove. A terminal failure releases
    // ownership and permits the restored draft to be edited normally.
    let pending_discard: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pending_draft_discards WHERE draft_id = ?)",
    )
    .bind(&id)
    .fetch_one(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;
    if pending_discard {
        return Err(DraftError::GoneElsewhere);
    }
    let folder_id = ensure_drafts_folder(tx, &input.account_id, &now).await?;

    let to_json = serde_json::to_string(&input.to).unwrap_or_else(|_| "[]".into());
    let cc_json = serde_json::to_string(&input.cc).unwrap_or_else(|_| "[]".into());
    let bcc_json = serde_json::to_string(&input.bcc).unwrap_or_else(|_| "[]".into());
    let attachments_json =
        serde_json::to_string(&input.attachments).unwrap_or_else(|_| "[]".into());
    let has_attachments = if input.attachments.is_empty() { 0 } else { 1 };

    let requested_thread: Option<String> = if let Some(thread_id) = input.thread_id.as_deref() {
        sqlx::query_scalar("SELECT id FROM threads WHERE id = ? AND account_id = ?")
            .bind(thread_id)
            .bind(&input.account_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(DraftError::unexpected)?
    } else {
        None
    };
    let existing_remote: Option<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT m.account_id, m.remote_draft_id, m.remote_id, f.remote_id, m.thread_id,
                m.remote_draft_version
         FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ? AND m.is_draft = 1",
    )
    .bind(&id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;
    let previous_thread = existing_remote
        .as_ref()
        .and_then(|row| row.4.clone())
        .filter(|thread| !thread.trim().is_empty());
    if let Some((old_account, old_draft_id, old_message_id, old_folder, _, old_version)) =
        existing_remote
    {
        let account_changed = old_account != input.account_id;
        if account_changed && (old_draft_id.is_some() || old_message_id.is_some()) {
            let payload = serde_json::to_value(RemoteMutationPayload::DeleteDraft {
                expected_version: old_version,
                intent: Some(DraftDeleteIntent::Cleanup),
                local_draft_id: Some(id.clone()),
                remote_draft_id: old_draft_id,
                remote_message_id: old_message_id,
                source_folder: old_folder,
                discard_revision: None,
            })
            .map_err(DraftError::unexpected)?;
            queue
                .enqueue_in_transaction(
                    tx,
                    &QueuedAction::new(old_account, ACTION_REMOTE_MUTATION, payload),
                )
                .await
                .map_err(DraftError::unexpected)?;
        }
    }
    cancel_obsolete_draft_deletions(tx, &id, &input.account_id)
        .await
        .map_err(DraftError::unexpected)?;
    let from_address = draft_sender(tx, input).await?;
    let thread_id = match requested_thread.clone() {
        Some(thread_id) => thread_id,
        None => {
            own_draft_thread(
                tx,
                previous_thread.as_deref(),
                &input.account_id,
                &from_address,
                &now,
            )
            .await?
        }
    };
    // The draft leaves a thread when it changes account, becomes an answer, or
    // stops being one; that thread loses its count, or goes when it held only
    // this draft.
    let old_thread_to_refresh = previous_thread.filter(|previous| *previous != thread_id);

    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, in_reply_to, references_header, from_address, from_name, to_addresses, cc_addresses, bcc_addresses, reply_to, subject, date, body_text, body_html, snippet, is_read, is_starred, is_draft, is_sent, has_attachments, remote_uid, remote_id, raw_size, raw_headers, scheduled_for, remote_draft_id, draft_attachments_json, signature_id, signature_variant, signature_override_text, signature_override_html, created_at, updated_at, draft_revision)
         VALUES (?, ?, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, 1, 0, ?, NULL, NULL, NULL, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1)
         ON CONFLICT(id) DO UPDATE SET
            account_id = excluded.account_id,
            folder_id = excluded.folder_id,
            thread_id = excluded.thread_id,
            from_address = excluded.from_address,
            from_name = excluded.from_name,
            to_addresses = excluded.to_addresses,
            cc_addresses = excluded.cc_addresses,
            bcc_addresses = excluded.bcc_addresses,
            reply_to = excluded.reply_to,
            subject = excluded.subject,
            body_text = excluded.body_text,
            body_html = excluded.body_html,
            snippet = excluded.snippet,
            has_attachments = excluded.has_attachments,
            scheduled_for = excluded.scheduled_for,
            remote_draft_id = CASE WHEN messages.account_id = excluded.account_id THEN messages.remote_draft_id ELSE NULL END,
            remote_draft_version = CASE WHEN messages.account_id = excluded.account_id THEN messages.remote_draft_version ELSE NULL END,
            remote_id = CASE WHEN messages.account_id = excluded.account_id THEN messages.remote_id ELSE NULL END,
            remote_uid = CASE WHEN messages.account_id = excluded.account_id THEN messages.remote_uid ELSE NULL END,
            draft_attachments_json = excluded.draft_attachments_json,
            signature_id = excluded.signature_id,
            signature_variant = excluded.signature_variant,
            signature_override_text = excluded.signature_override_text,
            signature_override_html = excluded.signature_override_html,
            draft_revision = messages.draft_revision + 1,
            updated_at = excluded.updated_at",
    )
    .bind(&id)
    .bind(&input.account_id)
    .bind(&folder_id)
    .bind(&thread_id)
    .bind(format!("<{id}@satchel.draft>"))
    .bind(&from_address)
    .bind(input.from_name.as_deref())
    .bind(&to_json)
    .bind(&cc_json)
    .bind(&bcc_json)
    .bind(input.reply_to.as_deref())
    .bind(&input.subject)
    .bind(&now)
    .bind(&input.body)
    .bind(input.body_html.as_deref())
    .bind(snippet(&input.body, &input.subject))
    .bind(has_attachments)
    .bind(input.scheduled_for.as_deref())
    .bind(Option::<&str>::None)
    .bind(&attachments_json)
    .bind(input.signature_id.as_deref())
    .bind(input.signature_variant.as_deref())
    .bind(input.signature_override_text.as_deref())
    .bind(input.signature_override_html.as_deref())
    .bind(&now)
    .bind(&now)
    .execute(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;

    sqlx::query("UPDATE messages SET draft_send_options_json = ? WHERE id = ?")
        .bind(
            input
                .send_options
                .as_ref()
                .map(serde_json::Value::to_string),
        )
        .bind(&id)
        .execute(&mut **tx)
        .await
        .map_err(DraftError::unexpected)?;

    let row = sqlx::query_as::<_, DraftRow>(
        "SELECT id, account_id, thread_id, to_addresses, cc_addresses, bcc_addresses, subject, body_text, body_html, from_address, from_name, reply_to, scheduled_for, draft_attachments_json, signature_id, signature_variant, signature_override_text, signature_override_html, updated_at, draft_send_options_json, draft_revision, provider_draft_revision
         FROM messages WHERE id = ?",
    )
    .bind(&id)
    .fetch_one(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;

    let mut remote_input = input.clone();
    remote_input.id = Some(id.clone());
    // The provider copy answers only a conversation the composer named; the
    // draft's own thread holds nothing to answer.
    remote_input.thread_id = requested_thread;
    let payload = serde_json::to_value(QueuedDraftSync {
        input: remote_input,
        revision: UploadRevision::Local(row.draft_revision),
    })
    .map_err(DraftError::unexpected)?;
    // Only the newest not-yet-started upload matters. This also removes an
    // older upload in backoff so it cannot hold the account's queue head.
    sqlx::query(
        "DELETE FROM sync_queue
         WHERE action_type = ? AND status IN ('pending', 'scheduled', 'failed')
           AND json_extract(payload, '$.input.id') = ?",
    )
    .bind(ACTION_SYNC_DRAFT)
    .bind(&id)
    .execute(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;
    queue
        .enqueue_in_transaction(
            tx,
            &QueuedAction::new(input.account_id.clone(), ACTION_SYNC_DRAFT, payload),
        )
        .await
        .map_err(DraftError::unexpected)?;
    let mut refresh = vec![thread_id];
    refresh.extend(old_thread_to_refresh);
    crate::db::threads::refresh_thread_projections_tx(tx, &refresh)
        .await
        .map_err(DraftError::from)?;

    Ok((row.into(), now))
}

/// The thread a draft lives in when the composer names no conversation: the
/// one it already has, if that thread holds nothing but drafts, or a new one.
///
/// Every list is a list of threads, so a draft without a thread is in none of
/// them until a sync files the provider copy — minutes after it was written.
/// The provider copy carries the draft's `Message-ID`, which leads ingest back
/// to this row and its thread (`resolve_provider_thread_tx`), so the sync
/// adopts the thread instead of opening a second one.
async fn own_draft_thread(
    tx: &mut Transaction<'_, Sqlite>,
    previous_thread: Option<&str>,
    account_id: &str,
    from_address: &str,
    now: &str,
) -> DraftResult<String> {
    if let Some(previous) = previous_thread {
        let kept: Option<String> = sqlx::query_scalar(
            "SELECT id FROM threads
             WHERE id = ? AND account_id = ?
               AND NOT EXISTS (
                 SELECT 1 FROM messages
                 WHERE messages.thread_id = threads.id AND COALESCE(messages.is_draft, 0) = 0
               )",
        )
        .bind(previous)
        .bind(account_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(DraftError::unexpected)?;
        if let Some(kept) = kept {
            return Ok(kept);
        }
    }
    let thread_id = format!("th-{}", uuid::Uuid::new_v4());
    // The same defaults as a thread that ingest opens for a provider draft;
    // the projection refresh after the message write fills in the rest.
    sqlx::query(
        "INSERT INTO threads (id, account_id, subject, last_message_date, message_count, unread_count,
                              has_attachments, participants, snippet, workflow_state, workflow_changed_at,
                              priority, board_column, board_position, created_at, updated_at)
         VALUES (?, ?, '', ?, 1, 0, 0, ?, '', 'inbox', ?, 1, 'inbox', 1, ?, ?)",
    )
    .bind(&thread_id)
    .bind(account_id)
    .bind(now)
    .bind(serde_json::to_string(&[from_address]).unwrap_or_else(|_| "[]".into()))
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;
    Ok(thread_id)
}

/// The address a draft row is stored under: the identity the composer named,
/// or the account's own address when it named none. The composer leaves
/// `from_address` empty for the primary identity, and `messages.from_address`
/// is `NOT NULL`, so this lookup is what keeps such a save from failing.
async fn draft_sender(tx: &mut Transaction<'_, Sqlite>, input: &DraftInput) -> DraftResult<String> {
    if let Some(chosen) = input
        .from_address
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Ok(chosen.to_string());
    }
    let primary: Option<String> = sqlx::query_scalar("SELECT email FROM accounts WHERE id = ?")
        .bind(&input.account_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(DraftError::unexpected)?;
    primary
        .map(|email| email.trim().to_string())
        .filter(|email| !email.is_empty())
        .ok_or(DraftError::SenderAddressMissing)
}

fn draft_input_for_send(
    account_id: &str,
    input: &OutgoingMessageInput,
    scheduled_for: Option<&str>,
) -> DraftResult<DraftInput> {
    let mut value = serde_json::to_value(input).map_err(DraftError::unexpected)?;
    value["id"] = serde_json::json!(input.draft_id);
    value["account_id"] = serde_json::json!(account_id);
    value["scheduled_for"] = serde_json::json!(scheduled_for);
    // The queue body already includes the resolved signature and inline assets.
    value["signature_variant"] = serde_json::json!("none");
    value["send_options"] = draft_send_options(input);
    serde_json::from_value(value).map_err(DraftError::unexpected)
}

fn draft_send_options(input: &OutgoingMessageInput) -> serde_json::Value {
    serde_json::json!({
        "reply_to_message_id": input.reply_to_message_id, "follow_up_at": input.follow_up_at,
        "smime_sign_with_cert_id": input.smime_sign_with_cert_id,
        "smime_encrypt_to_recipients": input.smime_encrypt_to_recipients,
        "pgp_sign_with_key_id": input.pgp_sign_with_key_id,
        "pgp_encrypt_to_recipients": input.pgp_encrypt_to_recipients, "priority": input.priority,
    })
}

/// Refuses a write from an editor that did not see the latest revision. Runs
/// before `ensure_draft_not_queued`, so a stale editor cannot cancel a failed send.
async fn ensure_draft_revision(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    expected: i64,
) -> DraftResult<()> {
    let current: Option<i64> = sqlx::query_scalar(
        "SELECT m.draft_revision + m.provider_draft_revision
         FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ? AND m.is_draft = 1 AND LOWER(TRIM(f.folder_type)) <> 'trash'
           AND NOT EXISTS (SELECT 1 FROM pending_draft_discards p WHERE p.draft_id = m.id)",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;
    match current {
        None => Err(DraftError::GoneElsewhere),
        Some(revision) if revision != expected => Err(DraftError::ChangedElsewhere),
        Some(_) => Ok(()),
    }
}

async fn ensure_draft_not_queued(tx: &mut Transaction<'_, Sqlite>, id: &str) -> DraftResult<bool> {
    // Known rejections can return to editing; no worker may claim a failed row.
    let cancelled = sqlx::query("DELETE FROM sync_queue WHERE action_type = 'send_message' AND status = 'failed' AND json_valid(payload) AND json_extract(payload, '$.input.draft_id') = ?")
        .bind(id).execute(&mut **tx).await.map_err(DraftError::unexpected)?.rows_affected() > 0;
    let queued: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE action_type = 'send_message'
         AND json_valid(payload) AND json_extract(payload, '$.input.draft_id') = ?)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;
    if queued {
        return Err(DraftError::SendPending);
    }
    Ok(cancelled)
}

pub async fn restore_queued_draft(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
) -> DraftResult<DraftDto> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(DraftError::unexpected)?;
    let draft = restore_queued_draft_tx(&mut tx, queue, id).await?;
    tx.commit().await.map_err(DraftError::unexpected)?;
    queue.wake_worker();
    Ok(draft)
}

async fn restore_queued_draft_tx(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    id: &str,
) -> DraftResult<DraftDto> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT account_id, payload FROM sync_queue WHERE id = ? AND action_type = 'send_message'
         AND status IN ('pending', 'scheduled', 'failed')",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;
    let (account_id, payload) = row.ok_or_else(|| DraftError::OutboxActionCannotBeDiscarded)?;
    let payload: SendActionPayload =
        serde_json::from_str(&payload).map_err(DraftError::unexpected)?;
    if let Some(draft_id) = payload.input.draft_id.as_deref() {
        // The writer is already owned. Check before publishing any queue content
        // or allowing the upsert to overwrite a row that replaced the draft.
        // Neither syncing nor retrying brings such a draft back; the send stays
        // queued, and only the Outbox can still show or discard it.
        let current = ContentReference::find_on(tx, draft_id)
            .await?
            .ok_or(DraftError::QueuedDraftNotRestorable)?;
        // Read in this transaction, so `ensure_current` reduces to this check:
        // a row whose folder has since changed generation is stale.
        current
            .validate_cached_read()
            .map_err(|_| DraftError::QueuedDraftNotRestorable)?;
        let restorable = match payload.draft_reference.as_ref() {
            // Sync adopting the server copy keeps the draft; a reset does not.
            Some(saved) => saved.same_draft_identity(&current),
            // A legacy queue snapshot cannot borrow a replacement envelope's
            // valid generation. Local and imported snapshots remain editable.
            None => !current.is_remote_imap(),
        };
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ? AND account_id = ? AND is_draft = 1)",
        )
        .bind(draft_id)
        .bind(&account_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(DraftError::unexpected)?;
        // The upsert files the draft under the account's Drafts folder and keeps
        // its UID. A row synced into another folder carries that folder's UID,
        // even within the same generation. A renamed Drafts folder is still
        // the save target, so it passes.
        let drafts_folder =
            ensure_drafts_folder(tx, &account_id, &chrono::Utc::now().to_rfc3339()).await?;
        let in_drafts = current.folder_id.as_deref() == Some(drafts_folder.as_str());
        if !restorable || !owned || !in_drafts {
            return Err(DraftError::QueuedDraftNotRestorable);
        }
    }
    sqlx::query("DELETE FROM sync_queue WHERE id = ?")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(DraftError::unexpected)?;
    let input = draft_input_for_send(&account_id, &payload.input, None)?;
    let (draft, _) = save_draft_in_transaction(tx, queue, &input).await?;
    Ok(draft)
}

pub async fn enqueue_send_with_draft(
    pool: &SqlitePool,
    queue: &SyncQueue,
    action: &QueuedAction,
) -> DraftResult<()> {
    enqueue_send_with_draft_revision(pool, queue, action, None)
        .await
        .map(|_| ())
}

pub async fn enqueue_send_with_draft_revision(
    pool: &SqlitePool,
    queue: &SyncQueue,
    action: &QueuedAction,
    expected_revision: Option<i64>,
) -> DraftResult<QueuedAction> {
    enqueue_send(pool, queue, action, expected_revision, None)
        .await?
        .ok_or_else(|| DraftError::unexpected("unclaimed send was not enqueued"))
}

/// Enqueues `action` only if `claim_key` is not taken yet, in one transaction,
/// so a caller that is run again cannot send twice. `None`: already taken.
/// The setting keeps the queue id.
pub async fn enqueue_send_once(
    pool: &SqlitePool,
    queue: &SyncQueue,
    action: &QueuedAction,
    claim_key: &str,
) -> DraftResult<Option<QueuedAction>> {
    enqueue_send(pool, queue, action, None, Some(claim_key)).await
}

/// [`save`] only if `claim_key` is not taken yet, claim and draft in one
/// transaction, so a rerun can neither write it twice nor send it instead.
pub async fn save_once(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: &DraftInput,
    claim_key: &str,
    claim_value: &str,
) -> DraftResult<bool> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(DraftError::unexpected)?;
    if !claim(&mut tx, claim_key, claim_value).await? {
        return Ok(false);
    }
    save_draft_in_transaction(&mut tx, queue, input).await?;
    tx.commit().await.map_err(DraftError::unexpected)?;
    queue.wake_worker();
    Ok(true)
}

/// Undo a send queued by [`enqueue_send_once`] that has not started: it
/// becomes a draft and the claim holds `prefix` plus the draft id. `false`
/// when there is nothing left to undo.
pub async fn undo_claimed_send(
    pool: &SqlitePool,
    queue: &SyncQueue,
    claim_key: &str,
    prefix: &str,
) -> DraftResult<bool> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(DraftError::unexpected)?;
    let queued: Option<String> = sqlx::query_scalar("SELECT value FROM app_settings WHERE key = ?")
        .bind(claim_key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(DraftError::unexpected)?;
    let Some(queued) = queued else {
        return Ok(false);
    };
    let draft = match restore_queued_draft_tx(&mut tx, queue, &queued).await {
        Ok(draft) => draft,
        // Sent, sending, or already a draft.
        Err(DraftError::OutboxActionCannotBeDiscarded) => return Ok(false),
        Err(error) => return Err(error),
    };
    sqlx::query("UPDATE app_settings SET value = ? WHERE key = ?")
        .bind(format!("{prefix}{}", draft.id))
        .bind(claim_key)
        .execute(&mut *tx)
        .await
        .map_err(DraftError::unexpected)?;
    tx.commit().await.map_err(DraftError::unexpected)?;
    queue.wake_worker();
    Ok(true)
}

async fn claim(tx: &mut Transaction<'_, Sqlite>, key: &str, value: &str) -> DraftResult<bool> {
    let claimed =
        sqlx::query("INSERT OR IGNORE INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)")
            .bind(key)
            .bind(value)
            .bind(chrono::Utc::now().to_rfc3339())
            .execute(&mut **tx)
            .await
            .map_err(DraftError::unexpected)?;
    Ok(claimed.rows_affected() == 1)
}

async fn enqueue_send(
    pool: &SqlitePool,
    queue: &SyncQueue,
    action: &QueuedAction,
    expected_revision: Option<i64>,
    claim_key: Option<&str>,
) -> DraftResult<Option<QueuedAction>> {
    let payload: SendActionPayload =
        serde_json::from_value(action.payload.clone()).map_err(DraftError::unexpected)?;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(DraftError::unexpected)?;
    if let Some(key) = claim_key {
        if !claim(&mut tx, key, &action.id).await? {
            return Ok(None);
        }
    }
    if let Some(id) = payload.input.draft_id.as_deref() {
        if let Some(expected) = expected_revision {
            ensure_draft_revision(&mut tx, id, expected).await?;
        }
        ensure_draft_not_queued(&mut tx, id).await?;
        let input = draft_input_for_send(
            &action.account_id,
            &payload.input,
            payload.scheduled_for.as_deref(),
        )?;
        save_draft_in_transaction(&mut tx, queue, &input).await?;
        // The queued send owns this snapshot; uploading an older draft adds no value.
        sqlx::query("DELETE FROM sync_queue WHERE action_type = 'sync_draft' AND status <> 'sending' AND json_extract(payload, '$.input.id') = ?")
            .bind(id).execute(&mut *tx).await.map_err(DraftError::unexpected)?;
    }
    let mut captured = action.clone();
    if let Some(id) = payload.input.draft_id.as_deref() {
        let reference = ContentReference::load_on(&mut tx, id).await?;
        reference.ensure_current(&mut tx).await?;
        captured.payload["draft_reference"] =
            serde_json::to_value(reference).map_err(DraftError::unexpected)?;
        // The combined value the editor compares: local edits plus provider syncs.
        let revision: i64 = sqlx::query_scalar(
            "SELECT draft_revision + provider_draft_revision FROM messages WHERE id = ?",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await
        .map_err(DraftError::unexpected)?;
        captured.payload["draft_revision"] = revision.into();
    }
    queue.enqueue_in_transaction(&mut tx, &captured).await?;
    tx.commit().await.map_err(DraftError::unexpected)?;
    queue.wake_worker();
    Ok(Some(captured))
}

pub async fn load(
    pool: &SqlitePool,
    read: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
) -> DraftResult<Option<DraftDto>> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(DraftError::unexpected)?;
    let queued: Option<String> = sqlx::query_scalar(
        "SELECT id FROM sync_queue WHERE action_type = 'send_message' AND json_valid(payload) AND json_extract(payload, '$.input.draft_id') = ? LIMIT 1",
    ).bind(id).fetch_optional(&mut *tx).await.map_err(DraftError::unexpected)?;
    if let Some(queued) = queued {
        let mut draft = restore_queued_draft_tx(&mut tx, queue, &queued).await?;
        draft.send_cancelled = true;
        tx.commit().await.map_err(DraftError::unexpected)?;
        queue.wake_worker();
        return Ok(Some(draft));
    }
    tx.commit().await.map_err(DraftError::unexpected)?;
    load_draft_inner(read, pool, id)
        .await
        .map_err(DraftError::from)
}

/// A best-effort Undo snapshot is a read, not opening the editor. Do not
/// cancel a queued send even if its snapshot outlives the discard deadline.
pub async fn snapshot_for_discard(read: &SqlitePool, id: &str) -> DraftResult<Option<DraftDto>> {
    let queued: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE action_type = 'send_message'
          AND json_valid(payload) AND json_extract(payload, '$.input.draft_id') = ?)",
    )
    .bind(id)
    .fetch_one(read)
    .await
    .map_err(DraftError::unexpected)?;
    if queued {
        return Ok(None);
    }
    read_draft(read, id, None).await.map_err(DraftError::from)
}

async fn cancel_obsolete_draft_deletions(
    tx: &mut Transaction<'_, Sqlite>,
    draft_id: &str,
    account_id: &str,
) -> Result<u64, String> {
    // A cleanup from an earlier account switch must not delete the active
    // account's draft after a later switch back. SQL write serialization makes
    // this atomic with a worker claim or a user's retry of a failed action.
    let removed = sqlx::query(
        "DELETE FROM sync_queue
         WHERE account_id = ? AND action_type = ?
           AND status IN ('pending', 'scheduled', 'failed')
           AND json_valid(payload)
           AND json_extract(payload, '$.kind') = 'delete_draft'
           AND json_extract(payload, '$.local_draft_id') = ?",
    )
    .bind(account_id)
    .bind(ACTION_REMOTE_MUTATION)
    .bind(draft_id)
    .execute(&mut **tx)
    .await
    .map_err(|error| error.to_string())?
    .rows_affected();
    Ok(removed)
}

pub async fn execute_queued_draft_sync(
    pool: &SqlitePool,
    queue: &SyncQueue,
    action: &QueuedAction,
) -> crate::sync::errors::SyncResult<()> {
    let payload: QueuedDraftSync =
        serde_json::from_value(action.payload.clone()).map_err(|error| {
            tracing::warn!(action_id = %action.id, %error, "invalid queued draft payload");
            crate::sync::errors::SyncError::Permanent("backend.errors.draftSyncQueueInvalid".into())
        })?;
    let id = payload.input.id.clone().ok_or_else(|| {
        crate::sync::errors::SyncError::Permanent("backend.errors.draftSyncQueueInvalid".into())
    })?;
    sync_draft_remotely(pool, queue, payload.input, id, payload.revision).await
}

async fn sync_draft_remotely(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: DraftInput,
    id: String,
    revision: UploadRevision,
) -> crate::sync::errors::SyncResult<()> {
    // Provider calls are serialized, but this lock never delays a local write.
    // A newer local revision supersedes a queued upload before it starts.
    let _remote_guard = REMOTE_DRAFT_SYNC_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .await;
    let current: Option<(String, String, i64, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT account_id, updated_at, draft_revision, remote_draft_id, remote_id
         FROM messages WHERE id = ? AND is_draft = 1",
    )
    .bind(&id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    let Some((
        account_id,
        updated_at,
        draft_revision,
        existing_remote_draft_id,
        existing_remote_message_id,
    )) = current
    else {
        return Ok(());
    };
    let current_revision = match revision {
        UploadRevision::Local(expected) => draft_revision == expected,
        UploadRevision::LegacyTimestamp(expected) => updated_at == expected,
    };
    if account_id != input.account_id || !current_revision {
        return Ok(());
    }
    let pending_discard: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pending_draft_discards WHERE draft_id = ?)",
    )
    .bind(&id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    if pending_discard {
        return Ok(());
    }
    // A delete that was already sending during A -> B -> A can fail after the
    // switch-back transaction. This account's queue runs one action at a time,
    // so the old delete has settled before this upload is dispatched.
    let mut tx = pool.begin().await.map_err(|error| error.to_string())?;
    cancel_obsolete_draft_deletions(&mut tx, &id, &input.account_id).await?;
    tx.commit().await.map_err(|error| error.to_string())?;

    let remote_result = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        push_draft_to_remote(
            pool,
            &input,
            &id,
            existing_remote_draft_id.as_deref(),
            existing_remote_message_id.as_deref(),
        ),
    )
    .await;
    match remote_result {
        Ok(Ok(Some(uploaded))) => {
            record_remote_draft_id(
                pool,
                queue,
                &id,
                &input.account_id,
                uploaded.id,
                existing_remote_message_id.as_deref(),
                uploaded.version,
            )
            .await?;
        }
        Ok(Ok(None)) => {}
        Ok(Err(err)) => return Err(err),
        Err(_) => return Err("backend.errors.draftSyncTimedOut".into()),
    }
    Ok(())
}

pub(crate) async fn record_remote_draft_id(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
    account_id: &str,
    remote_id: String,
    previous_message_id: Option<&str>,
    version: Option<String>,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    // A -> B -> A can happen while A's earlier upload is in flight. Keep the
    // queued deletion ahead of the new A upload; publishing that doomed id on
    // the current row would make the new upload update a draft about to vanish.
    let pending_deletion: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sync_queue
         WHERE account_id = ? AND action_type = ?
           AND status IN ('pending', 'scheduled', 'sending', 'failed')
           AND json_extract(payload, '$.kind') = 'delete_draft'
           AND (json_extract(payload, '$.remote_draft_id') = ?
                OR json_extract(payload, '$.remote_message_id') = ?)",
    )
    .bind(account_id)
    .bind(ACTION_REMOTE_MUTATION)
    .bind(&remote_id)
    .bind(previous_message_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    if pending_deletion > 0 {
        tx.commit().await.map_err(|err| err.to_string())?;
        return Ok(());
    }
    let updated = sqlx::query(
        "UPDATE messages SET remote_draft_id = ?, remote_draft_version = ?
         WHERE id = ? AND account_id = ? AND is_draft = 1",
    )
    .bind(&remote_id)
    .bind(&version)
    .bind(id)
    .bind(account_id)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    if updated.rows_affected() == 0 {
        let payload = serde_json::to_value(RemoteMutationPayload::DeleteDraft {
            expected_version: version,
            intent: Some(DraftDeleteIntent::Cleanup),
            local_draft_id: Some(id.to_string()),
            remote_draft_id: Some(remote_id),
            remote_message_id: None,
            source_folder: None,
            discard_revision: None,
        })
        .map_err(|err| err.to_string())?;
        queue
            .enqueue_in_transaction(
                &mut tx,
                &QueuedAction::new(account_id.to_string(), ACTION_REMOTE_MUTATION, payload),
            )
            .await?;
    }
    tx.commit().await.map_err(|err| err.to_string())?;
    if updated.rows_affected() == 0 {
        queue.wake_worker();
    }
    Ok(())
}

pub async fn list(pool: &SqlitePool) -> Result<Vec<DraftDto>, String> {
    finish_draft_list(pool, draft_list_snapshot(pool).await?).await
}

async fn draft_list_snapshot(pool: &SqlitePool) -> Result<Vec<ReferencedDraftRow>, String> {
    sqlx::query_as::<_, ReferencedDraftRow>(
        "SELECT m.id, m.account_id, m.thread_id, m.to_addresses, m.cc_addresses, m.bcc_addresses, m.subject, m.body_text, m.body_html, m.from_address, m.from_name, m.reply_to, m.scheduled_for, m.draft_attachments_json, m.signature_id, m.signature_variant, m.signature_override_text, m.signature_override_html, m.updated_at, m.draft_send_options_json, m.draft_revision, m.provider_draft_revision,
                m.id AS message_id, m.folder_id, m.remote_id, m.remote_uidvalidity,
                m.created_at, a.provider, COALESCE(f.remote_id, f.full_path) AS source_folder,
                f.uidvalidity AS folder_uidvalidity
         FROM messages m JOIN accounts a ON a.id = m.account_id
         JOIN folders f ON f.id = m.folder_id
         WHERE m.is_draft = 1 AND LOWER(TRIM(f.folder_type)) <> 'trash'
           AND NOT EXISTS (SELECT 1 FROM pending_draft_discards p WHERE p.draft_id = m.id)
         ORDER BY m.updated_at DESC",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())
}

async fn finish_draft_list(
    pool: &SqlitePool,
    rows: Vec<ReferencedDraftRow>,
) -> Result<Vec<DraftDto>, String> {
    let mut drafts = Vec::with_capacity(rows.len());
    let mut references = Vec::with_capacity(rows.len());
    for row in rows {
        let draft = match row.reference.validate_cached_read() {
            Ok(()) => sanitize_draft_html(row.draft.into()).await?,
            Err(error) => unavailable_draft(row.draft.into(), error),
        };
        references.push(row.reference);
        drafts.push(draft);
    }
    // Sanitization yields to blocking workers. Recheck every captured identity
    // after those awaits, retaining unavailable metadata for changed/deleted rows.
    // The list shows each draft's own editable state, so sync replacing its
    // server copy meanwhile leaves the snapshot valid; a new generation does not.
    let ids = references
        .iter()
        .map(|reference| reference.message_id.clone())
        .collect::<Vec<_>>();
    let current = ContentReference::load_many(pool, &ids).await?;
    for (draft, reference) in drafts.iter_mut().zip(references) {
        let error = match current.get(&reference.message_id) {
            Some(value) if reference.same_draft_identity(value) => {
                value.validate_cached_read().err()
            }
            _ => Some(reference.changed_error()),
        };
        if let Some(error) = error {
            *draft = unavailable_draft(draft.clone(), error);
        }
    }
    Ok(drafts)
}

fn unavailable_draft(draft: DraftDto, error: String) -> DraftDto {
    // Construct from an empty row rather than keeping any content fields from
    // an unverified identity, including recipients, signatures and send options.
    DraftDto {
        id: draft.id,
        account_id: draft.account_id,
        thread_id: draft.thread_id,
        updated_at: draft.updated_at,
        revision: draft.revision,
        content_error: Some(error),
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: String::new(),
        body: String::new(),
        body_html: None,
        from_address: None,
        from_name: None,
        reply_to: None,
        scheduled_for: None,
        attachments: Vec::new(),
        signature_id: None,
        signature_variant: None,
        signature_override_text: None,
        signature_override_html: None,
        send_options: None,
        send_cancelled: false,
        remote_error: None,
    }
}

async fn sanitize_draft_html(mut draft: DraftDto) -> Result<DraftDto, String> {
    if let Some(html) = draft.body_html.take() {
        draft.body_html = Some(
            crate::email::processing::sanitize_message_html(draft.id.clone(), html)
                .await
                .map_err(|error| error.to_string())?,
        );
    }
    Ok(draft)
}

async fn load_draft_inner(
    read: &SqlitePool,
    write: &SqlitePool,
    id: &str,
) -> Result<Option<DraftDto>, String> {
    read_draft(read, id, Some(write)).await
}

async fn read_draft(
    read: &SqlitePool,
    id: &str,
    attachment_hydration: Option<&SqlitePool>,
) -> Result<Option<DraftDto>, String> {
    let row = sqlx::query_as::<_, ReferencedDraftRow>(
        "SELECT m.id, m.account_id, m.thread_id, m.to_addresses, m.cc_addresses, m.bcc_addresses, m.subject, m.body_text, m.body_html, m.from_address, m.from_name, m.reply_to, m.scheduled_for, m.draft_attachments_json, m.signature_id, m.signature_variant, m.signature_override_text, m.signature_override_html, m.updated_at, m.draft_send_options_json, m.draft_revision, m.provider_draft_revision,
                m.id AS message_id, m.folder_id, m.remote_id, m.remote_uidvalidity,
                m.created_at, a.provider, COALESCE(f.remote_id, f.full_path) AS source_folder,
                f.uidvalidity AS folder_uidvalidity
         FROM messages m JOIN accounts a ON a.id = m.account_id
         JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ? AND m.is_draft = 1 AND LOWER(TRIM(f.folder_type)) <> 'trash'
           AND NOT EXISTS (SELECT 1 FROM pending_draft_discards p WHERE p.draft_id = m.id)",
    )
    .bind(id)
    .fetch_optional(read)
    .await
    .map_err(|err| err.to_string())?;
    let Some(row) = row else { return Ok(None) };
    let ReferencedDraftRow {
        draft: row,
        reference,
    } = row;
    reference.validate_cached_read()?;
    let had_local_attachment_payload = row
        .draft_attachments_json
        .as_deref()
        .is_some_and(|raw| !raw.trim().is_empty());
    let mut draft: DraftDto = row.into();
    if !had_local_attachment_payload {
        if let Some(write) = attachment_hydration {
            hydrate_imported_draft_attachments(read, write, &reference, &mut draft).await?;
        } else {
            // Undo is optional; do not make a remote read or offer to
            // restore a draft without its imported attachments.
            let has_attachments: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM attachments WHERE message_id = ?)")
                    .bind(id)
                    .fetch_one(read)
                    .await
                    .map_err(|error| error.to_string())?;
            if has_attachments {
                return Ok(None);
            }
        }
    }
    let draft = sanitize_draft_html(draft).await?;
    let mut tx = read.begin().await.map_err(|error| error.to_string())?;
    let pending: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pending_draft_discards WHERE draft_id = ?)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    if pending {
        return Ok(None);
    }
    reference.ensure_current(&mut tx).await?;
    Ok(Some(draft))
}

async fn hydrate_imported_draft_attachments(
    read: &SqlitePool,
    write: &SqlitePool,
    reference: &ContentReference,
    draft: &mut DraftDto,
) -> Result<(), String> {
    reference.validate_cached_read()?;
    let draft_id = &reference.message_id;
    let rows = sqlx::query_as::<_, ImportedDraftAttachmentRow>(
        "SELECT a.id, a.filename, a.content_type, a.content_id, a.is_inline, a.cached_path,
                a.remote_part_id, acc.provider, acc.id AS account_id, acc.email AS account_email,
                acc.config
         FROM attachments a
         JOIN messages m ON m.id = a.message_id
         JOIN accounts acc ON acc.id = m.account_id
         JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ? AND m.is_draft = 1
         ORDER BY a.id",
    )
    .bind(draft_id)
    .fetch_all(read)
    .await
    .map_err(|err| err.to_string())?;
    if rows.is_empty() {
        return Ok(());
    }
    let mut attachments = Vec::with_capacity(rows.len());
    for row in rows {
        let cached = if let Some(path) = row.cached_path.as_deref() {
            if reference.owns_attachment_cache(path, &row.id) {
                tokio::fs::read(path).await.ok()
            } else {
                None
            }
        } else {
            None
        };
        let (bytes, fetched_filename, fetched_type) = if let Some(bytes) = cached {
            (bytes, None, None)
        } else {
            let message = reference.message_ref()?;
            let remote_part_id = row.remote_part_id.as_deref().ok_or_else(|| {
                format!(
                    "draft attachment {} has no remote part id",
                    row.filename.as_deref().unwrap_or("(unnamed)")
                )
            })?;
            let config = crate::utils::oauth::refresh_account_config(
                write,
                &row.account_id,
                &row.provider,
                &row.config,
            )
            .await
            .map_err(|err| err.encoded())?;
            let provider = provider_for_stored_account(
                write,
                &row.account_id,
                &row.provider,
                &config,
                &row.account_email,
                None,
            )?;
            let fetched = tokio::time::timeout(
                std::time::Duration::from_secs(60),
                provider.fetch_attachment(&message, remote_part_id),
            )
            .await
            .map_err(|_| "draft attachment fetch timed out".to_string())?
            .map_err(|error| error.to_string())?;
            (fetched.bytes, fetched.filename, Some(fetched.content_type))
        };
        let mime_type = fetched_type
            .filter(|value| {
                !value.trim().is_empty()
                    && (!value.eq_ignore_ascii_case("application/octet-stream")
                        || row
                            .content_type
                            .eq_ignore_ascii_case("application/octet-stream"))
            })
            .unwrap_or(row.content_type);
        attachments.push(OutgoingAttachmentInput {
            filename: crate::utils::filename::safe_attachment_name(
                &fetched_filename
                    .or(row.filename)
                    .unwrap_or_else(|| "attachment".to_string()),
            ),
            mime_type,
            content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
            content_id: row.content_id,
            inline: row.is_inline > 0,
        });
    }

    let mut tx = reference.begin_write(write).await?;
    // Outlook can edit a draft in place while its attachments are being read.
    // The bytes just fetched must belong to the revision whose cache we write.
    ensure_draft_revision(&mut tx, draft_id, draft.revision)
        .await
        .map_err(|error| error.to_string())?;
    let serialized = serde_json::to_string(&attachments).map_err(|err| err.to_string())?;
    sqlx::query(
        "UPDATE messages SET draft_attachments_json = ?, updated_at = ?
         WHERE id = ? AND is_draft = 1",
    )
    .bind(serialized)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(draft_id)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    tx.commit().await.map_err(|err| err.to_string())?;
    draft.attachments = attachments;
    Ok(())
}

pub async fn delete_after_send(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
) -> Result<(), String> {
    delete_draft_with_queue(pool, queue, id, false)
        .await
        .map(|_| ())
        .map_err(|error| error.encoded())
}

/// Held across a transaction that calls [`delete_after_send_in_transaction`]:
/// a concurrent save must publish its remote draft id before deletion reads it.
pub async fn lock_remote_draft_sync() -> tokio::sync::MutexGuard<'static, ()> {
    REMOTE_DRAFT_SYNC_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .await
}

/// Remove the draft a sent mail was composed from, inside the caller's
/// transaction. Returns `false` and keeps the row when it is no longer that
/// draft: another account's row, or one a UIDVALIDITY reset replaced under
/// the same local id. The caller commits and wakes the queue.
pub async fn delete_after_send_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    account_id: &str,
    id: &str,
    reference: Option<&ContentReference>,
    revision: Option<i64>,
) -> Result<bool, String> {
    if !sent_draft_is_current(tx, account_id, id, reference, revision).await? {
        return Ok(false);
    }
    delete_draft_in_transaction(tx, queue, id, false)
        .await
        .map(|_| true)
        .map_err(|error| error.encoded())
}

/// Same identity rule as restoring a queued snapshot: the saved reference must
/// still describe the row, and a snapshot without one only matches a local row.
async fn sent_draft_is_current(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    id: &str,
    reference: Option<&ContentReference>,
    revision: Option<i64>,
) -> Result<bool, String> {
    // A send queued before the revision was captured cannot tell a later edit
    // (a recipient or attachment change keeps the text) from its own: keep.
    let Some(revision) = revision else {
        return Ok(false);
    };
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ? AND account_id = ? AND is_draft = 1
                       AND draft_revision + provider_draft_revision = ?)",
    )
    .bind(id)
    .bind(account_id)
    .bind(revision)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| error.to_string())?;
    if !owned {
        return Ok(false);
    }
    let Some(current) = ContentReference::find_on(tx, id).await? else {
        return Ok(false);
    };
    Ok(match reference {
        Some(saved) => saved.same_draft_identity(&current),
        None => !current.is_remote_imap(),
    })
}

/// The cleanup of a delivered mail's draft, from the inline attempt or the
/// queue. `job_id` is the durable job to remove in the same transaction.
pub async fn cleanup_sent_draft(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account_id: &str,
    id: &str,
    reference: Option<&ContentReference>,
    revision: Option<i64>,
    job_id: Option<&str>,
) -> Result<(), String> {
    let _remote_guard = lock_remote_draft_sync().await;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    delete_after_send_in_transaction(&mut tx, queue, account_id, id, reference, revision).await?;
    if let Some(job_id) = job_id {
        sqlx::query("DELETE FROM sync_queue WHERE id = ?")
            .bind(job_id)
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
    }
    tx.commit().await.map_err(|error| error.to_string())?;
    queue.wake_worker();
    Ok(())
}

/// True when a background provider deletion must confirm before pruning the hidden local draft.
pub async fn discard(pool: &SqlitePool, queue: &SyncQueue, id: &str) -> DraftResult<bool> {
    delete_draft_with_queue(pool, queue, id, true).await
}

async fn delete_draft_with_queue(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
    cancel_send: bool,
) -> DraftResult<bool> {
    // Lock before reading the identity: a concurrent save may have just created
    // or replaced the remote draft and must publish that id before deletion.
    let _remote_guard = lock_remote_draft_sync().await;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(DraftError::unexpected)?;
    let queued_discard = delete_draft_in_transaction(&mut tx, queue, id, cancel_send).await?;
    tx.commit().await.map_err(DraftError::unexpected)?;
    queue.wake_worker();
    Ok(queued_discard)
}

async fn delete_draft_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    id: &str,
    cancel_send: bool,
) -> DraftResult<bool> {
    let mut cancelled_schedule = false;
    if cancel_send {
        // The draft goes, so its queued snapshot is not restored first: a
        // snapshot whose draft changed since queueing must not block Discard.
        // A send the worker owns, or that may have reached the provider, stays.
        let cancelled = sqlx::query_scalar::<_, Option<String>>(
            "DELETE FROM sync_queue WHERE action_type = 'send_message'
             AND status IN ('pending', 'scheduled', 'failed')
             AND json_valid(payload) AND json_extract(payload, '$.input.draft_id') = ?
             RETURNING scheduled_for",
        )
        .bind(id)
        .fetch_all(&mut **tx)
        .await
        .map_err(DraftError::unexpected)?;
        cancelled_schedule = cancelled.into_iter().any(|schedule| schedule.is_some());
        let protected: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sync_queue WHERE action_type = 'send_message'
             AND json_valid(payload) AND json_extract(payload, '$.input.draft_id') = ?)",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(DraftError::unexpected)?;
        if protected {
            return Err(DraftError::OutboxActionCannotBeDiscarded);
        }
    }
    #[derive(sqlx::FromRow)]
    struct DraftIdentity {
        account_id: String,
        provider: String,
        remote_draft_id: Option<String>,
        remote_message_id: Option<String>,
        source_folder: String,
        message_id_header: Option<String>,
        revision: i64,
        remote_draft_version: Option<String>,
    }

    let remote: Option<DraftIdentity> = sqlx::query_as(
        "SELECT m.account_id, a.provider, m.remote_draft_id, m.remote_id AS remote_message_id,
                COALESCE(f.remote_id, f.full_path) AS source_folder, m.message_id_header,
                m.draft_revision + m.provider_draft_revision AS revision,
                m.remote_draft_version
         FROM messages m
         JOIN folders f ON f.id = m.folder_id
         JOIN accounts a ON a.id = m.account_id
         WHERE m.id = ? AND m.is_draft = 1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(DraftError::unexpected)?;

    let mut queued_discard = false;
    if let Some(draft) = remote {
        // Cancelling the send is how the user's own discard arrives here.
        let intent = if cancel_send {
            DraftDeleteIntent::Discard
        } else {
            DraftDeleteIntent::Cleanup
        };
        // Only a write receipt or adopted contents set the stored version. A discard needs
        // none, except on Outlook, which never deletes without one.
        let expected_version = draft
            .remote_draft_version
            .clone()
            .filter(|version| !version.is_empty())
            .filter(|_| {
                intent == DraftDeleteIntent::Cleanup
                    || draft.provider.eq_ignore_ascii_case("outlook")
            });
        // A sent draft whose version is unknown may carry an edit from
        // elsewhere, so it stays on the server.
        let unverifiable = intent == DraftDeleteIntent::Cleanup && expected_version.is_none();
        if !unverifiable && (draft.remote_draft_id.is_some() || draft.remote_message_id.is_some()) {
            queued_discard = cancel_send && draft.provider.eq_ignore_ascii_case("imap");
            let remote_draft_id = draft.remote_draft_id.or_else(|| {
                queued_discard
                    .then_some(draft.message_id_header)
                    .flatten()
                    .map(|header| {
                        crate::providers::imap::encode_imap_draft_ref(&draft.source_folder, &header)
                    })
            });
            let payload = serde_json::to_value(RemoteMutationPayload::DeleteDraft {
                expected_version,
                intent: Some(intent),
                local_draft_id: Some(id.into()),
                remote_draft_id,
                remote_message_id: draft.remote_message_id,
                source_folder: Some(draft.source_folder),
                discard_revision: queued_discard.then_some(draft.revision),
            })
            .map_err(DraftError::unexpected)?;
            let mut action = QueuedAction::new(draft.account_id, ACTION_REMOTE_MUTATION, payload);
            if queued_discard {
                action.id = format!("imap-draft-discard:{id}:{}", draft.revision);
            }
            // Explicitly discarding a draft that was restored by terminal
            // failure is a fresh attempt, not a no-op on its failed queue row.
            if queued_discard {
                sqlx::query("DELETE FROM sync_queue WHERE id = ? AND status = 'failed'")
                    .bind(&action.id)
                    .execute(&mut **tx)
                    .await
                    .map_err(DraftError::unexpected)?;
            }
            let already_queued: bool =
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sync_queue WHERE id = ?)")
                    .bind(&action.id)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(DraftError::unexpected)?;
            if !already_queued {
                queue.enqueue_in_transaction(tx, &action).await?;
            }
        }
    }
    sqlx::query("DELETE FROM sync_queue WHERE action_type = 'sync_draft' AND status <> 'sending' AND json_extract(payload, '$.input.id') = ?")
        .bind(id).execute(&mut **tx).await.map_err(DraftError::unexpected)?;
    if !queued_discard {
        remove_local_draft(tx, id).await?;
    } else if cancelled_schedule {
        // If the server refuses deletion, restore an ordinary editable draft.
        // Its explicitly cancelled send must not reappear or look scheduled.
        sqlx::query("UPDATE messages SET scheduled_for = NULL WHERE id = ? AND is_draft = 1")
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(DraftError::unexpected)?;
    }
    Ok(queued_discard)
}

pub(crate) async fn is_current_discard<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
    id: &str,
    account_id: &str,
    revision: i64,
) -> Result<bool, String> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE id = ? AND account_id = ? AND is_draft = 1
            AND draft_revision + provider_draft_revision = ?)",
    )
    .bind(id)
    .bind(account_id)
    .bind(revision)
    .fetch_one(executor)
    .await
    .map_err(|error| error.to_string())
}

pub(crate) async fn finish_remote_discard(
    pool: &SqlitePool,
    id: &str,
    account_id: &str,
    revision: i64,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    if is_current_discard(&mut *tx, id, account_id, revision).await? {
        remove_local_draft(&mut tx, id)
            .await
            .map_err(|error| error.encoded())?;
    }
    tx.commit().await.map_err(|error| error.to_string())
}

async fn remove_local_draft(tx: &mut Transaction<'_, Sqlite>, id: &str) -> DraftResult<()> {
    // Read the conversation before the row is gone: a draft written inside a
    // thread leaves message count, snippet and date behind, and the thread
    // itself has to disappear when the draft was all it held.
    let thread_id: Option<String> =
        sqlx::query_scalar("SELECT thread_id FROM messages WHERE id = ? AND is_draft = 1")
            .bind(id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|err| err.to_string())?
            .flatten();

    // attachments.message_id has no ON DELETE clause — the rows must go first
    // or the message delete fails with a foreign key error.
    sqlx::query(
        "DELETE FROM attachments
         WHERE message_id IN (SELECT id FROM messages WHERE id = ? AND is_draft = 1)",
    )
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;

    sqlx::query("DELETE FROM messages WHERE id = ? AND is_draft = 1")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;

    if let Some(thread_id) = thread_id {
        crate::db::threads::refresh_thread_projections_tx(tx, &[thread_id])
            .await
            .map_err(DraftError::from)?;
    }
    Ok(())
}

async fn push_draft_to_remote(
    pool: &SqlitePool,
    input: &DraftInput,
    local_draft_id: &str,
    remote_draft_id: Option<&str>,
    remote_message_id: Option<&str>,
) -> crate::sync::errors::SyncResult<Option<UploadedDraft>> {
    let row: Option<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT id, display_name, provider, email, config FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(&input.account_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| err.to_string())?;
    let Some((account_id, display_name, provider_kind, email, stored_config)) = row else {
        return Ok(None);
    };
    // The folder the local draft lives in (`ensure_drafts_folder`).
    let drafts_folder = crate::db::folders::preferred_folder_of_type(pool, &account_id, "drafts")
        .await
        .map_err(|err| err.to_string())?
        .map_or_else(|| "Drafts".to_string(), |folder| folder.remote_path);
    let config = crate::utils::oauth::refresh_account_config(
        pool,
        &account_id,
        &provider_kind,
        &stored_config,
    )
    .await?;

    let provider =
        provider_for_stored_account(pool, &account_id, &provider_kind, &config, &email, None)?;
    let resolved_remote_draft_id = if remote_draft_id.is_none() {
        if let Some(message_remote_id) = remote_message_id {
            provider
                .resolve_draft_id(message_remote_id, Some(&drafts_folder))
                .await?
        } else {
            None
        }
    } else {
        remote_draft_id.map(str::to_string)
    };

    if provider_kind.eq_ignore_ascii_case("imap")
        && resolved_remote_draft_id.is_none()
        && remote_message_id.is_some()
    {
        return Err(crate::sync::errors::SyncError::Permanent(
            "backend.errors.imapDraftSyncUnverified".into(),
        ));
    }

    let attachments = input
        .attachments
        .iter()
        .map(|att| OutgoingAttachment {
            filename: att.filename.clone(),
            mime_type: att.mime_type.clone(),
            content_base64: att.content_base64.clone(),
            content_id: att.content_id.clone(),
            inline: att.inline,
        })
        .collect::<Vec<_>>();
    // Same treatment the send path gives them. A draft uploaded with a raw chip
    // ("Morgan, Alex <t@x.de>") carries an invalid recipient list, and whoever
    // opens it in webmail sends to that list.
    let normalize =
        |values: &[String]| normalize_recipients(values).map_err(|error| error.encoded());

    // A draft reply that carries no threading headers starts a new thread for
    // the recipient when it is sent from the provider's own web interface.
    let reply_context = match input.thread_id.as_deref() {
        Some(thread_id) => Some(
            SentMessageRepository::new(pool)
                .load_reply_context(&input.account_id, thread_id, None)
                .await
                .map_err(|error| DraftError::from(error).encoded())?,
        ),
        None => None,
    };

    let outgoing = OutgoingMessage {
        from_address: input.from_address.clone(),
        from_name: input.from_name.clone().or(Some(display_name)),
        reply_to: input.reply_to.clone(),
        to: normalize(&input.to)?,
        cc: normalize(&input.cc)?,
        bcc: normalize(&input.bcc)?,
        recipient_names: recipient_display_names(&[&input.to, &input.cc, &input.bcc]),
        subject: input.subject.clone(),
        body: input.body.clone(),
        body_html: input.body_html.clone(),
        in_reply_to: reply_context.as_ref().and_then(|c| c.in_reply_to.clone()),
        references: reply_context
            .as_ref()
            .map(|c| c.references.clone())
            .unwrap_or_default(),
        attachments,
        message_id_header: Some(format!("<{local_draft_id}@satchel.draft>")),
        request_read_receipt_to: None,
        raw_rfc822_override: None,
        smime_sign_with_cert_id: None,
        smime_encrypt_to_recipients: false,
        // Drafts are stored as plaintext; crypto is applied on send.
        pgp_sign_with_key_id: None,
        pgp_encrypt_to_recipients: false,
        priority: None,
        auto_submitted: None,
        // A server draft is mail in progress; chat headers go on at send.
        extra_headers: Vec::new(),
        recipient_public_keys: Vec::new(),
    };
    provider
        .upsert_draft(
            outgoing,
            resolved_remote_draft_id.as_deref(),
            Some(&drafts_folder),
        )
        .await
}

fn snippet(body: &str, fallback_subject: &str) -> String {
    let normalized = body
        .replace("\r\n", "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        return fallback_subject.to_string();
    }
    const MAX: usize = 180;
    let mut out = normalized.chars().take(MAX).collect::<String>();
    if normalized.chars().count() > MAX {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        cancel_obsolete_draft_deletions, delete_after_send, discard, execute_queued_draft_sync,
        load_draft_inner, record_remote_draft_id, save, DraftInput, ACTION_SYNC_DRAFT,
        REMOTE_DRAFT_SYNC_LOCK,
    };
    use sqlx::sqlite::SqlitePoolOptions;
    use tokio::sync::Mutex;

    fn draft_input(account_id: &str, body: &str) -> DraftInput {
        DraftInput {
            id: Some("draft".into()),
            account_id: account_id.into(),
            thread_id: None,
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: "Subject".into(),
            body: body.into(),
            body_html: None,
            from_address: Some(format!("{account_id}@example.test")),
            from_name: None,
            reply_to: None,
            scheduled_for: None,
            attachments: vec![],
            signature_id: None,
            signature_variant: None,
            signature_override_text: None,
            signature_override_html: None,
            send_options: None,
            expected_revision: None,
        }
    }

    async fn draft_test_pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::raw_sql(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('A', 'A', 'a@example.test', 'imap', '{}', '', '2026-01-01', '2026-01-01'),
                    ('B', 'B', 'b@example.test', 'imap', '{}', '', '2026-01-01', '2026-01-01');",
        ).execute(&pool).await.expect("accounts");
        pool
    }

    async fn listed_in(pool: &sqlx::SqlitePool, section: &str) -> Vec<String> {
        crate::db::threads::ThreadRepository::new(pool)
            .list(crate::db::threads::ThreadListRequest {
                mailbox_kind: Some("section".into()),
                mailbox_value: Some(section.into()),
                ..Default::default()
            })
            .await
            .expect("thread list")
            .threads
            .into_iter()
            .map(|thread| thread.id)
            .collect()
    }

    async fn thread_ids(pool: &sqlx::SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT id FROM threads ORDER BY id")
            .fetch_all(pool)
            .await
            .expect("threads")
    }

    /// A new mail's draft is in the Drafts list from its first save, not only
    /// once a sync has filed the provider copy.
    #[tokio::test]
    async fn a_new_mail_draft_is_listed_under_drafts_from_its_first_save() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        let (first, _) = save(&pool, &queue, &draft_input("A", "first lines"))
            .await
            .unwrap();
        let thread = first.thread_id.clone().expect("a thread of its own");
        assert_eq!(listed_in(&pool, "drafts").await, vec![thread.clone()]);
        assert!(listed_in(&pool, "inbox").await.is_empty());

        // Autosaves keep the draft in that one thread and keep its row current.
        let mut next = draft_input("A", "more lines");
        next.subject = "Changed subject".into();
        let (second, _) = save(&pool, &queue, &next).await.unwrap();
        assert_eq!(second.thread_id.as_deref(), Some(thread.as_str()));
        assert_eq!(thread_ids(&pool).await, vec![thread.clone()]);
        let (subject, count): (String, i64) =
            sqlx::query_as("SELECT subject, message_count FROM threads WHERE id = ?")
                .bind(&thread)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((subject.as_str(), count), ("Changed subject", 1));

        // Discarding the draft takes its thread along.
        discard(&pool, &queue, "draft").await.unwrap();
        assert!(thread_ids(&pool).await.is_empty());
    }

    /// A draft that turns into an answer leaves its own thread behind, and one
    /// that stops being an answer gets a thread of its own again.
    #[tokio::test]
    async fn a_draft_moves_between_its_own_thread_and_a_conversation() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        sqlx::raw_sql(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'A', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01');
             INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at)
             VALUES ('conversation', 'A', 'Question', '2026-01-01', '2026-01-01', '2026-01-01');
             INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses,
                                   subject, date, body_text, is_read, is_draft, created_at, updated_at)
             VALUES ('incoming', 'A', 'inbox', 'conversation', 'you@example.test', '[]',
                     'Question', '2026-01-01', 'Hello', 1, 0, '2026-01-01', '2026-01-01');",
        )
        .execute(&pool)
        .await
        .unwrap();

        let (own, _) = save(&pool, &queue, &draft_input("A", "new mail"))
            .await
            .unwrap();
        let own_thread = own.thread_id.expect("own thread");

        let mut reply = draft_input("A", "an answer");
        reply.thread_id = Some("conversation".into());
        let (answer, _) = save(&pool, &queue, &reply).await.unwrap();
        assert_eq!(answer.thread_id.as_deref(), Some("conversation"));
        assert_eq!(thread_ids(&pool).await, vec!["conversation".to_string()]);

        let (detached, _) = save(&pool, &queue, &draft_input("A", "new mail again"))
            .await
            .unwrap();
        let detached_thread = detached.thread_id.expect("own thread again");
        assert_ne!(detached_thread, "conversation");
        assert_ne!(detached_thread, own_thread);
        let count: i64 =
            sqlx::query_scalar("SELECT message_count FROM threads WHERE id = 'conversation'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 1, "the conversation no longer counts the draft");

        // Moving to another account files the draft in a thread of that account.
        let (moved, _) = save(&pool, &queue, &draft_input("B", "other account"))
            .await
            .unwrap();
        let moved_thread = moved.thread_id.expect("thread in B");
        let owner: String = sqlx::query_scalar("SELECT account_id FROM threads WHERE id = ?")
            .bind(&moved_thread)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(owner, "B");
        assert_eq!(thread_ids(&pool).await, {
            let mut ids = vec!["conversation".to_string(), moved_thread];
            ids.sort();
            ids
        });
    }

    #[tokio::test]
    async fn a_draft_without_a_chosen_identity_is_stored_under_the_account_address() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        for from in [None, Some(String::new()), Some("  ".to_string())] {
            let mut input = draft_input("A", "body");
            input.from_address = from;
            let (draft, _) = save(&pool, &queue, &input).await.unwrap();
            assert_eq!(draft.from_address.as_deref(), Some("a@example.test"));
        }
    }

    #[tokio::test]
    async fn a_draft_whose_account_has_no_address_names_the_missing_sender() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        sqlx::query("UPDATE accounts SET email = '' WHERE id = 'A'")
            .execute(&pool)
            .await
            .unwrap();
        let mut input = draft_input("A", "body");
        input.from_address = None;
        let error = save(&pool, &queue, &input).await.unwrap_err();
        assert!(matches!(error, super::DraftError::SenderAddressMissing));
        assert_eq!(error.message_key(), "backend.errors.senderAddressMissing");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[tokio::test]
    async fn draft_generation_guards_cover_cached_bodies_and_json_attachments() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        save(&pool, &queue, &draft_input("A", "Saved body"))
            .await
            .unwrap();
        sqlx::query("UPDATE folders SET uidvalidity = 8 WHERE account_id = 'A'")
            .execute(&pool)
            .await
            .unwrap();
        let attachments = serde_json::json!([{
            "filename": "saved.txt", "mime_type": "text/plain", "content_base64": "c2F2ZWQ="
        }])
        .to_string();
        for payload in [None, Some(attachments.as_str())] {
            for generation in [None, Some(7), Some(8)] {
                sqlx::query("UPDATE messages SET remote_id = '42', remote_uidvalidity = ?, draft_attachments_json = ? WHERE id = 'draft'")
                    .bind(generation).bind(payload).execute(&pool).await.unwrap();
                let listed = super::list(&pool).await;
                let loaded = super::load(&pool, &pool, &queue, "draft").await;
                if generation == Some(8) {
                    let listed = listed.unwrap();
                    let loaded = loaded.unwrap().unwrap();
                    assert_eq!(listed[0].body, "Saved body");
                    assert_eq!(loaded.body, "Saved body");
                    assert_eq!(loaded.attachments.len(), usize::from(payload.is_some()));
                } else {
                    let key = if generation.is_none() {
                        "imapUidValidityMissing"
                    } else {
                        "imapUidValidityChanged"
                    };
                    let unavailable = listed.unwrap().remove(0);
                    assert!(unavailable.content_error.unwrap().contains(key));
                    assert!(unavailable.body.is_empty());
                    assert!(unavailable.attachments.is_empty());
                    assert!(loaded.unwrap_err().to_string().contains(key));
                }
            }
        }
        for local_id in [None, Some("import-123e4567-e89b-12d3-a456-426614174000")] {
            sqlx::query(
                "UPDATE messages SET remote_id = ?, remote_uidvalidity = NULL WHERE id = 'draft'",
            )
            .bind(local_id)
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("UPDATE folders SET uidvalidity = 9")
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(super::list(&pool).await.unwrap()[0].body, "Saved body");
            assert_eq!(
                super::load(&pool, &pool, &queue, "draft")
                    .await
                    .unwrap()
                    .unwrap()
                    .attachments
                    .len(),
                1
            );
        }
    }

    #[tokio::test]
    async fn draft_list_keeps_valid_entries_alongside_unavailable_content() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        for (id, account, remote_id, generation) in [
            ("local", "A", None, None),
            (
                "imported",
                "A",
                Some("import-123e4567-e89b-12d3-a456-426614174000"),
                None,
            ),
            ("verified", "B", Some("42"), Some(8)),
            ("legacy", "A", Some("43"), None),
            ("mismatched", "B", Some("44"), Some(7)),
        ] {
            let mut input = draft_input(account, "Secret body");
            input.id = Some(id.into());
            input.to = vec!["secret@example.test".into()];
            input.cc = input.to.clone();
            input.bcc = input.to.clone();
            input.body_html = Some("<p>Secret HTML</p>".into());
            input.signature_override_text = Some("Secret signature".into());
            input.signature_override_html = Some("<p>Secret signature</p>".into());
            input.reply_to = Some("secret@example.test".into());
            input.send_options = Some(serde_json::json!({"priority": "high"}));
            input.attachments = vec![super::OutgoingAttachmentInput {
                filename: "secret.txt".into(),
                mime_type: "text/plain".into(),
                content_base64: "c2VjcmV0".into(),
                content_id: None,
                inline: false,
            }];
            save(&pool, &queue, &input).await.unwrap();
            sqlx::query("UPDATE messages SET remote_id = ?, remote_uidvalidity = ? WHERE id = ?")
                .bind(remote_id)
                .bind(generation)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE folders SET uidvalidity = 8")
            .execute(&pool)
            .await
            .unwrap();
        let drafts = super::list(&pool).await.unwrap();
        assert_eq!(drafts.len(), 5);
        for draft in drafts {
            if matches!(draft.id.as_str(), "legacy" | "mismatched") {
                let error: serde_json::Value =
                    serde_json::from_str(draft.content_error.as_ref().unwrap()).unwrap();
                assert_eq!(error["params"]["folder"], "Drafts");
                assert_eq!(
                    error["key"],
                    if draft.id == "legacy" {
                        "backend.errors.imapUidValidityMissing"
                    } else {
                        "backend.errors.imapUidValidityChanged"
                    }
                );
                assert!(draft.remote_error.is_none());
                let mut payload = serde_json::to_value(&draft).unwrap();
                for metadata in [
                    "id",
                    "account_id",
                    "thread_id",
                    "updated_at",
                    "revision",
                    "content_error",
                ] {
                    payload.as_object_mut().unwrap().remove(metadata);
                }
                assert!(
                    payload.as_object().unwrap().values().all(|value| {
                        value.is_null()
                            || value.as_str() == Some("")
                            || value.as_bool() == Some(false)
                            || value.as_array().is_some_and(Vec::is_empty)
                    }),
                    "content leaked: {payload}"
                );
                assert!(super::load(&pool, &pool, &queue, &draft.id).await.is_err());
            } else {
                assert!(draft.content_error.is_none());
                assert_eq!(draft.body, "Secret body");
                assert_eq!(draft.attachments.len(), 1);
                assert_eq!(
                    super::load(&pool, &pool, &queue, &draft.id)
                        .await
                        .unwrap()
                        .unwrap()
                        .body,
                    "Secret body"
                );
            }
        }
    }

    #[tokio::test]
    async fn draft_list_revalidates_each_snapshot_after_identity_change_or_removal() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        for id in ["stable", "reuploaded", "changed", "removed"] {
            let mut input = draft_input("A", "Saved body");
            input.id = Some(id.into());
            input.body_html = Some("<p>Saved HTML</p>".into());
            save(&pool, &queue, &input).await.unwrap();
        }
        sqlx::raw_sql(
            "UPDATE folders SET uidvalidity = 8;
            UPDATE messages SET remote_id = '42', remote_uidvalidity = 8 WHERE id <> 'stable';",
        )
        .execute(&pool)
        .await
        .unwrap();
        let snapshot = super::draft_list_snapshot(&pool).await.unwrap();
        // An autosave re-upload replaces the UID within the generation; a row
        // adopted under another generation is a different mailbox's content.
        sqlx::raw_sql(
            "UPDATE messages SET remote_id = '43' WHERE id = 'reuploaded';
            UPDATE messages SET remote_uidvalidity = 9 WHERE id = 'changed';
            DELETE FROM messages WHERE id = 'removed';",
        )
        .execute(&pool)
        .await
        .unwrap();
        let drafts = super::finish_draft_list(&pool, snapshot).await.unwrap();
        assert_eq!(drafts.len(), 4);
        for draft in drafts {
            if matches!(draft.id.as_str(), "stable" | "reuploaded") {
                assert!(draft.content_error.is_none(), "{}", draft.id);
                assert_eq!(draft.body, "Saved body");
            } else {
                assert!(draft
                    .content_error
                    .unwrap()
                    .contains("imapUidValidityChanged"));
                assert!(draft.body.is_empty());
                assert!(draft.body_html.is_none());
                assert!(draft.attachments.is_empty());
            }
        }
        pool.close().await;
        assert!(
            super::list(&pool).await.is_err(),
            "database failures must still fail the list"
        );
    }

    #[tokio::test]
    async fn draft_fallback_preserves_an_exact_remote_folder_with_a_legacy_id() {
        let pool = draft_test_pool().await;
        sqlx::query("INSERT INTO folders (id, account_id, name, full_path, remote_id, folder_type, created_at, updated_at) VALUES ('drafts-legacy', 'A', 'Drafts', 'Drafts', 'Drafts', 'custom', '', '')").execute(&pool).await.unwrap();
        let (draft, _) = save(
            &pool,
            &crate::sync::queue::SyncQueue::new(),
            &draft_input("A", "Body"),
        )
        .await
        .unwrap();
        let folder: String = sqlx::query_scalar("SELECT folder_id FROM messages WHERE id = ?")
            .bind(&draft.id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(folder, "drafts-legacy");
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM folders WHERE account_id = 'A'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn draft_reads_sanitize_legacy_html_before_the_repair_finishes() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        let (draft, _) = save(&pool, &queue, &draft_input("A", "Body"))
            .await
            .unwrap();
        sqlx::query("UPDATE messages SET body_html = '<p onclick=bad()>Hi<script>bad()</script></p>' WHERE id = ?")
            .bind(&draft.id).execute(&pool).await.unwrap();
        let listed = super::list(&pool).await.unwrap();
        assert_eq!(listed[0].body_html.as_deref(), Some("<p>Hi</p>"));
        let loaded = load_draft_inner(&pool, &pool, &draft.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.body_html.as_deref(), Some("<p>Hi</p>"));
    }

    #[tokio::test]
    async fn cached_draft_load_does_not_wait_for_the_write_pool() {
        let dir = tempfile::tempdir().unwrap();
        let pools = crate::db::connect_pools(dir.path().join("satchel.db"))
            .await
            .unwrap();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at) VALUES ('A', 'A', 'a@example.test', 'imap', '{}', '', '2026-01-01', '2026-01-01')").execute(&pools.write).await.unwrap();
        save(
            &pools.write,
            &crate::sync::queue::SyncQueue::new(),
            &draft_input("A", "Cached body"),
        )
        .await
        .unwrap();
        let first = pools.write.acquire().await.unwrap();
        let second = pools.write.acquire().await.unwrap();
        let draft = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            load_draft_inner(pools.read.as_ref(), &pools.write, "draft"),
        )
        .await
        .expect("cached draft uses read pool")
        .unwrap()
        .unwrap();
        assert_eq!(draft.body, "Cached body");
        drop((first, second));
    }

    #[tokio::test]
    async fn imap_failed_draft_upload_and_discard_keep_an_editable_local_revision() {
        use super::DraftError;
        use crate::sync::{
            errors::{SyncError, IMAP_UID_EXPUNGE_UNSUPPORTED},
            worker::{settle_action, Outcome},
        };

        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        sqlx::query("UPDATE accounts SET provider = 'imap' WHERE id = 'A'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO threads (id, account_id, subject, participants, message_count, unread_count, has_attachments, workflow_state, board_column, priority, last_message_date, created_at, updated_at) VALUES ('thread', 'A', 'Subject', '[]', 1, 0, 0, 'inbox', 'inbox', 0, '2026-01-01', '2026-01-01', '2026-01-01')")
            .execute(&pool)
            .await
            .unwrap();
        let mut input = draft_input("A", "latest local edits");
        input.thread_id = Some("thread".into());
        let (stored, _) = save(&pool, &queue, &input).await.unwrap();
        let messages = crate::db::messages::MessageReadRepository::new(&pool);
        sqlx::query(
            "UPDATE messages SET remote_draft_id = '<old@example.test>' WHERE id = 'draft'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let upload = queue.claim_next(&pool).await.unwrap().unwrap();
        settle_action(
            &pool,
            &queue,
            &upload,
            Err(SyncError::Permanent(
                "backend.errors.imapDraftSyncUnsupported".into(),
            )),
        )
        .await
        .unwrap();
        assert!(discard(&pool, &queue, "draft").await.unwrap());
        assert!(discard(&pool, &queue, "draft").await.unwrap());
        assert!(
            super::list(&pool).await.unwrap().is_empty(),
            "a queued discard must be hidden across app restarts"
        );
        assert!(load_draft_inner(&pool, &pool, "draft")
            .await
            .unwrap()
            .is_none());
        let deletion = queue.claim_next(&pool).await.unwrap().unwrap();
        assert_eq!(deletion.payload["kind"], "delete_draft");
        let discard_revision = deletion.payload["discard_revision"].as_i64().unwrap();
        assert!(messages
            .list_messages_preview("thread")
            .await
            .unwrap()
            .is_empty());
        assert!(matches!(
            save(&pool, &queue, &input).await,
            Err(DraftError::GoneElsewhere)
        ));
        let wait = settle_action(
            &pool,
            &queue,
            &deletion,
            Err(SyncError::Transient("offline".into())),
        )
        .await
        .unwrap();
        assert!(matches!(wait, Outcome::Retry { .. }));
        assert!(super::list(&pool).await.unwrap().is_empty());
        assert!(messages.list_messages("thread").await.unwrap().is_empty());

        // A fresh worker sees the same durable intent after a restart.
        let queue = crate::sync::queue::SyncQueue::new();
        assert!(queue.claim_next(&pool).await.unwrap().is_none());
        queue.requeue(&pool, &deletion.id).await.unwrap();
        let deletion = queue.claim_next(&pool).await.unwrap().unwrap();
        assert_eq!(
            deletion.payload["discard_revision"].as_i64(),
            Some(stored.revision)
        );
        settle_action(
            &pool,
            &queue,
            &deletion,
            Err(SyncError::Permanent(IMAP_UID_EXPUNGE_UNSUPPORTED.into())),
        )
        .await
        .unwrap();
        assert!(queue.claim_next(&pool).await.unwrap().is_none());
        assert_eq!(
            super::list(&pool).await.unwrap()[0].body,
            "latest local edits"
        );
        assert_eq!(
            messages
                .list_messages_preview("thread")
                .await
                .unwrap()
                .len(),
            1
        );
        let failed = queue.list_failed_sync_actions(&pool).await.unwrap();
        assert_eq!(failed.len(), 1);
        assert_eq!(
            failed[0].last_error.as_deref(),
            Some(IMAP_UID_EXPUNGE_UNSUPPORTED)
        );
        assert_eq!(
            queue
                .requeue_failed_remote_mutations_with_drafts(&pool)
                .await
                .unwrap(),
            (1, true)
        );
        assert!(super::list(&pool).await.unwrap().is_empty());
        let again = queue.claim_next(&pool).await.unwrap().unwrap();
        assert_eq!(again.id, deletion.id);
        settle_action(
            &pool,
            &queue,
            &again,
            Err(SyncError::Permanent(IMAP_UID_EXPUNGE_UNSUPPORTED.into())),
        )
        .await
        .unwrap();
        let (saved, _) = save(&pool, &queue, &draft_input("A", "edited after refusal"))
            .await
            .unwrap();
        assert_eq!(saved.id, "draft");
        assert_eq!(saved.body, "edited after refusal");
        assert!(queue
            .list_failed_sync_actions(&pool)
            .await
            .unwrap()
            .is_empty());
        super::finish_remote_discard(&pool, "draft", "A", discard_revision)
            .await
            .unwrap();
        let draft = load_draft_inner(&pool, &pool, "draft")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(draft.body, "edited after refusal");
        assert!(discard(&pool, &queue, "draft").await.unwrap());
        super::finish_remote_discard(&pool, "draft", "A", saved.revision)
            .await
            .unwrap();
        assert!(load_draft_inner(&pool, &pool, "draft")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn local_save_completes_while_remote_sync_is_blocked() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        let lock = REMOTE_DRAFT_SYNC_LOCK.get_or_init(|| Mutex::new(()));
        let _blocked_remote = lock.lock().await;

        let (first, _) = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            save(&pool, &queue, &draft_input("A", "first revision")),
        )
        .await
        .expect("local save must not wait for remote")
        .expect("first save");
        let first_action: String =
            sqlx::query_scalar("SELECT id FROM sync_queue WHERE action_type = ?")
                .bind(ACTION_SYNC_DRAFT)
                .fetch_one(&pool)
                .await
                .expect("first queued upload");
        sqlx::query("UPDATE sync_queue SET status = 'sending' WHERE id = ?")
            .bind(&first_action)
            .execute(&pool)
            .await
            .expect("start first upload");
        let (latest, _) = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            save(&pool, &queue, &draft_input("A", "latest revision")),
        )
        .await
        .expect("latest local revision must not wait for remote")
        .expect("latest save");

        assert_eq!(first.id, latest.id);
        assert_eq!(latest.body, "latest revision");
        let persisted: String =
            sqlx::query_scalar("SELECT body_text FROM messages WHERE id = 'draft'")
                .fetch_one(&pool)
                .await
                .expect("persisted body");
        assert_eq!(persisted, "latest revision");

        // The latest upload survives a worker restart, even when the old one
        // was already claimed before the process stopped.
        let actions: Vec<(String, String)> = sqlx::query_as(
            "SELECT id, status FROM sync_queue WHERE action_type = ? ORDER BY rowid",
        )
        .bind(ACTION_SYNC_DRAFT)
        .fetch_all(&pool)
        .await
        .expect("queued uploads");
        assert_eq!(actions.len(), 2);
        assert_eq!(
            queue.reset_sending(&pool).await.expect("startup recovery"),
            1
        );
        let status: String = sqlx::query_scalar("SELECT status FROM sync_queue WHERE id = ?")
            .bind(&actions[0].0)
            .fetch_one(&pool)
            .await
            .expect("recovered upload");
        assert_eq!(status, "pending");
        drop(_blocked_remote);
        let old_action = queue
            .claim_next(&pool)
            .await
            .expect("claim")
            .expect("old upload");
        assert_eq!(old_action.id, actions[0].0);
        execute_queued_draft_sync(&pool, &queue, &old_action)
            .await
            .expect("superseded upload skips the provider");
    }

    #[tokio::test]
    async fn a_save_from_a_stale_editor_is_refused() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        let (first, _) = save(&pool, &queue, &draft_input("A", "first"))
            .await
            .expect("first save");
        assert_eq!(first.revision, 1);

        let mut window_a = draft_input("A", "edit from window A");
        window_a.expected_revision = Some(first.revision);
        let (second, _) = save(&pool, &queue, &window_a)
            .await
            .expect("current editor saves");
        assert_eq!(second.revision, 2);

        // Thread-wide updates touch updated_at; they must not read as an edit.
        sqlx::query("UPDATE messages SET is_read = 1, updated_at = 'later' WHERE id = 'draft'")
            .execute(&pool)
            .await
            .expect("thread-wide update");
        let mut window_a_again = draft_input("A", "still window A");
        window_a_again.expected_revision = Some(second.revision);
        let (third, _) = save(&pool, &queue, &window_a_again)
            .await
            .expect("unrelated bump is not a conflict");

        let mut window_b = draft_input("A", "stale window B");
        window_b.expected_revision = Some(first.revision);
        let error = save(&pool, &queue, &window_b)
            .await
            .expect_err("stale editor is refused");
        assert_eq!(error.message_key(), "backend.errors.draftChangedElsewhere");
        let body: String = sqlx::query_scalar("SELECT body_text FROM messages WHERE id = 'draft'")
            .fetch_one(&pool)
            .await
            .expect("body");
        assert_eq!(body, "still window A");

        discard(&pool, &queue, "draft")
            .await
            .expect("sent or discarded elsewhere");
        let mut after_delete = draft_input("A", "would resurrect");
        after_delete.expected_revision = Some(third.revision);
        let error = save(&pool, &queue, &after_delete)
            .await
            .expect_err("a vanished draft is not recreated");
        assert_eq!(error.message_key(), "backend.errors.draftGoneElsewhere");
    }

    #[tokio::test]
    async fn account_change_moves_local_draft_and_queues_old_remote_identity() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        save(&pool, &queue, &draft_input("A", "body"))
            .await
            .expect("draft under A");
        sqlx::query("UPDATE messages SET remote_draft_id = 'remote-A', remote_id = 'message-A', remote_uid = '9' WHERE id = 'draft'")
            .execute(&pool).await.expect("remote identity");

        let (draft, _) = save(&pool, &queue, &draft_input("B", "body for B"))
            .await
            .expect("move to B");
        assert_eq!(draft.id, "draft");
        assert_eq!(draft.account_id, "B");
        assert_eq!(draft.body, "body for B");
        let identity: (String, String, Option<String>, Option<String>, Option<String>) =
            sqlx::query_as("SELECT m.account_id, f.account_id, m.remote_draft_id, m.remote_id, m.remote_uid FROM messages m JOIN folders f ON f.id = m.folder_id WHERE m.id = 'draft'")
                .fetch_one(&pool).await.expect("moved identity");
        assert_eq!(identity, ("B".into(), "B".into(), None, None, None));
        let (queue_account, payload): (String, String) = sqlx::query_as(
            "SELECT account_id, payload FROM sync_queue WHERE action_type = 'remote_mutation'",
        )
        .fetch_one(&pool)
        .await
        .expect("old remote cleanup");
        assert_eq!(queue_account, "A");
        assert!(payload.contains("remote-A"), "{payload}");
        assert!(payload.contains("message-A"), "{payload}");
    }

    #[tokio::test]
    async fn remote_save_finishing_after_account_change_cleans_up_its_old_copy() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        save(&pool, &queue, &draft_input("A", "body"))
            .await
            .expect("draft under A");
        save(&pool, &queue, &draft_input("B", "body for B"))
            .await
            .expect("move to B while A upload is in flight");

        record_remote_draft_id(
            &pool,
            &queue,
            "draft",
            "A",
            "late-remote-A".into(),
            None,
            None,
        )
        .await
        .expect("record late upload");

        let current: (String, Option<String>) =
            sqlx::query_as("SELECT account_id, remote_draft_id FROM messages WHERE id = 'draft'")
                .fetch_one(&pool)
                .await
                .expect("current draft");
        assert_eq!(current, ("B".into(), None));
        let (account_id, payload): (String, String) = sqlx::query_as(
            "SELECT account_id, payload FROM sync_queue WHERE action_type = 'remote_mutation'",
        )
        .fetch_one(&pool)
        .await
        .expect("cleanup for in-flight upload");
        assert_eq!(account_id, "A");
        assert!(payload.contains("late-remote-A"), "{payload}");
    }

    #[tokio::test]
    async fn switching_back_cancels_a_failed_old_remote_delete() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        save(&pool, &queue, &draft_input("A", "first A"))
            .await
            .expect("first A save");
        sqlx::query("DELETE FROM sync_queue WHERE action_type = ?")
            .bind(ACTION_SYNC_DRAFT)
            .execute(&pool)
            .await
            .expect("first A upload completed");
        sqlx::query("UPDATE messages SET remote_draft_id = 'remote-A' WHERE id = 'draft'")
            .execute(&pool)
            .await
            .expect("remote A identity");
        save(&pool, &queue, &draft_input("B", "B revision"))
            .await
            .expect("switch to B");
        sqlx::query("UPDATE sync_queue SET status = 'failed' WHERE account_id = 'A' AND action_type = 'remote_mutation'")
            .execute(&pool)
            .await
            .expect("old A delete failed");
        save(&pool, &queue, &draft_input("A", "latest A"))
            .await
            .expect("switch back to A");

        let failed_cleanup: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sync_queue WHERE account_id = 'A' AND action_type = 'remote_mutation'",
        )
        .fetch_one(&pool)
        .await
        .expect("obsolete cleanup count");
        assert_eq!(failed_cleanup, 0);
        assert_eq!(
            queue
                .requeue_failed_remote_mutations(&pool)
                .await
                .expect("retry old failures"),
            0
        );
        let ordered: Vec<String> = sqlx::query_scalar(
            "SELECT action_type FROM sync_queue WHERE account_id = 'A' ORDER BY rowid",
        )
        .fetch_all(&pool)
        .await
        .expect("A action order");
        assert_eq!(ordered, vec![ACTION_SYNC_DRAFT]);
    }

    #[tokio::test]
    async fn an_inflight_delete_that_fails_after_switch_back_is_removed_before_upload() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        save(&pool, &queue, &draft_input("A", "first A"))
            .await
            .expect("first A save");
        sqlx::query("DELETE FROM sync_queue WHERE action_type = ?")
            .bind(ACTION_SYNC_DRAFT)
            .execute(&pool)
            .await
            .expect("first A upload completed");
        sqlx::query("UPDATE messages SET remote_draft_id = 'remote-A' WHERE id = 'draft'")
            .execute(&pool)
            .await
            .expect("remote A identity");
        save(&pool, &queue, &draft_input("B", "B revision"))
            .await
            .expect("switch to B");
        sqlx::query("UPDATE sync_queue SET status = 'sending' WHERE account_id = 'A' AND action_type = 'remote_mutation'")
            .execute(&pool)
            .await
            .expect("claim old A deletion");
        save(&pool, &queue, &draft_input("A", "latest A"))
            .await
            .expect("switch back to A");
        let sending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sync_queue WHERE account_id = 'A' AND status = 'sending'",
        )
        .fetch_one(&pool)
        .await
        .expect("sending cleanup");
        assert_eq!(
            sending, 1,
            "an already claimed deletion cannot be cancelled by save"
        );

        // The account's queue worker settles this action before starting the
        // later A upload; its executor then removes the failed obsolete row.
        sqlx::query("UPDATE sync_queue SET status = 'failed' WHERE account_id = 'A' AND action_type = 'remote_mutation'")
            .execute(&pool)
            .await
            .expect("old A deletion failed");
        let mut tx = pool.begin().await.expect("cleanup transaction");
        assert_eq!(
            cancel_obsolete_draft_deletions(&mut tx, "draft", "A")
                .await
                .expect("cancel obsolete failure"),
            1
        );
        tx.commit().await.expect("commit cancellation");
        assert_eq!(
            queue
                .requeue_failed_remote_mutations(&pool)
                .await
                .expect("retry old failures"),
            0
        );
    }

    #[tokio::test]
    async fn retrying_failed_cleanup_before_switch_back_still_cancels_it() {
        let pool = draft_test_pool().await;
        let queue = crate::sync::queue::SyncQueue::new();
        save(&pool, &queue, &draft_input("A", "first A"))
            .await
            .expect("first A save");
        sqlx::query("DELETE FROM sync_queue WHERE action_type = ?")
            .bind(ACTION_SYNC_DRAFT)
            .execute(&pool)
            .await
            .expect("first A upload completed");
        sqlx::query("UPDATE messages SET remote_draft_id = 'remote-A' WHERE id = 'draft'")
            .execute(&pool)
            .await
            .expect("remote A identity");
        save(&pool, &queue, &draft_input("B", "B revision"))
            .await
            .expect("switch to B");
        sqlx::query("UPDATE sync_queue SET status = 'failed' WHERE account_id = 'A' AND action_type = 'remote_mutation'")
            .execute(&pool)
            .await
            .expect("old A deletion failed");
        assert_eq!(
            queue
                .requeue_failed_remote_mutations(&pool)
                .await
                .expect("user retry"),
            1
        );
        save(&pool, &queue, &draft_input("A", "latest A"))
            .await
            .expect("switch back to A");
        let old_cleanup: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sync_queue WHERE account_id = 'A' AND action_type = 'remote_mutation'",
        )
        .fetch_one(&pool)
        .await
        .expect("old cleanup count");
        assert_eq!(old_cleanup, 0);
    }

    #[tokio::test]
    async fn discard_projection_failure_uses_thread_persistence_key_without_sql_detail() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::raw_sql(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES('account', 'Account', 'me@example.test', 'imap', '{}', '', '2026-01-01', '2026-01-01');
             INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'Drafts',
                    '2026-01-01', '2026-01-01'),
                   ('inbox', 'account', 'Inbox', 'INBOX', 'inbox', 'INBOX',
                    '2026-01-01', '2026-01-01');
             INSERT INTO threads
             (id, account_id, subject, last_message_date, message_count, unread_count,
              created_at, updated_at)
             VALUES('thread', 'account', 'Subject', '2026-01-01', 2, 0,
                    '2026-01-01', '2026-01-01');
             INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, to_addresses, subject,
              date, is_read, is_draft, created_at, updated_at)
             VALUES('message', 'account', 'inbox', 'thread', 'sender@example.test', '[]',
                    'Subject', '2026-01-01', 1, 0, '2026-01-01', '2026-01-01'),
                   ('draft', 'account', 'drafts', 'thread', 'me@example.test', '[]',
                    'Subject', '2026-01-02', 1, 1, '2026-01-01', '2026-01-01');
             CREATE TRIGGER fail_thread_projection BEFORE UPDATE ON threads
             BEGIN SELECT RAISE(ABORT, 'private draft SQL detail'); END;",
        )
        .execute(&pool)
        .await
        .expect("fixture");
        let queue = crate::sync::queue::SyncQueue::new();

        let error = discard(&pool, &queue, "draft")
            .await
            .expect_err("projection failure");
        let serialized: serde_json::Value = serde_json::from_str(&error.encoded()).unwrap();

        assert_eq!(
            serialized,
            serde_json::json!({ "key": "backend.errors.threadPersistenceFailed" })
        );
        assert!(!serialized.to_string().contains("private draft SQL detail"));
    }

    #[tokio::test]
    async fn a_trashed_draft_cannot_be_reopened_as_an_active_draft() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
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
             VALUES ('trash', 'account', 'Trash', 'Trash', 'trash', 'Trash', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, from_address, to_addresses, subject, date,
              body_text, is_read, is_draft, created_at, updated_at)
             VALUES ('draft', 'account', 'trash', 'me@example.com', '[]', 'Discarded', ?,
                     'Body', 1, 1, ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("draft");

        assert!(load_draft_inner(&pool, &pool, "draft")
            .await
            .expect("load")
            .is_none());
    }

    #[tokio::test]
    async fn imported_draft_hydrates_cached_remote_attachments_before_editing() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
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
             VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'Drafts', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, message_id_header, from_address,
              to_addresses, subject, date, body_text, is_read, is_draft, remote_id,
              created_at, updated_at)
             VALUES ('draft', 'account', 'drafts', NULL, '<draft@example.com>',
                     'me@example.com', '[]', 'Draft', ?, 'Body', 1, 1, '42', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("draft");
        let cache_path =
            std::env::temp_dir().join(format!("satchel-draft-attachment-{}", uuid::Uuid::new_v4()));
        tokio::fs::write(&cache_path, b"attachment body")
            .await
            .expect("cache");
        sqlx::query(
            "INSERT INTO attachments
             (id, message_id, filename, content_type, content_id, is_inline, cached_path,
              remote_uid, remote_part_id, created_at)
             VALUES ('attachment', 'draft', 'note.txt', 'text/plain', NULL, 0, ?,
                     '42', 'part-1', ?)",
        )
        .bind(cache_path.to_string_lossy().to_string())
        .bind(&now)
        .execute(&pool)
        .await
        .expect("attachment");

        let error = load_draft_inner(&pool, &pool, "draft").await.unwrap_err();
        assert!(error.contains("imapUidValidityMissing"));
        sqlx::raw_sql(
            "UPDATE messages SET remote_uidvalidity = 7;
            UPDATE folders SET uidvalidity = 8;",
        )
        .execute(&pool)
        .await
        .unwrap();
        let error = load_draft_inner(&pool, &pool, "draft").await.unwrap_err();
        assert!(error.contains("imapUidValidityChanged"));

        // A verified cache remains usable without downloading the draft again.
        use sha2::{Digest, Sha256};
        let prefix: String = Sha256::digest(b"attachment:imap:7")
            .iter()
            .take(12)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let verified_path =
            cache_path.with_file_name(format!("{prefix}-{}-note.txt", uuid::Uuid::new_v4()));
        tokio::fs::rename(&cache_path, &verified_path)
            .await
            .unwrap();
        sqlx::query("UPDATE attachments SET cached_path = ?")
            .bind(verified_path.to_string_lossy().as_ref())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE folders SET uidvalidity = 7")
            .execute(&pool)
            .await
            .unwrap();
        assert!(super::snapshot_for_discard(&pool, "draft")
            .await
            .unwrap()
            .is_none());
        let draft = load_draft_inner(&pool, &pool, "draft")
            .await
            .expect("load")
            .expect("draft dto");
        assert_eq!(draft.attachments.len(), 1);
        assert_eq!(draft.attachments[0].filename, "note.txt");
        assert_eq!(draft.attachments[0].mime_type, "text/plain");
        assert_eq!(draft.attachments[0].content_base64, "YXR0YWNobWVudCBib2R5");
        let stored: String =
            sqlx::query_scalar("SELECT draft_attachments_json FROM messages WHERE id = 'draft'")
                .fetch_one(&pool)
                .await
                .expect("stored attachments");
        assert!(stored.contains("note.txt"));
        let _ = tokio::fs::remove_file(verified_path).await;
    }

    /// attachments.message_id carries no ON DELETE clause, so discarding a
    /// draft that has attachment rows used to die on the foreign key.
    #[tokio::test]
    async fn discarding_a_draft_with_attachments_survives_the_foreign_key() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        // The app connects with foreign_keys(true); the test must too, or the
        // regression this guards against cannot fire at all.
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&pool)
            .await
            .expect("fk pragma");
        sqlx::migrate!("./src/db/migrations")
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
             VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'Drafts', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, to_addresses, subject, date,
              body_text, is_read, is_draft, created_at, updated_at)
             VALUES ('draft', 'account', 'drafts', NULL, 'me@example.com', '[]', 'Betreff', ?,
                     'Text', 1, 1, ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("draft");
        sqlx::query(
            "INSERT INTO attachments
             (id, message_id, filename, content_type, is_inline, created_at)
             VALUES ('attachment', 'draft', 'liste.xlsx', 'application/vnd.ms-excel', 0, ?)",
        )
        .bind(&now)
        .execute(&pool)
        .await
        .expect("attachment");

        let queue = crate::sync::queue::SyncQueue::new();
        delete_after_send(&pool, &queue, "draft")
            .await
            .expect("discard with attachment");

        let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("messages");
        let attachments: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments")
            .fetch_one(&pool)
            .await
            .expect("attachments");
        assert_eq!((messages, attachments), (0, 0));
    }

    /// The provider half of a discard goes to the queue. Doing it inline meant
    /// a rate-limited Gmail — blocks run up to an hour — could refuse the
    /// delete outright, leaving the draft in the conversation with an error
    /// nobody can act on.
    #[tokio::test]
    async fn discarding_queues_the_remote_delete_instead_of_awaiting_it() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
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
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, to_addresses, subject, date,
              body_text, is_read, is_draft, remote_id, remote_draft_id, created_at, updated_at)
             VALUES ('draft', 'account', 'drafts', NULL, 'me@example.com', '[]', 'Betreff', ?,
                     'Text', 1, 1, 'msg-42', 'r-7', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("draft");

        let queue = crate::sync::queue::SyncQueue::new();
        super::discard(&pool, &queue, "draft")
            .await
            .expect("discard");

        let gone: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE id = 'draft'")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(gone, 0, "the local draft goes immediately");
        let queued: String = sqlx::query_scalar(
            "SELECT payload FROM sync_queue WHERE action_type = 'remote_mutation'",
        )
        .fetch_one(&pool)
        .await
        .expect("queued remote delete");
        assert!(queued.contains("delete_draft"), "{queued}");
        assert!(queued.contains("r-7"), "{queued}");
    }

    #[tokio::test]
    async fn a_sent_imap_draft_is_deleted_in_the_uploaded_revision_or_kept() {
        // An upload with and without APPENDUID, on a draft never synced since.
        for uploaded in [Some("42:9".to_string()), None] {
            let pool = draft_test_pool().await;
            let queue = crate::sync::queue::SyncQueue::new();
            save(&pool, &queue, &draft_input("A", "body"))
                .await
                .expect("draft");
            record_remote_draft_id(
                &pool,
                &queue,
                "draft",
                "A",
                "ref".into(),
                None,
                uploaded.clone(),
            )
            .await
            .expect("upload recorded");
            sqlx::query("DELETE FROM sync_queue")
                .execute(&pool)
                .await
                .expect("upload done");
            let revision: i64 = sqlx::query_scalar(
                "SELECT draft_revision + provider_draft_revision FROM messages WHERE id = 'draft'",
            )
            .fetch_one(&pool)
            .await
            .expect("revision");

            super::cleanup_sent_draft(&pool, &queue, "A", "draft", None, Some(revision), None)
                .await
                .expect("cleanup");

            let expected: Vec<String> = sqlx::query_scalar(
                "SELECT json_extract(payload, '$.expected_version') FROM sync_queue
                 WHERE action_type = 'remote_mutation'",
            )
            .fetch_all(&pool)
            .await
            .expect("delete jobs");
            assert_eq!(expected, uploaded.into_iter().collect::<Vec<_>>());
        }
    }

    #[tokio::test]
    async fn outlook_deletes_carry_the_stored_version_and_a_sent_draft_without_one_stays() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        for sql in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'outlook', '{}', '', '', '')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'drafts', '', '')",
            "INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses, subject, date, is_draft, remote_id, remote_draft_id, remote_draft_version, created_at, updated_at)
             VALUES ('discarded', 'account', 'drafts', 'me@example.com', '[]', 'S', '', 1, 'r1', 'r1', 'W/\"a\"', '', ''),
                    ('sent', 'account', 'drafts', 'me@example.com', '[]', 'S', '', 1, 'r2', 'r2', NULL, '', '')",
        ] {
            sqlx::query(sql).execute(&pool).await.expect("fixture");
        }
        let queue = crate::sync::queue::SyncQueue::new();
        super::discard(&pool, &queue, "discarded")
            .await
            .expect("discard");
        super::cleanup_sent_draft(&pool, &queue, "account", "sent", None, Some(0), None)
            .await
            .expect("cleanup");
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("count");
        assert_eq!(left, 0, "both local drafts are gone");

        let queued: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT json_extract(payload, '$.remote_draft_id'),
                    json_extract(payload, '$.expected_version')
             FROM sync_queue WHERE action_type = 'remote_mutation'",
        )
        .fetch_all(&pool)
        .await
        .expect("queue");
        assert_eq!(queued, [("r1".into(), Some("W/\"a\"".into()))]);
    }

    /// The delete queued after a send is for the version the send left on the
    /// server; a webmail edit since then must survive it.
    #[tokio::test]
    async fn the_cleanup_after_a_send_queues_a_delete_for_that_server_version() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        for sql in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'gmail', '{}', '', '', '')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'DRAFT', '', '')",
            "INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses, subject, date,
              is_read, is_draft, remote_id, remote_draft_id, remote_draft_version, created_at, updated_at)
             VALUES ('draft', 'account', 'drafts', 'me@example.com', '[]', 'S', '', 1, 1, 'msg-42', 'r-7', 'msg-42', '', '')",
        ] {
            sqlx::query(sql).execute(&pool).await.expect("seed");
        }
        let queue = crate::sync::queue::SyncQueue::new();
        super::cleanup_sent_draft(&pool, &queue, "account", "draft", None, Some(0), None)
            .await
            .expect("cleanup");
        let queued: String = sqlx::query_scalar(
            "SELECT payload FROM sync_queue WHERE action_type = 'remote_mutation'",
        )
        .fetch_one(&pool)
        .await
        .expect("queued remote delete");
        assert!(
            queued.contains(r#""expected_version":"msg-42""#),
            "{queued}"
        );
        assert!(queued.contains("r-7"), "{queued}");
    }

    /// A draft written inside a conversation is a message of that thread.
    /// Discarding it has to leave the thread's projection correct — and take
    /// the thread with it when the draft was the only message left.
    #[tokio::test]
    async fn discarding_a_thread_draft_refreshes_the_conversation() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("./src/db/migrations")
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
             VALUES ('drafts', 'account', 'Drafts', 'Drafts', 'drafts', 'Drafts', ?, ?),
                    ('inbox', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folders");
        for (thread_id, subject) in [("th-kept", "Mit Antwort"), ("th-lonely", "Nur Entwurf")] {
            sqlx::query(
                "INSERT INTO threads
                 (id, account_id, subject, participants, message_count, unread_count,
                  has_attachments, workflow_state, board_column, priority, last_message_date,
                  created_at, updated_at)
                 VALUES (?, 'account', ?, '[]', 2, 0, 0, 'inbox', 'inbox', 0, ?, ?, ?)",
            )
            .bind(thread_id)
            .bind(subject)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .execute(&pool)
            .await
            .expect("thread");
        }
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, to_addresses, subject, date,
              body_text, is_read, is_draft, created_at, updated_at)
             VALUES ('incoming', 'account', 'inbox', 'th-kept', 'you@example.com', '[]',
                     'Mit Antwort', ?, 'Hallo', 1, 0, ?, ?),
                    ('draft-kept', 'account', 'drafts', 'th-kept', 'me@example.com', '[]',
                     'Mit Antwort', ?, 'Entwurf', 1, 1, ?, ?),
                    ('draft-lonely', 'account', 'drafts', 'th-lonely', 'me@example.com', '[]',
                     'Nur Entwurf', ?, 'Entwurf', 1, 1, ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("messages");

        let queue = crate::sync::queue::SyncQueue::new();
        delete_after_send(&pool, &queue, "draft-kept")
            .await
            .expect("discard");
        delete_after_send(&pool, &queue, "draft-lonely")
            .await
            .expect("discard");

        let kept: i64 =
            sqlx::query_scalar("SELECT message_count FROM threads WHERE id = 'th-kept'")
                .fetch_one(&pool)
                .await
                .expect("kept thread");
        assert_eq!(kept, 1, "the remaining message still counts");
        let lonely: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM threads WHERE id = 'th-lonely'")
            .fetch_one(&pool)
            .await
            .expect("lonely thread");
        assert_eq!(lonely, 0, "a thread without messages must not survive");
    }
}

#[cfg(test)]
mod queued_send_tests {
    use super::*;

    async fn fixture() -> (SqlitePool, SyncQueue) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at) VALUES ('a', 'A', 'a@example.test', 'imap', '{}', 'test', '2026-01-01', '2026-01-01')")
            .execute(&pool).await.unwrap();
        (pool, SyncQueue::new())
    }

    fn action(draft_id: Option<&str>) -> QueuedAction {
        let input: OutgoingMessageInput = serde_json::from_value(serde_json::json!({
            "draft_id": draft_id, "to": ["you@example.test"], "cc": ["cc@example.test"], "bcc": ["bcc@example.test"],
            "subject": "Latest subject", "body": "Latest edits before autosave", "body_html": "<p>Latest edits</p>",
            "from_address": "alias@example.test", "from_name": "Alias", "reply_to": "reply@example.test",
            "reply_to_message_id": "reply-branch", "priority": "high", "follow_up_at": "2026-12-01T12:00:00Z",
            "pgp_sign_with_key_id": "test-fingerprint", "pgp_encrypt_to_recipients": true,
            "attachments": [{"filename": "offer.pdf", "mime_type": "application/pdf", "content_base64": "aGVsbG8=", "content_id": "offer", "inline": true}]
        })).unwrap();
        build_send_action(
            "a".into(),
            input,
            Some(chrono::Utc::now() + chrono::Duration::days(1)),
        )
        .unwrap()
    }

    /// The composer leaves `from_address` empty for the account's own address
    /// (it only names an alias). A queued send still keeps its draft snapshot,
    /// and that row needs a sender.
    #[tokio::test]
    async fn queued_send_from_the_primary_identity_keeps_a_sender_on_its_draft() {
        for id in [None, Some("reply-draft")] {
            let (pool, queue) = fixture().await;
            let mut action = action(id);
            action.payload["input"]["from_address"] = serde_json::Value::Null;
            if id.is_none() {
                action.payload["input"]["draft_id"] = serde_json::json!("draft-new");
            }
            enqueue_send_with_draft(&pool, &queue, &action)
                .await
                .unwrap();
            let draft_id = id.unwrap_or("draft-new");
            let from: String = sqlx::query_scalar("SELECT from_address FROM messages WHERE id = ?")
                .bind(draft_id)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(from, "a@example.test");
        }
    }

    #[tokio::test]
    async fn undo_restores_latest_content_and_full_attachments_with_or_without_autosave() {
        for id in [None, Some("old-draft")] {
            let (pool, queue) = fixture().await;
            let action = action(id);
            enqueue_send_with_draft(&pool, &queue, &action)
                .await
                .unwrap();
            if let Some(id) = id {
                sqlx::query("UPDATE messages SET body_text = 'Old autosave' WHERE id = ?")
                    .bind(id)
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            let draft = restore_queued_draft(&pool, &queue, &action.id)
                .await
                .unwrap();
            if let Some(id) = id {
                assert_eq!(draft.id, id);
            }
            let expected = &action.payload["input"];
            for field in [
                "to",
                "cc",
                "bcc",
                "subject",
                "body",
                "body_html",
                "from_address",
                "from_name",
                "reply_to",
                "attachments",
            ] {
                assert_eq!(
                    serde_json::to_value(&draft).unwrap()[field],
                    expected[field],
                    "{field}"
                );
            }
            assert_eq!(
                draft.send_options.as_ref().unwrap()["reply_to_message_id"],
                "reply-branch"
            );
            assert_eq!(draft.send_options.as_ref().unwrap()["priority"], "high");
            assert_eq!(
                draft.send_options.as_ref().unwrap()["pgp_encrypt_to_recipients"],
                true
            );
            assert_eq!(draft.scheduled_for, None);
            assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
            assert!(restore_queued_draft(&pool, &queue, &action.id)
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn queued_restoration_rejects_unavailable_and_replaced_drafts_without_writes() {
        for open in [false, true] {
            for status in ["pending", "scheduled", "failed"] {
                // A new UID or folder within the saved generation is sync
                // replacing the server copy; see
                // `queued_restoration_survives_sync_replacing_the_server_copy`.
                for change in [
                    "missing",
                    "changed",
                    "reset",
                    "account",
                    "recreated",
                    "removed",
                    "delivered",
                ] {
                    let (pool, queue) = fixture().await;
                    let mut action = action(Some("saved"));
                    let input = draft_input_for_send("a", &action_input(&action), None).unwrap();
                    save(&pool, &queue, &input).await.unwrap();
                    sqlx::raw_sql(
                        "UPDATE folders SET uidvalidity = 7;
                        UPDATE messages SET remote_id = '42', remote_uidvalidity = 7;",
                    )
                    .execute(&pool)
                    .await
                    .unwrap();
                    action.status = status.into();
                    enqueue_send_with_draft(&pool, &queue, &action)
                        .await
                        .unwrap();
                    match change {
                        "missing" => {
                            sqlx::query("UPDATE messages SET remote_uidvalidity = NULL")
                                .execute(&pool)
                                .await
                                .unwrap();
                        }
                        "changed" => {
                            sqlx::query("UPDATE folders SET uidvalidity = 8")
                                .execute(&pool)
                                .await
                                .unwrap();
                        }
                        "reset" => {
                            sqlx::raw_sql(
                                "UPDATE folders SET uidvalidity = 8;
                                UPDATE messages SET remote_id = '42', remote_uidvalidity = 8;",
                            )
                            .execute(&pool)
                            .await
                            .unwrap();
                        }
                        "account" => {
                            sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at) VALUES ('b', 'B', 'b@example.test', 'imap', '{}', '', '', '')").execute(&pool).await.unwrap();
                            sqlx::query("UPDATE messages SET account_id = 'b'")
                                .execute(&pool)
                                .await
                                .unwrap();
                        }
                        "recreated" => {
                            sqlx::query("UPDATE messages SET created_at = 'replacement'")
                                .execute(&pool)
                                .await
                                .unwrap();
                        }
                        "removed" => {
                            sqlx::query("DELETE FROM messages")
                                .execute(&pool)
                                .await
                                .unwrap();
                        }
                        "delivered" => {
                            sqlx::query("UPDATE messages SET is_draft = 0")
                                .execute(&pool)
                                .await
                                .unwrap();
                        }
                        _ => unreachable!(),
                    }
                    sqlx::query("UPDATE messages SET body_text = 'replacement content', draft_attachments_json = '[]'").execute(&pool).await.unwrap();
                    let before: Vec<(String, Option<String>, i64)> =
                        sqlx::query_as("SELECT id, body_text, draft_revision FROM messages")
                            .fetch_all(&pool)
                            .await
                            .unwrap();
                    let result = if open {
                        load(&pool, &pool, &queue, "saved")
                            .await
                            .map(|draft| draft.unwrap())
                    } else {
                        restore_queued_draft(&pool, &queue, &action.id).await
                    };
                    let error = match result {
                        Err(error) => error,
                        Ok(_) => panic!("{open}/{status}/{change} must not expose the snapshot"),
                    };
                    let encoded = match error {
                        DraftError::Failure(value) => value,
                        other => other.encoded(),
                    };
                    // Syncing cannot bring the saved draft back; only the Outbox can act.
                    assert!(
                        encoded.contains("queuedDraftNotRestorable"),
                        "{open}/{status}/{change}: {encoded}"
                    );
                    let after: Vec<(String, Option<String>, i64)> =
                        sqlx::query_as("SELECT id, body_text, draft_revision FROM messages")
                            .fetch_all(&pool)
                            .await
                            .unwrap();
                    assert_eq!(before, after, "no snapshot write may escape");
                    assert_eq!(
                        queue.list_mail_outbox(&pool).await.unwrap()[0].status,
                        status
                    );
                }
            }
        }
    }

    fn action_input(action: &QueuedAction) -> OutgoingMessageInput {
        serde_json::from_value(action.payload["input"].clone()).unwrap()
    }

    #[tokio::test]
    async fn queued_restoration_loses_to_a_committing_replacement() {
        for open in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(2)
                .connect_with(
                    sqlx::sqlite::SqliteConnectOptions::new()
                        .filename(directory.path().join("draft.db"))
                        .create_if_missing(true)
                        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
                        .busy_timeout(std::time::Duration::from_secs(5)),
                )
                .await
                .unwrap();
            crate::db::init(&pool).await.unwrap();
            sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at) VALUES ('a', 'A', 'a@example.test', 'imap', '{}', '', '', '')")
                .execute(&pool).await.unwrap();
            let queue = SyncQueue::new();
            let action = action(Some("saved"));
            let input = draft_input_for_send("a", &action_input(&action), None).unwrap();
            save(&pool, &queue, &input).await.unwrap();
            sqlx::query("UPDATE folders SET uidvalidity = 7")
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("UPDATE messages SET remote_id = '42', remote_uidvalidity = 7")
                .execute(&pool)
                .await
                .unwrap();
            enqueue_send_with_draft(&pool, &queue, &action)
                .await
                .unwrap();
            let mut reset = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
            sqlx::raw_sql(
                "UPDATE folders SET uidvalidity = 8;
                UPDATE messages SET remote_id = '43', remote_uidvalidity = 8,
                    body_text = 'replacement content';",
            )
            .execute(&mut *reset)
            .await
            .unwrap();
            let (started, waiting) = tokio::sync::oneshot::channel();
            let restore = tokio::spawn({
                let pool = pool.clone();
                let queue = queue.clone();
                let id = action.id.clone();
                async move {
                    started.send(()).unwrap();
                    if open {
                        load(&pool, &pool, &queue, "saved")
                            .await
                            .map(|draft| draft.unwrap())
                    } else {
                        restore_queued_draft(&pool, &queue, &id).await
                    }
                }
            });
            waiting.await.unwrap();
            reset.commit().await.unwrap();
            let result = restore.await.unwrap();
            assert!(matches!(result, Err(DraftError::QueuedDraftNotRestorable)));
            let body: String =
                sqlx::query_scalar("SELECT body_text FROM messages WHERE id = 'saved'")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(body, "replacement content");
            assert_eq!(
                queue.list_mail_outbox(&pool).await.unwrap()[0].id,
                action.id
            );
        }
    }

    #[tokio::test]
    async fn queued_restoration_does_not_borrow_a_valid_identity_for_legacy_snapshots() {
        for open in [false, true] {
            for remote in [
                None,
                Some("import-550e8400-e29b-41d4-a716-446655440000"),
                Some("42"),
            ] {
                let (pool, queue) = fixture().await;
                let action = action(Some("saved"));
                enqueue_send_with_draft(&pool, &queue, &action)
                    .await
                    .unwrap();
                sqlx::query("UPDATE sync_queue SET payload = json_remove(payload, '$.draft_reference') WHERE id = ?")
                    .bind(&action.id).execute(&pool).await.unwrap();
                sqlx::query("UPDATE folders SET uidvalidity = 8")
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("UPDATE messages SET remote_id = ?, remote_uidvalidity = 8, body_text = 'replacement content'")
                    .bind(remote).execute(&pool).await.unwrap();
                let result = if open {
                    load(&pool, &pool, &queue, "saved")
                        .await
                        .map(|draft| draft.unwrap())
                } else {
                    restore_queued_draft(&pool, &queue, &action.id).await
                };
                if remote == Some("42") {
                    assert!(matches!(result, Err(DraftError::QueuedDraftNotRestorable)));
                    assert_eq!(queue.list_mail_outbox(&pool).await.unwrap().len(), 1);
                    let body: String =
                        sqlx::query_scalar("SELECT body_text FROM messages WHERE id = 'saved'")
                            .fetch_one(&pool)
                            .await
                            .unwrap();
                    assert_eq!(body, "replacement content");
                } else {
                    assert_eq!(result.unwrap().body, "Latest edits before autosave");
                }
            }
        }
    }

    #[tokio::test]
    async fn queued_restoration_allows_matching_local_and_imported_drafts() {
        for open in [false, true] {
            for remote in [
                None,
                Some("import-550e8400-e29b-41d4-a716-446655440000"),
                Some("42"),
            ] {
                let (pool, queue) = fixture().await;
                let action = action(Some("saved"));
                let input = draft_input_for_send("a", &action_input(&action), None).unwrap();
                save(&pool, &queue, &input).await.unwrap();
                sqlx::query("UPDATE folders SET uidvalidity = 7")
                    .execute(&pool)
                    .await
                    .unwrap();
                sqlx::query("UPDATE messages SET remote_id = ?, remote_uidvalidity = 7")
                    .bind(remote)
                    .execute(&pool)
                    .await
                    .unwrap();
                enqueue_send_with_draft(&pool, &queue, &action)
                    .await
                    .unwrap();
                if remote != Some("42") {
                    sqlx::query("UPDATE folders SET uidvalidity = 8")
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                let draft = if open {
                    load(&pool, &pool, &queue, "saved").await.unwrap().unwrap()
                } else {
                    restore_queued_draft(&pool, &queue, &action.id)
                        .await
                        .unwrap()
                };
                assert_eq!(draft.body, "Latest edits before autosave");
                assert_eq!(draft.attachments.len(), 1);
                assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
            }
        }
    }

    /// Sync adopts the draft row for the server copy: the first ingest stamps a
    /// UID and generation, each autosave re-upload a new UID, and a folder
    /// rename moves the row within its generation. None of these is a reset.
    /// The app crate repeats this through the real ingest upsert.
    #[tokio::test]
    async fn queued_restoration_survives_sync_replacing_the_server_copy() {
        for open in [false, true] {
            for change in ["first-ingest", "reupload", "renamed"] {
                let (pool, queue) = fixture().await;
                let action = action(Some("saved"));
                let input = draft_input_for_send("a", &action_input(&action), None).unwrap();
                save(&pool, &queue, &input).await.unwrap();
                sqlx::query("UPDATE folders SET uidvalidity = 7")
                    .execute(&pool)
                    .await
                    .unwrap();
                if change != "first-ingest" {
                    sqlx::query("UPDATE messages SET remote_id = '41', remote_uidvalidity = 7")
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                enqueue_send_with_draft(&pool, &queue, &action)
                    .await
                    .unwrap();
                match change {
                    "first-ingest" | "reupload" => {
                        sqlx::query(
                            "UPDATE messages SET remote_id = ?, remote_uidvalidity = 7,
                                body_text = 'Server copy'",
                        )
                        .bind(if change == "reupload" { "42" } else { "41" })
                        .execute(&pool)
                        .await
                        .unwrap();
                    }
                    "renamed" => {
                        sqlx::raw_sql(
                            "INSERT INTO folders (id, account_id, name, full_path, folder_type, uidvalidity, created_at, updated_at)
                                VALUES ('renamed', 'a', 'Renamed', 'Renamed', 'drafts', 7, '', '');
                            UPDATE messages SET folder_id = 'renamed';
                            DELETE FROM folders WHERE id <> 'renamed';",
                        )
                        .execute(&pool)
                        .await
                        .unwrap();
                    }
                    _ => unreachable!(),
                }
                let draft = if open {
                    load(&pool, &pool, &queue, "saved").await.unwrap().unwrap()
                } else {
                    restore_queued_draft(&pool, &queue, &action.id)
                        .await
                        .unwrap()
                };
                assert_eq!(
                    draft.body, "Latest edits before autosave",
                    "{open}/{change}"
                );
                assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
                if change == "renamed" {
                    let row: (String, Option<String>) =
                        sqlx::query_as("SELECT folder_id, remote_id FROM messages")
                            .fetch_one(&pool)
                            .await
                            .unwrap();
                    assert_eq!(row, ("renamed".into(), Some("41".into())), "{open}");
                }
            }
        }
    }

    /// A draft trashed and synced keeps its generation when both folders share
    /// a UIDVALIDITY value, but its UID now names a Trash message. Restoring
    /// it would file that UID under Drafts.
    #[tokio::test]
    async fn queued_restoration_refuses_a_draft_moved_out_of_drafts() {
        for open in [false, true] {
            let (pool, queue) = fixture().await;
            let action = action(Some("saved"));
            let input = draft_input_for_send("a", &action_input(&action), None).unwrap();
            save(&pool, &queue, &input).await.unwrap();
            sqlx::raw_sql(
                "UPDATE folders SET uidvalidity = 7;
                UPDATE messages SET remote_id = '41', remote_uidvalidity = 7;",
            )
            .execute(&pool)
            .await
            .unwrap();
            enqueue_send_with_draft(&pool, &queue, &action)
                .await
                .unwrap();
            sqlx::raw_sql(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, uidvalidity, created_at, updated_at)
                    VALUES ('trash', 'a', 'Trash', 'Trash', 'trash', 7, '', '');
                UPDATE messages SET folder_id = 'trash', remote_id = '5', remote_uidvalidity = 7;",
            )
            .execute(&pool)
            .await
            .unwrap();
            let result = if open {
                load(&pool, &pool, &queue, "saved").await.map(|_| ())
            } else {
                restore_queued_draft(&pool, &queue, &action.id)
                    .await
                    .map(|_| ())
            };
            assert!(
                matches!(result, Err(DraftError::QueuedDraftNotRestorable)),
                "{open}"
            );
            assert_eq!(queue.list_mail_outbox(&pool).await.unwrap().len(), 1);
            let row: (String, Option<String>) =
                sqlx::query_as("SELECT folder_id, remote_id FROM messages")
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(row, ("trash".into(), Some("5".into())), "{open}");
        }
    }

    /// The restore target is the folder the save writes to, not a folder
    /// type: drafts filed under a legacy, untyped Drafts folder stay editable.
    #[tokio::test]
    async fn queued_restoration_keeps_a_legacy_untyped_drafts_folder() {
        let (pool, queue) = fixture().await;
        sqlx::query("INSERT INTO folders (id, account_id, name, full_path, remote_id, folder_type, uidvalidity, created_at, updated_at) VALUES ('drafts-legacy', 'a', 'Drafts', 'Drafts', 'Drafts', 'custom', 7, '', '')")
            .execute(&pool).await.unwrap();
        let action = action(Some("saved"));
        let input = draft_input_for_send("a", &action_input(&action), None).unwrap();
        save(&pool, &queue, &input).await.unwrap();
        sqlx::query("UPDATE messages SET remote_id = '41', remote_uidvalidity = 7")
            .execute(&pool)
            .await
            .unwrap();
        enqueue_send_with_draft(&pool, &queue, &action)
            .await
            .unwrap();
        let draft = restore_queued_draft(&pool, &queue, &action.id)
            .await
            .unwrap();
        assert_eq!(draft.body, "Latest edits before autosave");
        let folder: String = sqlx::query_scalar("SELECT folder_id FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(folder, "drafts-legacy");
    }

    #[tokio::test]
    async fn discarding_a_scheduled_draft_needs_no_restorable_snapshot() {
        for change in ["legacy", "reset", "removed"] {
            let (pool, queue) = fixture().await;
            let action = action(Some("saved"));
            let input = draft_input_for_send("a", &action_input(&action), None).unwrap();
            save(&pool, &queue, &input).await.unwrap();
            sqlx::raw_sql(
                "UPDATE folders SET uidvalidity = 7;
                UPDATE messages SET remote_id = '42', remote_uidvalidity = 7;",
            )
            .execute(&pool)
            .await
            .unwrap();
            enqueue_send_with_draft(&pool, &queue, &action)
                .await
                .unwrap();
            match change {
                "legacy" => {
                    sqlx::query("UPDATE sync_queue SET payload = json_remove(payload, '$.draft_reference') WHERE id = ?")
                        .bind(&action.id).execute(&pool).await.unwrap();
                }
                "reset" => {
                    sqlx::raw_sql(
                        "UPDATE folders SET uidvalidity = 8;
                        UPDATE messages SET remote_id = '43', remote_uidvalidity = 8;",
                    )
                    .execute(&pool)
                    .await
                    .unwrap();
                }
                "removed" => {
                    sqlx::query("DELETE FROM messages")
                        .execute(&pool)
                        .await
                        .unwrap();
                }
                _ => unreachable!(),
            }
            assert!(matches!(
                restore_queued_draft(&pool, &queue, &action.id).await,
                Err(DraftError::QueuedDraftNotRestorable)
            ));
            let pending = discard(&pool, &queue, "saved").await.unwrap();
            assert_eq!(pending, change != "removed", "{change}");
            assert!(
                queue.list_mail_outbox(&pool).await.unwrap().is_empty(),
                "{change}"
            );
            if pending {
                let deletion = queue.claim_next(&pool).await.unwrap().unwrap();
                assert_eq!(deletion.payload["local_draft_id"], "saved");
                assert_eq!(deletion.payload["kind"], "delete_draft");
                let revision = deletion.payload["discard_revision"].as_i64().unwrap();
                assert!(super::is_current_discard(&pool, "saved", "a", revision)
                    .await
                    .unwrap());
                super::finish_remote_discard(&pool, "saved", "a", revision)
                    .await
                    .unwrap();
            }
            let drafts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(drafts, 0, "{change}");
        }
    }

    #[tokio::test]
    async fn failed_restore_rolls_back_the_conditional_delete() {
        let (pool, queue) = fixture().await;
        let action = action(None);
        queue.enqueue(&pool, action.clone()).await.unwrap();
        sqlx::query("CREATE TRIGGER reject_draft BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'write failed'); END")
            .execute(&pool).await.unwrap();
        assert!(restore_queued_draft(&pool, &queue, &action.id)
            .await
            .is_err());
        assert_eq!(
            queue.list_mail_outbox(&pool).await.unwrap()[0].id,
            action.id
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE is_draft = 1")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn undo_and_claim_preserve_the_winners_record() {
        let (pool, queue) = fixture().await;
        let mut action = action(None);
        action.status = "pending".into();
        action.scheduled_for = None;
        queue.enqueue(&pool, action.clone()).await.unwrap();
        queue.claim_ready(&pool, &action.id).await.unwrap().unwrap();
        assert!(restore_queued_draft(&pool, &queue, &action.id)
            .await
            .is_err());
        assert_eq!(
            queue.list_mail_outbox(&pool).await.unwrap()[0].status,
            "sending"
        );
        let mut undone = action.clone();
        undone.id = "undo-first".into();
        undone.status = "pending".into();
        queue.enqueue(&pool, undone.clone()).await.unwrap();
        restore_queued_draft(&pool, &queue, &undone.id)
            .await
            .unwrap();
        assert!(queue
            .claim_ready(&pool, &undone.id)
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn opening_scheduled_draft_cancels_before_editing_and_rescheduling() {
        let (pool, queue) = fixture().await;
        let action = action(Some("scheduled-draft"));
        enqueue_send_with_draft(&pool, &queue, &action)
            .await
            .unwrap();
        assert!(enqueue_send_with_draft(&pool, &queue, &action)
            .await
            .is_err());
        assert!(super::snapshot_for_discard(&pool, "scheduled-draft")
            .await
            .unwrap()
            .is_none());
        assert_eq!(
            queue.list_mail_outbox(&pool).await.unwrap()[0].id,
            action.id
        );
        let projected = load_draft_inner(&pool, &pool, "scheduled-draft")
            .await
            .unwrap()
            .unwrap();
        let mut input: DraftInput =
            serde_json::from_value(serde_json::to_value(&projected).unwrap()).unwrap();
        input.body = "Stale composer edit".into();
        assert!(save(&pool, &queue, &input).await.is_err());
        let opened = load(&pool, &pool, &queue, "scheduled-draft")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(opened.body, "Latest edits before autosave");
        assert_eq!(opened.scheduled_for, None);
        assert!(opened.send_cancelled);
        assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
        input.body = "Corrected version".into();
        input.scheduled_for = None;
        save(&pool, &queue, &input).await.unwrap();
        assert_eq!(
            load_draft_inner(&pool, &pool, "scheduled-draft")
                .await
                .unwrap()
                .unwrap()
                .body,
            "Corrected version"
        );
        let mut replacement = action.clone();
        replacement.id = "replacement".into();
        replacement.payload["input"]["body"] = serde_json::json!("Corrected version");
        enqueue_send_with_draft(&pool, &queue, &replacement)
            .await
            .unwrap();
        assert_eq!(queue.list_mail_outbox(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn stale_send_cannot_replace_a_newer_or_removed_draft() {
        let (pool, queue) = fixture().await;
        let action = action(Some("shared-draft"));
        let mut input = draft_input_for_send("a", &action_input(&action), None).unwrap();
        let (first, _) = save(&pool, &queue, &input).await.unwrap();
        input.expected_revision = Some(first.revision);
        input.body = "Newer editor content".into();
        let (second, _) = save(&pool, &queue, &input).await.unwrap();

        assert!(matches!(
            enqueue_send_with_draft_revision(&pool, &queue, &action, Some(first.revision)).await,
            Err(DraftError::ChangedElsewhere)
        ));
        assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
        let stored = load_draft_inner(&pool, &pool, "shared-draft")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.body, input.body);
        assert_eq!(stored.revision, second.revision);

        enqueue_send_with_draft_revision(&pool, &queue, &action, Some(second.revision))
            .await
            .unwrap();
        sqlx::query("DELETE FROM messages WHERE id = 'shared-draft'")
            .execute(&pool)
            .await
            .unwrap();
        queue.mark_completed(&pool, &action.id).await.unwrap();
        assert!(matches!(
            enqueue_send_with_draft_revision(&pool, &queue, &action, Some(second.revision)).await,
            Err(DraftError::GoneElsewhere)
        ));
        assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
        assert!(load_draft_inner(&pool, &pool, "shared-draft")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn known_rejection_can_be_edited_and_resubmitted_but_uncertain_delivery_stays_locked() {
        let (pool, queue) = fixture().await;
        let mut original = action(Some("rejected-draft"));
        original.status = "sending".into();
        enqueue_send_with_draft(&pool, &queue, &original)
            .await
            .unwrap();
        queue
            .mark_failed_permanent(&pool, &original.id, "recipient rejected")
            .await
            .unwrap();
        let draft = load_draft_inner(&pool, &pool, "rejected-draft")
            .await
            .unwrap()
            .unwrap();
        let mut input: DraftInput =
            serde_json::from_value(serde_json::to_value(draft).unwrap()).unwrap();
        input.body = "Corrected text".into();
        let (saved, _) = save(&pool, &queue, &input).await.unwrap();
        assert!(saved.send_cancelled);
        assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
        let mut replacement = action(Some("rejected-draft"));
        replacement.payload["input"]["body"] = serde_json::json!("Corrected text");
        enqueue_send_with_draft(&pool, &queue, &replacement)
            .await
            .unwrap();
        queue
            .mark_failed_permanent(&pool, &replacement.id, "rejected again")
            .await
            .unwrap();
        let mut direct_retry = replacement.clone();
        direct_retry.id = "explicit-resend".into();
        enqueue_send_with_draft(&pool, &queue, &direct_retry)
            .await
            .unwrap();
        assert_eq!(queue.list_mail_outbox(&pool).await.unwrap().len(), 1);
        queue
            .mark_submission_started(&pool, &direct_retry.id)
            .await
            .unwrap();
        queue
            .mark_delivery_unknown(&pool, &direct_retry.id)
            .await
            .unwrap();
        assert!(save(&pool, &queue, &input).await.is_err());
        assert!(enqueue_send_with_draft(&pool, &queue, &replacement)
            .await
            .is_err());
        assert_eq!(
            queue.list_mail_outbox(&pool).await.unwrap()[0].status,
            "delivery_unknown"
        );
    }

    #[tokio::test]
    async fn refused_imap_discard_restores_an_ordinary_draft_without_rearming_its_send() {
        use crate::sync::{errors::SyncError, worker::settle_action};

        let (pool, queue) = fixture().await;
        let targeted = action(Some("scheduled-draft"));
        let sibling = action(Some("other-send"));
        for send in [&targeted, &sibling] {
            enqueue_send_with_draft(&pool, &queue, send).await.unwrap();
        }
        sqlx::query("UPDATE messages SET remote_draft_id = '<remote@example.test>' WHERE id = 'scheduled-draft'")
            .execute(&pool).await.unwrap();
        assert!(super::list(&pool)
            .await
            .unwrap()
            .iter()
            .all(|draft| draft.scheduled_for.is_some()));

        assert!(discard(&pool, &queue, "scheduled-draft").await.unwrap());
        let shown = super::list(&pool).await.unwrap();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].id, "other-send");
        let outbox = queue.list_mail_outbox(&pool).await.unwrap();
        assert_eq!(outbox.len(), 1);
        assert_eq!(outbox[0].id, sibling.id);

        let deletion = queue.claim_next(&pool).await.unwrap().unwrap();
        assert_eq!(deletion.payload["local_draft_id"], "scheduled-draft");
        settle_action(
            &pool,
            &queue,
            &deletion,
            Err(SyncError::Permanent(
                "backend.errors.imapUidExpungeUnsupported".into(),
            )),
        )
        .await
        .unwrap();
        let shown = super::list(&pool).await.unwrap();
        let restored = shown
            .iter()
            .find(|draft| draft.id == "scheduled-draft")
            .unwrap();
        assert_eq!(restored.body, "Latest edits before autosave");
        assert!(restored.scheduled_for.is_none());
        assert!(shown
            .iter()
            .find(|draft| draft.id == "other-send")
            .unwrap()
            .scheduled_for
            .is_some());
        assert_eq!(
            queue.list_mail_outbox(&pool).await.unwrap()[0].id,
            sibling.id
        );
    }

    #[tokio::test]
    async fn deleting_scheduled_draft_cancels_send_but_worker_owned_draft_is_protected() {
        let (pool, queue) = fixture().await;
        let action = action(Some("scheduled-draft"));
        enqueue_send_with_draft(&pool, &queue, &action)
            .await
            .unwrap();
        discard(&pool, &queue, "scheduled-draft").await.unwrap();
        assert!(queue.list_mail_outbox(&pool).await.unwrap().is_empty());
        assert!(load_draft_inner(&pool, &pool, "scheduled-draft")
            .await
            .unwrap()
            .is_none());
        let mut sending = action.clone();
        sending.id = "worker-owned".into();
        sending.status = "sending".into();
        enqueue_send_with_draft(&pool, &queue, &sending)
            .await
            .unwrap();
        assert!(discard(&pool, &queue, "scheduled-draft").await.is_err());
        assert!(load(&pool, &pool, &queue, "scheduled-draft").await.is_err());
        assert_eq!(
            queue.list_mail_outbox(&pool).await.unwrap()[0].status,
            "sending"
        );
    }
}
