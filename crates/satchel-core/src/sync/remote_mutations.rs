use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, QueryBuilder, Sqlite, SqlitePool, Transaction};

use crate::{
    providers::{
        folder_mapping::default_remote_folder, provider_for_stored_account, traits::MessageRef,
    },
    sync::queue::{QueuedAction, SyncQueue},
};

pub const ACTION_REMOTE_MUTATION: &str = "remote_mutation";

/// Why a server draft is being deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftDeleteIntent {
    /// The user threw the draft away.
    Discard,
    /// Satchel tidying up: deletes only a version it can verify.
    Cleanup,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteMutationPayload {
    UndoTrash {
        receipt_id: String,
    },
    Move {
        refs: Vec<MessageRef>,
        target_remote_folder_id: String,
    },
    /// A blocked-sender move is one immutable remote ref per queue row, so a
    /// new folder-scoped ref gets a separate durable provider operation.
    BlockedMove {
        blocked_thread_id: String,
        refs: Vec<MessageRef>,
        target_remote_folder_id: String,
        /// Persisted before the provider call so an ambiguous IMAP response
        /// can be reconciled from the source mailbox on retry.
        #[serde(default)]
        provider_move_started: bool,
        /// Set after the provider accepted the move. A retry never submits
        /// the source refs again once this bit is durable.
        #[serde(default)]
        provider_move_completed: bool,
        /// UIDVALIDITY for every IMAP source mailbox before the first MOVE.
        #[serde(default)]
        source_uidvalidity_before: Option<HashMap<String, u32>>,
    },
    /// A workflow-owned move is deliberately one thread per queue row. The
    /// stable thread id makes Undo exact even for IMAP, where the same UID can
    /// name unrelated messages in different folders.
    WorkflowMove {
        workflow_thread_id: String,
        source_folder_type: String,
        target_folder_type: String,
        refs: Vec<MessageRef>,
        target_remote_folder_id: String,
        /// Persisted before the provider call. If the process dies while the
        /// request is in flight, IMAP retries reconcile the source mailbox
        /// before deciding whether any source refs still need moving.
        #[serde(default)]
        provider_move_started: bool,
        /// UIDVALIDITY for every IMAP source mailbox before the first MOVE.
        /// A retry refuses stale UIDs if a mailbox generation changed.
        #[serde(default)]
        source_uidvalidity_before: Option<HashMap<String, u32>>,
        /// Set by the queue worker after the provider accepted the move. A
        /// subsequent retry then performs reconciliation only instead of
        /// repeating an IMAP move whose source UID no longer exists.
        #[serde(default)]
        provider_move_completed: bool,
        /// IMAP UIDs present in the target immediately before this move. New
        /// target UIDs are proven by set difference during reconciliation.
        #[serde(default)]
        target_remote_ids_before: Option<Vec<String>>,
        /// UIDVALIDITY generation of the pre-move IMAP target snapshot.
        #[serde(default)]
        target_uidvalidity_before: Option<u32>,
        /// UIDNEXT of the IMAP target before this move: every UID at or above
        /// it is new. Replaces the full UID list for rows queued from now on;
        /// rows that carry `target_remote_ids_before` keep the set difference.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_uidnext_before: Option<u32>,
        /// Where the server said each moved message landed (`COPYUID`),
        /// stored with `provider_move_completed`. Names the exact copies, so a
        /// concurrent copy of the same message cannot be mistaken for ours.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        target_copyuid: Vec<crate::providers::traits::CopiedUid>,
        /// Set atomically with deleting the old local source copies. A retry
        /// after a crash or queue-delete failure can then safely no-op.
        #[serde(default)]
        projection_completed: bool,
    },
    Delete {
        refs: Vec<MessageRef>,
    },
    Flags {
        refs: Vec<MessageRef>,
        read: Option<bool>,
        starred: Option<bool>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        superseded: Vec<super::flag_intents::FlagSupersession>,
    },
    DeleteDraft {
        /// The provider version the delete is for. It is deleted only while the
        /// server still holds this version; a webmail edit since then is kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_version: Option<String>,
        /// Absent on jobs an earlier build queued; their version is not trusted
        /// until the local message confirms it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        intent: Option<DraftDeleteIntent>,
        /// Local draft whose former account owns this cleanup. When that draft
        /// returns to the account, the cleanup becomes obsolete.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_draft_id: Option<String>,
        /// Known provider draft id, if the local row already carried one.
        remote_draft_id: Option<String>,
        /// Otherwise the message id the draft was imported under, which the
        /// worker resolves to a draft id when it runs.
        remote_message_id: Option<String>,
        source_folder: Option<String>,
        /// An explicit IMAP discard keeps its editable local row until
        /// the server confirms deletion of this revision.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        discard_revision: Option<i64>,
    },
    CreateFolder {
        path: String,
    },
    RenameFolder {
        from_path: String,
        to_path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        imap_rename: Option<crate::db::folders::ImapFolderRename>,
    },
    DeleteFolder {
        path: String,
        /// Generation recorded at confirmation. Old queue rows have no proof.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uidvalidity: Option<u32>,
        /// A refused verification invalidates this confirmation even if the
        /// mailbox becomes empty before an individual or bulk queue retry.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refusal: Option<String>,
    },
    /// Satchel's Done/Snooze marker for the listed threads (ADR 0009).
    /// Absolute: the provider replaces whatever Satchel marker the copies
    /// carry with this one, so a newer marker for a thread takes it out of an
    /// unsent row (`workflow_markers::enqueue_workflow_marker_in_transaction`).
    WorkflowMarker {
        threads: Vec<crate::sync::workflow_markers::MarkedThread>,
        marker: crate::workflow::remote_marker::WorkflowMarker,
        /// These refs may already carry a write, including a write this row
        /// was queued to compensate. Absent on legacy rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        may_have_written: Option<bool>,
    },
    /// File the copy of a mail that has already been delivered.
    ///
    /// Only ever appends: the message left over SMTP before this row existed,
    /// so a retry here must not go anywhere near the transport again. The raw
    /// bytes travel in the payload because they are the wire form — a rebuild
    /// would file different boundaries, and for a crypto send the plaintext.
    AppendSent {
        raw_base64: String,
        folder_hint: Option<String>,
        /// Set by the worker before the first attempt: a later run may be
        /// repeating an APPEND the server already stored. A row without it
        /// predates the field and was queued after a failed attempt.
        #[serde(default = "attempted_by_default")]
        attempted: bool,
        /// The copy's Message-ID, so seeing it in the Sent folder settles the job.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    /// Remove the draft of a mail that has been delivered, when the inline
    /// cleanup could not. Local only; checked against the identity the send
    /// captured, so a draft that replaced it is left alone.
    CleanupSentDraft {
        draft_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_reference: Option<crate::db::remote_content::ContentReference>,
        /// The draft revision the send owned; a later edit is kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        draft_revision: Option<i64>,
    },
}

/// Only the very version the delete was queued for may go; a different or
/// unknown one is a webmail edit (or cannot be told apart from it).
fn sent_draft_unchanged(expected: &str, current: Option<&str>) -> bool {
    current == Some(expected)
}

/// The version a delete queued by an earlier build may remove: Gmail's message
/// id, or the IMAP UID and generation recorded on the message. A queued IMAP
/// version may come from the folder, which may since have reused the UID.
async fn legacy_draft_version(
    pool: &SqlitePool,
    account_id: &str,
    provider: &str,
    local_draft_id: Option<&str>,
    remote_message_id: Option<&str>,
    queued_version: Option<String>,
) -> Result<Option<String>, String> {
    let message_id = remote_message_id.map(str::trim).filter(|id| !id.is_empty());
    if provider.eq_ignore_ascii_case("gmail") {
        return Ok(queued_version.or(message_id.map(str::to_string)));
    }
    if !provider.eq_ignore_ascii_case("imap") {
        return Ok(queued_version);
    }
    // A pending discard still has its local row.
    let kept: Option<(Option<i64>, Option<i64>)> = sqlx::query_as(
        "SELECT remote_uid, remote_uidvalidity FROM messages
         WHERE id = ? AND account_id = ? AND is_draft = 1",
    )
    .bind(local_draft_id)
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| err.to_string())?;
    let Some((Some(uid), Some(validity))) = kept else {
        return Ok(None);
    };
    // The row has moved on to another revision than the one being deleted.
    if message_id.is_some_and(|queued| queued != uid.to_string()) {
        return Ok(None);
    }
    let seen = format!("{validity}:{uid}");
    Ok(queued_version
        .is_none_or(|queued| queued == seen)
        .then_some(seen))
}

