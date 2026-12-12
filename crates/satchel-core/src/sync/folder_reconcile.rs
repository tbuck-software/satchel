//! Reconcile remote folder state with Satchel's local message and workflow
//! projections.
//!
//! Mailbox sync decides when to fetch folders. This module owns what an
//! authoritative folder listing, message snapshot, or tombstone means locally,
//! including the queued-mutation exceptions that protect optimistic changes.

use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

use sqlx::{Executor, Sqlite, SqlitePool, Transaction};

use crate::providers::gmail::gmail_label_is_state_view;
use crate::providers::traits::{MessageRef, RemoteMessageRemoval, RemoteMessageState};
use crate::sync::remote_mutations::{remote_move_thread_id_from_json, RemoteMutationPayload};

use crate::db::threads::refresh_thread_projections_batch_tx;

#[derive(Debug, Default)]
pub struct ImapSnapshotChanges {
    pub relocated_threads: HashSet<String>,
    pub flag_threads: HashSet<String>,
    /// Threads whose Satchel markers changed or were rechecked after a write.
    /// Pass these to `workflow_markers::reconcile_remote_workflow_markers`.
    pub marker_threads: HashSet<String>,
    /// The snapshot named a different identity generation than the folder, so
    /// nothing was removed. Visible to the caller because a folder that keeps
    /// skipping its reconciliation is a fault worth seeing.
    pub skipped_stale_generation: bool,
    /// A row the server reported flags for was skipped (its own queued
    /// mutation still owned it). An incremental baseline must not advance
    /// past it: the next snapshot would never see that UID again.
    pub flags_deferred: bool,
}

/// Which queued mutations count as still owning a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingMutations {
    /// Everything that still has to reach the server. A message under any of
    /// them must not be relocated or removed locally.
    All,
    /// Only flag changes. A queued move says nothing about read or star state,
    /// and holding those back on its account would keep the provider's values
    /// out for as long as the move is stuck.
    FlagsOnly,
}

/// The `(source folder, remote id)` pairs a queued mutation still owns.
pub async fn pending_remote_message_refs<'e, E>(
    executor: E,
    account_id: &str,
    scope: PendingMutations,
) -> Result<HashSet<(String, String)>, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    pending_refs(executor, account_id, scope, None).await
}

/// `pending_remote_message_refs` for one remote message: only payloads that
/// name the ID are parsed, so a single-message lookup does not decode every
/// open row.
pub async fn pending_refs_for_message<'e, E>(
    executor: E,
    account_id: &str,
    scope: PendingMutations,
    remote_id: &str,
) -> Result<HashSet<(String, String)>, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    // Payloads are serde_json output, so the ID appears JSON-escaped.
    let needle = serde_json::to_string(remote_id).map_err(|err| err.to_string())?;
    let needle = needle.trim_matches('"');
    let mut refs = pending_refs(executor, account_id, scope, Some(needle)).await?;
    refs.retain(|(_, id)| id == remote_id);
    Ok(refs)
}

/// Whether a queued mutation still owns this one remote message.
pub async fn remote_message_has_pending_mutation<'e, E>(
    executor: E,
    account_id: &str,
    remote_id: &str,
) -> Result<bool, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(
        !pending_refs_for_message(executor, account_id, PendingMutations::All, remote_id)
            .await?
            .is_empty(),
    )
}

async fn pending_refs<'e, E>(
    executor: E,
    account_id: &str,
    scope: PendingMutations,
    payload_contains: Option<&str>,
) -> Result<HashSet<(String, String)>, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    // The kind filter keeps rows that can never own a message out of the load:
    // append_sent payloads carry the whole mail as base64.
    let payloads = sqlx::query_scalar::<_, String>(
        "SELECT payload
         FROM sync_queue
         WHERE account_id = ?
           AND action_type = 'remote_mutation'
           AND status IN ('pending', 'sending', 'scheduled', 'failed')
           AND NOT (status = 'failed' AND COALESCE(last_error, '') IN (?, ?, ?, ?, ?, ?))
           AND CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END
               IS NOT 'append_sent'
           AND (? = 0 OR CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END
               IS 'flags')
           AND (? IS NULL OR instr(payload, ?) > 0)",
    )
    .bind(account_id)
    // These operations have stopped owning the optimistic projection. Partial
    // successes and changes made in webmail should reconcile normally.
    .bind(super::errors::IMAP_UID_EXPUNGE_UNSUPPORTED)
    .bind(super::errors::IMAP_MOVE_COPY_REFUSED)
    .bind(super::errors::IMAP_MOVE_COPY_NEEDS_REVIEW)
    .bind("backend.errors.imapDeleteRefused")
    // A refused flag write left nothing on the server to wait for; the row
    // stays for retry or discard, but the server's flags are the truth now.
    .bind("backend.errors.imapFlagStoreRefused")
    .bind("backend.errors.imapFolderAccessRefused")
    .bind(i64::from(scope == PendingMutations::FlagsOnly))
    .bind(payload_contains)
    .bind(payload_contains)
    .fetch_all(executor)
    .await
    .map_err(|err| err.to_string())?;

    let mut refs = HashSet::new();
    for payload in payloads {
        let Ok(mutation) = serde_json::from_str::<RemoteMutationPayload>(&payload) else {
            continue;
        };
        if scope == PendingMutations::FlagsOnly
            && !matches!(mutation, RemoteMutationPayload::Flags { .. })
        {
            continue;
        }
        let message_refs = match mutation {
            RemoteMutationPayload::Move { refs, .. }
            | RemoteMutationPayload::BlockedMove { refs, .. }
            | RemoteMutationPayload::Delete { refs } => refs,
            RemoteMutationPayload::Flags {
                refs,
                read,
                starred,
                superseded,
            } => super::flag_intents::batches(refs, read, starred, &superseded)
                .into_iter()
                .flat_map(|(refs, _)| refs)
                .collect(),
            RemoteMutationPayload::WorkflowMove { refs, .. } => refs,
            // A draft waiting to be removed on the server must not be pulled
            // back in locally while that delete is still queued.
            RemoteMutationPayload::DeleteDraft {
                remote_message_id,
                source_folder,
                ..
            } => match remote_message_id {
                Some(remote_id) => vec![MessageRef {
                    remote_id,
                    source_folder,
                    source_uidvalidity: None,
                }],
                None => continue,
            },
            // Folder operations carry no message refs, so there is nothing to
            // reconcile here.
            RemoteMutationPayload::CreateFolder { .. }
            | RemoteMutationPayload::RenameFolder { .. }
            | RemoteMutationPayload::DeleteFolder { .. }
            | RemoteMutationPayload::AppendSent { .. }
            | RemoteMutationPayload::CleanupSentDraft { .. }
            | RemoteMutationPayload::UndoTrash { .. }
            // A marker changes keywords, never where a message lies.
            | RemoteMutationPayload::WorkflowMarker { .. } => continue,
        };
        for message_ref in message_refs {
            if let Some(folder) = message_ref.source_folder {
                refs.insert((folder.to_ascii_lowercase(), message_ref.remote_id));
            }
        }
    }
    Ok(refs)
}

/// Which flags of each remote message a queued flag change still owns:
/// `(read, starred)` by remote id. A queued read change says nothing about the
/// star, so the provider's star is still taken.
async fn pending_flag_owners<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<std::collections::HashMap<String, (bool, bool)>, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    let payloads = sqlx::query_scalar::<_, String>(
        "SELECT payload FROM sync_queue
         WHERE account_id = ? AND action_type = 'remote_mutation'
           AND status IN ('pending', 'sending', 'scheduled', 'failed')
           AND CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END IS 'flags'",
    )
    .bind(account_id)
    .fetch_all(executor)
    .await
    .map_err(|err| err.to_string())?;
    let mut owners = std::collections::HashMap::<String, (bool, bool)>::new();
    for payload in payloads {
        let Ok(RemoteMutationPayload::Flags {
            refs,
            read,
            starred,
            superseded,
        }) = serde_json::from_str::<RemoteMutationPayload>(&payload)
        else {
            continue;
        };
        for (refs, flags) in super::flag_intents::batches(refs, read, starred, &superseded) {
            for message_ref in refs {
                let owned = owners.entry(message_ref.remote_id).or_default();
                owned.0 |= flags.read.is_some();
                owned.1 |= flags.starred.is_some();
            }
        }
    }
    Ok(owners)
}

/// What applying a provider's flag-only updates changed.
#[derive(Debug, Default)]
pub struct AppliedFlagUpdates {
    /// Threads whose read or star state changed.
    pub changed_threads: HashSet<String>,
    /// Updates for messages not stored here; the caller fetches them in full.
    pub unknown: Vec<crate::providers::traits::RemoteFlagUpdate>,
    /// Updates held back because a stored copy changed after the fetch and the
    /// server's flags differ from it. Which flag the local change touched is
    /// not known, so neither is applied; the caller asks again next run.
    pub stale: Vec<crate::providers::traits::RemoteFlagUpdate>,
}

