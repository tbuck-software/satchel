//! Push and pull of Done/Snooze markers (see `workflow::remote_marker`).
//!
//! Push: a workflow transition queues the thread's copies under one
//! `workflow_marker` mutation, inside the transition's transaction and before
//! its moves, so the keyword is on the source copy when MOVE carries it
//! along. Threads with the same marker share one unsent row, so archiving 300
//! threads is a few provider sessions, not 300. A newer marker for a thread
//! takes it out of the unsent row it was in; Done plus its Undo inside the
//! Undo window never reaches the server.
//!
//! Queue lookups are done by SQLite over the payload (`json_each`), so the
//! cost of queueing one thread does not grow with the threads already
//! waiting, and a batch ([`enqueue_workflow_markers_in_transaction`]) writes
//! each row once.
//!
//! Marker writes are best effort. A server that refuses them never blocks
//! the account's queue: the folder counts as refused and the row settles.
//! `threads.remote_workflow_marker` records only what the server accepted.
//!
//! Pull: sync stores what the server reports per copy
//! (`messages.remote_workflow_marker`, `NULL` = no marker) and calls
//! [`reconcile_remote_workflow_markers`] for threads whose copies changed or
//! were observed again after a confirmed write.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::{Executor, Sqlite, SqlitePool, Transaction};

use crate::providers::traits::{
    KeywordSupport, MarkerTarget, MessageRef, WorkflowMarkerReport, WorkflowMarkerWrite,
};
use crate::sync::queue::{QueuedAction, SyncQueue};
use crate::sync::remote_mutations::{
    remote_move_thread_id_from_json, stable_queue_id, RemoteMutationPayload,
    ACTION_REMOTE_MUTATION, QUEUED_MOVE_THREAD_ID,
};
use crate::workflow::remote_marker::{
    pull_decision, same_on_server, thread_marker, MarkerCopy, PullDecision, Snooze, WorkflowMarker,
};
use crate::workflow::states::WorkflowState;

/// `account_workflow_sync.mode` once INBOX accepted Satchel's keywords.
pub const MODE_SERVER: &str = "server";
/// `account_workflow_sync.mode` when the server cannot store them.
pub const MODE_LOCAL_ONLY: &str = "local_only";
/// INBOX's PERMANENTFLAGS lack `\*`. A later snapshot that shows `\*` lifts it.
pub const REASON_NO_CUSTOM_KEYWORDS: &str = "no_custom_keywords";
/// The account is on Gmail's IMAP host, where keywords become Gmail labels.
pub const REASON_GMAIL_IMAP: &str = "gmail_imap";
/// INBOX answered a keyword STORE with a definite `NO` or `BAD`. Not
/// permanent: it holds for [`STORE_REFUSED_RETRY_AFTER`] and until the app
/// restarts, then the next push tries again, and an accepted INBOX store
/// lifts it.
pub const REASON_STORE_REFUSED: &str = "store_refused";
/// How long a refused STORE keeps the account local-only.
pub const STORE_REFUSED_RETRY_AFTER: chrono::Duration = chrono::Duration::hours(6);

/// Threads per unsent marker row; keeps one payload and one STORE bounded.
const THREADS_PER_ROW: usize = 100;

/// When this process started: a refused STORE recorded before it is retried.
fn process_started() -> &'static str {
    static STARTED: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    STARTED.get_or_init(|| chrono::Utc::now().to_rfc3339())
}

/// One thread's share of a `workflow_marker` mutation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkedThread {
    pub thread_id: String,
    pub refs: Vec<MessageRef>,
    /// Compare-and-clear: the marker this device last saw. The write only
    /// goes ahead while the thread's recorded marker and its copies on the
    /// server still show exactly this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<WorkflowMarker>,
}

impl MarkedThread {
    fn target(&self) -> MarkerTarget {
        MarkerTarget {
            refs: self.refs.clone(),
            expected: self.expected,
        }
    }
}

/// Providers whose server can hold the markers. Outlook would need
/// categories and is not wired yet; POP3 has no server state at all.
pub fn provider_carries_markers(provider: &str) -> bool {
    matches!(
        provider.trim().to_ascii_lowercase().as_str(),
        "imap" | "gmail"
    )
}

/// Record a push or snapshot verdict. A refused STORE always moves
/// `checked_at`, which is when its retry clock starts; anything else is
/// written only when it changes. A snapshot verdict cannot replace a STORE
/// refusal whose retry window still holds.
pub async fn record_workflow_sync_mode<'e, E>(
    executor: E,
    account_id: &str,
    mode: &str,
    reason: Option<&str>,
) -> Result<(), String>
where
    E: Executor<'e, Database = Sqlite>,
{
    let started = process_started();
    sqlx::query(&format!(
        "INSERT INTO account_workflow_sync AS s (account_id, mode, reason, checked_at) VALUES (?, ?, ?, ?)
         ON CONFLICT(account_id) DO UPDATE SET
             mode = excluded.mode, reason = excluded.reason, checked_at = excluded.checked_at,
             inbox_restriction = NULL
         WHERE (s.mode IS NOT excluded.mode OR s.reason IS NOT excluded.reason
                OR excluded.reason = 'store_refused')
           AND NOT (excluded.reason IS NOT 'store_refused' AND s.reason IS 'store_refused'
                    AND ({FRESH_STORE_REFUSAL}))",
    ))
    .bind(account_id)
    .bind(mode)
    .bind(reason)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(started)
    .bind(retry_cutoff())
    .execute(executor)
    .await
    .map_err(|err| err.to_string())?;
    Ok(())
}

/// SQL condition (on `account_workflow_sync s`) for a local-only verdict that
/// still holds. Binds: process start, retry cutoff.
const EFFECTIVE_LOCAL_ONLY: &str = "s.mode = 'local_only'
     AND (s.reason IS NOT 'store_refused' OR s.inbox_restriction IS NOT NULL
          OR (s.checked_at >= ? AND s.checked_at > ?))";