fn attempted_by_default() -> bool {
    true
}

/// Return the thread id owned by a durable remote move, regardless of the
/// feature that created it.
pub fn remote_move_thread_id(payload: &RemoteMutationPayload) -> Option<&str> {
    match payload {
        RemoteMutationPayload::WorkflowMove {
            workflow_thread_id, ..
        } => Some(workflow_thread_id),
        RemoteMutationPayload::BlockedMove {
            blocked_thread_id, ..
        } => Some(blocked_thread_id),
        _ => None,
    }
}

/// SQL over a `sync_queue` row: the thread of a queued provider move, as
/// [`remote_move_thread_id_from_json`] reads it from `payload`, NULL for any
/// other row. Migration 0160 indexes it, so guards find a thread's moves
/// without parsing every queued payload; a query must spell it exactly like
/// this for SQLite to use the index.
pub(crate) const QUEUED_MOVE_THREAD_ID: &str = "CASE WHEN json_valid(payload) THEN
    CASE json_extract(payload, '$.kind')
        WHEN 'workflow_move' THEN json_extract(payload, '$.workflow_thread_id')
        WHEN 'blocked_move' THEN json_extract(payload, '$.blocked_thread_id')
    END END";

/// SQL over a `sync_queue` row: the payload's `kind`, NULL for a payload that
/// is not JSON. Migration 0160 indexes it, with the account.
pub(crate) const QUEUED_KIND: &str =
    "CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END";