/// Apply read/star values to the stored copies of each message, inside the
/// caller's sync write.
///
/// A copy is left alone when a queued local flag change owns it, or when it
/// changed after `fetched_at`: the provider answered before that change, and a
/// local flag job may already have completed.
pub async fn apply_remote_flag_updates_in_transaction(
    tx: &mut sqlx::Transaction<'_, Sqlite>,
    account_id: &str,
    updates: &[crate::providers::traits::RemoteFlagUpdate],
    fetched_at: &str,
) -> Result<AppliedFlagUpdates, String> {
    let mut applied = AppliedFlagUpdates::default();
    if updates.is_empty() {
        return Ok(applied);
    }
    let owners = pending_flag_owners(&mut **tx, account_id).await?;
    let now = chrono::Utc::now().to_rfc3339();
    for update in updates {
        let rows = sqlx::query_as::<_, (String, String, i64, i64, bool)>(
            "SELECT id, thread_id, is_read, is_starred, julianday(updated_at) > julianday(?)
             FROM messages
             WHERE account_id = ? AND remote_id = ? AND COALESCE(is_draft, 0) = 0",
        )
        .bind(fetched_at)
        .bind(account_id)
        .bind(&update.remote_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
        if rows.is_empty() {
            applied.unknown.push(update.clone());
            continue;
        }
        let (read_owned, star_owned) = owners.get(&update.remote_id).copied().unwrap_or_default();
        let mut held_back = false;
        for (id, thread_id, was_read, was_starred, changed_since) in rows {
            let read = if read_owned {
                was_read
            } else {
                i64::from(update.is_read)
            };
            let starred = if star_owned {
                was_starred
            } else {
                i64::from(update.is_starred)
            };
            if (was_read, was_starred) == (read, starred) {
                continue;
            }
            if changed_since {
                held_back = true;
                continue;
            }
            sqlx::query(
                "UPDATE messages SET is_read = ?, is_starred = ?, updated_at = ? WHERE id = ?",
            )
            .bind(read)
            .bind(starred)
            .bind(&now)
            .bind(id)
            .execute(&mut **tx)
            .await
            .map_err(|err| err.to_string())?;
            applied.changed_threads.insert(thread_id);
        }
        if held_back {
            applied.stale.push(update.clone());
        }
    }
    let threads = applied.changed_threads.iter().cloned().collect::<Vec<_>>();
    refresh_thread_projections_batch_tx(tx, &threads, &now)
        .await
        .map_err(|error| error.to_string())?;
    Ok(applied)
}

fn normalized_remote_folder(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

async fn pending_remote_folder_paths<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<HashSet<String>, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    let payloads = sqlx::query_scalar::<_, String>(
        "SELECT payload FROM sync_queue
         WHERE account_id = ? AND action_type = 'remote_mutation'
           AND status IN ('pending', 'sending', 'scheduled')",
    )
    .bind(account_id)
    .fetch_all(executor)
    .await
    .map_err(|err| err.to_string())?;

    let mut paths = HashSet::new();
    let add_refs = |paths: &mut HashSet<String>, refs: &[MessageRef]| {
        paths.extend(
            refs.iter()
                .filter_map(|message| message.source_folder.as_deref())
                .map(normalized_remote_folder),
        );
    };
    for payload in payloads {
        let Ok(payload) = serde_json::from_str::<RemoteMutationPayload>(&payload) else {
            continue;
        };
        match payload {
            RemoteMutationPayload::Move {
                refs,
                target_remote_folder_id,
            } => {
                add_refs(&mut paths, &refs);
                paths.insert(normalized_remote_folder(&target_remote_folder_id));
            }
            RemoteMutationPayload::WorkflowMove {
                refs,
                target_remote_folder_id,
                ..
            } => {
                add_refs(&mut paths, &refs);
                paths.insert(normalized_remote_folder(&target_remote_folder_id));
            }
            RemoteMutationPayload::BlockedMove {
                refs,
                target_remote_folder_id,
                ..
            } => {
                add_refs(&mut paths, &refs);
                paths.insert(normalized_remote_folder(&target_remote_folder_id));
            }
            RemoteMutationPayload::Delete { refs } => add_refs(&mut paths, &refs),
            RemoteMutationPayload::WorkflowMarker { threads, .. } => {
                for thread in &threads {
                    add_refs(&mut paths, &thread.refs);
                }
            }
            RemoteMutationPayload::Flags {
                refs,
                read,
                starred,
                superseded,
            } => {
                for (refs, _) in super::flag_intents::batches(refs, read, starred, &superseded) {
                    add_refs(&mut paths, &refs);
                }
            }
            RemoteMutationPayload::DeleteDraft { source_folder, .. } => {
                if let Some(folder) = source_folder {
                    paths.insert(normalized_remote_folder(&folder));
                }
            }
            RemoteMutationPayload::CreateFolder { path }
            | RemoteMutationPayload::DeleteFolder { path, .. } => {
                paths.insert(normalized_remote_folder(&path));
            }
            RemoteMutationPayload::RenameFolder {
                from_path, to_path, ..
            } => {
                paths.insert(normalized_remote_folder(&from_path));
                paths.insert(normalized_remote_folder(&to_path));
            }
            // The forward move owns the folders until this dependent action
            // can enqueue its reverse move.
            RemoteMutationPayload::UndoTrash { .. } => {}
            RemoteMutationPayload::CleanupSentDraft { .. } => {}
            RemoteMutationPayload::AppendSent { folder_hint, .. } => {
                if let Some(folder) = folder_hint {
                    paths.insert(normalized_remote_folder(&folder));
                }
            }
        }
    }
    Ok(paths)
}

fn complete_remote_folder_list_available(provider: &str) -> bool {
    if !provider.eq_ignore_ascii_case("imap") {
        return provider.eq_ignore_ascii_case("gmail") || provider.eq_ignore_ascii_case("outlook");
    }
    !matches!(
        std::env::var("SATCHEL_IMAP_SYNC_ALL_FOLDERS")
            .ok()
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("0" | "false" | "no" | "off")
    )
}

/// Require consecutive complete listings before retiring a remote folder.
/// Cached mail stays in a local folder so thread metadata remains attached.
pub async fn reconcile_missing_remote_folders(
    pool: &SqlitePool,
    account_id: &str,
    provider: &str,
    remote_folder_ids: &HashSet<String>,
    sync_started_at: &str,
) -> Result<HashSet<String>, String> {
    if !complete_remote_folder_list_available(provider) {
        return Ok(HashSet::new());
    }
    let present = remote_folder_ids
        .iter()
        .map(|folder| normalized_remote_folder(folder))
        .collect::<HashSet<_>>();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let protected = pending_remote_folder_paths(&mut *tx, account_id).await?;
    let folders = sqlx::query_as::<_, (String, String, String, String, String, i64)>(
        "SELECT id, COALESCE(remote_id, ''), full_path, folder_type, updated_at, absent_runs
         FROM folders WHERE account_id = ? AND folder_type != 'local'",
    )
    .bind(account_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    let eligible = folders
        .into_iter()
        .filter(|(_, remote, path, kind, _, _)| {
            let remote = if remote.trim().is_empty() {
                path
            } else {
                remote
            };
            !remote.trim().is_empty()
                && kind != "aside"
                && !(provider.eq_ignore_ascii_case("gmail")
                    && (remote.eq_ignore_ascii_case("archive")
                        || gmail_label_is_state_view(remote)))
        })
        .collect::<Vec<_>>();
    let missing = eligible
        .iter()
        .filter(|(_, remote, path, _, _, _)| {
            !present.contains(&normalized_remote_folder(if remote.is_empty() {
                path
            } else {
                remote
            }))
        })
        .count();
    // An Inbox fallback or loss of at least half the known folders is not a
    // trustworthy LIST. Reset the streak rather than confirming earlier gaps.
    if present.is_empty()
        || (provider.eq_ignore_ascii_case("imap")
            && present.len() == 1
            && present.contains("inbox")
            && eligible.len() > 1)
        || (missing >= 2 && missing * 2 >= eligible.len())
    {
        sqlx::query("UPDATE folders SET absent_runs = 0 WHERE account_id = ?")
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(|err| err.to_string())?;
        tx.commit().await.map_err(|err| err.to_string())?;
        return Ok(HashSet::new());
    }
    let mut retained_threads = HashSet::new();
    for (folder_id, remote_id, path, _, updated_at, absent_runs) in eligible {
        let normalized = normalized_remote_folder(if remote_id.is_empty() {
            &path
        } else {
            &remote_id
        });
        if present.contains(&normalized)
            || protected.contains(&normalized)
            || updated_at.as_str() >= sync_started_at
        {
            sqlx::query("UPDATE folders SET absent_runs = 0 WHERE id = ?")
                .bind(&folder_id)
                .execute(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
            continue;
        }
        if absent_runs == 0 {
            sqlx::query("UPDATE folders SET absent_runs = 1 WHERE id = ?")
                .bind(&folder_id)
                .execute(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
            continue;
        }
        retained_threads.extend(sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT thread_id FROM messages WHERE folder_id = ? AND thread_id IS NOT NULL"
        ).bind(&folder_id).fetch_all(&mut *tx).await.map_err(|err| err.to_string())?);
        let recovered = format!("recovered-{folder_id}");
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, sync_enabled, created_at, updated_at)
             SELECT ?, account_id, name, ?, 'local', NULL, 0, created_at, ? FROM folders WHERE id = ?
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at"
        ).bind(&recovered).bind(format!("local/{recovered}")).bind(sync_started_at).bind(&folder_id).execute(&mut *tx).await.map_err(|err| err.to_string())?;
        sqlx::query("UPDATE messages SET folder_id = ?, remote_id = NULL, remote_uid = NULL, remote_draft_id = NULL WHERE folder_id = ?")
            .bind(&recovered).bind(&folder_id).execute(&mut *tx).await.map_err(|err| err.to_string())?;
        sqlx::query("UPDATE messages SET pending_folder_id = ? WHERE pending_folder_id = ?")
            .bind(&recovered)
            .bind(&folder_id)
            .execute(&mut *tx)
            .await
            .map_err(|err| err.to_string())?;
        retained_threads.extend(
            finish_imap_generation_recovery_tx(&mut tx, &folder_id, sync_started_at).await?,
        );
        sqlx::query("DELETE FROM folders WHERE id = ?")
            .bind(&folder_id)
            .execute(&mut *tx)
            .await
            .map_err(|err| err.to_string())?;
    }
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(retained_threads)
}

/// Match a renamed IMAP folder only when its generation and UID/header pairs
/// agree with exactly one absent folder. UIDVALIDITY alone is not unique.
pub async fn reconcile_imap_folder_rename(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    present: &HashSet<String>,
    batch: &crate::providers::traits::SyncBatch,
) -> Result<(), String> {
    let Some(generation) = batch.remote_uidvalidity else {
        return Ok(());
    };
    if !complete_remote_folder_list_available("imap") {
        return Ok(());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let has_messages: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE folder_id = ?)")
            .bind(folder_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
    if has_messages {
        return Ok(());
    }
    let protected = pending_remote_folder_paths(&mut *tx, account_id).await?;
    let candidates: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, COALESCE(remote_id, full_path) FROM folders
         WHERE account_id = ? AND id != ? AND uidvalidity = ? AND folder_type != 'local'",
    )
    .bind(account_id)
    .bind(folder_id)
    .bind(i64::from(generation))
    .fetch_all(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    let mut matches = Vec::new();
    for (old_id, remote) in candidates {
        if present.contains(&remote) || protected.contains(&normalized_remote_folder(&remote)) {
            continue;
        }
        let rows: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT remote_id, message_id_header FROM messages WHERE folder_id = ? AND remote_id IS NOT NULL"
        ).bind(&old_id).fetch_all(&mut *tx).await.map_err(|err| err.to_string())?;
        let mut overlap = 0;
        let mut conflict = false;
        for message in &batch.messages {
            if let Some((_, header)) = rows.iter().find(|(uid, _)| uid == &message.remote_id) {
                match (header.as_deref(), message.message_id_header.as_deref()) {
                    (Some(old), Some(new)) if old == new && !old.contains(".satchel.local>") => {
                        overlap += 1
                    }
                    _ => conflict = true,
                }
            }
        }
        if overlap > 0 && !conflict {
            matches.push(old_id);
        }
    }
    if matches.len() != 1 {
        return Ok(());
    }
    let old = &matches[0];
    for statement in [
        "UPDATE messages SET folder_id = ?1 WHERE folder_id = ?2",
        "UPDATE messages SET pending_folder_id = ?1 WHERE pending_folder_id = ?2",
        "UPDATE sync_quarantine SET folder_id = ?1 WHERE folder_id = ?2",
    ] {
        sqlx::query(statement)
            .bind(folder_id)
            .bind(old)
            .execute(&mut *tx)
            .await
            .map_err(|err| err.to_string())?;
    }
    sqlx::query(
        "INSERT OR IGNORE INTO imap_generation_recovery (folder_id, message_id_header, thread_id)
         SELECT ?, message_id_header, thread_id FROM imap_generation_recovery WHERE folder_id = ?",
    )
    .bind(folder_id)
    .bind(old)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    sqlx::query("UPDATE folders SET uidvalidity = ? WHERE id = ?")
        .bind(i64::from(generation))
        .bind(folder_id)
        .execute(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
    sqlx::query("DELETE FROM folders WHERE id = ?")
        .bind(old)
        .execute(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(())
}

/// Whether the snapshot and the local folder speak of the same message ids.
///
/// IMAP UIDs mean nothing outside their UIDVALIDITY generation. One side
/// naming a generation the other does not know is enough of a mismatch:
/// providers with account-wide ids leave both empty and reconcile as before.
fn generations_agree(snapshot: Option<u32>, local: Option<u32>) -> bool {
    snapshot == local
}

type LocalRow = (String, String, String, i64, i64, Option<String>, bool, bool);

const LOCAL_ROW_COLUMNS: &str = "SELECT id, thread_id, remote_id, is_read, is_starred,
        remote_workflow_marker, workflow_marker_recheck, COALESCE(is_draft, 0)
     FROM messages WHERE account_id = ? AND folder_id = ? AND remote_id IS NOT NULL";

/// Every local row of the folder, or in delta mode only the rows a changed UID
/// or a vanished range can touch (`BETWEEN` per range, not one value per UID).
async fn load_local_rows(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    folder_id: &str,
    changed: &[RemoteMessageState],
    vanished: Option<&[RangeInclusive<u32>]>,
) -> Result<Vec<LocalRow>, String> {
    let Some(vanished) = vanished else {
        return sqlx::query_as(LOCAL_ROW_COLUMNS)
            .bind(account_id)
            .bind(folder_id)
            .fetch_all(&mut **tx)
            .await
            .map_err(|err| err.to_string());
    };
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    let mut keep = |found: Vec<LocalRow>| {
        rows.extend(found.into_iter().filter(|row| seen.insert(row.0.clone())));
    };
    for range in vanished {
        let found: Vec<LocalRow> = sqlx::query_as(&format!(
            "{LOCAL_ROW_COLUMNS} AND CAST(remote_id AS INTEGER) BETWEEN ? AND ?"
        ))
        .bind(account_id)
        .bind(folder_id)
        .bind(i64::from(*range.start()))
        .bind(i64::from(*range.end()))
        .fetch_all(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
        keep(found);
    }
    for chunk in changed.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(", ");
        let sql = format!("{LOCAL_ROW_COLUMNS} AND remote_id IN ({placeholders})");
        let mut statement = sqlx::query_as::<_, LocalRow>(&sql)
            .bind(account_id)
            .bind(folder_id);
        for state in chunk {
            statement = statement.bind(&state.remote_id);
        }
        keep(
            statement
                .fetch_all(&mut **tx)
                .await
                .map_err(|err| err.to_string())?,
        );
    }
    Ok(rows)
}

/// Reconcile one folder against a provider snapshot.
///
/// `snapshot_uidvalidity` is the generation the snapshot's remote ids belong
/// to. If it disagrees with the folder's own, even a matching UID can
/// identify a different message. Skip the whole snapshot.
pub async fn reconcile_imap_folder_snapshot(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    remote_folder_id: &str,
    remote_states: &[RemoteMessageState],
    snapshot_uidvalidity: Option<u32>,
) -> Result<ImapSnapshotChanges, String> {
    reconcile_imap_folder(
        pool,
        account_id,
        folder_id,
        remote_folder_id,
        remote_states,
        None,
        snapshot_uidvalidity,
    )
    .await
}

/// The QRESYNC form of [`reconcile_imap_folder_snapshot`]: `changed` holds only
/// messages whose flags moved, and absence proves nothing; a row goes away
/// only when its UID is among `vanished`.
pub async fn reconcile_imap_folder_delta(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    remote_folder_id: &str,
    changed: &[RemoteMessageState],
    vanished: &[RangeInclusive<u32>],
    snapshot_uidvalidity: Option<u32>,
) -> Result<ImapSnapshotChanges, String> {
    // Nothing moved: no transaction, and no read of the folder's rows.
    if changed.is_empty() && vanished.is_empty() {
        return Ok(ImapSnapshotChanges::default());
    }
    let vanished = normalize_uid_ranges(vanished.to_vec());
    reconcile_imap_folder(
        pool,
        account_id,
        folder_id,
        remote_folder_id,
        changed,
        Some(&vanished),
        snapshot_uidvalidity,
    )
    .await
}

/// Inclusive UID ranges in ascending endpoint order, sorted and merged. IMAP
/// sets may name either end first (`43:41` is `41:43`).
pub fn normalize_uid_ranges(ranges: Vec<RangeInclusive<u32>>) -> Vec<RangeInclusive<u32>> {
    let mut ranges: Vec<(u32, u32)> = ranges
        .into_iter()
        .map(|range| {
            let (a, b) = (*range.start(), *range.end());
            (a.min(b), a.max(b))
        })
        .collect();
    ranges.sort_unstable();
    let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
    for (low, high) in ranges {
        match merged.last_mut() {
            Some(last) if low <= last.1.saturating_add(1) => last.1 = last.1.max(high),
            _ => merged.push((low, high)),
        }
    }
    merged.into_iter().map(|(low, high)| low..=high).collect()
}

fn in_uid_ranges(ranges: &[RangeInclusive<u32>], uid: &str) -> bool {
    let Ok(uid) = uid.parse::<u32>() else {
        return false;
    };
    let after = ranges.partition_point(|range| *range.end() < uid);
    ranges.get(after).is_some_and(|range| *range.start() <= uid)
}

async fn reconcile_imap_folder(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    remote_folder_id: &str,
    remote_states: &[RemoteMessageState],
    vanished: Option<&[RangeInclusive<u32>]>,
    snapshot_uidvalidity: Option<u32>,
) -> Result<ImapSnapshotChanges, String> {
    let remote_by_id = remote_states
        .iter()
        .map(|state| (state.remote_id.as_str(), state))
        .collect::<HashMap<_, _>>();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let local_uidvalidity =
        sqlx::query_scalar::<_, Option<i64>>("SELECT uidvalidity FROM folders WHERE id = ?")
            .bind(folder_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(|err| err.to_string())?
            .flatten()
            .and_then(|value| u32::try_from(value).ok());
    if !generations_agree(snapshot_uidvalidity, local_uidvalidity) {
        return Ok(ImapSnapshotChanges {
            skipped_stale_generation: true,
            ..ImapSnapshotChanges::default()
        });
    }

    let pending_refs =
        pending_remote_message_refs(&mut *tx, account_id, PendingMutations::All).await?;
    let local_rows =
        load_local_rows(&mut tx, account_id, folder_id, remote_states, vanished).await?;

    let now = chrono::Utc::now().to_rfc3339();
    let normalized_folder = remote_folder_id.to_ascii_lowercase();
    let mut changes = ImapSnapshotChanges::default();

    for (message_id, thread_id, remote_id, is_read, is_starred, stored_marker, recheck, is_draft) in
        local_rows
    {
        let owned = pending_refs.contains(&(normalized_folder.clone(), remote_id.clone()))
            || (is_draft
                && crate::drafts::has_pending_upload(&mut tx, account_id, &message_id).await?);
        if owned {
            let remote = remote_by_id.get(remote_id.as_str());
            let flagged = remote
                .is_some_and(|remote| remote.is_read.is_some() || remote.is_starred.is_some());
            // A UID gone from the server while its own mutation owns the row
            // is a deferred expunge. QRESYNC reports it once; a presence list
            // would repeat it, but the baseline must not move past it either.
            let expunged = match vanished {
                Some(gone) => in_uid_ranges(gone, &remote_id),
                None => remote.is_none(),
            };
            if flagged || expunged {
                changes.flags_deferred = true;
            }
            continue;
        }

        let gone = vanished.map(|gone| in_uid_ranges(gone, &remote_id));
        if gone == Some(false) && !remote_by_id.contains_key(remote_id.as_str()) {
            continue;
        }
        if let Some(remote) = remote_by_id
            .get(remote_id.as_str())
            .filter(|_| gone != Some(true))
        {
            // An observation, not a decision: the thread-level rule (and its
            // guard for unsent local changes) runs on the caller's side.
            // `NULL` is no marker: a mailbox without markers writes nothing.
            if let Some(marker) = remote.workflow_marker.as_ref() {
                let stored = crate::workflow::remote_marker::WorkflowMarker::from_column(
                    stored_marker.as_deref(),
                );
                if recheck || stored != *marker {
                    sqlx::query(
                        "UPDATE messages SET remote_workflow_marker = ?, workflow_marker_recheck = 0
                         WHERE id = ?",
                    )
                    .bind(marker.as_column())
                    .bind(&message_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(|err| err.to_string())?;
                    crate::sync::workflow_markers::record_workflow_marker_observation(
                        &mut tx,
                        account_id,
                        &message_id,
                    )
                    .await?;
                    changes.marker_threads.insert(thread_id.clone());
                }
            }
            let next_read = remote
                .is_read
                .map(|value| if value { 1 } else { 0 })
                .unwrap_or(is_read);
            let next_starred = remote
                .is_starred
                .map(|value| if value { 1 } else { 0 })
                .unwrap_or(is_starred);
            if is_read != next_read || is_starred != next_starred {
                sqlx::query(
                    "UPDATE messages
                     SET is_read = ?, is_starred = ?, updated_at = ?
                     WHERE id = ?",
                )
                .bind(next_read)
                .bind(next_starred)
                .bind(&now)
                .bind(&message_id)
                .execute(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
                changes.flag_threads.insert(thread_id);
            }
            continue;
        }

        sqlx::query("DELETE FROM attachments WHERE message_id = ?")
            .bind(&message_id)
            .execute(&mut *tx)
            .await
            .map_err(|err| err.to_string())?;
        sqlx::query("DELETE FROM messages WHERE id = ?")
            .bind(&message_id)
            .execute(&mut *tx)
            .await
            .map_err(|err| err.to_string())?;
        changes.relocated_threads.insert(thread_id);
    }

    let projection_threads = changes
        .flag_threads
        .union(&changes.relocated_threads)
        .cloned()
        .collect::<Vec<_>>();
    refresh_thread_projections_batch_tx(&mut tx, &projection_threads, &now)
        .await
        .map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(changes)
}

/// Clear rows whose numeric IMAP UIDs became invalid after UIDVALIDITY changed.
/// Keeping them would let a reused UID overwrite an unrelated message and its
/// thread projection. Threads that still have messages in other folders live on.
pub async fn reset_local_provider_folder(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
) -> Result<HashSet<String>, String> {
    reset_local_provider_folder_inner(pool, account_id, folder_id, None).await
}

/// Commit the new generation with the deletion of old UIDs. Otherwise an
/// action can read an old message joined to the new folder UIDVALIDITY and
/// mutate a different server message that reused its UID.
pub async fn reset_local_provider_folder_with_generation(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    uidvalidity: u32,
    now: &str,
) -> Result<HashSet<String>, String> {
    reset_local_provider_folder_inner(pool, account_id, folder_id, Some((uidvalidity, now))).await
}

async fn reset_local_provider_folder_inner(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    generation: Option<(u32, &str)>,
) -> Result<HashSet<String>, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let thread_ids =
        reset_local_provider_folder_tx(&mut tx, account_id, folder_id, generation).await?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(thread_ids)
}

/// Reset inside the caller's transaction so cursor invalidation and the new
/// folder generation become visible together.
pub async fn reset_local_provider_folder_with_generation_tx(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    folder_id: &str,
    uidvalidity: u32,
    now: &str,
) -> Result<HashSet<String>, String> {
    reset_local_provider_folder_tx(tx, account_id, folder_id, Some((uidvalidity, now))).await
}

async fn reset_local_provider_folder_tx(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    folder_id: &str,
    generation: Option<(u32, &str)>,
) -> Result<HashSet<String>, String> {
    // A local Sent copy or a draft without a server UID does not belong to
    // the obsolete generation. An edited draft keeps its content and its
    // stable draft ID (the IMAP Message-ID) while losing only the invalid UID.
    sqlx::query(
        "UPDATE messages SET remote_id = NULL, remote_uid = NULL, remote_uidvalidity = NULL,
                remote_workflow_marker = NULL, workflow_marker_recheck = 0
         WHERE account_id = ? AND folder_id = ? AND is_draft = 1
           AND (remote_id IS NOT NULL OR remote_uid IS NOT NULL)
           AND (draft_revision > 0 OR id IN (
               SELECT json_extract(payload, '$.input.id') FROM sync_queue
               WHERE account_id = ? AND action_type = ?
                 AND status IN ('pending', 'scheduled', 'sending', 'failed')
                 AND json_valid(payload)
           ))",
    )
    .bind(account_id)
    .bind(folder_id)
    .bind(account_id)
    .bind(crate::sync::queue::ACTION_SYNC_DRAFT)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    let thread_ids = sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT thread_id FROM messages
         WHERE account_id = ? AND folder_id = ? AND NULLIF(TRIM(thread_id), '') IS NOT NULL
           AND (remote_id IS NOT NULL OR remote_uid IS NOT NULL)",
    )
    .bind(account_id)
    .bind(folder_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;

    if let Some((uidvalidity, now)) = generation {
        sqlx::query(
            "INSERT OR IGNORE INTO imap_generation_recovery (folder_id, message_id_header, thread_id)
             SELECT m.folder_id,
                    CASE WHEN LOWER(m.message_id_header) LIKE '%@%.satchel.local>'
                           OR LOWER(m.message_id_header) LIKE '%@%.flowmail.local>' THEN ''
                         ELSE COALESCE(TRIM(m.message_id_header), '') END,
                    m.thread_id
             FROM messages m JOIN threads t ON t.id = m.thread_id
             WHERE m.account_id = ? AND m.folder_id = ?
               AND (m.remote_id IS NOT NULL OR m.remote_uid IS NOT NULL)",
        )
        .bind(account_id)
        .bind(folder_id)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
        sqlx::query(
            "UPDATE folders SET uidvalidity = ?, updated_at = ? WHERE id = ? AND account_id = ?",
        )
        .bind(i64::from(uidvalidity))
        .bind(now)
        .bind(folder_id)
        .bind(account_id)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
    }
    sqlx::query(
        "DELETE FROM attachments
         WHERE message_id IN (SELECT id FROM messages WHERE account_id = ? AND folder_id = ?
           AND (remote_id IS NOT NULL OR remote_uid IS NOT NULL))",
    )
    .bind(account_id)
    .bind(folder_id)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    sqlx::query(
        "DELETE FROM messages WHERE account_id = ? AND folder_id = ?
                   AND (remote_id IS NOT NULL OR remote_uid IS NOT NULL)",
    )
    .bind(account_id)
    .bind(folder_id)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    if let Some((_, now)) = generation {
        refresh_thread_projections_batch_tx(tx, &thread_ids, now)
            .await
            .map_err(|err| err.to_string())?;
    }
    Ok(thread_ids.into_iter().collect())
}

pub async fn imap_generation_recovery_pending(
    pool: &SqlitePool,
    folder_id: &str,
) -> Result<bool, String> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM imap_generation_recovery WHERE folder_id = ?)")
        .bind(folder_id)
        .fetch_one(pool)
        .await
        .map_err(|err| err.to_string())
}

/// Release a folder's holds only after its replacement cursor is durable.
/// If another folder is still recovering the same thread, its hold survives.
pub async fn finish_imap_generation_recovery(
    pool: &SqlitePool,
    folder_id: &str,
    now: &str,
) -> Result<Vec<String>, String> {
    if !imap_generation_recovery_pending(pool, folder_id).await? {
        return Ok(Vec::new());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let thread_ids = finish_imap_generation_recovery_tx(&mut tx, folder_id, now).await?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(thread_ids)
}

async fn finish_imap_generation_recovery_tx(
    tx: &mut Transaction<'_, Sqlite>,
    folder_id: &str,
    now: &str,
) -> Result<Vec<String>, String> {
    let thread_ids: HashSet<String> = sqlx::query_scalar(
        "DELETE FROM imap_generation_recovery WHERE folder_id = ? RETURNING thread_id",
    )
    .bind(folder_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?
    .into_iter()
    .collect();
    let thread_ids: Vec<_> = thread_ids.into_iter().collect();
    refresh_thread_projections_batch_tx(tx, &thread_ids, now)
        .await
        .map_err(|err| err.to_string())?;
    Ok(thread_ids)
}

pub async fn reconcile_remote_message_removals(
    pool: &SqlitePool,
    account_id: &str,
    removals: &[RemoteMessageRemoval],
) -> Result<HashSet<String>, String> {
    reconcile_confirmed_removals(
        pool,
        account_id,
        removals
            .iter()
            .map(|removal| {
                (
                    removal.remote_id.as_str(),
                    removal.source_folder.as_deref(),
                    None,
                )
            })
            .collect(),
    )
    .await
}

/// Apply a confirmed IMAP delete only to the same folder and UID generation.
pub(crate) async fn reconcile_confirmed_imap_delete(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
) -> Result<HashSet<String>, String> {
    reconcile_confirmed_removals(
        pool,
        account_id,
        refs.iter()
            .filter_map(|reference| {
                let folder = reference.source_folder.as_deref()?.trim();
                let generation = reference.source_uidvalidity.filter(|uid| *uid != 0)?;
                Some((reference.remote_id.as_str(), Some(folder), Some(generation)))
            })
            .collect(),
    )
    .await
}

async fn reconcile_confirmed_removals<'a>(
    pool: &SqlitePool,
    account_id: &str,
    removals: Vec<(&'a str, Option<&'a str>, Option<u32>)>,
) -> Result<HashSet<String>, String> {
    if removals.is_empty() {
        return Ok(HashSet::new());
    }

    let mut touched_threads = HashSet::new();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    for (remote_id, folder, generation) in removals {
        let rows = sqlx::query_as::<_, (String, String, bool)>(
            "SELECT m.id, m.thread_id, COALESCE(m.is_draft, 0)
             FROM messages m
             JOIN folders f ON f.id = m.folder_id
             WHERE m.account_id = ? AND m.remote_id = ?
               AND (
                    (? IS NULL AND (? IS NULL
                        OR LOWER(TRIM(f.remote_id)) = LOWER(TRIM(?))
                        OR LOWER(TRIM(f.id)) = LOWER(TRIM(?))))
                    OR (m.remote_uidvalidity = ? AND f.uidvalidity = ?
                        AND TRIM(COALESCE(f.remote_id, f.full_path)) = ?)
               )",
        )
        .bind(account_id)
        .bind(remote_id)
        .bind(generation)
        .bind(folder)
        .bind(folder)
        .bind(folder)
        .bind(generation)
        .bind(generation)
        .bind(folder)
        .fetch_all(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;

        for (message_id, thread_id, is_draft) in rows {
            if is_draft
                && crate::drafts::has_pending_upload(&mut tx, account_id, &message_id).await?
            {
                continue;
            }
            sqlx::query("DELETE FROM attachments WHERE message_id = ?")
                .bind(&message_id)
                .execute(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
            sqlx::query("DELETE FROM messages WHERE id = ?")
                .bind(&message_id)
                .execute(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
            touched_threads.insert(thread_id);
        }
    }
    refresh_thread_projections_batch_tx(
        &mut tx,
        &touched_threads.iter().cloned().collect::<Vec<_>>(),
        &chrono::Utc::now().to_rfc3339(),
    )
    .await
    .map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(touched_threads)
}

pub async fn reconcile_external_workflow_states(
    pool: &SqlitePool,
    thread_ids: &HashSet<String>,
) -> Result<(), String> {
    if thread_ids.is_empty() {
        return Ok(());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let now = chrono::Utc::now().to_rfc3339();
    let queued_payloads = sqlx::query_scalar::<_, String>(
        "SELECT payload FROM sync_queue
         WHERE action_type = 'remote_mutation'
           AND status IN ('pending', 'sending', 'scheduled')",
    )
    .fetch_all(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    let pending_workflow_thread_ids = queued_payloads
        .iter()
        .filter_map(|payload| remote_move_thread_id_from_json(payload))
        .collect::<HashSet<_>>();
    for thread_id in thread_ids {
        // During the Undo window the provider intentionally still exposes the
        // old location. The durable workflow move is the authoritative intent;
        // do not let a concurrent sync immediately revert the optimistic state.
        if pending_workflow_thread_ids.contains(thread_id) {
            continue;
        }
        let row = sqlx::query_as::<_, (String, Option<String>, i64, i64, i64, i64)>(
            "SELECT
                workflow_state,
                snooze_until,
                EXISTS (
                    SELECT 1 FROM messages m
                    JOIN folders f ON f.id = m.folder_id
                    WHERE m.thread_id = threads.id
                      AND LOWER(TRIM(f.folder_type)) = 'inbox'
                ) AS has_inbox,
                EXISTS (
                    SELECT 1 FROM messages m
                    JOIN folders f ON f.id = m.folder_id
                    WHERE m.thread_id = threads.id
                      AND LOWER(TRIM(f.folder_type)) = 'aside'
                ) AS has_aside,
                EXISTS (
                    SELECT 1 FROM messages m
                    JOIN folders f ON f.id = m.folder_id
                    WHERE m.thread_id = threads.id
                      AND (
                        LOWER(TRIM(COALESCE(f.remote_id, f.full_path, f.name))) = 'later'
                        OR LOWER(TRIM(COALESCE(f.remote_id, f.full_path, f.name))) LIKE '%.later'
                        OR LOWER(TRIM(COALESCE(f.remote_id, f.full_path, f.name))) LIKE '%/later'
                      )
                ) AS has_later,
                EXISTS (
                    SELECT 1 FROM messages m
                    JOIN folders f ON f.id = m.folder_id
                    WHERE m.thread_id = threads.id
                      AND LOWER(TRIM(f.folder_type)) = 'archive'
                ) AS has_archive
             FROM threads
             WHERE id = ?",
        )
        .bind(thread_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
        let Some((current, snooze_until, has_inbox, has_aside, has_later, has_archive)) = row
        else {
            continue;
        };

        // Pending Satchel moves were filtered above. Without one, a real Inbox
        // copy is authoritative: it can be a new reply to a conversation whose
        // older messages are still in Aside, and that reply must resurface the
        // thread on every device and regardless of folder sync order.
        let target = if has_inbox > 0 {
            Some("inbox")
        } else if has_aside > 0 {
            Some("aside")
        } else if has_later > 0 {
            Some("snoozed")
        } else if has_archive > 0 {
            Some("done")
        } else {
            None
        };
        let Some(target) = target else {
            continue;
        };
        if current == target && (target == "snoozed" || snooze_until.is_none()) {
            continue;
        }

        sqlx::query(
            "UPDATE threads
             SET workflow_state = ?, board_column = ?, snooze_until = NULL,
                 workflow_changed_at = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(target)
        .bind(target)
        .bind(&now)
        .bind(&now)
        .bind(thread_id)
        .execute(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
    }
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(())
}

pub fn is_snooze_folder(name: &str) -> bool {
    let normalized = name.trim().to_ascii_lowercase();
    normalized == "later" || normalized.ends_with(".later") || normalized.ends_with("/later")
}

pub fn should_snapshot_folder(provider: &str, folder_type: &str, folder_name: &str) -> bool {
    let provider = provider.trim().to_ascii_lowercase();
    matches!(provider.as_str(), "imap" | "gmail" | "outlook")
        && (!folder_name.trim().is_empty() || !folder_type.trim().is_empty())
}

pub fn folder_snapshot_due(
    provider: &str,
    folder_type: &str,
    folder_name: &str,
    last_snapshot_at: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    if !provider.eq_ignore_ascii_case("imap") {
        return true;
    }
    let Some(last_snapshot_at) =
        last_snapshot_at.and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
    else {
        return true;
    };
    now.signed_duration_since(last_snapshot_at) >= imap_snapshot_interval(folder_type, folder_name)
}

/// How often an IMAP folder's flags and expunges are read.
fn imap_snapshot_interval(folder_type: &str, folder_name: &str) -> chrono::Duration {
    if matches!(folder_type, "inbox" | "archive" | "drafts" | "aside")
        || is_snooze_folder(folder_name)
    {
        chrono::Duration::minutes(5)
    } else {
        chrono::Duration::hours(24)
    }
}

/// How long incremental (CONDSTORE) snapshots may follow one another before a
/// full one re-reads every flag, against a server that misreports modseqs.
/// Longer than the snapshot interval, or no snapshot would be incremental.
pub fn full_flag_read_interval(folder_type: &str, folder_name: &str) -> chrono::Duration {
    if imap_snapshot_interval(folder_type, folder_name) < chrono::Duration::hours(24) {
        chrono::Duration::hours(24)
    } else {
        chrono::Duration::days(7)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        folder_snapshot_due, in_uid_ranges, is_snooze_folder, normalize_uid_ranges,
        reconcile_external_workflow_states, reconcile_imap_folder_delta,
        reconcile_imap_folder_snapshot, reconcile_missing_remote_folders, should_snapshot_folder,
    };
    use crate::providers::{folder_mapping::provider_folder_type, traits::RemoteMessageState};
    use crate::sync::remote_mutations::RemoteMutationPayload;
    use sqlx::sqlite::SqlitePoolOptions;
    use std::collections::HashSet;
    use std::ops::RangeInclusive;

    #[tokio::test]
    async fn failed_imap_generation_reset_keeps_the_old_generation_with_its_uids() {
        let pool = snapshot_pool(Some(17)).await;
        sqlx::query("CREATE TRIGGER reject_reset BEFORE DELETE ON messages BEGIN SELECT RAISE(ABORT, 'reset failed'); END")
            .execute(&pool).await.expect("trigger");

        super::reset_local_provider_folder_with_generation(&pool, "account", "folder", 18, "new")
            .await
            .expect_err("reset must fail");

        let generation: i64 =
            sqlx::query_scalar("SELECT uidvalidity FROM folders WHERE id = 'folder'")
                .fetch_one(&pool)
                .await
                .expect("generation");
        let old_uid_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE remote_id IS NOT NULL")
                .fetch_one(&pool)
                .await
                .expect("message count");
        assert_eq!((generation, old_uid_count), (17, 3));

        sqlx::query("DROP TRIGGER reject_reset")
            .execute(&pool)
            .await
            .expect("remove trigger");
        let affected = super::reset_local_provider_folder_with_generation(
            &pool, "account", "folder", 18, "new",
        )
        .await
        .expect("reset");
        assert_eq!(
            affected,
            HashSet::from(["thread-1".into(), "thread-2".into(), "thread-3".into()])
        );
        let generation: i64 =
            sqlx::query_scalar("SELECT uidvalidity FROM folders WHERE id = 'folder'")
                .fetch_one(&pool)
                .await
                .expect("new generation");
        let old_uid_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE remote_id IS NOT NULL")
                .fetch_one(&pool)
                .await
                .expect("old message count");
        assert_eq!((generation, old_uid_count), (18, 0));
    }

    #[test]
    fn inbox_descendants_are_custom_folders() {
        assert_eq!(
            provider_folder_type("imap", "INBOX", "INBOX", None),
            "inbox"
        );
        assert_eq!(
            provider_folder_type(
                "imap",
                "INBOX.Abuse - ExampleMap",
                "INBOX.Abuse - ExampleMap",
                None,
            ),
            "custom"
        );
        assert_eq!(
            provider_folder_type("imap", "INBOX/Clients", "INBOX/Clients", None),
            "custom"
        );
        assert!(is_snooze_folder("INBOX.Later"));
        assert!(is_snooze_folder("Later"));
        assert!(!is_snooze_folder("Newsletter"));
        assert!(should_snapshot_folder("gmail", "drafts", "DRAFT"));
        assert!(should_snapshot_folder("gmail", "inbox", "INBOX"));
        assert!(should_snapshot_folder("outlook", "archive", "Archive"));
        assert_eq!(
            provider_folder_type("gmail", "Aside", "Label_123", Some("user"),),
            "aside"
        );
        assert!(should_snapshot_folder("imap", "aside", "Aside"));
        assert!(should_snapshot_folder("imap", "drafts", "Entwürfe"));
        assert!(should_snapshot_folder("imap", "sent", "Gesendet"));
        assert!(should_snapshot_folder("imap", "custom", "Kunden"));
    }

    #[test]
    fn imap_snapshots_are_throttled_even_for_primary_folders() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-08-11T12:00:00Z")
            .expect("now")
            .with_timezone(&chrono::Utc);
        assert!(!folder_snapshot_due(
            "imap",
            "sent",
            "Sent",
            Some("2026-08-11T11:00:00Z"),
            now,
        ));
        assert!(folder_snapshot_due(
            "imap",
            "sent",
            "Sent",
            Some("2026-08-10T11:00:00Z"),
            now,
        ));
        for kind in ["inbox", "archive", "drafts", "aside"] {
            assert!(folder_snapshot_due("imap", kind, kind, None, now));
            assert!(!folder_snapshot_due(
                "imap",
                kind,
                kind,
                Some("2026-08-11T11:59:59Z"),
                now
            ));
            assert!(folder_snapshot_due(
                "imap",
                kind,
                kind,
                Some("2026-08-11T11:55:00Z"),
                now
            ));
        }
    }

    #[tokio::test]
    async fn a_confirmed_folder_removal_keeps_cached_mail() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        crate::db::init(&pool).await.expect("migrations");
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'imap', '{}', '', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("account");
        for (id, remote_id) in [
            ("present", "INBOX"),
            ("missing", "Old.Folder"),
            ("pending", "New.Folder"),
            ("present-2", "Archive"),
            ("present-3", "Sent"),
        ] {
            sqlx::query(
                "INSERT INTO folders
                 (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, ?, 'custom', ?, '2026-01-01', '2026-01-01')",
            )
            .bind(id)
            .bind(remote_id)
            .bind(remote_id)
            .bind(remote_id)
            .execute(&pool)
            .await
            .expect("folder");
        }
        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, from_address, to_addresses, subject, date, is_draft, created_at, updated_at)
             VALUES ('stale-message', 'account', 'missing', 'a@example.com', '[]', 'Old',
                     '2026-01-01', 0, '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("message");
        let payload = serde_json::to_string(&RemoteMutationPayload::CreateFolder {
            path: "New.Folder".into(),
        })
        .expect("payload");
        sqlx::query(
            "INSERT INTO sync_queue
             (id, account_id, action_type, payload, status, created_at, updated_at)
             VALUES ('create', 'account', 'remote_mutation', ?, 'pending', '2026-01-01', '2026-01-01')",
        )
        .bind(payload)
        .execute(&pool)
        .await
        .expect("queue");

        for statement in [
            "INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at) VALUES ('kept-thread', 'account', 'Old', '2026-01-01', '', '')",
            "UPDATE messages SET thread_id = 'kept-thread' WHERE id = 'stale-message'",
            "INSERT INTO tags (id, name) VALUES ('kept-tag', 'Important')",
            "INSERT INTO thread_tags (thread_id, tag_id) VALUES ('kept-thread', 'kept-tag')",
            "INSERT INTO topics (id, name, created_at, updated_at) VALUES ('kept-topic', 'Project', '', '')",
            "INSERT INTO topic_items (topic_id, item_type, item_id, added_at) VALUES ('kept-topic', 'thread', 'kept-thread', '')",
            "INSERT INTO workflow_events (id, thread_id, from_state, to_state, reason, created_at) VALUES ('kept-event', 'kept-thread', 'todo', 'waiting', 'user', '')",
        ] { sqlx::query(statement).execute(&pool).await.unwrap(); }
        let listing = HashSet::from([
            "INBOX".to_string(),
            "Archive".to_string(),
            "Sent".to_string(),
        ]);
        reconcile_missing_remote_folders(
            &pool,
            "account",
            "imap",
            &listing,
            "2026-08-11T12:00:00Z",
        )
        .await
        .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM folders WHERE id = 'missing'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        reconcile_missing_remote_folders(
            &pool,
            "account",
            "imap",
            &listing,
            "2026-08-11T13:00:00Z",
        )
        .await
        .unwrap();
        let remaining: Vec<String> = sqlx::query_scalar("SELECT id FROM folders ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(
            remaining,
            vec![
                "pending",
                "present",
                "present-2",
                "present-3",
                "recovered-missing"
            ]
        );
        let folder: String =
            sqlx::query_scalar("SELECT folder_id FROM messages WHERE id = 'stale-message'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(folder, "recovered-missing");
        for table in ["thread_tags", "topic_items", "workflow_events"] {
            assert_eq!(
                sqlx::query_scalar::<_, i64>(&format!("SELECT COUNT(*) FROM {table}"))
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                1
            );
        }
    }

    #[tokio::test]
    async fn truncated_and_empty_listings_preserve_mail_and_reset_absence_streaks() {
        let pool = snapshot_pool(Some(111)).await;
        for name in ["Archive", "Sent", "Projects"] {
            sqlx::query("INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at) VALUES (?, 'account', ?, ?, 'custom', ?, '', '')")
                .bind(name).bind(name).bind(name).bind(name).execute(&pool).await.unwrap();
        }
        for listing in [HashSet::from(["INBOX".into()]), HashSet::new()] {
            for _ in 0..3 {
                reconcile_missing_remote_folders(
                    &pool,
                    "account",
                    "imap",
                    &listing,
                    "2026-08-11T12:00:00Z",
                )
                .await
                .unwrap();
            }
            assert_eq!(snapshot_counts(&pool).await, (3, 3));
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM folders")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                4
            );
        }
        let absent = HashSet::from(["INBOX".into(), "Archive".into(), "Sent".into()]);
        let full = HashSet::from([
            "INBOX".into(),
            "Archive".into(),
            "Sent".into(),
            "Projects".into(),
        ]);
        for listing in [&absent, &full, &absent] {
            reconcile_missing_remote_folders(
                &pool,
                "account",
                "imap",
                listing,
                "2026-08-11T12:00:00Z",
            )
            .await
            .unwrap();
        }
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM folders WHERE id = 'Projects'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn an_imap_rename_moves_mail_without_losing_local_thread_data() {
        let pool = snapshot_pool(Some(111)).await;
        sqlx::query("INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at) VALUES ('renamed', 'account', 'Renamed', 'Renamed', 'custom', 'Renamed', '', '')").execute(&pool).await.unwrap();
        let message = serde_json::from_value(serde_json::json!({
            "remote_id":"1", "remote_thread_id":null, "message_id_header":"<1@example.com>",
            "subject":"Subject", "snippet":"", "from_address":"a@example.com", "from_name":null,
            "to_addresses":[], "cc_addresses":[], "date_rfc3339":"2026-01-01T00:00:00Z",
            "body_text":null, "body_html":null, "is_read":false, "is_starred":false, "attachments":[]
        })).unwrap();
        let batch = crate::providers::traits::SyncBatch {
            flag_updates: Vec::new(),
            messages: vec![message],
            removals: vec![],
            remote_uidvalidity: Some(111),
            reset_folder: false,
            snapshot_required: false,
            interruption: None,
            next: Default::default(),
        };
        super::reconcile_imap_folder_rename(
            &pool,
            "account",
            "renamed",
            &HashSet::from(["Renamed".into()]),
            &batch,
        )
        .await
        .unwrap();
        assert_eq!(snapshot_counts(&pool).await, (3, 3));
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM messages WHERE folder_id = 'renamed'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            3
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM folders WHERE id = 'folder'")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn remote_aside_is_reconstructed_and_a_later_inbox_reply_resurfaces_it() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        for statement in [
            "CREATE TABLE folders (id TEXT PRIMARY KEY, name TEXT, full_path TEXT, folder_type TEXT, remote_id TEXT)",
            "CREATE TABLE threads (id TEXT PRIMARY KEY, workflow_state TEXT, board_column TEXT, snooze_until TEXT, workflow_changed_at TEXT, updated_at TEXT)",
            "CREATE TABLE messages (id TEXT PRIMARY KEY, folder_id TEXT, thread_id TEXT)",
            "CREATE TABLE sync_queue (payload TEXT, action_type TEXT, status TEXT)",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("schema");
        }
        sqlx::query(
            "INSERT INTO folders (id, name, full_path, folder_type, remote_id) VALUES
             ('inbox', 'Posteingang', 'Posteingang', 'inbox', 'inbox-id'),
             ('aside', 'Aside', 'Aside', 'aside', 'Label_123')",
        )
        .execute(&pool)
        .await
        .expect("folders");
        sqlx::query(
            "INSERT INTO threads (id, workflow_state, board_column, snooze_until, workflow_changed_at, updated_at)
             VALUES ('thread', 'inbox', 'inbox', NULL, '', '')",
        )
        .execute(&pool)
        .await
        .expect("thread");
        sqlx::query(
            "INSERT INTO messages (id, folder_id, thread_id) VALUES
             ('aside-copy', 'aside', 'thread')",
        )
        .execute(&pool)
        .await
        .expect("messages");

        reconcile_external_workflow_states(&pool, &HashSet::from(["thread".to_string()]))
            .await
            .expect("aside reconciliation");
        let aside: String =
            sqlx::query_scalar("SELECT workflow_state FROM threads WHERE id = 'thread'")
                .fetch_one(&pool)
                .await
                .expect("aside state");
        assert_eq!(aside, "aside");

        // A newer reply arrives in Inbox while old conversation messages keep
        // the Aside label/folder. Inbox must resurface the thread.
        sqlx::query(
            "INSERT INTO messages (id, folder_id, thread_id) VALUES
             ('inbox-copy', 'inbox', 'thread')",
        )
        .execute(&pool)
        .await
        .expect("inbox reply");
        reconcile_external_workflow_states(&pool, &HashSet::from(["thread".to_string()]))
            .await
            .expect("inbox reconciliation");
        let inbox: String =
            sqlx::query_scalar("SELECT workflow_state FROM threads WHERE id = 'thread'")
                .fetch_one(&pool)
                .await
                .expect("inbox state");
        assert_eq!(inbox, "inbox");
    }

    #[tokio::test]
    async fn pending_blocked_move_protects_done_projection_from_inbox_reconcile() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        for statement in [
            "CREATE TABLE folders (id TEXT PRIMARY KEY, name TEXT, full_path TEXT, folder_type TEXT, remote_id TEXT)",
            "CREATE TABLE threads (id TEXT PRIMARY KEY, workflow_state TEXT, board_column TEXT, snooze_until TEXT, workflow_changed_at TEXT, updated_at TEXT)",
            "CREATE TABLE messages (id TEXT PRIMARY KEY, folder_id TEXT, thread_id TEXT)",
            "CREATE TABLE sync_queue (payload TEXT, action_type TEXT, status TEXT)",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("schema");
        }
        sqlx::query(
            "INSERT INTO folders (id, name, full_path, folder_type, remote_id)
             VALUES ('inbox', 'Inbox', 'Inbox', 'inbox', 'INBOX'),
                    ('spam', 'Spam', 'Spam', 'spam', 'Spam')",
        )
        .execute(&pool)
        .await
        .expect("folders");
        sqlx::query(
            "INSERT INTO threads (id, workflow_state, board_column, snooze_until, workflow_changed_at, updated_at)
             VALUES ('thread', 'done', 'done', NULL, '', '')",
        )
        .execute(&pool)
        .await
        .expect("thread");
        sqlx::query(
            "INSERT INTO messages (id, folder_id, thread_id) VALUES ('message', 'inbox', 'thread')",
        )
        .execute(&pool)
        .await
        .expect("message");
        let payload = serde_json::to_string(&RemoteMutationPayload::BlockedMove {
            blocked_thread_id: "thread".into(),
            refs: vec![crate::providers::traits::MessageRef {
                remote_id: "42".into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: None,
            }],
            target_remote_folder_id: "Spam".into(),
            provider_move_started: false,
            provider_move_completed: false,
            source_uidvalidity_before: None,
        })
        .expect("payload");
        sqlx::query(
            "INSERT INTO sync_queue (payload, action_type, status)
             VALUES (?, 'remote_mutation', 'pending')",
        )
        .bind(payload)
        .execute(&pool)
        .await
        .expect("queue");

        reconcile_external_workflow_states(&pool, &HashSet::from(["thread".to_string()]))
            .await
            .expect("reconcile");
        let state: String =
            sqlx::query_scalar("SELECT workflow_state FROM threads WHERE id = 'thread'")
                .fetch_one(&pool)
                .await
                .expect("state");
        assert_eq!(state, "done");
    }

    /// One folder, three messages, each with a tag of its own.
    async fn snapshot_pool(folder_uidvalidity: Option<u32>) -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        crate::db::init(&pool).await.expect("migrations");
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Me', 'me@example.com', 'imap', '{}', '', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders
             (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES ('folder', 'account', 'INBOX', 'INBOX', 'inbox', 'INBOX', ?, '2026-01-01', '2026-01-01')",
        )
        .bind(folder_uidvalidity.map(i64::from))
        .execute(&pool)
        .await
        .expect("folder");
        sqlx::query("INSERT INTO tags (id, name) VALUES ('tag', 'Important')")
            .execute(&pool)
            .await
            .expect("tag");
        for uid in ["1", "2", "3"] {
            sqlx::query(
                "INSERT INTO threads
                 (id, account_id, subject, last_message_date, created_at, updated_at)
                 VALUES (?, 'account', 'Subject', '2026-01-01', '2026-01-01', '2026-01-01')",
            )
            .bind(format!("thread-{uid}"))
            .execute(&pool)
            .await
            .expect("thread");
            sqlx::query(
                "INSERT INTO messages
                 (id, account_id, folder_id, thread_id, message_id_header, remote_id,
                  from_address, to_addresses, subject, date, created_at, updated_at)
                 VALUES (?, 'account', 'folder', ?, ?, ?, 'a@example.com', '[]', 'Subject',
                         '2026-01-01', '2026-01-01', '2026-01-01')",
            )
            .bind(format!("message-{uid}"))
            .bind(format!("thread-{uid}"))
            .bind(format!("<{uid}@example.com>"))
            .bind(uid)
            .execute(&pool)
            .await
            .expect("message");
            sqlx::query("INSERT INTO thread_tags (thread_id, tag_id) VALUES (?, 'tag')")
                .bind(format!("thread-{uid}"))
                .execute(&pool)
                .await
                .expect("thread tag");
        }
        pool
    }

    async fn snapshot_counts(pool: &sqlx::SqlitePool) -> (i64, i64) {
        let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(pool)
            .await
            .expect("messages");
        let tags: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM thread_tags")
            .fetch_one(pool)
            .await
            .expect("thread tags");
        (messages, tags)
    }

    fn snapshot_states(remote_ids: &[&str]) -> Vec<RemoteMessageState> {
        remote_ids
            .iter()
            .map(|remote_id| RemoteMessageState {
                remote_id: (*remote_id).to_string(),
                is_read: Some(false),
                is_starred: Some(false),
                workflow_marker: None,
            })
            .collect()
    }

    #[test]
    fn uid_ranges_normalize_to_ascending_merged_inclusive_ranges() {
        assert_eq!(
            normalize_uid_ranges(vec![RangeInclusive::new(3, 1), 7..=8, 2..=5]),
            vec![1..=5, 7..=8]
        );
        assert_eq!(
            normalize_uid_ranges(vec![RangeInclusive::new(43, 41)]),
            vec![41..=43]
        );
        assert!(in_uid_ranges(&[41..=43], "42"));
        assert!(!in_uid_ranges(&[41..=43], "44"));
    }

    #[tokio::test]
    async fn a_reversed_range_deletes_what_it_names_and_an_empty_delta_reads_nothing() {
        let pool = snapshot_pool(Some(111)).await;
        // `3:1` is the range 1 to 3.
        let changes = reconcile_imap_folder_delta(
            &pool,
            "account",
            "folder",
            "INBOX",
            &[],
            &[RangeInclusive::new(3, 1)],
            Some(111),
        )
        .await
        .unwrap();
        assert_eq!(changes.relocated_threads.len(), 3);
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0);

        // With the only connection held, any transaction would hang.
        let _held = pool.acquire().await.unwrap();
        let empty = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            reconcile_imap_folder_delta(&pool, "account", "folder", "INBOX", &[], &[], Some(111)),
        )
        .await
        .expect("an empty delta must not open a transaction")
        .unwrap();
        assert!(empty.flag_threads.is_empty() && empty.relocated_threads.is_empty());
    }

    #[tokio::test]
    async fn a_qresync_delta_removes_only_vanished_uids_and_updates_changed_flags() {
        let pool = snapshot_pool(Some(111)).await;
        let mut changed = snapshot_states(&["1"]);
        changed[0].is_read = Some(true);
        let vanished = [3..=3];

        let changes = reconcile_imap_folder_delta(
            &pool,
            "account",
            "folder",
            "INBOX",
            &changed,
            &vanished,
            Some(111),
        )
        .await
        .unwrap();

        // UID 2 is absent from the delta and survives: absence proves nothing.
        assert_eq!(changes.flag_threads, HashSet::from(["thread-1".into()]));
        assert_eq!(
            changes.relocated_threads,
            HashSet::from(["thread-3".into()])
        );
        let left: Vec<String> =
            sqlx::query_scalar("SELECT remote_id FROM messages ORDER BY remote_id")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(left, ["1", "2"]);
    }

    #[tokio::test]
    async fn imap_flag_changes_report_the_thread_and_commit_with_its_projection() {
        let pool = snapshot_pool(Some(111)).await;
        let mut states = snapshot_states(&["1", "3"]);
        states[0].is_read = Some(true);
        states[0].is_starred = Some(true);
        sqlx::query(
            "CREATE TRIGGER fail_projection BEFORE UPDATE ON threads WHEN NEW.id = 'thread-1'
             BEGIN SELECT RAISE(ABORT, 'projection failed'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            reconcile_imap_folder_snapshot(&pool, "account", "folder", "INBOX", &states, Some(111))
                .await
                .unwrap_err(),
            "thread persistence failed"
        );
        assert_eq!(snapshot_counts(&pool).await, (3, 3));
        let read: bool = sqlx::query_scalar("SELECT is_read FROM messages WHERE id = 'message-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(!read);
        sqlx::query("DROP TRIGGER fail_projection")
            .execute(&pool)
            .await
            .unwrap();
        let changes =
            reconcile_imap_folder_snapshot(&pool, "account", "folder", "INBOX", &states, Some(111))
                .await
                .unwrap();
        assert_eq!(changes.flag_threads, HashSet::from(["thread-1".into()]));
        assert_eq!(
            changes.relocated_threads,
            HashSet::from(["thread-2".into()])
        );
        let unread_count: i64 =
            sqlx::query_scalar("SELECT unread_count FROM threads WHERE id = 'thread-1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(unread_count, 0);
        assert_eq!(snapshot_counts(&pool).await, (2, 2));
    }

    /// A UID owned by a pending write that is already gone from the server
    /// must not let the baseline move past its expunge.
    #[tokio::test]
    async fn an_expunge_deferred_by_a_pending_write_holds_the_baseline_back() {
        use crate::providers::traits::MessageRef;
        use crate::sync::queue::{QueuedAction, SyncQueue};

        let pool = snapshot_pool(Some(111)).await;
        let action = QueuedAction::new(
            "account".into(),
            crate::sync::remote_mutations::ACTION_REMOTE_MUTATION,
            serde_json::to_value(RemoteMutationPayload::Flags {
                refs: vec![MessageRef {
                    remote_id: "3".into(),
                    source_folder: Some("INBOX".into()),
                    source_uidvalidity: Some(111),
                }],
                read: Some(true),
                starred: None,
                superseded: Vec::new(),
            })
            .unwrap(),
        );
        SyncQueue::new().enqueue(&pool, action).await.unwrap();

        // Full presence: UID 3 is absent and owned.
        let full = reconcile_imap_folder_snapshot(
            &pool,
            "account",
            "folder",
            "INBOX",
            &snapshot_states(&["1", "2"]),
            Some(111),
        )
        .await
        .unwrap();
        assert!(full.flags_deferred);
        assert!(full.relocated_threads.is_empty(), "the owned row stays");

        // QRESYNC delta: UID 3 vanished, reported once.
        let delta = reconcile_imap_folder_delta(
            &pool,
            "account",
            "folder",
            "INBOX",
            &[],
            &[RangeInclusive::new(4, 2), 3..=3],
            Some(111),
        )
        .await
        .unwrap();
        assert!(delta.flags_deferred);
    }

    /// A flag write the server refused for good no longer owns its messages:
    /// a changed flag and an expunged UID in the next snapshot both land, while
    /// a row still in flight keeps protecting its refs.
    #[tokio::test]
    async fn a_permanently_refused_flag_write_releases_its_messages() {
        use crate::providers::traits::MessageRef;
        use crate::sync::queue::{QueuedAction, SyncQueue};

        let pool = snapshot_pool(Some(111)).await;
        let refs = ["1", "2", "3"]
            .map(|uid| MessageRef {
                remote_id: uid.into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: Some(111),
            })
            .to_vec();
        let action = QueuedAction::new(
            "account".into(),
            crate::sync::remote_mutations::ACTION_REMOTE_MUTATION,
            serde_json::to_value(RemoteMutationPayload::Flags {
                refs,
                read: Some(true),
                starred: None,
                superseded: Vec::new(),
            })
            .unwrap(),
        );
        let id = action.id.clone();
        SyncQueue::new().enqueue(&pool, action).await.unwrap();
        let mut states = snapshot_states(&["1", "2"]);
        states[0].is_read = Some(true);

        // Still queued: every ref stays untouched.
        let held =
            reconcile_imap_folder_snapshot(&pool, "account", "folder", "INBOX", &states, Some(111))
                .await
                .unwrap();
        assert!(held.flag_threads.is_empty() && held.relocated_threads.is_empty());
        assert!(
            held.flags_deferred,
            "a skipped row with server flags must hold the baseline back"
        );

        sqlx::query("UPDATE sync_queue SET status = 'failed', last_error = ? WHERE id = ?")
            .bind("backend.errors.imapFlagStoreRefused")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        let changes =
            reconcile_imap_folder_snapshot(&pool, "account", "folder", "INBOX", &states, Some(111))
                .await
                .unwrap();
        assert_eq!(changes.flag_threads, HashSet::from(["thread-1".into()]));
        assert_eq!(
            changes.relocated_threads,
            HashSet::from(["thread-3".into()])
        );
        // The failed row stays for retry or discard.
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue WHERE id = ?")
            .bind(&id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn imap_generation_reset_keeps_local_messages_and_detaches_edited_drafts() {
        use crate::sync::queue::{QueuedAction, SyncQueue, ACTION_SYNC_DRAFT};

        let pool = snapshot_pool(Some(111)).await;
        sqlx::query(
            "UPDATE messages SET remote_id = NULL, is_sent = 1, body_text = 'local sent' WHERE id = 'message-1'",
        ).execute(&pool).await.unwrap();
        sqlx::query(
            "UPDATE messages SET is_draft = 1, draft_revision = 4, remote_uid = 2,
                remote_uidvalidity = 111, remote_draft_id = 'stable-draft', body_text = 'local edit'
             WHERE id = 'message-2'",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, thread_id, remote_id, remote_uid,
                remote_draft_id, remote_uidvalidity, is_draft, draft_revision, body_text,
                from_address, to_addresses, date, created_at, updated_at)
             VALUES ('legacy-draft', 'account', 'folder', 'thread-2', '4', 4, 'legacy-stable-draft',
                     111, 1, 0, 'legacy local edit', 'a@example.test', '[]', '', '', 'legacy-date')",
        ).execute(&pool).await.unwrap();
        SyncQueue::new()
            .enqueue(
                &pool,
                QueuedAction::new(
                    "account".into(),
                    ACTION_SYNC_DRAFT,
                    serde_json::json!({"input": {"id": "legacy-draft"}, "revision": "legacy-date"}),
                ),
            )
            .await
            .unwrap();
        for id in ["legacy-draft", "message-1", "message-2", "message-3"] {
            sqlx::query("INSERT INTO attachments (id, message_id, content_type, created_at) VALUES (?, ?, 'text/plain', '')")
                .bind(id).bind(id).execute(&pool).await.unwrap();
        }
        let removed = super::reset_local_provider_folder_with_generation(
            &pool, "account", "folder", 112, "now",
        )
        .await
        .unwrap();
        assert_eq!(removed, HashSet::from(["thread-3".into()]));
        let rows = sqlx::query_as::<_, (String, String, Option<String>, Option<i64>, Option<i64>, Option<String>)>(
            "SELECT m.id, m.body_text, m.remote_id, m.remote_uid, m.remote_uidvalidity, m.remote_draft_id
             FROM messages m JOIN attachments a ON a.message_id = m.id ORDER BY m.id",
        ).fetch_all(&pool).await.unwrap();
        assert_eq!(
            rows,
            [
                (
                    "legacy-draft".into(),
                    "legacy local edit".into(),
                    None,
                    None,
                    None,
                    Some("legacy-stable-draft".into())
                ),
                (
                    "message-1".into(),
                    "local sent".into(),
                    None,
                    None,
                    None,
                    None
                ),
                (
                    "message-2".into(),
                    "local edit".into(),
                    None,
                    None,
                    None,
                    Some("stable-draft".into())
                ),
            ]
        );
    }

    /// A snapshot from another UIDVALIDITY names UIDs that mean nothing here.
    /// Treating it as authoritative wiped the folder — and with it the tags,
    /// topics and workflow events of every thread that lived only there.
    #[tokio::test]
    async fn imap_snapshot_with_a_changed_generation_deletes_nothing() {
        let pool = snapshot_pool(Some(111)).await;

        let changes = reconcile_imap_folder_snapshot(
            &pool,
            "account",
            "folder",
            "INBOX",
            &snapshot_states(&["70", "71"]),
            Some(222),
        )
        .await
        .expect("reconcile");

        assert!(changes.skipped_stale_generation);
        assert!(changes.relocated_threads.is_empty());
        assert_eq!(snapshot_counts(&pool).await, (3, 3));
    }

    #[tokio::test]
    async fn imap_snapshot_without_a_generation_deletes_nothing() {
        let pool = snapshot_pool(Some(111)).await;

        let changes = reconcile_imap_folder_snapshot(
            &pool,
            "account",
            "folder",
            "INBOX",
            &snapshot_states(&["1", "2"]),
            None,
        )
        .await
        .expect("reconcile");

        assert!(changes.skipped_stale_generation);
        assert_eq!(snapshot_counts(&pool).await, (3, 3));
    }

    #[tokio::test]
    async fn imap_snapshot_still_reconciles_within_one_generation() {
        let pool = snapshot_pool(Some(111)).await;

        let changes = reconcile_imap_folder_snapshot(
            &pool,
            "account",
            "folder",
            "INBOX",
            &snapshot_states(&["1", "3"]),
            Some(111),
        )
        .await
        .expect("reconcile");

        assert!(!changes.skipped_stale_generation);
        assert_eq!(
            changes.relocated_threads,
            HashSet::from(["thread-2".into()])
        );
        let remaining: Vec<String> =
            sqlx::query_scalar("SELECT remote_id FROM messages ORDER BY remote_id")
                .fetch_all(&pool)
                .await
                .expect("messages");
        assert_eq!(remaining, vec!["1".to_string(), "3".to_string()]);
    }

    #[tokio::test]
    async fn imap_snapshot_reconciles_flags_moves_and_workflow_states() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        for statement in [
            "CREATE TABLE folders (
               id TEXT PRIMARY KEY,
               name TEXT,
               full_path TEXT,
               folder_type TEXT,
               remote_id TEXT,
               uidvalidity INTEGER
             )",
            "CREATE TABLE threads (
               id TEXT PRIMARY KEY,
               workflow_state TEXT,
               board_column TEXT,
               snooze_until TEXT,
               workflow_changed_at TEXT,
               updated_at TEXT,
               message_count INTEGER,
               unread_count INTEGER,
               is_starred INTEGER,
               has_attachments INTEGER,
               subject TEXT,
               snippet TEXT,
               last_message_date TEXT
             )",
            "CREATE TABLE messages (
               id TEXT PRIMARY KEY,
               account_id TEXT,
               folder_id TEXT,
               thread_id TEXT,
               message_id_header TEXT,
               remote_id TEXT,
               is_read INTEGER,
               is_starred INTEGER,
               remote_workflow_marker TEXT,
               workflow_marker_recheck INTEGER NOT NULL DEFAULT 0,
               is_draft INTEGER DEFAULT 0,
               has_attachments INTEGER DEFAULT 0,
               subject TEXT,
               snippet TEXT,
               date TEXT,
               updated_at TEXT
             )",
            "CREATE TABLE attachments (id TEXT PRIMARY KEY, message_id TEXT)",
            "CREATE TABLE sync_queue (
               account_id TEXT,
               action_type TEXT,
               payload TEXT,
               status TEXT,
               last_error TEXT
             )",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("schema");
        }

        for (id, name, kind) in [
            ("inbox", "INBOX", "inbox"),
            ("archive", "INBOX.Archive", "archive"),
            ("later", "INBOX.Later", "custom"),
        ] {
            sqlx::query(
                "INSERT INTO folders (id, name, full_path, folder_type, remote_id, uidvalidity)
                 VALUES (?, ?, ?, ?, ?, 111)",
            )
            .bind(id)
            .bind(name)
            .bind(name)
            .bind(kind)
            .bind(name)
            .execute(&pool)
            .await
            .expect("folder");
        }
        for (id, state) in [
            ("thread-flags", "inbox"),
            ("thread-pending", "inbox"),
            ("thread-completed-move", "done"),
            ("thread-done", "inbox"),
            ("thread-snooze", "inbox"),
        ] {
            sqlx::query(
                "INSERT INTO threads
                 (id, workflow_state, board_column, snooze_until, workflow_changed_at,
                  updated_at, message_count, unread_count, is_starred)
                 VALUES (?, ?, ?, NULL, '', '', 1, 1, 0)",
            )
            .bind(id)
            .bind(state)
            .bind(state)
            .execute(&pool)
            .await
            .expect("thread");
        }
        for (id, folder, thread, header, remote_id) in [
            ("m-imap-flags", "inbox", "thread-flags", "<flags>", "1"),
            (
                "m-imap-pending",
                "inbox",
                "thread-pending",
                "<pending>",
                "5",
            ),
            (
                "m-imap-completed-move",
                "inbox",
                "thread-completed-move",
                "<completed-move>",
                "6",
            ),
            ("m-imap-done-old", "inbox", "thread-done", "<done>", "2"),
            ("m-imap-done-new", "archive", "thread-done", "<done>", "20"),
            (
                "m-imap-snooze-old",
                "inbox",
                "thread-snooze",
                "<snooze>",
                "3",
            ),
            (
                "m-imap-snooze-new",
                "later",
                "thread-snooze",
                "<snooze>",
                "30",
            ),
        ] {
            sqlx::query(
                "INSERT INTO messages
                 (id, account_id, folder_id, thread_id, message_id_header, remote_id,
                  is_read, is_starred, updated_at)
                 VALUES (?, 'account', ?, ?, ?, ?, 0, 0, '')",
            )
            .bind(id)
            .bind(folder)
            .bind(thread)
            .bind(header)
            .bind(remote_id)
            .execute(&pool)
            .await
            .expect("message");
        }
        sqlx::query(
            "INSERT INTO attachments (id, message_id) VALUES ('attachment', 'm-imap-done-old')",
        )
        .execute(&pool)
        .await
        .expect("attachment");
        sqlx::query(
            "INSERT INTO sync_queue (account_id, action_type, payload, status)
             VALUES (
               'account',
               'remote_mutation',
               '{\"kind\":\"flags\",\"refs\":[{\"remote_id\":\"5\",\"source_folder\":\"INBOX\"}],\"read\":true,\"starred\":null}',
               'pending'
             )",
        )
        .execute(&pool)
        .await
        .expect("pending mutation");
        sqlx::query(
            r#"INSERT INTO sync_queue (account_id, action_type, payload, status)
             VALUES (
               'account',
               'remote_mutation',
               '{"kind":"workflow_move","workflow_thread_id":"thread-completed-move","source_folder_type":"inbox","target_folder_type":"archive","refs":[{"remote_id":"6","source_folder":"INBOX"}],"target_remote_folder_id":"INBOX.Archive","provider_move_completed":true}',
               'failed'
             )"#,
        )
        .execute(&pool)
        .await
        .expect("completed workflow move");

        let changes = reconcile_imap_folder_snapshot(
            &pool,
            "account",
            "inbox",
            "INBOX",
            &[
                RemoteMessageState {
                    remote_id: "1".to_string(),
                    is_read: Some(true),
                    is_starred: Some(true),
                    workflow_marker: None,
                },
                RemoteMessageState {
                    remote_id: "5".to_string(),
                    is_read: Some(true),
                    is_starred: Some(false),
                    workflow_marker: None,
                },
            ],
            Some(111),
        )
        .await
        .expect("reconcile inbox");
        reconcile_external_workflow_states(&pool, &changes.relocated_threads)
            .await
            .expect("workflow reconciliation");

        let flags = sqlx::query_as::<_, (i64, i64)>(
            "SELECT is_read, is_starred FROM messages WHERE id = 'm-imap-flags'",
        )
        .fetch_one(&pool)
        .await
        .expect("flags");
        let pending_read: i64 =
            sqlx::query_scalar("SELECT is_read FROM messages WHERE id = 'm-imap-pending'")
                .fetch_one(&pool)
                .await
                .expect("pending read state");
        let completed_source_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE id = 'm-imap-completed-move'")
                .fetch_one(&pool)
                .await
                .expect("completed move source");
        let workflows = sqlx::query_as::<_, (String, String, String)>(
            "SELECT
               (SELECT workflow_state FROM threads WHERE id = 'thread-flags'),
               (SELECT workflow_state FROM threads WHERE id = 'thread-done'),
               (SELECT workflow_state FROM threads WHERE id = 'thread-snooze')",
        )
        .fetch_one(&pool)
        .await
        .expect("workflows");
        let attachments: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments")
            .fetch_one(&pool)
            .await
            .expect("attachments");
        assert_eq!(flags, (1, 1));
        assert_eq!(pending_read, 0);
        assert_eq!(completed_source_count, 1);
        assert_eq!(workflows, ("inbox".into(), "done".into(), "snoozed".into()));
        assert_eq!(attachments, 0);

        sqlx::query(
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, message_id_header, remote_id,
              is_read, is_starred, updated_at)
             VALUES ('m-imap-done-returned', 'account', 'inbox', 'thread-done',
                     '<done>', '4', 1, 0, '')",
        )
        .execute(&pool)
        .await
        .expect("returned inbox copy");
        let changes = reconcile_imap_folder_snapshot(
            &pool,
            "account",
            "archive",
            "INBOX.Archive",
            &[],
            Some(111),
        )
        .await
        .expect("reconcile archive");
        reconcile_external_workflow_states(&pool, &changes.relocated_threads)
            .await
            .expect("returned workflow");
        let returned: String =
            sqlx::query_scalar("SELECT workflow_state FROM threads WHERE id = 'thread-done'")
                .fetch_one(&pool)
                .await
                .expect("returned state");
        assert_eq!(returned, "inbox");
    }

    #[tokio::test]
    async fn one_message_lookup_reads_only_payloads_that_name_it() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::query("CREATE TABLE sync_queue (account_id TEXT, payload TEXT, action_type TEXT, status TEXT, last_error TEXT)")
            .execute(&pool)
            .await
            .expect("schema");
        let mv = |id: &str| {
            serde_json::to_string(&RemoteMutationPayload::Delete {
                refs: vec![crate::providers::traits::MessageRef {
                    remote_id: id.into(),
                    source_folder: Some("INBOX".into()),
                    source_uidvalidity: None,
                }],
            })
            .expect("payload")
        };
        let append = serde_json::json!({
            "kind": "append_sent", "raw_base64": "bWFpbA==", "folder_hint": "msg-1"
        })
        .to_string();
        for payload in [mv("msg-2"), append, "not json msg-1".into()] {
            sqlx::query(
                "INSERT INTO sync_queue VALUES ('a', ?, 'remote_mutation', 'pending', NULL)",
            )
            .bind(payload)
            .execute(&pool)
            .await
            .expect("row");
        }
        let has = |id: &'static str| {
            let pool = pool.clone();
            async move { super::remote_message_has_pending_mutation(&pool, "a", id).await }
        };
        assert!(!has("msg-1").await.expect("lookup"));
        assert!(has("msg-2").await.expect("lookup"));
        let refs = super::pending_remote_message_refs(&pool, "a", super::PendingMutations::All)
            .await
            .expect("refs");
        assert_eq!(refs.len(), 1);
    }

    #[tokio::test]
    async fn a_flag_update_never_overwrites_a_copy_changed_after_the_fetch() {
        use crate::providers::traits::RemoteFlagUpdate;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        crate::db::init(&pool).await.expect("migrations");
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('a', 'A', 'a@example.test', 'gmail', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .expect("account");
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'a', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .expect("folder");
        for (id, updated_at) in [
            ("old", "2026-01-01T00:00:00+00:00"),
            ("new", "2026-01-01T00:10:00+00:00"),
        ] {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, remote_id, from_address, to_addresses, date, is_read, is_starred, created_at, updated_at)
                 VALUES (?, 'a', 'inbox', 'th', ?, 'x@example.test', '[]', '2026-01-01', 0, 0, '2026-01-01', ?)",
            )
            .bind(id)
            .bind(id)
            .bind(updated_at)
            .execute(&pool)
            .await
            .expect("message");
        }
        let update = |id: &str| RemoteFlagUpdate {
            remote_id: id.into(),
            is_read: true,
            is_starred: true,
            resume_cursor: None,
        };
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        // The fetch started at 00:05: "new" changed locally after it.
        let applied = super::apply_remote_flag_updates_in_transaction(
            &mut tx,
            "a",
            &[update("old"), update("new"), update("absent")],
            "2026-01-01T00:05:00+00:00",
        )
        .await
        .expect("apply");
        tx.commit().await.unwrap();
        let state = |id: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (i64, i64)>(
                    "SELECT is_read, is_starred FROM messages WHERE id = ?",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(state("old").await, (1, 1));
        assert_eq!(state("new").await, (0, 0), "the newer local change stays");
        assert_eq!(applied.unknown.len(), 1);
        assert_eq!(applied.unknown[0].remote_id, "absent");
    }

    #[tokio::test]
    async fn a_local_read_during_the_fetch_does_not_lose_the_remote_star() {
        use crate::providers::traits::RemoteFlagUpdate;
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        crate::db::init(&pool).await.expect("migrations");
        for sql in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('a', 'A', 'a@example.test', 'gmail', '{}', '', '', '')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'a', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
            // The user read it after the fetch began; the job already ran.
            "INSERT INTO messages (id, account_id, folder_id, thread_id, remote_id, from_address, to_addresses, date, is_read, is_starred, created_at, updated_at)
             VALUES ('m1', 'a', 'inbox', 'th', 'm1', 'x@example.test', '[]', '2026-01-01', 1, 0, '2026-01-01', '2026-06-02T00:00:00+00:00')",
        ] {
            sqlx::query(sql).execute(&pool).await.expect("seed");
        }
        let update = RemoteFlagUpdate {
            remote_id: "m1".into(),
            is_read: false,
            is_starred: true,
            resume_cursor: Some("before".into()),
        };
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let applied = super::apply_remote_flag_updates_in_transaction(
            &mut tx,
            "a",
            std::slice::from_ref(&update),
            "2026-06-01T00:00:00+00:00",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        // Neither flag is guessed at; the update comes back for a later run.
        assert_eq!(applied.stale.len(), 1);
        let state: (i64, i64) =
            sqlx::query_as("SELECT is_read, is_starred FROM messages WHERE id = 'm1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, (1, 0));
        // The next run's fetch is newer than the local change: the star lands
        // and the read state is whatever the server now says.
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let again = super::apply_remote_flag_updates_in_transaction(
            &mut tx,
            "a",
            &[RemoteFlagUpdate {
                is_read: true,
                ..update
            }],
            "2026-06-03T00:00:00+00:00",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert!(again.stale.is_empty());
        let state: (i64, i64) =
            sqlx::query_as("SELECT is_read, is_starred FROM messages WHERE id = 'm1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, (1, 1));
    }

    #[tokio::test]
    async fn a_queued_read_change_does_not_hide_an_independent_remote_star() {
        use crate::providers::traits::{MessageRef, RemoteFlagUpdate};
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        crate::db::init(&pool).await.expect("migrations");
        for sql in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('a', 'A', 'a@example.test', 'gmail', '{}', '', '', '')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'a', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
            "INSERT INTO messages (id, account_id, folder_id, thread_id, remote_id, from_address, to_addresses, date, is_read, is_starred, created_at, updated_at)
             VALUES ('m1', 'a', 'inbox', 'th', 'm1', 'x@example.test', '[]', '2026-01-01', 1, 0, '2026-01-01', '2026-01-01')",
        ] {
            sqlx::query(sql).execute(&pool).await.expect("seed");
        }
        // A read change is queued; the star is not ours.
        let payload = serde_json::to_value(RemoteMutationPayload::Flags {
            refs: vec![MessageRef {
                remote_id: "m1".into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: None,
            }],
            read: Some(true),
            starred: None,
            superseded: Vec::new(),
        })
        .unwrap();
        crate::sync::queue::SyncQueue::new()
            .enqueue(
                &pool,
                crate::sync::queue::QueuedAction::new(
                    "a".into(),
                    crate::sync::remote_mutations::ACTION_REMOTE_MUTATION,
                    payload,
                ),
            )
            .await
            .unwrap();
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        super::apply_remote_flag_updates_in_transaction(
            &mut tx,
            "a",
            &[RemoteFlagUpdate {
                remote_id: "m1".into(),
                is_read: false,
                is_starred: true,
                resume_cursor: None,
            }],
            "2026-06-01T00:00:00+00:00",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let state: (i64, i64) =
            sqlx::query_as("SELECT is_read, is_starred FROM messages WHERE id = 'm1'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(state, (1, 1), "read stays ours, the remote star arrives");
    }
}