const FRESH_STORE_REFUSAL: &str = "s.checked_at >= ? AND s.checked_at > ?";

fn retry_cutoff() -> String {
    (chrono::Utc::now() - STORE_REFUSED_RETRY_AFTER).to_rfc3339()
}

/// What INBOX's PERMANENTFLAGS (or the host) say. A refused STORE that still
/// holds is not lifted by flags that only say `\*` again.
pub async fn record_inbox_keyword_support(
    pool: &SqlitePool,
    account_id: &str,
    support: KeywordSupport,
) -> Result<(), String> {
    let (mode, restriction) = match support {
        KeywordSupport::NotAllowed => (MODE_LOCAL_ONLY, Some(REASON_NO_CUSTOM_KEYWORDS)),
        KeywordSupport::GmailHost => (MODE_LOCAL_ONLY, Some(REASON_GMAIL_IMAP)),
        KeywordSupport::Allowed => (MODE_SERVER, None),
    };
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    record_workflow_sync_mode(&mut *tx, account_id, mode, restriction).await?;
    // Only a live STORE refusal can have blocked the snapshot verdict.
    // Keep the latest flags alongside it so a permanent restriction still
    // applies after the retry window ends or the process restarts.
    sqlx::query(
        "UPDATE account_workflow_sync SET inbox_restriction = ?1
         WHERE account_id = ?2 AND reason = 'store_refused' AND inbox_restriction IS NOT ?1",
    )
    .bind(restriction)
    .bind(account_id)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;
    tx.commit().await.map_err(|err| err.to_string())
}

/// An account that keeps Done and Snooze on this device, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOnlyAccount {
    pub account_id: String,
    pub reason: String,
}

/// Accounts whose verdict currently keeps Done and Snooze local.
pub async fn list_local_only_accounts(pool: &SqlitePool) -> Result<Vec<LocalOnlyAccount>, String> {
    Ok(sqlx::query_as::<_, (String, Option<String>)>(&format!(
        "SELECT s.account_id, COALESCE(s.inbox_restriction, s.reason) FROM account_workflow_sync s
         JOIN accounts a ON a.id = s.account_id
         WHERE {EFFECTIVE_LOCAL_ONLY} ORDER BY s.account_id"
    ))
    .bind(process_started())
    .bind(retry_cutoff())
    .fetch_all(pool)
    .await
    .map_err(|err| err.to_string())?
    .into_iter()
    .map(|(account_id, reason)| LocalOnlyAccount {
        account_id,
        reason: reason.unwrap_or_else(|| REASON_NO_CUSTOM_KEYWORDS.into()),
    })
    .collect())
}

pub(super) async fn account_is_local_only<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<bool, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM account_workflow_sync s WHERE s.account_id = ? AND {EFFECTIVE_LOCAL_ONLY})"
    ))
    .bind(account_id)
    .bind(process_started())
    .bind(retry_cutoff())
    .fetch_one(executor)
    .await
    .map_err(|err| err.to_string())
}

/// After the first full INBOX snapshot read on this device. Before it, an
/// IMAP snooze set elsewhere is recorded but not adopted: a new device would
/// otherwise hide every thread a lost device left `$Satchel-Snoozed` on.
pub async fn mark_snapshot_baseline(pool: &SqlitePool, account_id: &str) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO account_workflow_sync (account_id, mode, reason, checked_at, baseline_at)
         VALUES (?, 'server', NULL, ?, ?)
         ON CONFLICT(account_id) DO UPDATE SET baseline_at = excluded.baseline_at
         WHERE account_workflow_sync.baseline_at IS NULL",
    )
    .bind(account_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(pool)
    .await
    .map_err(|err| err.to_string())?;
    Ok(())
}

pub async fn has_snapshot_baseline<'e, E>(executor: E, account_id: &str) -> Result<bool, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM account_workflow_sync WHERE account_id = ? AND baseline_at IS NOT NULL)",
    )
    .bind(account_id)
    .fetch_one(executor)
    .await
    .map_err(|err| err.to_string())
}

#[derive(Debug, Clone)]
struct MarkerThreadRow {
    account_id: String,
    provider: String,
    recorded: WorkflowMarker,
}

/// The thread's account if it can carry markers at all. Account verdicts
/// are looked up once per batch.
async fn marker_thread(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
    local_only: &mut HashMap<String, bool>,
) -> Result<Option<MarkerThreadRow>, String> {
    let Some((account_id, provider, kind, recorded)) =
        sqlx::query_as::<_, (String, String, String, Option<String>)>(
            "SELECT t.account_id, a.provider, a.kind, t.remote_workflow_marker
             FROM threads t JOIN accounts a ON a.id = t.account_id WHERE t.id = ?",
        )
        .bind(thread_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|err| err.to_string())?
    else {
        return Ok(None);
    };
    if kind != "email" || !provider_carries_markers(&provider) {
        return Ok(None);
    }
    let excluded = match local_only.get(&account_id) {
        Some(excluded) => *excluded,
        None => {
            let excluded = account_is_local_only(&mut **tx, &account_id).await?;
            local_only.insert(account_id.clone(), excluded);
            excluded
        }
    };
    if excluded {
        return Ok(None);
    }
    Ok(Some(MarkerThreadRow {
        account_id,
        provider,
        recorded: WorkflowMarker::from_column(recorded.as_deref()),
    }))
}

