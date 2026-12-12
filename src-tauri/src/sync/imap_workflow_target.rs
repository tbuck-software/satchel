//! IMAP workflow-move machinery: executing a queued move against the real
//! IMAP target folder, then verifying and persisting the projection.
//!
//! Entry points are crate-visible because the queue worker, workflow commands,
//! and focused regression tests drive pieces of this pipeline directly.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use sqlx::SqlitePool;
use tauri::AppHandle;

use crate::providers::cursor::backfill_pending;
use crate::providers::{
    provider_for_account,
    traits::{
        CopiedUid, MailProvider, MessageEnvelope, MessageRef, RemoteMessageRemoval, SyncBatch,
        SyncCheckpoint,
    },
};
use crate::AppState;

use super::attachment_carry::carry_cached_attachments;
use super::folder_reconcile::{
    reconcile_imap_folder_snapshot, reconcile_remote_message_removals, reset_local_provider_folder,
};
use super::mailbox_sync::stored_body_window_days;
use super::message_ingest::upsert_provider_message;
use super::thread_resolution::refresh_provider_thread_projection;
use super::workflow_executor::set_workflow_payload_field;

/// What the target folder held before a move, as persisted in the queue row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetBefore {
    /// Every UID at or above this value is new. Constant-size.
    UidNext(u32),
    /// Full UID list: rows queued before UIDNEXT was recorded, and servers
    /// that give no UIDNEXT.
    Ids(Vec<String>),
}

impl TargetBefore {
    pub(crate) fn from_payload(ids: Option<Vec<String>>, uid_next: Option<u32>) -> Option<Self> {
        uid_next.map(Self::UidNext).or(ids.map(Self::Ids))
    }
}

/// Record the target folder's state before a move: a UIDNEXT read costs one
/// SELECT; the full UID snapshot is the fallback for servers without one.
pub(crate) async fn snapshot_imap_target_before(
    pool: &SqlitePool,
    account_id: &str,
    target_remote_folder_id: &str,
) -> crate::sync::errors::SyncResult<(TargetBefore, u32)> {
    let (email, encrypted_config): (String, String) = sqlx::query_as(
        "SELECT email, config FROM accounts
         WHERE id = ? AND provider = 'imap' AND is_active = 1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("IMAP workflow account lookup failed: {err}"))?;
    let config = crate::commands::accounts::decrypt_account_config(account_id, &encrypted_config)?;
    let provider =
        provider_for_account("imap", &config, &email, stored_body_window_days(pool).await)?;
    if let Some(cursor) = provider.folder_uid_cursor(target_remote_folder_id).await? {
        if let Some(uid_next) = cursor.uid_next {
            return Ok((TargetBefore::UidNext(uid_next), cursor.uidvalidity));
        }
    }
    let snapshot = provider
        .sync_message_state_snapshot(target_remote_folder_id)
        .await?
        .ok_or_else(|| "IMAP target folder did not provide a UID snapshot".to_string())?;
    let uidvalidity = snapshot.remote_uidvalidity.ok_or_else(|| {
        "IMAP target folder did not provide UIDVALIDITY for its UID snapshot".to_string()
    })?;
    let mut ids = snapshot
        .states
        .into_iter()
        .map(|state| state.remote_id)
        .collect::<Vec<_>>();
    ids.sort();
    ids.dedup();
    Ok((TargetBefore::Ids(ids), uidvalidity))
}

/// Return only source refs that still exist after an interrupted IMAP MOVE.
/// UIDs are checked inside their original mailbox and UIDVALIDITY generation,
/// so a retry cannot accidentally apply a stale UID to another message.
pub(crate) async fn present_imap_workflow_sources(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
    expected_generations: &HashMap<String, u32>,
) -> crate::sync::errors::SyncResult<Vec<MessageRef>> {
    let (email, encrypted_config): (String, String) = sqlx::query_as(
        "SELECT email, config FROM accounts
         WHERE id = ? AND provider = 'imap' AND is_active = 1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("IMAP workflow account lookup failed: {err}"))?;
    let config = crate::commands::accounts::decrypt_account_config(account_id, &encrypted_config)?;
    let provider =
        provider_for_account("imap", &config, &email, stored_body_window_days(pool).await)?;
    let mut refs_by_folder: HashMap<&str, Vec<&MessageRef>> = HashMap::new();
    for message in refs {
        let folder = message
            .source_folder
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("IMAP source folder is missing for {}", message.remote_id))?;
        refs_by_folder.entry(folder).or_default().push(message);
    }

    let mut remaining = Vec::new();
    for (folder, folder_refs) in refs_by_folder {
        let snapshot = provider
            .sync_message_state_snapshot(folder)
            .await?
            .ok_or_else(|| {
                format!("IMAP source folder `{folder}` did not provide a UID snapshot")
            })?;
        let current_generation = snapshot
            .remote_uidvalidity
            .ok_or_else(|| format!("IMAP source folder `{folder}` did not provide UIDVALIDITY"))?;
        if expected_generations.get(folder) != Some(&current_generation) {
            return Err(format!(
                "IMAP source folder `{folder}` changed UIDVALIDITY; refusing stale MOVE retry"
            )
            .into());
        }
        let present = snapshot
            .states
            .into_iter()
            .map(|state| state.remote_id)
            .collect::<HashSet<_>>();
        remaining.extend(
            folder_refs
                .into_iter()
                .filter(|message| present.contains(&message.remote_id))
                .cloned(),
        );
    }
    Ok(remaining)
}

/// Reconcile a legacy started move that has no persisted UIDVALIDITY. A
/// source UID that is still present is ambiguous and must not be submitted;
/// only source absence is safe to conclude from this weaker snapshot.
pub(crate) async fn present_imap_sources_without_generation(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
) -> crate::sync::errors::SyncResult<Vec<MessageRef>> {
    let (email, encrypted_config): (String, String) = sqlx::query_as(
        "SELECT email, config FROM accounts
         WHERE id = ? AND provider = 'imap' AND is_active = 1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("IMAP workflow account lookup failed: {err}"))?;
    let config = crate::commands::accounts::decrypt_account_config(account_id, &encrypted_config)?;
    let provider =
        provider_for_account("imap", &config, &email, stored_body_window_days(pool).await)?;
    let mut refs_by_folder: HashMap<&str, Vec<&MessageRef>> = HashMap::new();
    for message in refs {
        let folder = message
            .source_folder
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| format!("IMAP source folder is missing for {}", message.remote_id))?;
        refs_by_folder.entry(folder).or_default().push(message);
    }

    let mut remaining = Vec::new();
    for (folder, folder_refs) in refs_by_folder {
        let snapshot = provider
            .sync_message_state_snapshot(folder)
            .await?
            .ok_or_else(|| {
                format!("IMAP source folder `{folder}` did not provide a UID snapshot")
            })?;
        let present = snapshot
            .states
            .into_iter()
            .map(|state| state.remote_id)
            .collect::<HashSet<_>>();
        remaining.extend(
            folder_refs
                .into_iter()
                .filter(|message| present.contains(&message.remote_id))
                .cloned(),
        );
    }
    Ok(remaining)
}

pub(crate) async fn snapshot_imap_source_generations(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
) -> crate::sync::errors::SyncResult<HashMap<String, u32>> {
    let (email, encrypted_config): (String, String) = sqlx::query_as(
        "SELECT email, config FROM accounts
         WHERE id = ? AND provider = 'imap' AND is_active = 1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("IMAP workflow account lookup failed: {err}"))?;
    let config = crate::commands::accounts::decrypt_account_config(account_id, &encrypted_config)?;
    let provider =
        provider_for_account("imap", &config, &email, stored_body_window_days(pool).await)?;
    let folders = refs
        .iter()
        .map(|message| {
            message
                .source_folder
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .ok_or_else(|| format!("IMAP source folder is missing for {}", message.remote_id))
        })
        .collect::<Result<HashSet<_>, _>>()?;
    let mut generations = HashMap::new();
    for folder in folders {
        let snapshot = provider
            .sync_message_state_snapshot(folder)
            .await?
            .ok_or_else(|| {
                format!("IMAP source folder `{folder}` did not provide a UID snapshot")
            })?;
        let generation = snapshot
            .remote_uidvalidity
            .ok_or_else(|| format!("IMAP source folder `{folder}` did not provide UIDVALIDITY"))?;
        generations.insert(folder.to_string(), generation);
    }
    Ok(generations)
}