/// Parse and extract a durable remote-move thread id. Malformed and unrelated
/// queue payloads are intentionally ignored by lifecycle guards.
pub fn remote_move_thread_id_from_json(payload: &str) -> Option<String> {
    if let Ok(payload) = serde_json::from_str::<RemoteMutationPayload>(payload) {
        return remote_move_thread_id(&payload).map(str::to_owned);
    }

    // Older queue rows may contain only the move discriminator and its thread
    // id. Keep lifecycle guards compatible with those rows while all newly
    // written operations use the typed payload above.
    let value = serde_json::from_str::<serde_json::Value>(payload).ok()?;
    match value.get("kind").and_then(serde_json::Value::as_str) {
        Some("workflow_move") => value
            .get("workflow_thread_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        Some("blocked_move") => value
            .get("blocked_thread_id")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

#[derive(Debug, Clone, FromRow)]
struct RemoteMessageRow {
    account_id: String,
    provider: String,
    email: String,
    remote_id: Option<String>,
    folder_remote_id: Option<String>,
    folder_path: String,
    folder_uidvalidity: Option<i64>,
}

#[derive(Debug, Clone, FromRow)]
struct FolderTargetRow {
    account_id: String,
    remote_id: Option<String>,
    full_path: String,
}

#[derive(Debug, Clone)]
pub struct PreparedWorkflowMove {
    pub account_id: String,
    pub source_folder_type: String,
    pub target_folder_type: String,
    pub refs: Vec<MessageRef>,
    pub target_remote_folder_id: String,
}

impl PreparedWorkflowMove {
    pub fn into_action(
        self,
        thread_id: &str,
        scheduled_for: chrono::DateTime<chrono::Utc>,
    ) -> Result<QueuedAction, String> {
        let payload = serde_json::to_value(RemoteMutationPayload::WorkflowMove {
            workflow_thread_id: thread_id.to_string(),
            source_folder_type: self.source_folder_type,
            target_folder_type: self.target_folder_type,
            refs: self.refs,
            target_remote_folder_id: self.target_remote_folder_id,
            provider_move_started: false,
            source_uidvalidity_before: None,
            provider_move_completed: false,
            target_remote_ids_before: None,
            target_uidvalidity_before: None,
            target_uidnext_before: None,
            target_copyuid: Vec::new(),
            projection_completed: false,
        })
        .map_err(|err| err.to_string())?;
        Ok(
            QueuedAction::new(self.account_id, ACTION_REMOTE_MUTATION, payload)
                .scheduled(scheduled_for),
        )
    }
}

/// Resolve only message copies in the semantic source location. In
/// particular, an Inbox -> Aside move must never carry Sent or Draft copies of
/// the same conversation.
pub async fn prepare_thread_workflow_moves(
    pool: &SqlitePool,
    thread_id: &str,
    source_folder_type: &str,
    target_folder_type: &str,
) -> Result<Vec<PreparedWorkflowMove>, String> {
    let ids = [thread_id.to_string()];
    let groups = grouped_refs_for_threads_in_kind(pool, &ids, source_folder_type).await?;
    let mut moves = Vec::new();
    for (account_id, refs) in groups {
        if refs.is_empty() {
            continue;
        }
        let target_remote_folder_id =
            remote_folder_for_kind(pool, &account_id, target_folder_type).await?;
        if target_remote_folder_id.trim().is_empty() {
            continue;
        }
        ensure_local_workflow_target_folder(
            pool,
            &account_id,
            target_folder_type,
            &target_remote_folder_id,
        )
        .await?;
        moves.push(PreparedWorkflowMove {
            account_id,
            source_folder_type: source_folder_type.to_string(),
            target_folder_type: target_folder_type.to_string(),
            refs,
            target_remote_folder_id,
        });
    }
    Ok(moves)
}

/// Re-read workflow refs while the caller holds its `BEGIN IMMEDIATE`
/// reservation. The preflight version above may provision a missing target,
/// but only this snapshot is authoritative against a simultaneous queue claim.
pub async fn prepare_thread_workflow_moves_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
    source_folder_type: &str,
    target_folder_type: &str,
) -> Result<Vec<PreparedWorkflowMove>, String> {
    let rows = sqlx::query_as::<_, (String, String, Option<String>, String, Option<i64>)>(
        "SELECT m.account_id,
                m.remote_id,
                f.remote_id,
                f.full_path,
                f.uidvalidity
         FROM messages m
         JOIN accounts a ON a.id = m.account_id
         JOIN folders f ON f.id = m.folder_id
         WHERE a.kind = 'email'
           AND m.thread_id = ?
           AND m.remote_id IS NOT NULL
           AND LOWER(TRIM(f.folder_type)) = LOWER(TRIM(?))",
    )
    .bind(thread_id)
    .bind(source_folder_type)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;

    let mut targets = HashMap::<String, String>::new();
    let mut grouped = HashMap::<(String, String), Vec<MessageRef>>::new();
    for (account_id, remote_id, folder_remote_id, folder_path, folder_uidvalidity) in rows {
        let target_remote_id = match targets.get(&account_id) {
            Some(target) => target.clone(),
            None => {
                let target = crate::db::folders::preferred_folder_of_type(
                    &mut **tx,
                    &account_id,
                    target_folder_type,
                )
                .await
                .map_err(|err| err.to_string())?
                .ok_or_else(|| {
                    format!("local target folder missing for workflow move: {target_folder_type}")
                })?
                .remote_path;
                targets.insert(account_id.clone(), target.clone());
                target
            }
        };
        grouped
            .entry((account_id, target_remote_id))
            .or_default()
            .push(MessageRef {
                remote_id,
                source_folder: folder_remote_id.or(Some(folder_path)),
                source_uidvalidity: folder_uidvalidity.and_then(|value| u32::try_from(value).ok()),
            });
    }
    Ok(grouped
        .into_iter()
        .map(
            |((account_id, target_remote_folder_id), refs)| PreparedWorkflowMove {
                account_id,
                source_folder_type: source_folder_type.to_string(),
                target_folder_type: target_folder_type.to_string(),
                refs,
                target_remote_folder_id,
            },
        )
        .collect())
}

/// Remove the still-undoable provider half for exactly this workflow thread.
/// Returns the cancelled plans so a compound transition (for example
/// Done -> Aside) can reuse their original, provider-correct source refs.
pub async fn cancel_scheduled_workflow_moves_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
    target_folder_type: &str,
) -> Result<Vec<PreparedWorkflowMove>, String> {
    let rows = sqlx::query_as::<_, (String, String, String)>(&format!(
        "SELECT id, account_id, payload FROM sync_queue
             WHERE action_type = 'remote_mutation' AND +status = 'scheduled'
               AND {QUEUED_MOVE_THREAD_ID} = ?"
    ))
    .bind(thread_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    let mut cancelled = Vec::new();
    for (id, account_id, payload) in rows {
        let Ok(RemoteMutationPayload::WorkflowMove {
            workflow_thread_id,
            source_folder_type,
            target_folder_type: queued_target_type,
            refs,
            target_remote_folder_id,
            ..
        }) = serde_json::from_str::<RemoteMutationPayload>(&payload)
        else {
            continue;
        };
        if workflow_thread_id != thread_id || queued_target_type != target_folder_type {
            continue;
        }
        let removed = sqlx::query("DELETE FROM sync_queue WHERE id = ? AND status = 'scheduled'")
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(|err| err.to_string())?
            .rows_affected();
        if removed == 1 {
            cancelled.push(PreparedWorkflowMove {
                account_id,
                source_folder_type,
                target_folder_type: queued_target_type,
                refs,
                target_remote_folder_id,
            });
        }
    }
    Ok(cancelled)
}

pub async fn enqueue_thread_flags(
    pool: &SqlitePool,
    queue: &SyncQueue,
    thread_ids: &[String],
    read: Option<bool>,
    starred: Option<bool>,
) -> Result<(), String> {
    enqueue_thread_flags_with_queue(pool, queue, thread_ids, read, starred)
        .await
        .map(|_| ())
}

pub async fn enqueue_thread_flags_with_queue(
    pool: &SqlitePool,
    queue: &SyncQueue,
    thread_ids: &[String],
    read: Option<bool>,
    starred: Option<bool>,
) -> Result<Vec<String>, String> {
    enqueue_thread_flags_with_stable_ids(pool, queue, thread_ids, read, starred, None).await
}

pub async fn enqueue_thread_flags_with_stable_ids(
    pool: &SqlitePool,
    queue: &SyncQueue,
    thread_ids: &[String],
    read: Option<bool>,
    starred: Option<bool>,
    queue_prefix: Option<&str>,
) -> Result<Vec<String>, String> {
    crate::mail_actions::set_flags(pool, queue, thread_ids, read, starred, queue_prefix).await
}

pub fn stable_queue_id(prefix: &str, purpose: &str, account_id: &str) -> String {
    let account_hash = crate::utils::hex::lower_hex(&Sha256::digest(account_id.as_bytes()));
    format!("{prefix}:{purpose}:{}", &account_hash[..16])
}

/// Return the durable id for one immutable blocked-sender provider operation.
///
/// The source folder is part of the identity because IMAP remote ids are only
/// meaningful within that folder. A changed source or target therefore gets a
/// fresh queue row and can never inherit lifecycle bits from the old operation.
pub fn stable_blocked_move_id(
    thread_id: &str,
    account_id: &str,
    message_ref: &MessageRef,
    target_remote_folder_id: &str,
) -> String {
    let source_folder = message_ref
        .source_folder
        .as_deref()
        .map(str::trim)
        .unwrap_or_default();
    let remote_id = message_ref.remote_id.trim();
    let generation = message_ref
        .source_uidvalidity
        .map_or_else(|| "-".to_string(), |value| value.to_string());
    let operation_key = format!(
        "{thread_id}\0{account_id}\0{source_folder}\0{remote_id}\0{}\0{generation}",
        target_remote_folder_id.trim()
    );
    let operation_hash = crate::utils::hex::lower_hex(&Sha256::digest(operation_key.as_bytes()));
    stable_queue_id(
        &format!("blocked-sender-move:{operation_hash}"),
        "move",
        account_id,
    )
}

pub(crate) fn canonicalize_blocked_message_ref(message_ref: MessageRef) -> Option<MessageRef> {
    let remote_id = message_ref.remote_id.trim();
    if remote_id.is_empty() {
        return None;
    }
    let source_folder = message_ref
        .source_folder
        .map(|folder| folder.trim().to_string())
        .filter(|folder| !folder.is_empty());
    Some(MessageRef {
        remote_id: remote_id.to_string(),
        source_folder,
        source_uidvalidity: message_ref.source_uidvalidity,
    })
}

pub async fn enqueue_thread_move_to_folder(
    pool: &SqlitePool,
    queue: &SyncQueue,
    thread_ids: &[String],
    target_folder_id: &str,
) -> Result<(), String> {
    crate::mail_actions::move_threads(
        pool,
        queue,
        thread_ids,
        crate::mail_actions::MoveTarget::Folder(target_folder_id),
    )
    .await
    .map(|_| ())
}

/// Prepare the provider move for one blocked thread without changing the
/// queue. The caller can commit these actions together with the local thread
/// projection.
pub async fn prepare_blocked_thread_moves_to_folder(
    pool: &SqlitePool,
    thread_id: &str,
    target_folder_id: &str,
) -> Result<Vec<QueuedAction>, String> {
    let ids = [thread_id.to_string()];
    let groups = grouped_refs_for_threads(pool, &ids).await?;
    let targets = target_remote_folders(pool, target_folder_id).await?;
    let mut actions = Vec::new();
    for (account_id, refs) in groups {
        let Some(target) = targets.get(&account_id) else {
            continue;
        };
        actions.extend(prepared_blocked_move_actions(
            thread_id, account_id, refs, target,
        )?);
    }
    Ok(actions)
}

/// Prepare the provider move for one blocked thread using a provider-specific
/// folder kind (normally `spam`) without changing the queue.
pub async fn prepare_blocked_thread_moves_to_kind(
    pool: &SqlitePool,
    thread_id: &str,
    folder_type: &str,
) -> Result<Vec<QueuedAction>, String> {
    let ids = [thread_id.to_string()];
    let groups = grouped_refs_for_threads(pool, &ids).await?;
    let mut actions = Vec::new();
    for (account_id, refs) in groups {
        let target = remote_folder_for_kind(pool, &account_id, folder_type).await?;
        actions.extend(prepared_blocked_move_actions(
            thread_id, account_id, refs, &target,
        )?);
    }
    Ok(actions)
}

pub async fn enqueue_thread_move_to_kind(
    pool: &SqlitePool,
    queue: &SyncQueue,
    thread_ids: &[String],
    folder_type: &str,
) -> Result<(), String> {
    enqueue_thread_move_to_kind_tracked(pool, queue, thread_ids, folder_type)
        .await
        .map(|_| ())
}

pub async fn enqueue_thread_move_to_kind_tracked(
    pool: &SqlitePool,
    queue: &SyncQueue,
    thread_ids: &[String],
    folder_type: &str,
) -> Result<Vec<String>, String> {
    let target = match folder_type {
        "archive" => crate::mail_actions::MoveTarget::Archive,
        "trash" => crate::mail_actions::MoveTarget::Trash,
        "spam" => crate::mail_actions::MoveTarget::Spam,
        _ => return Err("unsupported mail move target".into()),
    };
    crate::mail_actions::move_threads(pool, queue, thread_ids, target).await
}

pub async fn enqueue_thread_delete(
    pool: &SqlitePool,
    queue: &SyncQueue,
    thread_ids: &[String],
) -> Result<(), String> {
    if thread_ids.is_empty() {
        return Ok(());
    }
    let groups = grouped_refs_for_threads(pool, thread_ids).await?;
    for (account_id, refs) in groups {
        if refs.is_empty() {
            continue;
        }
        let payload = serde_json::to_value(RemoteMutationPayload::Delete { refs })
            .map_err(|err| err.to_string())?;
        queue
            .enqueue(
                pool,
                QueuedAction::new(account_id, ACTION_REMOTE_MUTATION, payload),
            )
            .await?;
    }
    Ok(())
}

pub async fn execute_remote_mutation(
    pool: &SqlitePool,
    account_id: &str,
    payload: serde_json::Value,
) -> crate::sync::errors::SyncResult<()> {
    execute_remote_mutation_with_receipt(pool, account_id, payload)
        .await
        .map(|_| ())
}

/// Consume the confirmation for a claimed folder delete before using IMAP.
pub async fn execute_queued_folder_delete(
    pool: &SqlitePool,
    action: &QueuedAction,
) -> crate::sync::errors::SyncResult<()> {
    use crate::{
        providers::imap::{folder_delete_requires_confirmation, FOLDER_DELETE_UNCONFIRMED},
        sync::errors::SyncError,
    };

    let payload = &action.payload;
    if payload["uidvalidity"]
        .as_u64()
        .is_none_or(|value| value == 0)
        || !payload["refusal"].is_null()
    {
        return execute_remote_mutation(pool, &action.account_id, payload.clone()).await;
    }

    // Record the attempt before talking to IMAP. If the process disappears
    // before recording the verdict, a retry needs a new user confirmation.
    let claimed = sqlx::query(
        "UPDATE sync_queue SET payload = json_set(payload, '$.refusal', ?)
         WHERE id = ? AND status = 'sending' AND json_extract(payload, '$.refusal') IS NULL",
    )
    .bind(FOLDER_DELETE_UNCONFIRMED)
    .bind(&action.id)
    .execute(pool)
    .await
    .map_err(|error| format!("could not record IMAP folder delete attempt: {error}"))?
    .rows_affected();
    if claimed != 1 {
        return Err(SyncError::Permanent(FOLDER_DELETE_UNCONFIRMED.into()));
    }

    let result = execute_remote_mutation(pool, &action.account_id, payload.clone()).await;
    if let Err(failure) = &result {
        // A failure before verification began (for instance connecting to
        // IMAP) can be retried with the original confirmation.
        let refusal = match failure {
            SyncError::Permanent(reason) if folder_delete_requires_confirmation(reason) => {
                Some(reason.as_str())
            }
            _ => None,
        };
        sqlx::query(
            "UPDATE sync_queue SET payload = json_set(payload, '$.refusal', ?)
             WHERE id = ? AND status = 'sending'",
        )
        .bind(refusal)
        .bind(&action.id)
        .execute(pool)
        .await
        .map_err(|error| format!("could not record IMAP folder delete outcome: {error}"))?;
    }
    result
}

/// `execute_remote_mutation`, returning where a workflow move's messages
/// landed when the server said so.
pub async fn execute_remote_mutation_with_receipt(
    pool: &SqlitePool,
    account_id: &str,
    payload: serde_json::Value,
) -> crate::sync::errors::SyncResult<crate::providers::traits::MoveReceipt> {
    let mut receipt = crate::providers::traits::MoveReceipt::default();
    execute_remote_mutation_inner(pool, account_id, payload, None, None, &mut receipt).await?;
    Ok(receipt)
}

pub async fn execute_queued_workflow_marker(
    pool: &SqlitePool,
    action: &crate::sync::queue::QueuedAction,
) -> crate::sync::errors::SyncResult<()> {
    execute_remote_mutation_inner(
        pool,
        &action.account_id,
        action.payload.clone(),
        Some(&action.id),
        None,
        &mut Default::default(),
    )
    .await
}

pub async fn execute_queued_folder_rename(
    pool: &SqlitePool,
    action: &QueuedAction,
) -> crate::sync::errors::SyncResult<()> {
    execute_remote_mutation_inner(
        pool,
        &action.account_id,
        action.payload.clone(),
        None,
        Some(action),
        &mut Default::default(),
    )
    .await
}

async fn execute_remote_mutation_inner(
    pool: &SqlitePool,
    account_id: &str,
    payload: serde_json::Value,
    marker_action_id: Option<&str>,
    rename_action: Option<&QueuedAction>,
    receipt: &mut crate::providers::traits::MoveReceipt,
) -> crate::sync::errors::SyncResult<()> {
    let mutation: RemoteMutationPayload =
        serde_json::from_value(payload).map_err(|err| format!("decode remote mutation: {err}"))?;
    if let RemoteMutationPayload::RenameFolder {
        imap_rename: Some(rename),
        ..
    } = &mutation
    {
        if !rename.ready_for_execution()? {
            return Ok(());
        }
    }
    if let RemoteMutationPayload::DeleteFolder {
        refusal: Some(reason),
        ..
    } = &mutation
    {
        use crate::providers::imap::{
            folder_delete_requires_confirmation, FOLDER_DELETE_UNVERIFIED,
        };
        let reason = if folder_delete_requires_confirmation(reason) {
            reason.as_str()
        } else {
            FOLDER_DELETE_UNVERIFIED
        };
        return Err(crate::sync::errors::SyncError::Permanent(reason.into()));
    }
    if let RemoteMutationPayload::CleanupSentDraft {
        draft_id,
        draft_reference,
        draft_revision,
    } = &mutation
    {
        return crate::drafts::cleanup_sent_draft(
            pool,
            &SyncQueue::new(),
            account_id,
            draft_id,
            draft_reference.as_ref(),
            *draft_revision,
            None,
        )
        .await
        .map_err(Into::into);
    }
    let mutation = match mutation {
        RemoteMutationPayload::WorkflowMarker {
            threads,
            marker,
            may_have_written,
        } => {
            // Compare-and-clear entries whose thread moved on are dropped
            // before any network work, like superseded flags below.
            let threads =
                crate::sync::workflow_markers::retain_current_entries(pool, threads).await?;
            if threads.is_empty()
                || crate::sync::workflow_markers::account_is_local_only(pool, account_id).await?
            {
                return Ok(());
            }
            RemoteMutationPayload::WorkflowMarker {
                threads,
                marker,
                may_have_written,
            }
        }
        other => other,
    };
    if let RemoteMutationPayload::Flags {
        refs,
        read,
        starred,
        superseded,
    } = &mutation
    {
        if super::flag_intents::batches(refs.clone(), *read, *starred, superseded).is_empty() {
            // Superseded retries have nothing left to send. They must settle
            // even when this account is offline or its OAuth token expired.
            return Ok(());
        }
    }
    let account = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT id, provider, email, config FROM accounts WHERE id = ? AND is_active = 1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("account lookup failed: {err}"))?;
    if account.1.eq_ignore_ascii_case("imap") {
        if let RemoteMutationPayload::DeleteFolder {
            path, uidvalidity, ..
        } = &mutation
        {
            let generation = uidvalidity
                .filter(|generation| *generation != 0)
                .ok_or_else(|| {
                    crate::sync::errors::SyncError::Permanent(
                        crate::providers::imap::FOLDER_DELETE_UNVERIFIED.into(),
                    )
                })?;
            crate::db::folders::verify_imap_folder_delete(pool, account_id, path, generation)
                .await?;
        }
    }
    let config =
        crate::utils::oauth::refresh_account_config(pool, &account.0, &account.1, &account.3)
            .await?;

    let provider =
        provider_for_stored_account(pool, &account.0, &account.1, &config, &account.2, None)?;
    match mutation {
        RemoteMutationPayload::Move {
            refs,
            target_remote_folder_id,
        } => {
            let refs = refs_requiring_move(refs, &target_remote_folder_id);
            if refs.is_empty() {
                Ok(())
            } else {
                provider
                    .move_messages(&refs, &target_remote_folder_id)
                    .await
            }
        }
        RemoteMutationPayload::BlockedMove {
            refs,
            target_remote_folder_id,
            provider_move_completed,
            ..
        } => {
            if provider_move_completed {
                return Ok(());
            }
            let refs = refs_requiring_move(refs, &target_remote_folder_id);
            if refs.is_empty() {
                Ok(())
            } else {
                provider
                    .move_messages(&refs, &target_remote_folder_id)
                    .await
            }
        }
        RemoteMutationPayload::WorkflowMove {
            refs,
            target_remote_folder_id,
            provider_move_completed,
            ..
        } => {
            if !provider_move_completed {
                *receipt = provider
                    .move_messages_with_receipt(&refs, &target_remote_folder_id)
                    .await?;
            }
            Ok(())
        }
        RemoteMutationPayload::UndoTrash { .. } => Err("backend.errors.mailUndoUnavailable".into()),
        RemoteMutationPayload::Delete { refs } => {
            provider.delete_messages(&refs).await?;
            if account.1.eq_ignore_ascii_case("imap") {
                super::folder_reconcile::reconcile_confirmed_imap_delete(pool, account_id, &refs)
                    .await?;
            }
            Ok(())
        }
        RemoteMutationPayload::Flags {
            refs,
            read,
            starred,
            superseded,
        } => {
            for (refs, flags) in super::flag_intents::batches(refs, read, starred, &superseded) {
                provider.set_flags(&refs, flags).await?;
            }
            Ok(())
        }
        RemoteMutationPayload::DeleteDraft {
            expected_version,
            intent,
            local_draft_id,
            remote_draft_id,
            remote_message_id,
            source_folder,
            discard_revision,
        } => {
            let discard = local_draft_id.as_deref().zip(discard_revision);
            if let Some((id, revision)) = discard {
                if !crate::drafts::is_current_discard(pool, id, account_id, revision).await? {
                    return Ok(());
                }
            }
            // Only an explicit discard ever carried a revision.
            let intent = intent.or(discard.map(|_| DraftDeleteIntent::Discard));
            let expected = match intent {
                Some(DraftDeleteIntent::Discard) => expected_version,
                Some(DraftDeleteIntent::Cleanup) => {
                    match expected_version.filter(|version| !version.is_empty()) {
                        Some(version) => Some(version),
                        // Nothing to verify against: the server draft stays.
                        None => return Ok(()),
                    }
                }
                // Nothing confirmed: only a draft that is already gone counts.
                None => Some(
                    legacy_draft_version(
                        pool,
                        account_id,
                        &account.1,
                        local_draft_id.as_deref(),
                        remote_message_id.as_deref(),
                        expected_version,
                    )
                    .await?
                    .unwrap_or_default(),
                ),
            };
            let resolved = match remote_draft_id {
                Some(id) => Some(id),
                None => match remote_message_id {
                    Some(message_id) => {
                        provider
                            .resolve_draft_id(&message_id, source_folder.as_deref())
                            .await?
                    }
                    None => None,
                },
            };
            let mut gone = false;
            if let (Some(expected), Some(draft_id)) = (expected.as_deref(), &resolved) {
                match provider.remote_draft_version(draft_id).await?.as_deref() {
                    Some("") => gone = true,
                    current if sent_draft_unchanged(expected, current) => {}
                    // Changed or unverifiable: keep the draft and settle the job.
                    _ => return Ok(()),
                }
            }
            match resolved {
                Some(_) if gone => {}
                Some(draft_id) => {
                    provider
                        .delete_draft_if_unchanged(&draft_id, expected.as_deref())
                        .await?
                }
                None if discard.is_some() => {
                    return Err(crate::sync::errors::SyncError::Permanent(
                        "backend.errors.imapDraftDeleteUnverified".into(),
                    ));
                }
                None => {}
            }
            if let Some((id, revision)) = discard {
                crate::drafts::finish_remote_discard(pool, id, account_id, revision).await?;
            }
            Ok(())
        }
        RemoteMutationPayload::CreateFolder { path } => provider.create_folder(&path).await,
        RemoteMutationPayload::RenameFolder {
            from_path,
            to_path,
            imap_rename,
        } => {
            if let Some(rename) = imap_rename {
                let action = rename_action.ok_or_else(|| {
                    crate::sync::errors::SyncError::Permanent(
                        crate::db::folders::IMAP_FOLDER_RENAME_UNCONFIRMED.into(),
                    )
                })?;
                rename
                    .execute(
                        pool,
                        action,
                        &from_path,
                        &to_path,
                        provider.rename_folder(&from_path, &to_path),
                    )
                    .await
            } else {
                provider.rename_folder(&from_path, &to_path).await
            }
        }
        RemoteMutationPayload::DeleteFolder {
            path, uidvalidity, ..
        } => {
            provider.delete_folder(&path, uidvalidity).await?;
            if let Some(generation) = uidvalidity.filter(|_| account.1.eq_ignore_ascii_case("imap"))
            {
                if let Err(error) = crate::db::folders::finish_imap_folder_delete(
                    pool, account_id, &path, generation,
                )
                .await
                {
                    tracing::warn!(%error, %account_id, "could not project confirmed IMAP folder deletion");
                }
            }
            Ok(())
        }
        RemoteMutationPayload::WorkflowMarker {
            threads, marker, ..
        } => {
            if let Some(action_id) = marker_action_id {
                return crate::sync::workflow_markers::execute_claimed_marker_write(
                    pool,
                    account_id,
                    action_id,
                    provider.as_ref(),
                )
                .await;
            }
            crate::sync::workflow_markers::execute_marker_write(
                pool,
                account_id,
                provider.as_ref(),
                &threads,
                &marker,
            )
            .await
        }
        RemoteMutationPayload::AppendSent {
            raw_base64,
            folder_hint,
            attempted,
            ..
        } => {
            use base64::Engine as _;
            let raw = base64::engine::general_purpose::STANDARD
                .decode(raw_base64)
                .map_err(|err| {
                    crate::sync::errors::SyncError::Permanent(format!("decode sent copy: {err}"))
                })?;
            provider
                .append_sent(&raw, folder_hint.as_deref(), attempted)
                .await
        }
        RemoteMutationPayload::CleanupSentDraft { .. } => Ok(()),
    }
}

/// One header of a raw message, from its header block only.
pub fn header_of(raw: &[u8], name: &str) -> Option<String> {
    let end = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(raw.len());
    crate::providers::imap::parse_header_value(&String::from_utf8_lossy(&raw[..end]), name)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// A Sent-folder message with this Message-ID exists on the server, so the
/// APPEND job for it (queued, backing off or held) has nothing left to do.
pub async fn settle_filed_sent_copy_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    account_id: &str,
    message_id: &str,
) -> Result<u64, String> {
    sqlx::query(
        "DELETE FROM sync_queue
         WHERE account_id = ? AND action_type = ?
           AND status IN ('pending', 'scheduled', 'failed')
           AND json_valid(payload)
           AND json_extract(payload, '$.kind') = 'append_sent'
           AND json_extract(payload, '$.message_id') = ?",
    )
    .bind(account_id)
    .bind(ACTION_REMOTE_MUTATION)
    .bind(message_id.trim())
    .execute(&mut **tx)
    .await
    .map(|done| done.rows_affected())
    .map_err(|err| err.to_string())
}

fn append_sent_action(
    account_id: &str,
    raw_rfc822: &[u8],
    folder_hint: Option<&str>,
) -> Result<QueuedAction, String> {
    use base64::Engine as _;
    let payload = serde_json::to_value(RemoteMutationPayload::AppendSent {
        raw_base64: base64::engine::general_purpose::STANDARD.encode(raw_rfc822),
        folder_hint: folder_hint.map(str::to_string),
        attempted: false,
        message_id: header_of(raw_rfc822, "Message-ID"),
    })
    .map_err(|err| err.to_string())?;
    Ok(QueuedAction::new(
        account_id.to_string(),
        ACTION_REMOTE_MUTATION,
        payload,
    ))
}

/// Queue the Sent copy of a delivered mail.
pub async fn enqueue_append_sent(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account_id: &str,
    raw_rfc822: &[u8],
    folder_hint: Option<&str>,
) -> Result<(), String> {
    queue
        .enqueue(
            pool,
            append_sent_action(account_id, raw_rfc822, folder_hint)?,
        )
        .await
}

/// Queue the draft cleanup inside the transaction that records the delivery.
pub async fn enqueue_sent_draft_cleanup_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    queue: &SyncQueue,
    account_id: &str,
    draft_id: &str,
    draft_reference: Option<&crate::db::remote_content::ContentReference>,
    draft_revision: Option<i64>,
) -> Result<String, String> {
    let payload = serde_json::to_value(RemoteMutationPayload::CleanupSentDraft {
        draft_id: draft_id.to_string(),
        draft_reference: draft_reference.cloned(),
        draft_revision,
    })
    .map_err(|err| err.to_string())?;
    let action = QueuedAction::new(account_id.to_string(), ACTION_REMOTE_MUTATION, payload);
    queue
        .enqueue_in_transaction(tx, &action)
        .await
        .map_err(|err| err.to_string())?;
    Ok(action.id)
}