/// [`marker_thread`] for many threads in one query, in the given order.
async fn marker_threads(
    tx: &mut Transaction<'_, Sqlite>,
    thread_ids: &[String],
    local_only: &mut HashMap<String, bool>,
) -> Result<Vec<(String, MarkerThreadRow)>, String> {
    let rows = sqlx::query_as::<_, (String, String, String, String, Option<String>)>(
        "SELECT t.id, t.account_id, a.provider, a.kind, t.remote_workflow_marker
         FROM json_each(?) j JOIN threads t ON t.id = j.value
         JOIN accounts a ON a.id = t.account_id
         ORDER BY j.key",
    )
    .bind(serde_json::to_string(thread_ids).map_err(|err| err.to_string())?)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    let mut threads = Vec::with_capacity(rows.len());
    for (thread_id, account_id, provider, kind, recorded) in rows {
        if kind != "email" || !provider_carries_markers(&provider) {
            continue;
        }
        let excluded = match local_only.get(&account_id) {
            Some(excluded) => *excluded,
            None => {
                let excluded = account_is_local_only(&mut **tx, &account_id).await?;
                local_only.insert(account_id.clone(), excluded);
                excluded
            }
        };
        if !excluded {
            threads.push((
                thread_id,
                MarkerThreadRow {
                    account_id,
                    provider,
                    recorded: WorkflowMarker::from_column(recorded.as_deref()),
                },
            ));
        }
    }
    Ok(threads)
}

/// Marker rows in these states that list any of `thread_ids`, found by
/// SQLite without parsing the others.
async fn marker_rows_with_threads(
    tx: &mut Transaction<'_, Sqlite>,
    statuses: &str,
    thread_ids: &[String],
) -> Result<Vec<(String, String, bool, RemoteMutationPayload)>, String> {
    if thread_ids.is_empty() {
        return Ok(Vec::new());
    }
    // One thread, the common case: a byte search for its serialized key
    // skips unrelated rows in the account before expanding their JSON.
    let needle = match thread_ids {
        [only] => Some(format!(
            "\"thread_id\":{}",
            serde_json::to_string(only).map_err(|err| err.to_string())?
        )),
        _ => None,
    };
    let wanted = serde_json::to_string(thread_ids).map_err(|err| err.to_string())?;
    let rows = sqlx::query_as::<_, (String, String, bool, String)>(&format!(
        "SELECT id, status, {MAY_HAVE_WRITTEN}, payload FROM sync_queue
         WHERE action_type = 'remote_mutation' AND +status IN ({statuses})
           AND (? IS NULL OR instr(payload, ?) > 0)
           AND CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END = 'workflow_marker'
           AND account_id IN (
               SELECT t.account_id FROM threads t WHERE t.id IN (SELECT value FROM json_each(?))
           )
           AND EXISTS (
               SELECT 1 FROM json_each(CASE WHEN json_valid(payload) THEN payload ELSE '{{}}' END, '$.threads') queued
               WHERE json_extract(queued.value, '$.thread_id') IN (SELECT value FROM json_each(?))
           )
         ORDER BY rowid"
    ))
    .bind(needle.as_deref())
    .bind(needle.as_deref())
    .bind(&wanted)
    .bind(&wanted)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, status, may_have_written, payload)| {
            serde_json::from_str(&payload)
                .ok()
                .map(|payload| (id, status, may_have_written, payload))
        })
        .collect())
}

// Older rows cannot distinguish an interrupted or failed attempt from a
// fresh one using the payload. A changed timestamp also covers their retries.
const MAY_HAVE_WRITTEN: &str =
    "COALESCE(json_extract(payload, '$.may_have_written'), status = 'failed' OR updated_at <> created_at)";

/// Keep the stable Gmail IDs a discarded failed row may have written. The
/// caller has already deleted the failed row in this same transaction. These
/// refs are only read by explicit workflow actions and never hold back pull.
pub(crate) async fn remember_discarded_workflow_marker(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    payload: &str,
) -> Result<(), String> {
    let Ok(RemoteMutationPayload::WorkflowMarker {
        threads,
        may_have_written,
        ..
    }) = serde_json::from_str(payload)
    else {
        return Ok(());
    };
    if may_have_written == Some(false) {
        return Ok(());
    }
    sqlx::query(
        "INSERT OR IGNORE INTO discarded_gmail_workflow_marker_refs (thread_id, account_id, remote_id)
         SELECT t.id, t.account_id, json_extract(r.value, '$.remote_id')
         FROM json_each(?) j
         CROSS JOIN threads t ON t.id = json_extract(j.value, '$.thread_id')
         JOIN accounts a ON a.id = t.account_id
         CROSS JOIN json_each(j.value, '$.refs') r
         WHERE t.account_id = ? AND a.kind = 'email' AND LOWER(TRIM(a.provider)) = 'gmail'
           AND TRIM(json_extract(r.value, '$.remote_id')) <> ''",
    )
    .bind(serde_json::to_string(&threads).map_err(|err| err.to_string())?)
    .bind(account_id)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    Ok(())
}

/// Take these threads' discarded refs as part of queueing the next intent.
/// A message now known to belong to another thread follows that thread.
async fn take_discarded_gmail_refs(
    tx: &mut Transaction<'_, Sqlite>,
    thread_ids: &[&str],
) -> Result<HashMap<String, Vec<MessageRef>>, String> {
    if thread_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as::<_, (String, String, bool)>(
        "DELETE FROM discarded_gmail_workflow_marker_refs AS d
         WHERE thread_id IN (SELECT value FROM json_each(?))
           AND account_id = (SELECT t.account_id FROM threads t WHERE t.id = d.thread_id)
         RETURNING thread_id, remote_id, EXISTS (
             SELECT 1 FROM messages m
             WHERE m.account_id = discarded_gmail_workflow_marker_refs.account_id
               AND m.remote_id = discarded_gmail_workflow_marker_refs.remote_id
               AND m.thread_id <> discarded_gmail_workflow_marker_refs.thread_id
         )",
    )
    .bind(serde_json::to_string(thread_ids).map_err(|err| err.to_string())?)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    let mut refs = HashMap::<String, Vec<MessageRef>>::new();
    for (thread_id, remote_id, moved) in rows {
        if !moved {
            refs.entry(thread_id).or_default().push(MessageRef {
                remote_id,
                source_folder: None,
                source_uidvalidity: None,
            });
        }
    }
    Ok(refs)
}