/// Refuse a not-yet-started blocked move when its folder-scoped UID generation
/// no longer matches the selected IMAP mailboxes. The persisted generation is
/// part of the immutable operation identity, so a mismatch must fail rather
/// than risk applying the UID to a different message after rollover.
pub(crate) async fn validate_imap_source_generations(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
    expected_generations: &HashMap<String, u32>,
) -> crate::sync::errors::SyncResult<()> {
    let current_generations = snapshot_imap_source_generations(pool, account_id, refs).await?;
    if !source_generations_match(refs, expected_generations, &current_generations) {
        return Err(crate::sync::errors::SyncError::Permanent(
            satchel_core::sync::errors::IMAP_SOURCE_GENERATION_CHANGED.into(),
        ));
    }
    Ok(())
}

pub(crate) fn source_generations_match(
    refs: &[MessageRef],
    expected_generations: &HashMap<String, u32>,
    current_generations: &HashMap<String, u32>,
) -> bool {
    refs.iter().all(|message| {
        let Some(folder) = message
            .source_folder
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            return false;
        };
        let Some(message_generation) = message.source_uidvalidity else {
            return false;
        };
        expected_generations.get(folder) == Some(&message_generation)
            && current_generations.get(folder) == Some(&message_generation)
    })
}

/// `(source folder, source UID)` to the destination UID `COPYUID` paired it
/// with. Kept as pairs: two copies of one message are only told apart by them.
pub(crate) type ExactTargets = HashMap<(String, String), String>;

pub(crate) fn exact_key(folder: &str, remote_id: &str) -> (String, String) {
    (folder.trim().to_ascii_lowercase(), remote_id.to_string())
}

/// The destination UIDs `COPYUID` named, when it covered every moved message
/// and agreed on one target generation.
pub(crate) fn landed_copies(
    refs: &[MessageRef],
    copies: &[CopiedUid],
) -> Option<(u32, ExactTargets)> {
    let generation = copies.first()?.target_uidvalidity;
    if copies
        .iter()
        .any(|copy| copy.target_uidvalidity != generation)
    {
        return None;
    }
    let mut pairs = ExactTargets::new();
    for message in refs {
        let folder = message.source_folder.as_deref().map(str::trim)?;
        let copy = copies.iter().find(|copy| {
            copy.source_folder.trim() == folder && copy.source_uid == message.remote_id
        })?;
        pairs.insert(
            exact_key(folder, &message.remote_id),
            copy.target_uid.clone(),
        );
    }
    // One destination UID cannot stand for two sources.
    let distinct = pairs.values().collect::<HashSet<_>>().len();
    (distinct == pairs.len()).then_some((generation, pairs))
}

/// A receipt is current only on a positive generation match; a missing
/// cursor (no UIDVALIDITY from the server) confirms nothing.
pub(crate) fn receipt_is_current(
    cursor: Option<&crate::providers::traits::FolderUidCursor>,
    receipt_uidvalidity: u32,
) -> bool {
    cursor.is_some_and(|cursor| cursor.uidvalidity == receipt_uidvalidity)
}

/// A destination folder is rebuilt when the server's generation moved since
/// the move was queued, or when local rows belong to another generation than
/// the server's now (the reset happened before the first observation).
pub(crate) fn needs_rebuild(
    before: u32,
    current: u32,
    stored: Option<u32>,
    local_has_rows: bool,
    rebuild_pending: bool,
) -> bool {
    // An unfinished rebuild left the folder reset but partly empty.
    rebuild_pending
        || current != before
        || match stored {
            Some(stored) => stored != current,
            None => local_has_rows,
        }
}

/// A destination rebuild that has reset the local folder but not finished
/// filling it. Written with the reset, advanced per page, cleared after the
/// final reconciliation, so a crash in between cannot pass for a finished one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct RebuildMarker {
    pub(crate) uidvalidity: u32,
    /// The checkpoint of the next page to fetch; `None` is the first page.
    pub(crate) cursor: Option<String>,
}

fn rebuild_marker_key(local_folder_id: &str) -> String {
    format!("imap_target_rebuild.{local_folder_id}")
}

pub(crate) async fn read_rebuild_marker(
    pool: &SqlitePool,
    local_folder_id: &str,
) -> Result<Option<RebuildMarker>, String> {
    let value = sqlx::query_scalar::<_, String>("SELECT value FROM app_settings WHERE key = ?")
        .bind(rebuild_marker_key(local_folder_id))
        .fetch_optional(pool)
        .await
        .map_err(|err| err.to_string())?;
    Ok(value.and_then(|value| serde_json::from_str(&value).ok()))
}

async fn write_rebuild_marker<'e, E>(
    executor: E,
    local_folder_id: &str,
    marker: &RebuildMarker,
) -> Result<(), String>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(rebuild_marker_key(local_folder_id))
    .bind(serde_json::to_string(marker).map_err(|err| err.to_string())?)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(executor)
    .await
    .map_err(|err| err.to_string())?;
    Ok(())
}

async fn clear_rebuild_marker(pool: &SqlitePool, local_folder_id: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM app_settings WHERE key = ?")
        .bind(rebuild_marker_key(local_folder_id))
        .execute(pool)
        .await
        .map_err(|err| err.to_string())?;
    Ok(())
}

/// Reset the folder to `uidvalidity` and record the unfinished rebuild in the
/// same transaction.
async fn begin_rebuild(
    pool: &SqlitePool,
    account_id: &str,
    local_folder_id: &str,
    uidvalidity: u32,
) -> Result<HashSet<String>, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    let threads = super::folder_reconcile::reset_local_provider_folder_with_generation_tx(
        &mut tx,
        account_id,
        local_folder_id,
        uidvalidity,
        &chrono::Utc::now().to_rfc3339(),
    )
    .await?;
    write_rebuild_marker(
        &mut *tx,
        local_folder_id,
        &RebuildMarker {
            uidvalidity,
            cursor: None,
        },
    )
    .await?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(threads)
}

async fn stored_local_generation(
    pool: &SqlitePool,
    local_folder_id: &str,
) -> Result<Option<u32>, String> {
    Ok(
        sqlx::query_scalar::<_, Option<i64>>("SELECT uidvalidity FROM folders WHERE id = ?")
            .bind(local_folder_id)
            .fetch_optional(pool)
            .await
            .map_err(|err| err.to_string())?
            .flatten()
            .and_then(|value| u32::try_from(value).ok()),
    )
}

async fn local_folder_has_remote_rows(
    pool: &SqlitePool,
    local_folder_id: &str,
) -> Result<bool, String> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE folder_id = ? AND remote_id IS NOT NULL)",
    )
    .bind(local_folder_id)
    .fetch_one(pool)
    .await
    .map_err(|err| err.to_string())
}

/// One page of a destination rebuild must belong to the generation the rebuild
/// reset the folder to.
fn ensure_page_generation(batch: &SyncBatch, uidvalidity: u32) -> Result<(), String> {
    if batch.remote_uidvalidity != Some(uidvalidity)
        || batch
            .messages
            .iter()
            .any(|message| message.remote_uidvalidity != Some(uidvalidity))
    {
        return Err("IMAP target generation changed during its full rebuild".to_string());
    }
    Ok(())
}

/// The checkpoint for the page after one that ended at `next`, or `None` when
/// the download is complete. A cursor seen twice means no progress.
pub(crate) fn next_page_checkpoint(
    next: Option<String>,
    seen: &mut HashSet<String>,
) -> Result<Option<SyncCheckpoint>, String> {
    let Some(cursor) = next else {
        return Ok(None);
    };
    if !backfill_pending(&cursor) {
        return Ok(None);
    }
    if !seen.insert(cursor.clone()) {
        return Err("IMAP target backfill cursor stopped making progress".to_string());
    }
    Ok(Some(SyncCheckpoint {
        cursor: Some(cursor),
    }))
}