/// Queue the Sent copy inside the transaction that records the delivery, so
/// the record and the job to file it exist together or not at all.
pub async fn enqueue_append_sent_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    queue: &SyncQueue,
    account_id: &str,
    raw_rfc822: &[u8],
    folder_hint: Option<&str>,
) -> Result<(), String> {
    queue
        .enqueue_in_transaction(
            tx,
            &append_sent_action(account_id, raw_rfc822, folder_hint)?,
        )
        .await
}

/// Move the exact local source copies after the provider accepted a workflow
/// move. This closes the interval before the next regular sync in which a
/// reverse transition would otherwise resolve no refs from the target folder.
/// IMAP additionally performs an immediate account sync in the queue worker so
/// the destination UID replaces the now-stale source UID before completion.
pub async fn apply_completed_workflow_move_projection(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
    target_folder_type: &str,
) -> Result<(), String> {
    let target_folder_id =
        crate::db::folders::preferred_folder_of_type(pool, account_id, target_folder_type)
            .await
            .map_err(|err| err.to_string())?
            .map(|folder| folder.id);
    let Some(target_folder_id) = target_folder_id else {
        return Err(format!(
            "local target folder missing for workflow move: {target_folder_type}"
        ));
    };
    apply_completed_move_projection(pool, account_id, refs, &target_folder_id).await
}