async fn store_payload(
    tx: &mut Transaction<'_, Sqlite>,
    id: &str,
    payload: &RemoteMutationPayload,
) -> Result<(), String> {
    sqlx::query("UPDATE sync_queue SET payload = ? WHERE id = ?")
        .bind(serde_json::to_string(payload).map_err(|err| err.to_string())?)
        .bind(id)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
    Ok(())
}

#[derive(Default)]
struct SupersededMarker {
    sending: Option<WorkflowMarker>,
    possibly_written: Vec<MessageRef>,
}

/// Supersede these threads' older marker work, writing each affected row once.
/// A claimed row keeps the thread id so later decisions can still see what is
/// in flight. Its claimed payload is already in memory, but a retry reads the
/// updated payload and has no refs left for superseded threads.
async fn supersede_marker_work(
    tx: &mut Transaction<'_, Sqlite>,
    thread_ids: &[String],
) -> Result<HashMap<String, SupersededMarker>, String> {
    let withdrawn = thread_ids
        .iter()
        .map(String::as_str)
        .collect::<HashSet<_>>();
    let mut superseded = HashMap::<String, SupersededMarker>::new();
    for (id, status, may_have_written, mut payload) in marker_rows_with_threads(
        tx,
        "'pending', 'scheduled', 'failed', 'sending'",
        thread_ids,
    )
    .await?
    {
        let RemoteMutationPayload::WorkflowMarker {
            threads, marker, ..
        } = &mut payload
        else {
            continue;
        };
        let sending = status == "sending";
        for thread in threads.iter_mut() {
            if !withdrawn.contains(thread.thread_id.as_str()) {
                continue;
            }
            if sending || may_have_written {
                let entry = superseded.entry(thread.thread_id.clone()).or_default();
                if sending {
                    entry.sending = Some(*marker);
                }
                entry.possibly_written.append(&mut thread.refs);
            }
        }
        if sending {
            store_payload(tx, &id, &payload).await?;
            continue;
        }
        threads.retain(|thread| {
            !thread.refs.is_empty() && !withdrawn.contains(thread.thread_id.as_str())
        });
        if threads.is_empty() {
            sqlx::query("DELETE FROM sync_queue WHERE id = ?")
                .bind(&id)
                .execute(&mut **tx)
                .await
                .map_err(|err| err.to_string())?;
        } else {
            store_payload(tx, &id, &payload).await?;
        }
    }
    Ok(superseded)
}

/// A fresh `pending` row with this marker that still has room. A row waiting
/// for a retry would hold new threads back, and notification rows have their
/// own lease.
async fn joinable_row(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    marker: &WorkflowMarker,
) -> Result<Option<(String, RemoteMutationPayload)>, String> {
    let row = sqlx::query_as::<_, (String, String)>(&format!(
        "SELECT id, payload FROM sync_queue
         WHERE account_id = ? AND action_type = 'remote_mutation' AND +status = 'pending'
           AND retry_count = 0 AND next_retry_at IS NULL AND id NOT LIKE 'notification:%'
           AND CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END = 'workflow_marker'
           AND NOT ({MAY_HAVE_WRITTEN})
           AND json_extract(payload, '$.marker') = ?
           AND json_array_length(payload, '$.threads') < ?
         ORDER BY rowid DESC LIMIT 1",
    ))
    .bind(account_id)
    .bind(marker.as_db_value())
    .bind(THREADS_PER_ROW as i64)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    Ok(row.and_then(|(id, payload)| serde_json::from_str(&payload).ok().map(|p| (id, p))))
}

/// The server copies of each thread, in message order. Local-only folders
/// have none.
async fn threads_refs(
    tx: &mut Transaction<'_, Sqlite>,
    thread_ids: &[&str],
) -> Result<HashMap<String, Vec<MessageRef>>, String> {
    let rows = sqlx::query_as::<_, (String, Option<String>, String, Option<i64>)>(
        "SELECT m.thread_id, m.remote_id, COALESCE(f.remote_id, f.full_path) AS source_folder,
                f.uidvalidity AS source_uidvalidity
         FROM json_each(?) j JOIN messages m ON m.thread_id = j.value
         JOIN folders f ON f.id = m.folder_id
         WHERE f.folder_type != 'local'
         ORDER BY j.key, m.id",
    )
    .bind(serde_json::to_string(thread_ids).map_err(|err| err.to_string())?)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    let mut refs = HashMap::<String, Vec<MessageRef>>::new();
    for (thread_id, remote_id, source_folder, source_uidvalidity) in rows {
        let Some(remote_id) = remote_id.filter(|id| !id.trim().is_empty()) else {
            continue;
        };
        refs.entry(thread_id).or_default().push(MessageRef {
            remote_id,
            source_folder: Some(source_folder),
            source_uidvalidity: source_uidvalidity.and_then(|n| u32::try_from(n).ok()),
        });
    }
    Ok(refs)
}

/// One thread to queue: its account, the marker and an optional guard.
struct Planned {
    account_id: String,
    thread_id: String,
    marker: WorkflowMarker,
    expected: Option<WorkflowMarker>,
    possibly_written: Vec<MessageRef>,
    include_current_refs: bool,
}