/// Fetch and ingest a destination rebuild page by page. The marker moves to
/// the next page only after the current one is in, so a crash resumes at it.
pub(crate) async fn run_rebuild_pages<Fetch, FetchFut, Ingest, IngestFut>(
    pool: &SqlitePool,
    local_folder_id: &str,
    uidvalidity: u32,
    start: Option<String>,
    mut fetch: Fetch,
    mut ingest: Ingest,
) -> crate::sync::errors::SyncResult<()>
where
    Fetch: FnMut(SyncCheckpoint) -> FetchFut,
    FetchFut: std::future::Future<Output = crate::sync::errors::SyncResult<SyncBatch>>,
    Ingest: FnMut(SyncBatch) -> IngestFut,
    IngestFut: std::future::Future<Output = crate::sync::errors::SyncResult<()>>,
{
    let mut checkpoint = SyncCheckpoint { cursor: start };
    let mut seen_cursors = HashSet::new();
    loop {
        write_rebuild_marker(
            pool,
            local_folder_id,
            &RebuildMarker {
                uidvalidity,
                cursor: checkpoint.cursor.clone(),
            },
        )
        .await?;
        let batch = fetch(checkpoint).await?;
        ensure_page_generation(&batch, uidvalidity)?;
        let next_cursor = batch.next.cursor.clone();
        ingest(batch).await?;
        match next_page_checkpoint(next_cursor, &mut seen_cursors)? {
            Some(next) => checkpoint = next,
            None => return Ok(()),
        }
    }
}

/// IMAP UIDs are mailbox-local. Keep the source projection in place while the
/// exact destination mailbox is fetched, then remove it only after the moved
/// message has landed locally with its new destination UID.
pub(crate) async fn reconcile_exact_imap_workflow_target(
    pool: &SqlitePool,
    app: Option<&AppHandle>,
    state: &AppState,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    target_folder_type: &str,
    target_remote_folder_id: &str,
    target_before: &TargetBefore,
    copies: &[CopiedUid],
    target_uidvalidity_before: u32,
    source_uidvalidity_before: &HashMap<String, u32>,
    action_id: &str,
    completed_payload: &serde_json::Value,
) -> crate::sync::errors::SyncResult<()> {
    let (display_name, email, encrypted_config): (String, String, String) = sqlx::query_as(
        "SELECT display_name, email, config FROM accounts
         WHERE id = ? AND provider = 'imap' AND is_active = 1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| format!("IMAP workflow account lookup failed: {err}"))?;
    let config = crate::commands::accounts::decrypt_account_config(account_id, &encrypted_config)?;
    let provider =
        provider_for_account("imap", &config, &email, stored_body_window_days(pool).await)?;
    let local_folder_id = crate::sync::remote_mutations::ensure_local_workflow_target_folder(
        pool,
        account_id,
        target_folder_type,
        target_remote_folder_id,
    )
    .await?;

    // No regular account filter is involved here: Done must fetch Archive even
    // when the user's ordinary IMAP mode intentionally syncs only Inbox/Aside.
    //
    // `known_new_ids` proves what the move added; `None` across a generation
    // change. `target_snapshot` stays `None` unless a full read was needed.
    let mut target_snapshot = None;
    let landed = landed_copies(refs, copies);
    // COPYUID names the exact copies. It holds only while the folder still has
    // the generation it was issued under.
    let landed = match landed {
        Some((uidvalidity, ids)) => {
            // Only a positive match counts: a cursor the server could not
            // give is no confirmation that the receipt's generation is live.
            let cursor = provider.folder_uid_cursor(target_remote_folder_id).await?;
            let still_valid = receipt_is_current(cursor.as_ref(), uidvalidity);
            still_valid.then_some((uidvalidity, ids))
        }
        None => None,
    };
    let mut exact_targets = None;
    let (current_target_uidvalidity, known_new_ids) = if let Some((validity, pairs)) = landed {
        let ids = pairs.values().cloned().collect::<HashSet<_>>();
        // The receipt matches the live generation, so it stays valid across a
        // rebuild: only `known_new_ids` is a pre-move notion.
        exact_targets = Some(pairs);
        (
            validity,
            (validity == target_uidvalidity_before).then_some(ids),
        )
    } else {
        match target_before {
            TargetBefore::UidNext(uid_next) => {
                match provider
                    .uids_from(target_remote_folder_id, *uid_next)
                    .await?
                {
                    Some((validity, ids)) => (
                        validity,
                        (validity == target_uidvalidity_before).then(|| ids.into_iter().collect()),
                    ),
                    // The server's SEARCH reply cannot be read: UIDs only grow
                    // within a generation, so the snapshot says the same.
                    None => {
                        let snapshot = provider
                            .sync_message_state_snapshot(target_remote_folder_id)
                            .await?
                            .ok_or_else(|| {
                                "IMAP target folder did not provide a UID snapshot".to_string()
                            })?;
                        let validity = snapshot.remote_uidvalidity.ok_or_else(|| {
                            "IMAP target folder did not provide UIDVALIDITY for reconciliation"
                                .to_string()
                        })?;
                        let ids = (validity == target_uidvalidity_before).then(|| {
                            snapshot
                                .states
                                .iter()
                                .filter(|state| {
                                    state
                                        .remote_id
                                        .parse::<u32>()
                                        .is_ok_and(|uid| uid >= *uid_next)
                                })
                                .map(|state| state.remote_id.clone())
                                .collect()
                        });
                        target_snapshot = Some(snapshot);
                        (validity, ids)
                    }
                }
            }
            TargetBefore::Ids(before_ids) => {
                let snapshot = provider
                    .sync_message_state_snapshot(target_remote_folder_id)
                    .await?
                    .ok_or_else(|| {
                        "IMAP target folder did not provide a UID snapshot".to_string()
                    })?;
                let validity = snapshot.remote_uidvalidity.ok_or_else(|| {
                    "IMAP target folder did not provide UIDVALIDITY for reconciliation".to_string()
                })?;
                let ids = proven_new_imap_target_ids(
                    target_uidvalidity_before,
                    validity,
                    before_ids,
                    &snapshot.states,
                );
                target_snapshot = Some(snapshot);
                (validity, ids)
            }
        }
    };

    // Both server observations can agree on a generation the local rows never
    // saw: the folder reset before the first one. The stored generation is the
    // witness, and only a reset recorded together with it makes the rows safe.
    let stored_generation = stored_local_generation(pool, &local_folder_id).await?;
    let local_has_rows = match stored_generation {
        Some(_) => false,
        None => local_folder_has_remote_rows(pool, &local_folder_id).await?,
    };
    let marker = read_rebuild_marker(pool, &local_folder_id).await?;
    let rebuild = needs_rebuild(
        target_uidvalidity_before,
        current_target_uidvalidity,
        stored_generation,
        local_has_rows,
        marker.is_some(),
    );

    let mut reset_threads = HashSet::new();
    let mut rebuilt = false;
    let complete_batch = if rebuild {
        rebuilt = true;
        // An unfinished rebuild of this very generation resumes at its page.
        let start = match marker {
            Some(marker)
                if marker.uidvalidity == current_target_uidvalidity
                    && stored_generation == Some(current_target_uidvalidity) =>
            {
                marker.cursor
            }
            _ => {
                if stored_generation != Some(current_target_uidvalidity) {
                    reset_threads = begin_rebuild(
                        pool,
                        account_id,
                        &local_folder_id,
                        current_target_uidvalidity,
                    )
                    .await?;
                }
                None
            }
        };
        run_rebuild_pages(
            pool,
            &local_folder_id,
            current_target_uidvalidity,
            start,
            |checkpoint| {
                let provider = Arc::clone(&provider);
                let folder = target_remote_folder_id.to_string();
                async move { provider.sync_messages(&folder, checkpoint).await }
            },
            |batch| {
                let (provider_config, email, display_name) = (&config, &email, &display_name);
                let (local_folder_id, folder) = (&local_folder_id, target_remote_folder_id);
                async move {
                    reconcile_remote_message_removals(pool, account_id, &batch.removals).await?;
                    for message in batch.messages {
                        upsert_provider_message(
                            app,
                            pool,
                            "imap",
                            account_id,
                            email,
                            display_name,
                            provider_config,
                            local_folder_id,
                            folder,
                            target_folder_type,
                            &message,
                            Some(&state.events),
                        )
                        .await?;
                    }
                    Ok(())
                }
            },
        )
        .await?;
        let final_snapshot = provider
            .sync_message_state_snapshot(target_remote_folder_id)
            .await?
            .ok_or_else(|| "IMAP target folder did not provide a final UID snapshot".to_string())?;
        if final_snapshot.remote_uidvalidity != Some(current_target_uidvalidity) {
            return Err("IMAP target generation changed during its full rebuild".into());
        }
        target_snapshot = Some(final_snapshot);
        CompleteImapTargetBatch::default()
    } else {
        let batch = fetch_new_imap_target_messages(
            known_new_ids.clone(),
            current_target_uidvalidity,
            |remote_ids| {
                let provider = Arc::clone(&provider);
                let folder = target_remote_folder_id.to_string();
                async move {
                    provider
                        .fetch_messages_by_remote_ids(&folder, &remote_ids)
                        .await
                }
            },
            || {
                let provider = Arc::clone(&provider);
                let folder = target_remote_folder_id.to_string();
                async move {
                    provider
                        .sync_messages(&folder, SyncCheckpoint { cursor: None })
                        .await
                }
            },
        )
        .await?;
        reset_threads = validate_generation_then_reset_imap_target(
            pool,
            account_id,
            &local_folder_id,
            &batch.messages,
            current_target_uidvalidity,
            batch.reset_folder,
        )
        .await?;
        batch
    };
    reconcile_remote_message_removals(pool, account_id, &complete_batch.removals).await?;
    for message in complete_batch.messages {
        upsert_provider_message(
            app,
            pool,
            "imap",
            account_id,
            &email,
            &display_name,
            &config,
            &local_folder_id,
            target_remote_folder_id,
            target_folder_type,
            &message,
            Some(&state.events),
        )
        .await?;
    }
    // Every message above carries this generation; the snapshot below tells
    // these UIDs apart from a later generation's.
    sqlx::query("UPDATE folders SET uidvalidity = ?, updated_at = ? WHERE id = ?")
        .bind(i64::from(current_target_uidvalidity))
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&local_folder_id)
        .execute(pool)
        .await
        .map_err(|err| err.to_string())?;

    let new_target_remote_ids = known_new_ids;
    let snapshot_changes = match target_snapshot {
        Some(snapshot) => {
            reconcile_imap_folder_snapshot(
                pool,
                account_id,
                &local_folder_id,
                target_remote_folder_id,
                &snapshot.states,
                Some(current_target_uidvalidity),
            )
            .await?
        }
        // The regular folder sync reconciles flags and removals later.
        None => Default::default(),
    };
    if rebuilt {
        // Final reconciliation is done: the folder is whole again.
        clear_rebuild_marker(pool, &local_folder_id).await?;
    }
    for affected_thread_id in &reset_threads {
        refresh_provider_thread_projection(pool, affected_thread_id).await?;
    }
    let updated = snapshot_changes
        .flag_threads
        .into_iter()
        .chain(snapshot_changes.relocated_threads)
        .chain(reset_threads)
        .collect::<HashSet<_>>();
    if !updated.is_empty() {
        state
            .events
            .publish(crate::events::bus::AppEvent::ThreadsUpdated(
                updated.into_iter().collect(),
            ));
    }

    let target_result = finalize_persisted_imap_workflow_target_projection(
        pool,
        account_id,
        thread_id,
        refs,
        &local_folder_id,
        new_target_remote_ids.as_ref(),
        exact_targets.as_ref(),
        action_id,
        completed_payload,
    )
    .await;
    let Err(target_error) = target_result else {
        return Ok(());
    };
    if !target_error.contains("IMAP target reconciliation did not find moved message") {
        return Err(target_error.into());
    }

    // Some IMAP servers accept MOVE but do not expose the destination copy in
    // the first reconciliation fetch. Once the original UIDs are definitely
    // absent from every source mailbox, keeping their local Inbox projection is
    // less correct than completing the already accepted operation. A missing
    // snapshot or a still-present source remains an error and is retried.
    if !imap_workflow_sources_are_absent(provider.as_ref(), refs, source_uidvalidity_before).await?
    {
        return Err(target_error.into());
    }
    tracing::warn!(
        action_id,
        thread_id,
        "IMAP move target was not identifiable; completing from verified source absence"
    );
    Ok(finalize_persisted_imap_workflow_without_target_projection(
        pool,
        account_id,
        thread_id,
        refs,
        action_id,
        completed_payload,
    )
    .await?)
}