pub async fn apply_completed_move_projection(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
    target_folder_id: &str,
) -> Result<(), String> {
    let now = chrono::Utc::now().to_rfc3339();
    let mut tx = pool.begin().await.map_err(|err| err.to_string())?;
    for message in refs {
        match message.source_folder.as_deref() {
            Some(source) => {
                sqlx::query(
                    "UPDATE messages SET folder_id = ?, pending_folder_id = NULL, updated_at = ?
                     WHERE account_id = ? AND remote_id = ?
                       AND folder_id IN (
                         SELECT id FROM folders
                         WHERE account_id = ?
                           AND (
                             LOWER(TRIM(COALESCE(remote_id, ''))) = LOWER(TRIM(?))
                             OR LOWER(TRIM(full_path)) = LOWER(TRIM(?))
                           )
                       )",
                )
                .bind(target_folder_id)
                .bind(&now)
                .bind(account_id)
                .bind(&message.remote_id)
                .bind(account_id)
                .bind(source)
                .bind(source)
                .execute(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
            }
            None => {
                sqlx::query(
                    "UPDATE messages SET folder_id = ?, pending_folder_id = NULL, updated_at = ?
                     WHERE account_id = ? AND remote_id = ?",
                )
                .bind(target_folder_id)
                .bind(&now)
                .bind(account_id)
                .bind(&message.remote_id)
                .execute(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
            }
        }
    }
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(())
}

/// A workflow move must always have a local projection target before the
/// provider call starts. In particular Gmail's synthetic archive and filtered
/// IMAP archive folders may not have appeared in a regular folder sync yet.
pub async fn ensure_local_workflow_target_folder(
    pool: &SqlitePool,
    account_id: &str,
    folder_type: &str,
    remote_folder_id: &str,
) -> Result<String, String> {
    if let Some(id) = sqlx::query_scalar::<_, String>(
        "SELECT id FROM folders
         WHERE account_id = ? AND COALESCE(remote_id, full_path) = ?
         ORDER BY updated_at DESC LIMIT 1",
    )
    .bind(account_id)
    .bind(remote_folder_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| err.to_string())?
    {
        return Ok(id);
    }

    let id = crate::db::folders::resolve_provider_folder_id(pool, account_id, remote_folder_id)
        .await
        .map_err(|err| err.to_string())?;
    let display_name = match folder_type {
        "archive" => "Archiviert",
        "aside" => crate::workflow::states::ASIDE_FOLDER_NAME,
        "inbox" => "Posteingang",
        _ => remote_folder_id,
    };
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO folders
         (id, account_id, name, full_path, folder_type, remote_id,
          message_count, unread_count, sync_enabled, sort_order, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, 0, 0, 1, 0, ?, ?)
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&id)
    .bind(account_id)
    .bind(display_name)
    .bind(remote_folder_id)
    .bind(folder_type)
    .bind(remote_folder_id)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|err| err.to_string())?;
    Ok(id)
}