/// Write planned entries, filling a waiting row of the same marker first,
/// then new rows of [`THREADS_PER_ROW`]. Every row is written once.
async fn write_planned(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    planned: Vec<Planned>,
    queue_prefix: Option<&str>,
) -> Result<Vec<String>, String> {
    // Grouped in first-seen order, so rows keep the callers' order.
    let mut groups = BTreeMap::<(usize, String, String), (bool, Vec<MarkedThread>)>::new();
    let mut order = HashMap::<(String, String, bool), usize>::new();
    let mut markers = HashMap::<String, WorkflowMarker>::new();
    let mut thread_ids: Vec<&str> = planned
        .iter()
        .filter(|plan| plan.include_current_refs)
        .map(|plan| plan.thread_id.as_str())
        .collect();
    thread_ids.sort_unstable();
    thread_ids.dedup();
    let refs = threads_refs(tx, &thread_ids).await?;
    for plan in planned {
        let may_have_written = !plan.possibly_written.is_empty();
        let mut refs = refs.get(&plan.thread_id).cloned().unwrap_or_default();
        if may_have_written {
            refs.extend(plan.possibly_written);
            let mut seen = HashSet::new();
            refs.retain(|copy| {
                seen.insert((
                    copy.remote_id.clone(),
                    copy.source_folder.clone(),
                    copy.source_uidvalidity,
                ))
            });
        }
        if refs.is_empty() {
            continue;
        }
        let key = (
            plan.account_id,
            plan.marker.as_db_value(),
            queue_prefix.is_none() && may_have_written,
        );
        let next = order.len();
        let position = *order.entry(key.clone()).or_insert(next);
        markers.insert(key.1.clone(), plan.marker);
        let (group_may_have_written, entries) = groups.entry((position, key.0, key.1)).or_default();
        *group_may_have_written |= may_have_written;
        entries.push(MarkedThread {
            thread_id: plan.thread_id,
            refs,
            expected: plan.expected,
        });
    }

    let mut ids = Vec::new();
    for ((_, account_id, marker_key), (may_have_written, mut entries)) in groups {
        let marker = markers[&marker_key];
        if let Some(prefix) = queue_prefix {
            // Notification rows keep a stable id and never share.
            let mut action = QueuedAction::new(
                account_id.clone(),
                ACTION_REMOTE_MUTATION,
                serde_json::to_value(RemoteMutationPayload::WorkflowMarker {
                    threads: entries,
                    marker,
                    may_have_written: Some(may_have_written),
                })
                .map_err(|err| err.to_string())?,
            );
            action.id = stable_queue_id(prefix, "workflow-marker", &account_id);
            queue.enqueue_in_transaction(tx, &action).await?;
            ids.push(action.id);
            continue;
        }
        if let Some((id, mut payload)) = if may_have_written {
            None
        } else {
            joinable_row(tx, &account_id, &marker).await?
        } {
            if let RemoteMutationPayload::WorkflowMarker { threads, .. } = &mut payload {
                let room = THREADS_PER_ROW
                    .saturating_sub(threads.len())
                    .min(entries.len());
                threads.extend(entries.drain(..room));
                store_payload(tx, &id, &payload).await?;
                ids.push(id);
            }
        }
        while !entries.is_empty() {
            let take = entries.len().min(THREADS_PER_ROW);
            let action = QueuedAction::new(
                account_id.clone(),
                ACTION_REMOTE_MUTATION,
                serde_json::to_value(RemoteMutationPayload::WorkflowMarker {
                    threads: entries.drain(..take).collect(),
                    marker,
                    may_have_written: Some(may_have_written),
                })
                .map_err(|err| err.to_string())?,
            );
            queue.enqueue_in_transaction(tx, &action).await?;
            ids.push(action.id);
        }
    }
    Ok(ids)
}

/// Queue the server form of `marker` for a thread. Returns the queued ids;
/// none when the provider or server cannot carry markers, the thread has no
/// server copies, or the server already holds this marker.
pub async fn enqueue_workflow_marker_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    thread_id: &str,
    marker: &WorkflowMarker,
    queue_prefix: Option<&str>,
) -> Result<Vec<String>, String> {
    enqueue_workflow_markers_in_transaction(
        tx,
        queue,
        std::slice::from_ref(&thread_id.to_string()),
        marker,
        queue_prefix,
    )
    .await
}

/// Also compensate for discarded Gmail writes when the user explicitly
/// changes the thread's workflow state.
pub(crate) async fn enqueue_explicit_workflow_marker_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    thread_id: &str,
    marker: &WorkflowMarker,
    queue_prefix: Option<&str>,
) -> Result<Vec<String>, String> {
    // An interrupted pull can have stored a newer server marker than the
    // thread remembers. Use that observation as the baseline for this action
    // without applying the older workflow state over the user's selection.
    if take_marker_observations(tx, thread_id).await? {
        if let Some(row) = marker_thread(tx, thread_id, &mut HashMap::new()).await? {
            let server = server_marker(&mut **tx, thread_id).await?;
            if !same_on_server(&row.recorded, &server) {
                remember_server_marker(tx, thread_id, &server).await?;
            }
        }
    }
    enqueue_markers(
        tx,
        queue,
        std::slice::from_ref(&thread_id.to_string()),
        marker,
        queue_prefix,
        true,
    )
    .await
}

/// Queue the same marker for many threads in one pass: each account verdict
/// is read once and each row written once. Archiving from a rule or sweep
/// uses this ahead of the moves, inside the same transaction.
pub async fn enqueue_workflow_markers_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    thread_ids: &[String],
    marker: &WorkflowMarker,
    queue_prefix: Option<&str>,
) -> Result<Vec<String>, String> {
    enqueue_markers(tx, queue, thread_ids, marker, queue_prefix, false).await
}