pub(crate) async fn imap_workflow_sources_are_absent(
    provider: &dyn MailProvider,
    refs: &[MessageRef],
    expected_generations: &HashMap<String, u32>,
) -> crate::sync::errors::SyncResult<bool> {
    let mut refs_by_folder: HashMap<&str, HashSet<&str>> = HashMap::new();
    for message in refs {
        let source_folder = message
            .source_folder
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                format!(
                    "IMAP source folder is missing for message {}",
                    message.remote_id
                )
            })?;
        refs_by_folder
            .entry(source_folder)
            .or_default()
            .insert(message.remote_id.as_str());
    }

    for (source_folder, remote_ids) in refs_by_folder {
        let snapshot = provider
            .sync_message_state_snapshot(source_folder)
            .await?
            .ok_or_else(|| {
                format!("IMAP source folder `{source_folder}` did not provide a UID snapshot")
            })?;
        let current_generation = snapshot.remote_uidvalidity.ok_or_else(|| {
            format!("IMAP source folder `{source_folder}` did not provide UIDVALIDITY")
        })?;
        if expected_generations.get(source_folder) != Some(&current_generation) {
            return Err(format!(
                "IMAP source folder `{source_folder}` changed UIDVALIDITY; refusing ambiguous move completion"
            )
            .into());
        }
        if snapshot
            .states
            .iter()
            .any(|state| remote_ids.contains(state.remote_id.as_str()))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(crate) async fn validate_generation_then_reset_imap_target(
    pool: &SqlitePool,
    account_id: &str,
    local_folder_id: &str,
    messages: &[MessageEnvelope],
    current_uidvalidity: u32,
    should_reset: bool,
) -> Result<HashSet<String>, String> {
    if messages
        .iter()
        .any(|message| message.remote_uidvalidity != Some(current_uidvalidity))
    {
        return Err(
            "IMAP target generation changed while its messages were being reconciled".to_string(),
        );
    }
    if should_reset {
        reset_local_provider_folder(pool, account_id, local_folder_id).await
    } else {
        Ok(HashSet::new())
    }
}

#[derive(Default)]
pub(crate) struct CompleteImapTargetBatch {
    pub(crate) messages: Vec<MessageEnvelope>,
    pub(crate) removals: Vec<RemoteMessageRemoval>,
    pub(crate) reset_folder: bool,
}

impl From<SyncBatch> for CompleteImapTargetBatch {
    fn from(batch: SyncBatch) -> Self {
        Self {
            messages: batch.messages,
            removals: batch.removals,
            reset_folder: batch.reset_folder,
        }
    }
}

/// The messages a move added to its target folder, and only those.
///
/// A move into a folder of a thousand messages used to refetch the folder's
/// initial window from scratch. With both snapshots in the same generation
/// the new UIDs are known; the folder sync is the fallback when they are not,
/// or when the provider cannot fetch single messages.
pub(crate) async fn fetch_new_imap_target_messages<Targeted, TargetedFut, Full, FullFut>(
    new_remote_ids: Option<HashSet<String>>,
    expected_uidvalidity: u32,
    targeted: Targeted,
    full: Full,
) -> crate::sync::errors::SyncResult<CompleteImapTargetBatch>
where
    Targeted: FnOnce(Vec<String>) -> TargetedFut,
    TargetedFut: std::future::Future<Output = crate::sync::errors::SyncResult<Option<SyncBatch>>>,
    Full: FnOnce() -> FullFut,
    FullFut: std::future::Future<Output = crate::sync::errors::SyncResult<SyncBatch>>,
{
    let Some(new_remote_ids) = new_remote_ids else {
        return full().await.map(Into::into);
    };
    if new_remote_ids.is_empty() {
        return Ok(CompleteImapTargetBatch {
            messages: Vec::new(),
            removals: Vec::new(),
            reset_folder: false,
        });
    }
    let mut remote_ids: Vec<String> = new_remote_ids.into_iter().collect();
    remote_ids.sort();
    match targeted(remote_ids).await? {
        Some(batch) if batch.remote_uidvalidity == Some(expected_uidvalidity) => Ok(batch.into()),
        Some(_) => Err("IMAP target generation changed during its targeted fetch".into()),
        None => full().await.map(Into::into),
    }
}

pub(crate) fn proven_new_imap_target_ids(
    before_uidvalidity: u32,
    current_uidvalidity: u32,
    before_remote_ids: &[String],
    current_states: &[crate::providers::traits::RemoteMessageState],
) -> Option<HashSet<String>> {
    if before_uidvalidity != current_uidvalidity {
        return None;
    }
    let before = before_remote_ids.iter().collect::<HashSet<_>>();
    Some(
        current_states
            .iter()
            .filter(|state| !before.contains(&state.remote_id))
            .map(|state| state.remote_id.clone())
            .collect(),
    )
}

pub(crate) async fn verify_imap_workflow_target_projection(
    pool: &SqlitePool,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    local_target_folder_id: &str,
    eligible_target_remote_ids: Option<&HashSet<String>>,
    exact_targets: Option<&ExactTargets>,
) -> Result<Vec<(String, String)>, String> {
    let mut replacements = Vec::new();
    let mut matched_target_ids = HashSet::new();
    let mut all_eligible_target_ids = HashSet::new();
    for message in refs {
        let Some(source) = message.source_folder.as_deref() else {
            return Err("IMAP workflow source folder is missing".to_string());
        };
        let identity = sqlx::query_as::<
            _,
            (
                Option<String>,
                Option<String>,
                String,
                String,
                Option<i64>,
                String,
            ),
        >(
            "SELECT m.message_id_header, m.subject, m.from_address, m.date, m.raw_size, m.id
             FROM messages m
             JOIN folders f ON f.id = m.folder_id
             WHERE m.account_id = ? AND m.remote_id = ? AND (
               LOWER(TRIM(COALESCE(f.remote_id, ''))) = LOWER(TRIM(?))
               OR LOWER(TRIM(f.full_path)) = LOWER(TRIM(?))
             )
             LIMIT 1",
        )
        .bind(account_id)
        .bind(&message.remote_id)
        .bind(source)
        .bind(source)
        .fetch_optional(pool)
        .await
        .map_err(|err| err.to_string())?
        .ok_or_else(|| format!("IMAP workflow source {} disappeared", message.remote_id))?;

        // COPYUID named this message's own copy: no guessing among look-alikes.
        if let Some(target_uid) =
            exact_targets.and_then(|exact| exact.get(&exact_key(source, &message.remote_id)))
        {
            let target_id: Option<String> = sqlx::query_scalar(
                "SELECT id FROM messages
                 WHERE account_id = ? AND folder_id = ? AND thread_id = ? AND remote_id = ?
                 LIMIT 1",
            )
            .bind(account_id)
            .bind(local_target_folder_id)
            .bind(thread_id)
            .bind(target_uid)
            .fetch_optional(pool)
            .await
            .map_err(|err| err.to_string())?;
            let Some(target_id) = target_id else {
                return Err(format!(
                    "IMAP target reconciliation did not find moved message {}",
                    message.remote_id
                ));
            };
            all_eligible_target_ids.insert(target_id.clone());
            replacements.push((identity.5, target_id.clone()));
            if !matched_target_ids.insert(target_id) {
                return Err(
                    "IMAP target reconciliation reused one copy for multiple messages".into(),
                );
            }
            continue;
        }

        let real_message_id = identity
            .0
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .filter(|value| !is_synthetic_imap_message_id(value));
        let target_candidates: Vec<(String, String)> = match real_message_id {
            Some(message_id) => sqlx::query_as(
                "SELECT id, remote_id FROM messages
                 WHERE account_id = ? AND folder_id = ? AND thread_id = ?
                   AND LOWER(TRIM(COALESCE(message_id_header, ''))) = LOWER(TRIM(?))
                   AND remote_id IS NOT NULL
                 ORDER BY updated_at DESC",
            )
            .bind(account_id)
            .bind(local_target_folder_id)
            .bind(thread_id)
            .bind(message_id)
            .fetch_all(pool)
            .await
            .map_err(|err| err.to_string())?,
            None => sqlx::query_as(
                "SELECT id, remote_id FROM messages
                 WHERE account_id = ? AND folder_id = ? AND thread_id = ?
                   AND COALESCE(subject, '') = COALESCE(?, '')
                   AND LOWER(TRIM(from_address)) = LOWER(TRIM(?))
                   AND date = ?
                   AND COALESCE(raw_size, -1) = COALESCE(?, -1)
                   AND remote_id IS NOT NULL
                 ORDER BY updated_at DESC",
            )
            .bind(account_id)
            .bind(local_target_folder_id)
            .bind(thread_id)
            .bind(&identity.1)
            .bind(&identity.2)
            .bind(&identity.3)
            .bind(identity.4)
            .fetch_all(pool)
            .await
            .map_err(|err| err.to_string())?,
        };
        let eligible_candidates = target_candidates
            .into_iter()
            .filter(|(_, remote_id)| {
                eligible_target_remote_ids.is_none_or(|remote_ids| remote_ids.contains(remote_id))
            })
            .collect::<Vec<_>>();
        // Without COPYUID each source needs exactly one candidate; look-alike
        // copies are never told apart by age.
        if eligible_candidates.len() > 1 {
            return Err(format!(
                "IMAP target reconciliation did not find moved message {} unambiguously",
                message.remote_id
            ));
        }
        all_eligible_target_ids.extend(
            eligible_candidates
                .iter()
                .map(|(candidate_id, _)| candidate_id.clone()),
        );
        let Some(target_id) = eligible_candidates
            .into_iter()
            .find(|(candidate_id, _)| !matched_target_ids.contains(candidate_id))
            .map(|(candidate_id, _)| candidate_id)
        else {
            return Err(format!(
                "IMAP target reconciliation did not find moved message {}",
                message.remote_id
            ));
        };
        replacements.push((identity.5, target_id.clone()));
        if !matched_target_ids.insert(target_id) {
            return Err("IMAP target reconciliation reused one copy for multiple messages".into());
        }
    }

    // Across a UIDVALIDITY reset there is no set-difference proof. Only a
    // complete, unambiguous one-to-one identity match is safe: an extra
    // preexisting duplicate must keep the source projection intact.
    // With a proven set, more candidates than moved messages means a second
    // copy (another client filed it too): remapping Undo would be a guess.
    if eligible_target_remote_ids.is_some() && all_eligible_target_ids.len() > refs.len() {
        return Err(format!(
            "IMAP target reconciliation did not find moved message {} unambiguously",
            refs.first()
                .map_or("", |message| message.remote_id.as_str())
        ));
    }
    if eligible_target_remote_ids.is_none() && all_eligible_target_ids.len() != refs.len() {
        return Err(
            "IMAP target reconciliation is ambiguous after UIDVALIDITY changed".to_string(),
        );
    }

    Ok(replacements)
}

#[cfg(test)]
pub(crate) async fn finalize_imap_workflow_target_projection(
    pool: &SqlitePool,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    local_target_folder_id: &str,
    new_target_remote_ids: &HashSet<String>,
) -> Result<(), String> {
    verify_imap_workflow_target_projection(
        pool,
        account_id,
        thread_id,
        refs,
        local_target_folder_id,
        Some(new_target_remote_ids),
        None,
    )
    .await?;
    delete_completed_imap_workflow_sources(pool, account_id, refs).await?;
    refresh_provider_thread_projection(pool, thread_id).await?;
    Ok(())
}

#[cfg(test)]
pub(crate) async fn finalize_imap_workflow_target_after_uidvalidity_change(
    pool: &SqlitePool,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    local_target_folder_id: &str,
) -> Result<(), String> {
    verify_imap_workflow_target_projection(
        pool,
        account_id,
        thread_id,
        refs,
        local_target_folder_id,
        None,
        None,
    )
    .await?;
    delete_completed_imap_workflow_sources(pool, account_id, refs).await?;
    refresh_provider_thread_projection(pool, thread_id).await?;
    Ok(())
}

pub(crate) async fn finalize_persisted_imap_workflow_target_projection(
    pool: &SqlitePool,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    local_target_folder_id: &str,
    eligible_target_remote_ids: Option<&HashSet<String>>,
    exact_targets: Option<&ExactTargets>,
    action_id: &str,
    completed_payload: &serde_json::Value,
) -> Result<(), String> {
    if persisted_imap_projection_is_completed(pool, action_id).await? {
        refresh_provider_thread_projection(pool, thread_id).await?;
        return Ok(());
    }

    let replacements = verify_imap_workflow_target_projection(
        pool,
        account_id,
        thread_id,
        refs,
        local_target_folder_id,
        eligible_target_remote_ids,
        exact_targets,
    )
    .await?;

    persist_completed_imap_workflow_projection_with_replacements(
        pool,
        account_id,
        thread_id,
        refs,
        action_id,
        completed_payload,
        &replacements,
    )
    .await
}

pub(crate) async fn finalize_persisted_imap_workflow_without_target_projection(
    pool: &SqlitePool,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    action_id: &str,
    completed_payload: &serde_json::Value,
) -> Result<(), String> {
    if persisted_imap_projection_is_completed(pool, action_id).await? {
        refresh_provider_thread_projection(pool, thread_id).await?;
        return Ok(());
    }
    persist_completed_imap_workflow_projection(
        pool,
        account_id,
        thread_id,
        refs,
        action_id,
        completed_payload,
    )
    .await
}

pub(crate) async fn persisted_imap_projection_is_completed(
    pool: &SqlitePool,
    action_id: &str,
) -> Result<bool, String> {
    // Deleting the source projection and recording this bit happen in one
    // transaction below. A process that dies after commit but before the queue
    // row is removed therefore resumes without requiring the deleted source
    // copy to prove the move a second time.
    let stored_payload: Option<String> = sqlx::query_scalar(
        "SELECT payload FROM sync_queue WHERE id = ? AND status = 'sending' LIMIT 1",
    )
    .bind(action_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| err.to_string())?;
    let stored_payload = stored_payload
        .ok_or_else(|| "workflow move queue row disappeared during finalize".to_string())?;
    Ok(serde_json::from_str::<serde_json::Value>(&stored_payload)
        .map_err(|err| format!("decode persisted workflow move: {err}"))?
        .get("projection_completed")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false))
}