/// Queue a folder operation for the account. The local row is updated by the
/// caller; this only carries the remote half.
pub async fn enqueue_folder_mutation(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account_id: &str,
    payload: RemoteMutationPayload,
) -> Result<(), String> {
    let payload = serde_json::to_value(payload).map_err(|err| err.to_string())?;
    queue
        .enqueue(
            pool,
            QueuedAction::new(account_id.to_string(), ACTION_REMOTE_MUTATION, payload),
        )
        .await
}

fn prepared_blocked_move_actions(
    thread_id: &str,
    account_id: String,
    refs: Vec<MessageRef>,
    target_remote_folder_id: &str,
) -> Result<Vec<QueuedAction>, String> {
    let target_remote_folder_id = target_remote_folder_id.trim();
    if target_remote_folder_id.is_empty() {
        return Ok(Vec::new());
    }
    let refs = refs_requiring_move(refs, target_remote_folder_id);
    refs.into_iter()
        .filter_map(canonicalize_blocked_message_ref)
        .map(|message_ref| {
            let payload = serde_json::to_value(RemoteMutationPayload::BlockedMove {
                blocked_thread_id: thread_id.to_string(),
                refs: vec![message_ref.clone()],
                target_remote_folder_id: target_remote_folder_id.to_string(),
                provider_move_started: false,
                provider_move_completed: false,
                source_uidvalidity_before: None,
            })
            .map_err(|err| err.to_string())?;
            let mut action = QueuedAction::new(account_id.clone(), ACTION_REMOTE_MUTATION, payload);
            action.id = stable_blocked_move_id(
                thread_id,
                &account_id,
                &message_ref,
                target_remote_folder_id,
            );
            Ok(action)
        })
        .collect()
}

/// A conversation can contain local copies from several folders. Moving it to
/// Junk, for example, must not ask IMAP to move an already-junk copy back into
/// the same mailbox. Besides preventing new no-op jobs, this is used at
/// execution time so existing failed queue rows become retryable after an
/// update.
fn refs_requiring_move(refs: Vec<MessageRef>, target_remote_folder_id: &str) -> Vec<MessageRef> {
    let target = target_remote_folder_id.trim();
    refs.into_iter()
        .filter(|message| {
            message
                .source_folder
                .as_deref()
                .is_none_or(|source| source.trim() != target)
        })
        .collect()
}

async fn grouped_refs_for_threads(
    pool: &SqlitePool,
    thread_ids: &[String],
) -> Result<HashMap<String, Vec<MessageRef>>, String> {
    grouped_refs_for_threads_with_kind(pool, thread_ids, None).await
}

async fn grouped_refs_for_threads_in_kind(
    pool: &SqlitePool,
    thread_ids: &[String],
    folder_type: &str,
) -> Result<HashMap<String, Vec<MessageRef>>, String> {
    grouped_refs_for_threads_with_kind(pool, thread_ids, Some(folder_type)).await
}