async fn enqueue_markers(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    thread_ids: &[String],
    marker: &WorkflowMarker,
    queue_prefix: Option<&str>,
    include_discarded_refs: bool,
) -> Result<Vec<String>, String> {
    let mut seen = HashSet::new();
    let thread_ids = thread_ids
        .iter()
        .filter(|id| seen.insert(id.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    let mut superseded = supersede_marker_work(tx, &thread_ids).await?;
    let threads = marker_threads(tx, &thread_ids, &mut HashMap::new()).await?;
    let mut discarded = if include_discarded_refs {
        let gmail_thread_ids = threads
            .iter()
            .filter(|(_, row)| row.provider.trim().eq_ignore_ascii_case("gmail"))
            .map(|(thread_id, _)| thread_id.as_str())
            .collect::<Vec<_>>();
        take_discarded_gmail_refs(tx, &gmail_thread_ids).await?
    } else {
        HashMap::new()
    };
    let planned = threads
        .into_iter()
        .filter_map(|(thread_id, row)| {
            let marker = if row.provider.eq_ignore_ascii_case("imap") {
                marker.after(&row.recorded)
            } else {
                *marker
            };
            let mut previous = superseded.remove(&thread_id).unwrap_or_default();
            // A failed or interrupted write can have reached some copies.
            // Send the new intent to those refs even if the cached marker
            // already matches it or the old copy is missing locally. When
            // only a discarded write needs correction, target its own IDs.
            let include_current_refs = row.recorded != marker
                || previous.sending.is_some()
                || !previous.possibly_written.is_empty();
            if let Some(refs) = discarded.remove(&thread_id) {
                previous.possibly_written.extend(refs);
            }
            (include_current_refs || !previous.possibly_written.is_empty()).then_some(Planned {
                account_id: row.account_id,
                thread_id,
                marker,
                expected: None,
                possibly_written: previous.possibly_written,
                include_current_refs,
            })
        })
        .collect();
    write_planned(tx, queue, planned, queue_prefix).await
}

/// The snooze worker woke this thread. Cancel a snooze that never left, and
/// clear the one on the server only if it is the snooze this device set
/// (it knows its time) and nobody replaced it since: compare-and-clear, so a
/// newer snooze from another device survives a device that woke late. A
/// snooze push still in flight is the one to clear once it lands.
///
/// IMAP only. Gmail labels carry the time, every device resolves a passed
/// wake label to Inbox by itself, and expired labels are cleaned up with
/// their messages (`GmailProvider::delete_expired_wake_labels`).
pub async fn enqueue_wake_clear_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    thread_id: &str,
) -> Result<Vec<String>, String> {
    let ids = [thread_id.to_string()];
    let mut superseded = supersede_marker_work(tx, &ids).await?;
    let Some(row) = marker_thread(tx, thread_id, &mut HashMap::new()).await? else {
        return Ok(Vec::new());
    };
    if !row.provider.eq_ignore_ascii_case("imap") {
        return Ok(Vec::new());
    }
    let own = |marker: &WorkflowMarker| {
        matches!(
            marker,
            WorkflowMarker::Snoozed(Snooze { wake: Some(_), .. })
        )
    };
    let previous = superseded.remove(thread_id).unwrap_or_default();
    let expected = match previous.sending {
        Some(sending) if own(&sending) => sending,
        _ if own(&row.recorded) => row.recorded,
        _ => return Ok(Vec::new()),
    };
    write_planned(
        tx,
        queue,
        vec![Planned {
            account_id: row.account_id,
            thread_id: thread_id.to_string(),
            marker: WorkflowMarker::None,
            expected: Some(expected),
            possibly_written: previous.possibly_written,
            include_current_refs: true,
        }],
        None,
    )
    .await
}

/// Drop entries superseded while a previous attempt was in flight, and
/// compare-and-clear entries whose thread no longer has the expected marker.
pub async fn retain_current_entries(
    pool: &SqlitePool,
    threads: Vec<MarkedThread>,
) -> Result<Vec<MarkedThread>, String> {
    let mut current = Vec::with_capacity(threads.len());
    for thread in threads {
        if thread.refs.is_empty() {
            continue;
        }
        if let Some(expected) = thread.expected {
            let recorded: Option<Option<String>> =
                sqlx::query_scalar("SELECT remote_workflow_marker FROM threads WHERE id = ?")
                    .bind(&thread.thread_id)
                    .fetch_optional(pool)
                    .await
                    .map_err(|err| err.to_string())?;
            let Some(recorded) = recorded else {
                continue;
            };
            if WorkflowMarker::from_column(recorded.as_deref()) != expected {
                continue;
            }
        }
        current.push(thread);
    }
    Ok(current)
}

/// Record the uncertainty before the provider call. A crash or retry keeps
/// it in the payload even if the queue resets its attempt counters. Read
/// back the row here so a supersession after claim can still drop old refs.
pub async fn execute_claimed_marker_write(
    pool: &SqlitePool,
    account_id: &str,
    action_id: &str,
    provider: &dyn crate::providers::traits::MailProvider,
) -> crate::sync::errors::SyncResult<()> {
    if account_is_local_only(pool, account_id).await? {
        return Ok(());
    }
    let Some(payload) = record_marker_attempt(pool, account_id, action_id).await? else {
        return Ok(());
    };
    let RemoteMutationPayload::WorkflowMarker {
        threads, marker, ..
    } = serde_json::from_str(&payload).map_err(|error| error.to_string())?
    else {
        return Err("invalid claimed workflow marker".into());
    };
    let threads = retain_current_entries(pool, threads).await?;
    if threads.is_empty() {
        return Ok(());
    }
    execute_marker_write(pool, account_id, provider, &threads, &marker).await
}

async fn record_marker_attempt(
    pool: &SqlitePool,
    account_id: &str,
    action_id: &str,
) -> Result<Option<String>, String> {
    sqlx::query_scalar(
        "UPDATE sync_queue SET payload = json_set(payload, '$.may_have_written', json('true'))
         WHERE id = ? AND account_id = ? AND action_type = 'remote_mutation' AND status = 'sending'
           AND CASE WHEN json_valid(payload) THEN json_extract(payload, '$.kind') END = 'workflow_marker'
         RETURNING payload",
    )
    .bind(action_id)
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())
}

/// The provider call of a `workflow_marker` row, and its bookkeeping.
pub async fn execute_marker_write(
    pool: &SqlitePool,
    account_id: &str,
    provider: &dyn crate::providers::traits::MailProvider,
    threads: &[MarkedThread],
    marker: &WorkflowMarker,
) -> crate::sync::errors::SyncResult<()> {
    let targets = threads.iter().map(MarkedThread::target).collect::<Vec<_>>();
    if account_is_local_only(pool, account_id).await? {
        return Ok(());
    }
    let report = provider.set_workflow_marker(&targets, marker).await?;
    apply_marker_report(pool, account_id, threads, marker, &report).await?;
    Ok(())
}