pub(crate) async fn persist_completed_imap_workflow_projection(
    pool: &SqlitePool,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    action_id: &str,
    completed_payload: &serde_json::Value,
) -> Result<(), String> {
    persist_completed_imap_workflow_projection_with_replacements(
        pool,
        account_id,
        thread_id,
        refs,
        action_id,
        completed_payload,
        &[],
    )
    .await
}

async fn persist_completed_imap_workflow_projection_with_replacements(
    pool: &SqlitePool,
    account_id: &str,
    thread_id: &str,
    refs: &[MessageRef],
    action_id: &str,
    completed_payload: &serde_json::Value,
    replacements: &[(String, String)],
) -> Result<(), String> {
    let mut projection_payload = completed_payload.clone();
    set_workflow_payload_field(&mut projection_payload, "projection_completed", true.into())?;
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    for (source, target) in replacements {
        satchel_core::mail_actions::undo::remap_message_in_transaction(&mut tx, source, target)
            .await?;
        carry_cached_attachments(&mut tx, source, target).await?;
    }
    let deleted =
        delete_completed_imap_workflow_sources_in_transaction(&mut tx, account_id, refs).await?;
    if deleted != refs.len() as u64 {
        return Err(format!(
            "IMAP workflow finalize deleted {deleted} of {} source messages",
            refs.len()
        ));
    }
    let updated = sqlx::query(
        "UPDATE sync_queue SET payload = ?, updated_at_ms = ?
         WHERE id = ? AND status = 'sending'",
    )
    .bind(projection_payload.to_string())
    .bind(chrono::Utc::now().timestamp_millis())
    .bind(action_id)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?
    .rows_affected();
    if updated != 1 {
        return Err("workflow move queue row disappeared during finalize".into());
    }
    tx.commit().await.map_err(|err| err.to_string())?;
    refresh_provider_thread_projection(pool, thread_id).await?;
    Ok(())
}