async fn grouped_refs_for_threads_with_kind(
    pool: &SqlitePool,
    thread_ids: &[String],
    folder_type: Option<&str>,
) -> Result<HashMap<String, Vec<MessageRef>>, String> {
    let mut query = QueryBuilder::<Sqlite>::new(
        // Alias every column: `messages` and `folders` both carry `remote_id`,
        // and `FromRow` matches by name. Without the aliases the row decode
        // fails with "no column found for name: folder_remote_id" — which took
        // archive, trash and every flag update down before they reached the
        // queue, silently, because the callers swallow the error.
        "SELECT m.account_id AS account_id,
                a.provider AS provider,
                a.email AS email,
                m.remote_id AS remote_id,
                f.remote_id AS folder_remote_id,
                f.full_path AS folder_path,
                f.uidvalidity AS folder_uidvalidity
         FROM messages m
         JOIN accounts a ON a.id = m.account_id
         JOIN folders f ON f.id = m.folder_id
         WHERE a.kind = 'email' AND m.remote_id IS NOT NULL AND m.thread_id IN (",
    );
    let mut separated = query.separated(", ");
    for id in thread_ids {
        separated.push_bind(id);
    }
    query.push(")");
    if let Some(folder_type) = folder_type {
        query.push(" AND LOWER(TRIM(f.folder_type)) = LOWER(TRIM(");
        query.push_bind(folder_type);
        query.push("))");
    }

    let rows = query
        .build_query_as::<RemoteMessageRow>()
        .fetch_all(pool)
        .await
        .map_err(|err| err.to_string())?;

    let mut grouped = HashMap::<String, Vec<MessageRef>>::new();
    for row in rows {
        let Some(remote_id) = row.remote_id else {
            continue;
        };
        let _provider_context = (&row.provider, &row.email);
        grouped.entry(row.account_id).or_default().push(MessageRef {
            remote_id,
            source_folder: row.folder_remote_id.or(Some(row.folder_path)),
            source_uidvalidity: row
                .folder_uidvalidity
                .and_then(|value| u32::try_from(value).ok()),
        });
    }
    Ok(grouped)
}

async fn target_remote_folders(
    pool: &SqlitePool,
    target_folder_id: &str,
) -> Result<HashMap<String, String>, String> {
    let rows = sqlx::query_as::<_, FolderTargetRow>(
        "SELECT account_id, remote_id, full_path
         FROM folders WHERE id = ?",
    )
    .bind(target_folder_id)
    .fetch_all(pool)
    .await
    .map_err(|err| err.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            let remote = row.remote_id.or(Some(row.full_path));
            remote.map(|value| (row.account_id, value))
        })
        .collect())
}