/// Record what the server accepted. A refused or skipped thread keeps its
/// last recorded marker, so the server's silence later reads as no change.
/// Acknowledged targets need another comparison on their next observation,
/// even if the server has already returned to the copy's cached marker.
/// A definite refusal in INBOX turns the account local-only. A later
/// accepted INBOX store confirms server mode once the local-only verdict
/// no longer applies.
pub async fn apply_marker_report(
    pool: &SqlitePool,
    account_id: &str,
    threads: &[MarkedThread],
    marker: &WorkflowMarker,
    report: &WorkflowMarkerReport,
) -> Result<(), String> {
    let applied = threads
        .iter()
        .zip(&report.targets)
        .filter_map(|(thread, outcome)| {
            (*outcome == WorkflowMarkerWrite::Applied).then_some(thread)
        })
        .collect::<Vec<_>>();
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    if !applied.is_empty() {
        let applied = serde_json::to_string(&applied).map_err(|err| err.to_string())?;
        sqlx::query(
            "UPDATE threads SET remote_workflow_marker = ? WHERE account_id = ?
             AND id IN (SELECT json_extract(value, '$.thread_id') FROM json_each(?))",
        )
        .bind(marker.as_column())
        .bind(account_id)
        .bind(&applied)
        .execute(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
        sqlx::query(MARK_APPLIED_COPIES_FOR_RECHECK)
            .bind(&applied)
            .bind(account_id)
            .execute(&mut *tx)
            .await
            .map_err(|err| err.to_string())?;
    }
    if report.refused_in_inbox {
        record_workflow_sync_mode(
            &mut *tx,
            account_id,
            MODE_LOCAL_ONLY,
            Some(REASON_STORE_REFUSED),
        )
        .await?;
    } else if report.applied_in_inbox && !account_is_local_only(&mut *tx, account_id).await? {
        record_workflow_sync_mode(&mut *tx, account_id, MODE_SERVER, None).await?;
    }
    tx.commit().await.map_err(|err| err.to_string())
}

// Expand the small input first. Without the CROSS JOIN SQLite can drive the
// lookup from every message in the account and expand the JSON for each row.
const MARK_APPLIED_COPIES_FOR_RECHECK: &str =
    "UPDATE messages SET workflow_marker_recheck = 1 WHERE id IN (
         SELECT m.id
         FROM json_each(?) t
         CROSS JOIN json_each(t.value, '$.refs') r
         CROSS JOIN messages m INDEXED BY idx_messages_account_remote
             ON m.account_id = ? AND m.remote_id = json_extract(r.value, '$.remote_id')
         JOIN folders f ON f.id = m.folder_id
         JOIN accounts a ON a.id = m.account_id
         WHERE m.thread_id = json_extract(t.value, '$.thread_id') AND f.folder_type != 'local'
           AND (LOWER(TRIM(a.provider)) = 'gmail'
             OR (COALESCE(f.remote_id, f.full_path) = json_extract(r.value, '$.source_folder')
               AND f.uidvalidity IS json_extract(r.value, '$.source_uidvalidity')))
     )";