pub(crate) fn is_synthetic_imap_message_id(value: &str) -> bool {
    let normalized = value.trim().to_ascii_lowercase();
    normalized.ends_with("@imap.satchel.local>") || normalized.ends_with("@imap.flowmail.local>")
}

#[cfg(test)]
pub(crate) async fn delete_completed_imap_workflow_sources(
    pool: &SqlitePool,
    account_id: &str,
    refs: &[MessageRef],
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    delete_completed_imap_workflow_sources_in_transaction(&mut tx, account_id, refs).await?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(())
}

pub(crate) async fn delete_completed_imap_workflow_sources_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    account_id: &str,
    refs: &[MessageRef],
) -> Result<u64, String> {
    let mut deleted = 0_u64;
    for message in refs {
        let Some(source) = message.source_folder.as_deref() else {
            continue;
        };
        sqlx::query(
            "DELETE FROM attachments WHERE message_id IN (
               SELECT m.id FROM messages m
               JOIN folders f ON f.id = m.folder_id
               WHERE m.account_id = ? AND m.remote_id = ?
                 AND (
                   LOWER(TRIM(COALESCE(f.remote_id, ''))) = LOWER(TRIM(?))
                   OR LOWER(TRIM(f.full_path)) = LOWER(TRIM(?))
                 )
             )",
        )
        .bind(account_id)
        .bind(&message.remote_id)
        .bind(source)
        .bind(source)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
        deleted += sqlx::query(
            "DELETE FROM messages
             WHERE account_id = ? AND remote_id = ? AND folder_id IN (
               SELECT id FROM folders WHERE account_id = ? AND (
                 LOWER(TRIM(COALESCE(remote_id, ''))) = LOWER(TRIM(?))
                 OR LOWER(TRIM(full_path)) = LOWER(TRIM(?))
               )
             )",
        )
        .bind(account_id)
        .bind(&message.remote_id)
        .bind(account_id)
        .bind(source)
        .bind(source)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?
        .rows_affected();
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use super::refresh_provider_thread_projection;
    use super::{
        clear_rebuild_marker, exact_key, fetch_new_imap_target_messages, landed_copies,
        needs_rebuild, next_page_checkpoint, proven_new_imap_target_ids, read_rebuild_marker,
        receipt_is_current, reset_local_provider_folder, run_rebuild_pages,
        source_generations_match, validate_generation_then_reset_imap_target,
    };
    use crate::providers::traits::{
        CopiedUid, MessageEnvelope, MessageRef, RemoteMessageState, SyncBatch, SyncCheckpoint,
    };
    use sqlx::sqlite::SqlitePoolOptions;
    use sqlx::SqlitePool;
    use std::collections::{HashMap, HashSet};

    /// A minimal envelope; each test sets only the fields it cares about.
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

    #[test]
    fn imap_target_uid_difference_is_scoped_to_uidvalidity_generation() {
        let states = vec![
            RemoteMessageState {
                remote_id: "808".into(),
                is_read: None,
                is_starred: None,
                workflow_marker: None,
            },
            RemoteMessageState {
                remote_id: "909".into(),
                is_read: None,
                is_starred: None,
                workflow_marker: None,
            },
        ];
        assert_eq!(
            proven_new_imap_target_ids(11, 11, &["808".into()], &states),
            Some(HashSet::from(["909".into()]))
        );
        assert_eq!(
            proven_new_imap_target_ids(11, 22, &["808".into()], &states),
            None,
            "the same numeric UIDs cannot be compared across generations"
        );
    }

    #[test]
    fn target_before_prefers_uidnext_and_reads_rows_queued_with_a_uid_list() {
        use super::TargetBefore;
        assert_eq!(
            TargetBefore::from_payload(Some(vec!["1".into()]), Some(9)),
            Some(TargetBefore::UidNext(9))
        );
        assert_eq!(
            TargetBefore::from_payload(Some(vec!["1".into()]), None),
            Some(TargetBefore::Ids(vec!["1".into()]))
        );
        assert_eq!(TargetBefore::from_payload(None, None), None);
        let old: crate::sync::remote_mutations::RemoteMutationPayload =
            serde_json::from_value(serde_json::json!({
                "kind": "workflow_move", "workflow_thread_id": "t",
                "source_folder_type": "inbox", "target_folder_type": "archive",
                "refs": [], "target_remote_folder_id": "Archive",
                "target_remote_ids_before": ["5"], "target_uidvalidity_before": 3
            }))
            .expect("pre-UIDNEXT payload still decodes");
        assert!(matches!(
            old,
            crate::sync::remote_mutations::RemoteMutationPayload::WorkflowMove {
                target_uidnext_before: None,
                ..
            }
        ));
    }

    #[test]
    fn stale_blocked_move_generation_is_rejected_before_execution() {
        let refs = vec![MessageRef {
            remote_id: "42".into(),
            source_folder: Some("INBOX".into()),
            source_uidvalidity: Some(11),
        }];
        let expected = HashMap::from([(String::from("INBOX"), 11)]);
        assert!(source_generations_match(
            &refs,
            &expected,
            &HashMap::from([(String::from("INBOX"), 11)])
        ));
        assert!(!source_generations_match(
            &refs,
            &expected,
            &HashMap::from([(String::from("INBOX"), 22)])
        ));
        assert!(!source_generations_match(
            &[MessageRef {
                source_uidvalidity: None,
                ..refs[0].clone()
            }],
            &expected,
            &HashMap::from([(String::from("INBOX"), 11)])
        ));
    }

    /// What the provider was asked for: `Some(uids)` for a targeted fetch,
    /// `None` for a folder sync from an empty cursor.
    type Requests = std::sync::Arc<std::sync::Mutex<Vec<Option<Vec<String>>>>>;

    fn batch_of(uids: &[String], uidvalidity: u32) -> SyncBatch {
        SyncBatch {
            flag_updates: Vec::new(),
            messages: uids.iter().map(|uid| envelope(uid)).collect(),
            removals: Vec::new(),
            remote_uidvalidity: Some(uidvalidity),
            reset_folder: false,
            snapshot_required: false,
            interruption: None,
            next: SyncCheckpoint { cursor: None },
        }
    }

    async fn run_target_fetch(
        before: &[String],
        after: &[String],
        served_uidvalidity: u32,
    ) -> (
        crate::sync::errors::SyncResult<super::CompleteImapTargetBatch>,
        Vec<Option<Vec<String>>>,
    ) {
        let states = after
            .iter()
            .map(|uid| crate::providers::traits::RemoteMessageState {
                remote_id: uid.clone(),
                is_read: None,
                is_starred: None,
                workflow_marker: None,
            })
            .collect::<Vec<_>>();
        let requests: Requests = Default::default();
        let (targeted_log, full_log) = (requests.clone(), requests.clone());
        let result = fetch_new_imap_target_messages(
            proven_new_imap_target_ids(7, 7, before, &states),
            7,
            |uids: Vec<String>| async move {
                targeted_log.lock().unwrap().push(Some(uids.clone()));
                Ok(Some(batch_of(&uids, served_uidvalidity)))
            },
            || async move {
                full_log.lock().unwrap().push(None);
                Ok(batch_of(&[], 7))
            },
        )
        .await;
        let log = requests.lock().unwrap().clone();
        (result, log)
    }

    #[tokio::test]
    async fn a_workflow_move_fetches_only_the_new_target_uids() {
        let known: Vec<String> = (1..=1000).map(|uid| uid.to_string()).collect();
        let mut after = known.clone();
        after.push("1001".into());

        let (batch, requests) = run_target_fetch(&known, &after, 7).await;

        assert_eq!(requests, [Some(vec!["1001".to_string()])]);
        let batch = batch.expect("targeted fetch");
        assert_eq!(batch.messages.len(), 1);
        assert!(!batch.reset_folder);
    }

    #[tokio::test]
    async fn a_workflow_move_without_new_uids_fetches_nothing() {
        let known: Vec<String> = (1..=10).map(|uid| uid.to_string()).collect();

        let (batch, requests) = run_target_fetch(&known, &known, 7).await;

        assert!(requests.is_empty(), "{requests:?}");
        assert!(batch.expect("no fetch").messages.is_empty());
    }

    #[tokio::test]
    async fn a_generation_change_between_snapshot_and_fetch_is_refused() {
        let (batch, _) = run_target_fetch(&["1".into()], &["1".into(), "2".into()], 8).await;

        assert!(batch.is_err());
    }

    #[tokio::test]
    async fn unprovable_new_uids_fall_back_to_the_folder_sync() {
        let requests: Requests = Default::default();
        let full_log = requests.clone();

        fetch_new_imap_target_messages(
            None,
            7,
            |_uids: Vec<String>| async { Ok(None) },
            || async move {
                full_log.lock().unwrap().push(None);
                Ok(batch_of(&[], 7))
            },
        )
        .await
        .expect("fallback");

        assert_eq!(*requests.lock().unwrap(), [None]);
    }

    #[test]
    fn a_rebuild_asks_for_pages_until_the_backfill_is_done() {
        let pending = serde_json::json!({
            "backfill_remaining_messages": 1, "backfill_total_messages": 101
        })
        .to_string();
        let done = serde_json::json!({
            "backfill_remaining_messages": 0, "backfill_total_messages": 101
        })
        .to_string();
        let mut seen = HashSet::new();
        let next = next_page_checkpoint(Some(pending.clone()), &mut seen).unwrap();
        assert_eq!(
            next.and_then(|checkpoint| checkpoint.cursor),
            Some(pending.clone())
        );
        assert!(next_page_checkpoint(Some(done), &mut seen)
            .unwrap()
            .is_none());
        assert!(next_page_checkpoint(None, &mut seen).unwrap().is_none());
        // The same pending cursor twice is a server that makes no progress.
        assert!(next_page_checkpoint(Some(pending), &mut seen).is_err());
    }

    #[test]
    fn local_rows_from_another_generation_force_a_rebuild() {
        // The server reset before both observations: they agree with each
        // other, only the stored local generation tells.
        assert!(needs_rebuild(9, 9, Some(7), true, false));
        assert!(needs_rebuild(9, 9, None, true, false));
        assert!(!needs_rebuild(9, 9, Some(9), true, false));
        assert!(!needs_rebuild(9, 9, None, false, false));
        assert!(needs_rebuild(9, 10, Some(10), false, false));
        // An unfinished rebuild of this generation is never skipped.
        assert!(needs_rebuild(9, 9, Some(9), false, true));
    }

    #[test]
    fn copyuid_names_the_landed_copies_only_when_it_covers_every_ref() {
        let refs = vec![
            MessageRef {
                remote_id: "7".into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: Some(1),
            },
            MessageRef {
                remote_id: "9".into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: Some(1),
            },
        ];
        let copy = |source: &str, target: &str, validity| CopiedUid {
            source_folder: "INBOX".into(),
            source_uid: source.into(),
            target_uid: target.into(),
            target_uidvalidity: validity,
        };
        let (validity, pairs) =
            landed_copies(&refs, &[copy("7", "304", 5), copy("9", "319", 5)]).unwrap();
        assert_eq!(validity, 5);
        assert_eq!(pairs[&exact_key("INBOX", "7")], "304");
        assert_eq!(pairs[&exact_key("inbox", "9")], "319");
        // One destination UID cannot stand for two sources.
        assert!(landed_copies(&refs, &[copy("7", "304", 5), copy("9", "304", 5)]).is_none());
        assert!(landed_copies(&refs, &[copy("7", "304", 5)]).is_none());
        assert!(landed_copies(&refs, &[copy("7", "304", 5), copy("9", "319", 6)]).is_none());
        assert!(landed_copies(&refs, &[]).is_none());
    }

    #[tokio::test]
    async fn uidvalidity_reset_removes_stale_rows_and_repairs_shared_thread_projection() {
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
             VALUES ('sent', 'account', 'Sent', 'Sent', 'sent', 'Sent', '2026-01-01', '2026-01-01')",
            "INSERT INTO threads
             (id, account_id, subject, snippet, last_message_date, created_at, updated_at)
             VALUES ('thread', 'account', 'stale', 'stale', '2026-12-01', '2026-01-01', '2026-01-01')",
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, remote_id, from_address, to_addresses, subject, snippet, date, created_at, updated_at)
             VALUES ('inbox-message', 'account', 'inbox', 'thread', '1', 'old@example.com', '[]', 'stale', 'stale', '2026-12-01', '2026-01-01', '2026-01-01')",
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, to_addresses, subject, snippet, date, created_at, updated_at)
             VALUES ('sent-message', 'account', 'sent', 'thread', 'me@example.com', '[]', 'kept', 'kept body', '2026-01-02', '2026-01-01', '2026-01-01')",
            "INSERT INTO threads
             (id, account_id, subject, snippet, last_message_date, created_at, updated_at)
             VALUES ('orphan', 'account', 'orphan', 'orphan', '2026-01-03', '2026-01-01', '2026-01-01')",
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, remote_id, from_address, to_addresses, subject, snippet, date, created_at, updated_at)
             VALUES ('orphan-message', 'account', 'inbox', 'orphan', '2', 'old@example.com', '[]', 'orphan', 'orphan', '2026-01-03', '2026-01-01', '2026-01-01')",
            "INSERT INTO tags (id, name) VALUES ('tag', 'Tag')",
            "INSERT INTO thread_tags (thread_id, tag_id) VALUES ('orphan', 'tag')",
            "INSERT INTO workflow_events
             (id, thread_id, from_state, to_state, reason, created_at)
             VALUES ('event', 'orphan', 'inbox', 'done', 'test', '2026-01-01')",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("seed");
        }

        let before_mismatch: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("message count before mismatch");
        for invalid_uidvalidity in [Some(11), None] {
            let mut wrong_generation = envelope("999");
            wrong_generation.remote_uidvalidity = invalid_uidvalidity;
            validate_generation_then_reset_imap_target(
                &pool,
                "account",
                "inbox",
                &[wrong_generation],
                22,
                true,
            )
            .await
            .expect_err("unproven fetch must abort before reset");
        }
        let after_mismatch: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("message count after mismatch");
        assert_eq!(after_mismatch, before_mismatch);

        let reset_threads = reset_local_provider_folder(&pool, "account", "inbox")
            .await
            .expect("reset");
        for thread_id in reset_threads {
            refresh_provider_thread_projection(&pool, &thread_id)
                .await
                .expect("projection cleanup");
        }
        let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .expect("remaining");
        assert_eq!(remaining, 1);
        let projection: (String, String) =
            sqlx::query_as("SELECT subject, snippet FROM threads WHERE id = 'thread'")
                .fetch_one(&pool)
                .await
                .expect("projection");
        assert_eq!(projection, ("kept".to_string(), "kept body".to_string()));
        let orphan_exists: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM threads WHERE id = 'orphan'")
                .fetch_one(&pool)
                .await
                .expect("orphan count");
        assert_eq!(orphan_exists, 0);
    }

    fn envelope_at(uid: &str, uidvalidity: u32) -> MessageEnvelope {
        let mut envelope = envelope(uid);
        envelope.remote_uidvalidity = Some(uidvalidity);
        envelope
    }

    fn page(uids: &[&str], uidvalidity: u32, next: Option<&str>) -> SyncBatch {
        SyncBatch {
            flag_updates: Vec::new(),
            messages: uids
                .iter()
                .map(|uid| envelope_at(uid, uidvalidity))
                .collect(),
            removals: Vec::new(),
            remote_uidvalidity: Some(uidvalidity),
            reset_folder: false,
            snapshot_required: false,
            interruption: None,
            next: SyncCheckpoint {
                cursor: next.map(str::to_string),
            },
        }
    }

    async fn marker_pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE app_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    /// The reviewer's scenario: the process dies after page 1.
    #[tokio::test]
    async fn an_interrupted_rebuild_resumes_at_the_page_it_stopped_on() {
        let pool = marker_pool().await;
        let pending = |n: u32| {
            serde_json::json!({"backfill_remaining_messages": n, "backfill_total_messages": 9})
                .to_string()
        };
        let ingested = std::sync::Mutex::new(Vec::<String>::new());

        // The process dies when page 2 is requested.
        let first = run_rebuild_pages(
            &pool,
            "archive",
            9,
            None,
            |checkpoint| {
                let result = match checkpoint.cursor.as_deref() {
                    None => Ok(page(&["1", "2"], 9, Some(&pending(3)))),
                    Some(_) => Err("process died".to_string().into()),
                };
                async move { result }
            },
            |batch| {
                ingested
                    .lock()
                    .unwrap()
                    .extend(batch.messages.iter().map(|m| m.remote_id.clone()));
                async { Ok(()) }
            },
        )
        .await;
        assert!(first.is_err());
        assert_eq!(*ingested.lock().unwrap(), ["1", "2"]);
        // Page 1 is in and the marker names page 2.
        let marker = read_rebuild_marker(&pool, "archive")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(marker.uidvalidity, 9);
        assert!(
            marker.cursor.is_some(),
            "the retry must not start at page 1"
        );

        let fetched = std::sync::Mutex::new(Vec::<Option<String>>::new());
        run_rebuild_pages(
            &pool,
            "archive",
            9,
            marker.cursor.clone(),
            |checkpoint| {
                fetched.lock().unwrap().push(checkpoint.cursor.clone());
                async move { Ok(page(&["3", "4"], 9, None)) }
            },
            |_| async { Ok(()) },
        )
        .await
        .unwrap();
        assert_eq!(*fetched.lock().unwrap(), vec![marker.cursor]);
        clear_rebuild_marker(&pool, "archive").await.unwrap();
        assert!(read_rebuild_marker(&pool, "archive")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn a_page_from_another_generation_stops_the_rebuild_and_keeps_the_marker() {
        let pool = marker_pool().await;
        let result = run_rebuild_pages(
            &pool,
            "archive",
            9,
            None,
            |_| async { Ok(page(&["1"], 10, None)) },
            |_| async { Ok(()) },
        )
        .await;
        assert!(result.is_err());
        assert!(read_rebuild_marker(&pool, "archive")
            .await
            .unwrap()
            .is_some());
    }

    #[test]
    fn a_cursor_without_uidnext_still_names_the_generation_and_a_missing_one_confirms_nothing() {
        use crate::providers::traits::FolderUidCursor;
        let no_uidnext = FolderUidCursor {
            uidvalidity: 9,
            uid_next: None,
        };
        assert!(receipt_is_current(Some(&no_uidnext), 9));
        assert!(!receipt_is_current(Some(&no_uidnext), 8));
        assert!(
            !receipt_is_current(None, 9),
            "None must not authorize a reset"
        );
    }
}