async fn remote_folder_for_kind(
    pool: &SqlitePool,
    account_id: &str,
    folder_type: &str,
) -> Result<String, String> {
    if let Some(folder) =
        crate::db::folders::preferred_folder_of_type(pool, account_id, folder_type)
            .await
            .map_err(|err| err.to_string())?
    {
        return Ok(folder.remote_path);
    }

    let provider: String = sqlx::query_scalar("SELECT provider FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_one(pool)
        .await
        .map_err(|err| err.to_string())?;
    if folder_type == "aside" {
        return Err("backend.errors.asideFolderMissing".to_string());
    }
    Ok(default_remote_folder(&provider, folder_type).to_string())
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn seeing_the_copy_in_the_sent_folder_settles_its_pending_append() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        let queue = SyncQueue::new();
        let raw = b"Message-ID: <sent-1@example.test>\r\nSubject: Hi\r\n\r\nbody";
        let other = b"Message-ID: <sent-2@example.test>\r\nSubject: Hi\r\n\r\nbody";
        for raw in [&raw[..], &other[..]] {
            queue
                .enqueue(&pool, append_sent_action("acc-1", raw, None).unwrap())
                .await
                .unwrap();
        }
        // The first is backing off; the server copy is then seen.
        sqlx::query("UPDATE sync_queue SET next_retry_at = '2999-01-01T00:00:00Z' WHERE rowid = 1")
            .execute(&pool)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        assert_eq!(
            settle_filed_sent_copy_in_transaction(&mut tx, "acc-1", "<sent-1@example.test>")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            settle_filed_sent_copy_in_transaction(&mut tx, "acc-2", "<sent-2@example.test>")
                .await
                .unwrap(),
            0,
            "another account's job is untouched"
        );
        tx.commit().await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 1);
    }

    #[test]
    fn a_changed_or_unverifiable_server_draft_is_not_deleted_after_a_send() {
        assert!(super::sent_draft_unchanged("m1", Some("m1")));
        // Edited in webmail: Gmail issues a new message id.
        assert!(!super::sent_draft_unchanged("m1", Some("m2")));
        // Gone, or the provider could not say.
        assert!(!super::sent_draft_unchanged("m1", Some("")));
        assert!(!super::sent_draft_unchanged("m1", None));
    }

    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    /// Queue ids are persisted, and a re-enqueue matches on them.
    #[test]
    fn stable_queue_id_digest_is_pinned() {
        assert_eq!(
            stable_queue_id("p", "move", "acct"),
            "p:move:def0b17f603285ef"
        );
    }

    #[test]
    fn remote_move_thread_id_extractor_covers_workflow_and_blocked_moves() {
        let workflow = serde_json::to_string(&RemoteMutationPayload::WorkflowMove {
            workflow_thread_id: "workflow-thread".into(),
            source_folder_type: "inbox".into(),
            target_folder_type: "archive".into(),
            refs: Vec::new(),
            target_remote_folder_id: "Archive".into(),
            provider_move_started: false,
            source_uidvalidity_before: None,
            provider_move_completed: false,
            target_remote_ids_before: None,
            target_uidvalidity_before: None,
            target_uidnext_before: None,
            target_copyuid: Vec::new(),
            projection_completed: false,
        })
        .expect("workflow payload");
        let blocked = serde_json::to_string(&RemoteMutationPayload::BlockedMove {
            blocked_thread_id: "blocked-thread".into(),
            refs: Vec::new(),
            target_remote_folder_id: "Spam".into(),
            provider_move_started: false,
            provider_move_completed: false,
            source_uidvalidity_before: None,
        })
        .expect("blocked payload");

        assert_eq!(
            remote_move_thread_id_from_json(&workflow).as_deref(),
            Some("workflow-thread")
        );
        assert_eq!(
            remote_move_thread_id_from_json(&blocked).as_deref(),
            Some("blocked-thread")
        );
        assert_eq!(remote_move_thread_id_from_json("{not-json"), None);
        assert_eq!(
            remote_move_thread_id_from_json(r#"{"kind":"flags","refs":[]}"#),
            None
        );
    }

    async fn seed_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();

        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, sync_state, color, is_active, created_at, updated_at, kind)
             VALUES ('acc-1', 'A', 'a@example.com', 'imap', '{}', '', '{}', '#000', 1, '2026-01-01', '2026-01-01', 'email')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('fld-inbox', 'acc-1', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO threads (id, account_id, subject, participants, message_count, unread_count, has_attachments, workflow_state, board_column, priority, last_message_date, created_at, updated_at)
             VALUES ('th-1', 'acc-1', 'Betreff', '[]', 1, 0, 0, 'inbox', 'inbox', 0, '2026-01-01', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, remote_id, created_at, updated_at)
             VALUES ('msg-1', 'acc-1', 'fld-inbox', 'th-1', 'a@example.com', '[]', '2026-01-01', '42', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    /// MAIL-10. A failed Sent APPEND used to end in a `tracing::warn!`: the mail
    /// was delivered, and on every other device it did not exist. The copy now
    /// gets its own row — and that row must never be a second send.
    #[tokio::test]
    async fn a_failed_sent_copy_is_queued_as_an_append_and_never_as_a_send() {
        use base64::Engine as _;
        let pool = seed_pool().await;
        let queue = SyncQueue::new();
        let raw = b"From: a@example.com\r\nSubject: Status\r\n\r\nBody\r\n";

        enqueue_append_sent(&pool, &queue, "acc-1", raw, Some("INBOX.Gesendet"))
            .await
            .expect("queue the copy");

        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT action_type, payload FROM sync_queue")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows.len(), 1, "exactly one row, and not a send");
        assert_eq!(rows[0].0, ACTION_REMOTE_MUTATION);
        let payload: RemoteMutationPayload = serde_json::from_str(&rows[0].1).unwrap();
        let RemoteMutationPayload::AppendSent {
            raw_base64,
            folder_hint,
            ..
        } = payload
        else {
            panic!("queued something other than an append: {}", rows[0].1);
        };
        assert_eq!(folder_hint.as_deref(), Some("INBOX.Gesendet"));
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(raw_base64)
                .unwrap(),
            raw,
            "the queued copy has to be the bytes that went out"
        );
    }

    /// An append row written before `attempted` existed was queued after a
    /// failed attempt, so the server may already hold the copy.
    #[test]
    fn a_sent_copy_job_without_the_attempt_flag_counts_as_attempted() {
        let old = serde_json::json!({"kind": "append_sent", "raw_base64": "bWFpbA==", "folder_hint": null});
        let RemoteMutationPayload::AppendSent { attempted, .. } =
            serde_json::from_value(old).unwrap()
        else {
            panic!("not an append");
        };
        assert!(attempted);
        let fresh = append_sent_action("acc-1", b"mail", None).unwrap();
        assert_eq!(fresh.payload["attempted"], false);
    }

    #[tokio::test]
    async fn a_pre_guard_imap_delete_trusts_only_the_generation_on_the_message() {
        let pool = seed_pool().await;
        sqlx::raw_sql(
            "UPDATE folders SET uidvalidity = 8 WHERE id = 'fld-inbox';
             UPDATE messages SET is_draft = 1, remote_uid = 12, remote_uidvalidity = 7
             WHERE id = 'msg-1';",
        )
        .execute(&pool)
        .await
        .unwrap();
        let version =
            |draft, queued| legacy_draft_version(&pool, "acc-1", "imap", draft, queued, None);
        // The message's own generation, not the folder's newer one.
        for queued in [None, Some("12")] {
            assert_eq!(
                version(Some("msg-1"), queued).await.unwrap(),
                Some("7:12".into())
            );
        }
        // A version already on the job counts only where the message agrees.
        for (queued, trusted) in [("7:12", Some("7:12")), ("8:12", None)] {
            let got = legacy_draft_version(
                &pool,
                "acc-1",
                "imap",
                Some("msg-1"),
                Some("12"),
                Some(queued.into()),
            )
            .await
            .unwrap();
            assert_eq!(got.as_deref(), trusted);
        }
        // Another UID than the row holds, or no row: no evidence.
        assert_eq!(version(Some("msg-1"), Some("9")).await.unwrap(), None);
        assert_eq!(version(None, Some("12")).await.unwrap(), None);
        sqlx::query("UPDATE messages SET remote_uidvalidity = NULL")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(version(Some("msg-1"), Some("12")).await.unwrap(), None);
    }

    /// Regression: the SELECT joins two tables that both have a `remote_id`
    /// column. Without explicit aliases `FromRow` cannot find
    /// `folder_remote_id`/`folder_path`, and every archive, trash and flag
    /// mutation fails before it ever reaches the queue.
    #[tokio::test]
    async fn collects_message_refs_for_a_thread() {
        let pool = seed_pool().await;

        let grouped = grouped_refs_for_threads(&pool, &["th-1".to_string()])
            .await
            .expect("refs resolve");

        let refs = grouped.get("acc-1").expect("account group");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].remote_id, "42");
        assert_eq!(refs[0].source_folder.as_deref(), Some("INBOX"));
    }

    #[tokio::test]
    async fn blocked_move_preparation_is_stable_and_thread_identifiable() {
        let pool = seed_pool().await;
        let first = prepare_blocked_thread_moves_to_kind(&pool, "th-1", "spam")
            .await
            .expect("first preparation");
        let second = prepare_blocked_thread_moves_to_kind(&pool, "th-1", "spam")
            .await
            .expect("second preparation");

        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0].id, second[0].id);
        assert_eq!(first[0].account_id, "acc-1");
        assert_eq!(
            first[0]
                .payload
                .get("kind")
                .and_then(|value| value.as_str()),
            Some("blocked_move")
        );
        assert_eq!(
            first[0]
                .payload
                .get("blocked_thread_id")
                .and_then(|value| value.as_str()),
            Some("th-1")
        );
    }

    #[test]
    fn blocked_move_operation_ids_are_per_immutable_remote_ref() {
        let inbox = MessageRef {
            remote_id: "42".into(),
            source_folder: Some("INBOX".into()),
            source_uidvalidity: None,
        };
        let other_message = MessageRef {
            remote_id: "43".into(),
            source_folder: Some("INBOX".into()),
            source_uidvalidity: None,
        };
        let other_folder = MessageRef {
            remote_id: "42".into(),
            source_folder: Some("Archive".into()),
            source_uidvalidity: None,
        };
        let first = stable_blocked_move_id("th-1", "acc-1", &inbox, "Spam");
        assert_ne!(
            first,
            stable_blocked_move_id("th-1", "acc-1", &other_message, "Spam")
        );
        assert_ne!(
            first,
            stable_blocked_move_id("th-1", "acc-1", &other_folder, "Spam")
        );
        assert_eq!(
            first,
            stable_blocked_move_id("th-1", "acc-1", &inbox, " Spam ")
        );
        let actions = prepared_blocked_move_actions(
            "th-1",
            "acc-1".into(),
            vec![inbox, other_message],
            "Spam",
        )
        .expect("prepare immutable actions");
        assert_eq!(actions.len(), 2);
        assert_ne!(actions[0].id, actions[1].id);
        assert_eq!(actions[0].payload["refs"].as_array().unwrap().len(), 1);
        assert_eq!(actions[1].payload["refs"].as_array().unwrap().len(), 1);
        let canonical = prepared_blocked_move_actions(
            "th-1",
            "acc-1".into(),
            vec![MessageRef {
                remote_id: " 42 ".into(),
                source_folder: Some(" INBOX ".into()),
                source_uidvalidity: None,
            }],
            " Spam ",
        )
        .expect("canonical prepare");
        assert_eq!(canonical[0].payload["refs"][0]["remote_id"], "42");
        assert_eq!(canonical[0].payload["refs"][0]["source_folder"], "INBOX");
        assert_eq!(canonical[0].payload["target_remote_folder_id"], "Spam");
        assert_eq!(canonical[0].id, first);

        let generation_one = MessageRef {
            remote_id: "42".into(),
            source_folder: Some("INBOX".into()),
            source_uidvalidity: Some(1),
        };
        let generation_two = MessageRef {
            source_uidvalidity: Some(2),
            ..generation_one.clone()
        };
        assert_ne!(
            stable_blocked_move_id("th-1", "acc-1", &generation_one, "Spam"),
            stable_blocked_move_id("th-1", "acc-1", &generation_two, "Spam")
        );
        let generation_action =
            prepared_blocked_move_actions("th-1", "acc-1".into(), vec![generation_one], "Spam")
                .expect("generation prepare");
        assert_eq!(
            generation_action[0].payload["refs"][0]["source_uidvalidity"],
            1
        );
    }

    #[test]
    fn skips_message_refs_that_are_already_in_the_move_target() {
        let refs = vec![
            MessageRef {
                remote_id: "1".into(),
                source_folder: Some("Junkmail".into()),
                source_uidvalidity: None,
            },
            MessageRef {
                remote_id: "127".into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: None,
            },
        ];

        let remaining = refs_requiring_move(refs, "Junkmail");

        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].remote_id, "127");
    }

    #[test]
    fn treats_an_entirely_same_folder_move_as_completed() {
        let refs = vec![MessageRef {
            remote_id: "1".into(),
            source_folder: Some(" Junkmail ".into()),
            source_uidvalidity: None,
        }];

        assert!(refs_requiring_move(refs, "Junkmail").is_empty());
    }
}