/// Whether a workflow change of this thread is still on its way to the
/// server: a marker or a move not yet confirmed. Keep the local intent for
/// a failed clear too, while the user can still retry or discard it.
async fn local_change_pending(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
) -> Result<bool, String> {
    let ids = vec![thread_id.to_string()];
    if marker_rows_with_threads(tx, "'pending', 'scheduled', 'sending', 'failed'", &ids)
        .await?
        .iter()
        .any(|(_, status, may_have_written, payload)| {
            status != "failed"
                || (*may_have_written
                    && matches!(
                        payload,
                        RemoteMutationPayload::WorkflowMarker {
                            threads,
                            marker: WorkflowMarker::None,
                            ..
                        } if threads.iter().any(|entry| entry.thread_id == thread_id && !entry.refs.is_empty())
                    ))
        })
    {
        return Ok(true);
    }
    // The thread index (migration 0160) finds its moves without reading
    // any other payload.
    let payloads = sqlx::query_scalar::<_, String>(&format!(
        "SELECT payload FROM sync_queue
         WHERE action_type = 'remote_mutation' AND +status IN ('pending', 'scheduled', 'sending')
           AND {QUEUED_MOVE_THREAD_ID} = ?"
    ))
    .bind(thread_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    Ok(payloads
        .iter()
        .any(|payload| remote_move_thread_id_from_json(payload).as_deref() == Some(thread_id)))
}

/// Record a changed or rechecked marker in the transaction that stored it.
pub async fn record_workflow_marker_observation(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    message_id: &str,
) -> Result<(), String> {
    // A restart can lift a temporary refusal before it replays the journal.
    // Only observations made while the account carried markers are eligible.
    if account_is_local_only(&mut **tx, account_id).await? {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO workflow_marker_observations (message_id, account_id) VALUES (?, ?)
         ON CONFLICT(message_id) DO NOTHING",
    )
    .bind(message_id)
    .bind(account_id)
    .execute(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    Ok(())
}

/// Replay observations committed before an interruption, even if the next
/// fetch reports no changes.
pub async fn replay_workflow_marker_observations(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<HashSet<String>, String> {
    let thread_ids = sqlx::query_scalar(
        "SELECT DISTINCT m.thread_id FROM workflow_marker_observations o
         JOIN messages m ON m.id = o.message_id
         WHERE o.account_id = ? AND m.thread_id IS NOT NULL",
    )
    .bind(account_id)
    .fetch_all(pool)
    .await
    .map_err(|err| err.to_string())?
    .into_iter()
    .collect();
    reconcile_remote_workflow_markers(pool, &thread_ids).await
}

/// Consume only this thread's journal in the same transaction as the
/// decision that supersedes it, whether local or remote.
async fn take_marker_observations(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
) -> Result<bool, String> {
    // A later confirmed write can supersede an observation that survived
    // an interruption. Only a still-current remote copy can vote.
    let observations = sqlx::query_scalar::<_, bool>(
        "DELETE FROM workflow_marker_observations
             WHERE message_id IN (SELECT id FROM messages WHERE thread_id = ?)
             RETURNING EXISTS (
                 SELECT 1 FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE m.id = workflow_marker_observations.message_id
                   AND m.remote_id IS NOT NULL AND m.workflow_marker_recheck = 0
                   AND f.folder_type != 'local'
             )",
    )
    .bind(thread_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    Ok(observations.into_iter().any(|current| current))
}

/// Consume the observed changes and return threads whose local state changed.
pub async fn reconcile_remote_workflow_markers(
    pool: &SqlitePool,
    thread_ids: &HashSet<String>,
) -> Result<HashSet<String>, String> {
    let mut changed = HashSet::new();
    for thread_id in thread_ids {
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|err| err.to_string())?;
        if take_marker_observations(&mut tx, thread_id).await?
            && reconcile_thread(&mut tx, thread_id).await?
        {
            changed.insert(thread_id.clone());
        }
        tx.commit().await.map_err(|err| err.to_string())?;
    }
    Ok(changed)
}

async fn server_marker<'e, E>(executor: E, thread_id: &str) -> Result<WorkflowMarker, String>
where
    E: Executor<'e, Database = Sqlite>,
{
    let copies = sqlx::query_as::<_, (i64, Option<String>)>(
        // Until an acknowledged target is observed again, its cached copy
        // predates the write. Use the thread's recorded marker for that copy
        // so a partial fetch cannot mistake stale cache entries for a clear.
        "SELECT LOWER(TRIM(f.folder_type)) = 'inbox',
                CASE WHEN m.workflow_marker_recheck THEN t.remote_workflow_marker
                     ELSE m.remote_workflow_marker END
         FROM messages m JOIN folders f ON f.id = m.folder_id
         JOIN threads t ON t.id = m.thread_id
         WHERE m.thread_id = ? AND f.folder_type != 'local'",
    )
    .bind(thread_id)
    .fetch_all(executor)
    .await
    .map_err(|err| err.to_string())?
    .into_iter()
    .map(|(in_inbox, marker)| MarkerCopy {
        in_inbox: in_inbox != 0,
        marker: WorkflowMarker::from_column(marker.as_deref()),
    })
    .collect::<Vec<_>>();
    Ok(thread_marker(&copies))
}

#[derive(sqlx::FromRow)]
struct ThreadRow {
    account_id: String,
    provider: String,
    workflow_state: Option<String>,
    snooze_until: Option<String>,
    remote_workflow_marker: Option<String>,
}

async fn reconcile_thread(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
) -> Result<bool, String> {
    let server = server_marker(&mut **tx, thread_id).await?;
    let Some(row) = sqlx::query_as::<_, ThreadRow>(
        "SELECT t.account_id, a.provider, t.workflow_state, t.snooze_until, t.remote_workflow_marker
         FROM threads t JOIN accounts a ON a.id = t.account_id WHERE t.id = ?",
    )
    .bind(thread_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|err| err.to_string())?
    else {
        return Ok(false);
    };
    let seen = WorkflowMarker::from_column(row.remote_workflow_marker.as_deref());
    if same_on_server(&seen, &server) {
        return Ok(false);
    }
    // A server that cannot store keywords says nothing on purpose; its
    // silence must not wake a local snooze.
    if !provider_carries_markers(&row.provider)
        || account_is_local_only(&mut **tx, &row.account_id).await?
    {
        return Ok(false);
    }
    // Never fight the person: a change of theirs that has not reached the
    // server yet wins over what the server still shows.
    if local_change_pending(tx, thread_id).await? {
        return Ok(false);
    }
    let local_state = row
        .workflow_state
        .as_deref()
        .and_then(WorkflowState::from_db_value)
        .unwrap_or(WorkflowState::Inbox);
    let now = chrono::Utc::now();
    let foreign_imap_snooze = matches!(server, WorkflowMarker::Snoozed(Snooze { wake: None, .. }));
    let decision =
        if foreign_imap_snooze && !has_snapshot_baseline(&mut **tx, &row.account_id).await? {
            // First look at this mailbox from this device: an IMAP snooze it
            // finds may be years old. Seen, not adopted.
            PullDecision::Keep
        } else {
            pull_decision(
                &seen,
                &server,
                local_state,
                row.snooze_until.as_deref(),
                now,
            )
        };
    let mut applied = false;
    if let PullDecision::Apply {
        state,
        snooze_until,
    } = decision
    {
        let now = now.to_rfc3339();
        sqlx::query(
            "UPDATE threads
             SET workflow_state = ?, board_column = ?, snooze_until = ?,
                 workflow_changed_at = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(state.as_db_value())
        .bind(state.as_db_value())
        .bind(snooze_until.map(|at| at.to_rfc3339()))
        .bind(&now)
        .bind(&now)
        .bind(thread_id)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
        sqlx::query(
            "INSERT INTO workflow_events (id, thread_id, from_state, to_state, reason, created_at)
             VALUES (?, ?, ?, ?, 'server', ?)",
        )
        .bind(format!("wf-{}", uuid::Uuid::new_v4()))
        .bind(thread_id)
        .bind(local_state.as_db_value())
        .bind(state.as_db_value())
        .bind(&now)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
        applied = true;
    }
    remember_server_marker(tx, thread_id, &server).await?;
    Ok(applied)
}

async fn remember_server_marker(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
    server: &WorkflowMarker,
) -> Result<(), String> {
    sqlx::query("UPDATE threads SET remote_workflow_marker = ? WHERE id = ?")
        .bind(server.as_column())
        .bind(thread_id)
        .execute(&mut **tx)
        .await
        .map_err(|err| err.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests;
