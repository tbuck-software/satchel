use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use futures::TryStreamExt;
use satchel_core::db::sync_quarantine::SyncQuarantineRepository;
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, SqlitePool};
use tauri::{AppHandle, Manager};

use crate::events::bus::{AppEvent, EventBus};
use crate::providers::{
    cursor::{backfill_pending, backfill_stats, history_behind},
    folder_mapping::{kind_folder_type, provider_folder_type},
    imap::{imap_checkpoint, imap_incremental_complete},
    pop3::POP3_FOLDER,
    provider_for_stored_account,
    traits::{MessageEnvelope, MessageRef, RemoteFolder, SyncCheckpoint},
};
use crate::sync::errors::SyncError;
use crate::sync::folder_reconcile::{
    finish_imap_generation_recovery, folder_snapshot_due, imap_generation_recovery_pending,
    pending_remote_message_refs, reconcile_external_workflow_states, reconcile_imap_folder_rename,
    reconcile_imap_folder_snapshot, reconcile_missing_remote_folders,
    reconcile_remote_message_removals, reset_local_provider_folder_with_generation_tx,
    should_snapshot_folder, PendingMutations,
};
use crate::sync::gmail_reconcile::{
    ensure_gmail_label_folder, gmail_target_mailbox_ids, SnapshotDeferral, SnapshotResolution,
};

#[cfg(mobile)]
use crate::sync::leases::acquire_mobile_mailbox_work_permit;
use crate::sync::leases::begin_sync_write;
#[cfg(target_os = "android")]
use crate::sync::leases::CrossProcessSyncLease;
use crate::sync::message_ingest::{
    replay_ingest_effects, replay_ingested_workflow_markers, upsert_provider_messages,
};
use crate::sync::outlook_migration::migrate_outlook_remote_ids;
use crate::sync::queue::{QueuedAction, SyncQueue};
use crate::sync::remote_mutations::{RemoteMutationPayload, ACTION_REMOTE_MUTATION};
use crate::sync::repairs::{repair_gmail_archive_duplicates, repair_stale_done_threads_in_inbox};
use crate::sync::thread_resolution::{
    deduplicate_cached_draft_autosaves, reconcile_sent_draft_autosaves,
    refresh_provider_thread_projections,
};

/// Full lookups one account run spends on messages a flag-only change names
/// but this device does not hold; the rest waits for the next run.
const UNKNOWN_FLAG_RESOLUTIONS_PER_RUN: usize = 50;

/// Resolved messages stored together; a timeout keeps the groups already done.
const UNKNOWN_FLAG_GROUP: usize = 10;

/// Held-back flag changes looked up again per account run.
const FLAG_RECHECKS_PER_RUN: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AccountSelection<'a> {
    AllActive,
    One(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FolderSelection {
    All,
    Inbox,
}

pub(crate) struct MailboxSyncRequest<'a> {
    pub(crate) events: Option<&'a Arc<EventBus>>,
    pub(crate) app: Option<&'a AppHandle>,
    pub(crate) accounts: AccountSelection<'a>,
    pub(crate) folders: FolderSelection,
    /// A person asked for this run. Only then does an account whose server
    /// rejected its credentials get another login attempt.
    pub(crate) manual: bool,
}

fn prepare_folders_for_sync(
    provider: &str,
    folders: &mut Vec<RemoteFolder>,
    selection: FolderSelection,
) {
    folders.sort_by_key(|folder| {
        provider_folder_type(provider, &folder.name, &folder.id, folder.kind.as_deref()) != "inbox"
    });
    if selection == FolderSelection::Inbox {
        folders.retain(|folder| {
            provider_folder_type(provider, &folder.name, &folder.id, folder.kind.as_deref())
                == "inbox"
        });
    }
}

/// `accountId` lets the UI open that account's settings, e.g. to replace a rejected password.
/// `since` is when this run of failures began, so a long outage reads as one.
fn encoded_account_sync_failure(
    account: &str,
    account_id: &str,
    message: impl ToString,
    since: &str,
) -> String {
    crate::commands::error::CommandError::new("backend.errors.accountSyncFailed")
        .with_param("account", account)
        .with_param("accountId", account_id)
        .with_param("message", message.to_string())
        .with_param("since", since)
        .encoded()
}

fn encoded_folder_sync_failure(account: &str, folder: &str, message: impl ToString) -> String {
    crate::commands::error::CommandError::new("backend.errors.folderSyncFailed")
        .with_param("account", account)
        .with_param("folder", folder)
        .with_param("message", message.to_string())
        .encoded()
}

fn encoded_quarantined_messages(account: &str, folder: &str, count: usize) -> String {
    crate::commands::error::CommandError::new("backend.errors.messagesQuarantined")
        .with_param("account", account)
        .with_param("folder", folder)
        .with_param("count", count as i64)
        .encoded()
}

/// Reported once, in the run whose failure used up the last attempt.
fn encoded_skipped_messages(account: &str, folder: &str, count: usize) -> String {
    crate::commands::error::CommandError::new("backend.errors.messagesSkipped")
        .with_param("account", account)
        .with_param("folder", folder)
        .with_param("count", count as i64)
        .encoded()
}

/// Reported once per hold, by the first full sync after it. Inbox polls drop
/// their summary.
fn encoded_held_snapshot_messages(account: &str, folder: &str, count: usize) -> String {
    crate::commands::error::CommandError::new("backend.errors.snapshotMessagesHeld")
        .with_param("account", account)
        .with_param("folder", folder)
        .with_param("count", count as i64)
        .encoded()
}

fn encoded_folder_ingest_failure(account: &str, folders: &[String], count: usize) -> String {
    crate::commands::error::CommandError::new("backend.errors.folderIngestBlocked")
        .with_param("account", account)
        .with_param("folders", folders.join(", "))
        .with_param("count", count as i64)
        .encoded()
}

/// How long an owed snapshot ID waits after each transient failed lookup.
/// The failure after the last window holds it; a permanent error holds at
/// once. Inbox polls run every 15 seconds, so counting each of them would
/// turn a one-minute outage into a day's hold; this way an outage of up to an
/// hour costs at most four requests and holds nothing.
const RESOLUTION_BACKOFF_MINUTES: [i64; 3] = [1, 10, 60];

/// How long held work waits for one more attempt: an owed snapshot ID whose
/// lookups kept failing, or a Gmail message whose target used up its
/// quarantine. A stale copy heals within a day of its cause going away, and a
/// cause that stays costs one request a day.
const HELD_RETRY_AFTER_HOURS: i64 = 24;

/// How one folder's batch fared.
#[derive(Debug, Default)]
struct FolderIngestOutcome {
    ingested: usize,
    failed: usize,
    /// Failures that used up their last attempt in this batch. Also counted
    /// in `failed`; later batches skip them.
    exhausted: usize,
    skipped: usize,
    /// Remote ids this batch committed, with no failure of theirs on record.
    ///
    /// The only evidence that a message is stored locally. The cursor is none:
    /// it also moves past messages that exhausted their quarantine attempts
    /// and never landed.
    persisted: Vec<String>,
}

impl FolderIngestOutcome {
    /// Whether the folder's cursor may move past this batch.
    fn cursor_may_advance(&self) -> bool {
        self.failed == 0
    }
}

/// Everything one folder's ingest needs besides the messages themselves.
struct FolderIngestContext<'a> {
    app: Option<&'a AppHandle>,
    events: Option<&'a Arc<EventBus>>,
    account: &'a MailAccountRow,
    config: &'a crate::commands::accounts::AccountConfig,
    folder_id: &'a str,
    folder_remote_id: &'a str,
    folder_type: &'a str,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct MailboxSyncSummary {
    pub(crate) accounts_synced: usize,
    pub(crate) accounts_failed: usize,
    /// Of `accounts_failed`, the ones whose credentials were rejected: they
    /// stay visible, but retrying the same run cannot help.
    pub(crate) accounts_parked: usize,
    pub(crate) folders_synced: usize,
    pub(crate) messages_synced: usize,
    pub(crate) backfill_pending_accounts: usize,
    pub(crate) backfill_remaining_messages: usize,
    pub(crate) backfill_total_messages: usize,
    pub(crate) failures: Vec<String>,
}

#[derive(Debug, FromRow)]
struct MailAccountRow {
    id: String,
    display_name: String,
    email: String,
    provider: String,
    config: String,
    sync_state: Option<String>,
    outlook_immutable_ids_migrated: i64,
    ingest_cutoff: Option<String>,
}

impl MailAccountRow {
    async fn load(pool: &SqlitePool, account_id: &str) -> sqlx::Result<Option<Self>> {
        sqlx::query_as(
            "SELECT id, display_name, email, provider, config, sync_state,
                    outlook_immutable_ids_migrated,
                    COALESCE(NULLIF(COALESCE(incoming_effects_cutoff, last_sync_at), ''),
                             NULLIF(created_at, '')) AS ingest_cutoff
             FROM accounts
             WHERE provider IN ('imap', 'pop3', 'gmail', 'outlook')
               AND is_active = 1 AND id = ?",
        )
        .bind(account_id)
        .fetch_optional(pool)
        .await
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct ImapSyncState {
    #[serde(default)]
    cursors: HashMap<String, String>,
    #[serde(default)]
    folder_snapshot_at: HashMap<String, String>,
    /// Must survive a replacement cursor, failed snapshot, and process restart.
    /// Older state decodes as empty; older readers ignore the additional field.
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pending_snapshots: HashSet<String>,
    /// IDs stay owed even if another ingest moves their source before retry.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    snapshot_resolutions: HashMap<String, HashSet<String>>,
    /// A lookup can still name its source after a presence-listing race.
    /// Do not rediscover completed copies while this snapshot remains pending.
    /// Explicit owed IDs and quarantine retries bypass this exclusion.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    resolved_snapshot_copies: HashMap<String, HashSet<String>>,
    /// Failed resolutions of owed IDs, per folder. They survive restarts, so
    /// a lookup that keeps failing cannot be retried on every poll forever.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    snapshot_failures: HashMap<String, HashMap<String, SnapshotFailure>>,
    /// Held owed IDs no summary has reported yet, per folder. Inbox polls
    /// drop their summary, so the next full sync reports them, once.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    unreported_holds: HashMap<String, BTreeSet<String>>,
    /// Folders whose UIDVALIDITY changed between one run's sync and its
    /// snapshot. GroupWise's virtual folders get a new generation on every
    /// SELECT, so their snapshot can never apply; each run's reset covers them.
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    volatile_generations: HashSet<String>,
    /// Per folder: HIGHESTMODSEQ of the last completed snapshot, so the next
    /// one reads flags only for what changed (CONDSTORE).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    flag_baselines: HashMap<String, FlagBaselineState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct FlagBaselineState {
    uidvalidity: u32,
    modseq: u64,
    /// When flags were last read in full (RFC 3339).
    full_at: String,
}

impl ImapSyncState {
    /// The baseline an incremental snapshot of `folder` may start from; none
    /// once the last full read is `full_every` old.
    fn flag_baseline(
        &self,
        folder: &str,
        full_every: chrono::Duration,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Option<crate::providers::traits::FlagBaseline> {
        let known = self.flag_baselines.get(folder)?;
        let full_at = chrono::DateTime::parse_from_rfc3339(&known.full_at).ok()?;
        (now.signed_duration_since(full_at) < full_every).then_some(
            crate::providers::traits::FlagBaseline {
                uidvalidity: known.uidvalidity,
                modseq: known.modseq,
            },
        )
    }

    /// Record a completed snapshot. Without a modseq (server lacks CONDSTORE)
    /// nothing is kept.
    fn record_flag_baseline(
        &mut self,
        folder: &str,
        uidvalidity: Option<u32>,
        modseq: Option<u64>,
        incremental: bool,
        deferred: bool,
        now: chrono::DateTime<chrono::Utc>,
    ) {
        // A skipped row owed a flag read: keep no baseline, so the next
        // snapshot reads every flag again.
        let (Some(uidvalidity), Some(modseq), false) = (uidvalidity, modseq, deferred) else {
            self.flag_baselines.remove(folder);
            return;
        };
        let full_at = match self.flag_baselines.get(folder) {
            Some(previous) if incremental => previous.full_at.clone(),
            _ => now.to_rfc3339(),
        };
        self.flag_baselines.insert(
            folder.to_string(),
            FlagBaselineState {
                uidvalidity,
                modseq,
                full_at,
            },
        );
    }
}

/// The failed resolutions of one owed ID.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct SnapshotFailure {
    attempts: u32,
    failed_at: chrono::DateTime<chrono::Utc>,
    /// Retries stopped until [`HELD_RETRY_AFTER_HOURS`] after `failed_at`.
    #[serde(default)]
    held: bool,
}

impl ImapSyncState {
    fn request_snapshot(&mut self, folder: &str, snapshot_due: bool, required: bool) -> bool {
        if snapshot_due && required {
            self.pending_snapshots.insert(folder.to_string());
        }
        self.pending_snapshots.contains(folder)
    }

    /// Whether this run owes a folder its snapshot, once its batch is in.
    fn snapshot_after_batch(
        &mut self,
        folder: &str,
        reset: bool,
        due: bool,
        required: bool,
    ) -> bool {
        // A run without a reset shows the generation held still.
        if !reset {
            self.volatile_generations.remove(folder);
        }
        // The reset already reconciled it; a snapshot would meet yet another generation.
        if self.volatile_generations.contains(folder) {
            return false;
        }
        self.request_snapshot(folder, due, required)
    }

    /// Forget every per-folder entry of folders the provider no longer returns.
    fn retain_folders(&mut self, retained: &HashSet<String>) {
        self.cursors.retain(|folder, _| retained.contains(folder));
        self.folder_snapshot_at
            .retain(|folder, _| retained.contains(folder));
        self.pending_snapshots
            .retain(|folder| retained.contains(folder));
        self.snapshot_resolutions
            .retain(|folder, _| retained.contains(folder));
        self.resolved_snapshot_copies
            .retain(|folder, _| retained.contains(folder));
        self.snapshot_failures
            .retain(|folder, _| retained.contains(folder));
        self.unreported_holds
            .retain(|folder, _| retained.contains(folder));
        self.volatile_generations
            .retain(|folder| retained.contains(folder));
        self.flag_baselines
            .retain(|folder, _| retained.contains(folder));
    }

    /// Stop snapshotting a folder whose generation changes within a run, and
    /// drop what its snapshots owed: those UIDs named a void generation.
    /// Returns whether the folder was not marked yet.
    fn mark_volatile_generation(&mut self, folder: &str) -> bool {
        self.pending_snapshots.remove(folder);
        self.snapshot_resolutions.remove(folder);
        self.resolved_snapshot_copies.remove(folder);
        self.snapshot_failures.remove(folder);
        self.unreported_holds.remove(folder);
        self.flag_baselines.remove(folder);
        self.volatile_generations.insert(folder.to_string())
    }

    /// Whether ordinary polls owe this folder lookups: IDs a completed
    /// snapshot left owed. A pending snapshot looks them up itself.
    fn owes_resolutions(&self, folder: &str) -> bool {
        !self.pending_snapshots.contains(folder)
            && self
                .snapshot_resolutions
                .get(folder)
                .is_some_and(|ids| !ids.is_empty())
    }

    /// Whether earlier failures still hold this owed ID back at `now`: it is
    /// held, or its last transient failure's backoff window is still open.
    fn resolution_held(&self, folder: &str, id: &str, now: chrono::DateTime<chrono::Utc>) -> bool {
        self.snapshot_failures
            .get(folder)
            .and_then(|failures| failures.get(id))
            .is_some_and(|failure| {
                let wait = if failure.held {
                    chrono::Duration::hours(HELD_RETRY_AFTER_HOURS)
                } else {
                    RESOLUTION_BACKOFF_MINUTES
                        .get((failure.attempts as usize).saturating_sub(1))
                        .map_or_else(chrono::Duration::zero, |minutes| {
                            chrono::Duration::minutes(*minutes)
                        })
                };
                now.signed_duration_since(failure.failed_at) < wait
            })
    }

    /// Count one failed resolution. Returns whether the ID is held from now
    /// on: the error is permanent, or it failed after its last backoff window.
    fn record_resolution_failure(
        &mut self,
        folder: &str,
        id: &str,
        error: &SyncError,
        now: chrono::DateTime<chrono::Utc>,
    ) -> bool {
        let failure = self
            .snapshot_failures
            .entry(folder.to_string())
            .or_default()
            .entry(id.to_string())
            .or_insert(SnapshotFailure {
                attempts: 0,
                failed_at: now,
                held: false,
            });
        failure.attempts += 1;
        failure.failed_at = now;
        failure.held =
            error.is_permanent() || failure.attempts as usize > RESOLUTION_BACKOFF_MINUTES.len();
        failure.held
    }

    /// Forget a resolved ID, together with its failures.
    fn retire_resolution(&mut self, folder: &str, id: &str) {
        if let Some(owed) = self.snapshot_resolutions.get_mut(folder) {
            owed.remove(id);
            if owed.is_empty() {
                self.snapshot_resolutions.remove(folder);
            }
        }
        if let Some(failures) = self.snapshot_failures.get_mut(folder) {
            failures.remove(id);
            if failures.is_empty() {
                self.snapshot_failures.remove(folder);
            }
        }
        // A hold that healed before any full sync is not worth a report.
        if let Some(holds) = self.unreported_holds.get_mut(folder) {
            holds.remove(id);
            if holds.is_empty() {
                self.unreported_holds.remove(folder);
            }
        }
    }
}

/// What one folder snapshot settled. Deferred IDs stay owed durably.
#[derive(Debug, Default)]
struct SnapshotProgress {
    changed: HashSet<String>,
    flags_changed: HashSet<String>,
    /// Threads whose workflow followed a server marker. Kept apart from
    /// `changed`: folder reconciliation would put a snoozed Inbox thread
    /// straight back into the Inbox.
    markers_applied: HashSet<String>,
    deferred: BTreeMap<String, SnapshotDeferral>,
}

/// Whether a folder's initial download has finished: it has a cursor and
/// no backfill left. Until then, the marker baseline waits.
fn inbox_download_complete(state: &ImapSyncState, folder_id: &str) -> bool {
    state
        .cursors
        .get(folder_id)
        .is_some_and(|cursor| !backfill_pending(cursor))
}

/// A provider returns Some only after every snapshot page has succeeded.
/// Keep the obligation on None, network failure, or a stale IMAP generation.
async fn reconcile_folder_snapshot(
    pool: &SqlitePool,
    provider: &dyn crate::providers::traits::MailProvider,
    context: &FolderIngestContext<'_>,
    state: &mut ImapSyncState,
    queue: &SyncQueue,
) -> Result<SnapshotProgress, String> {
    let account_id = &context.account.id;
    let remote_folder_id = context.folder_remote_id;
    // Durable before any network or ingest work. Listing IDs is not completion.
    state.pending_snapshots.insert(remote_folder_id.to_string());
    persist_sync_cursors(pool, account_id, state, queue, None).await?;
    let now = chrono::Utc::now();
    // UIDs a failed flag write left unconfirmed; read before the snapshot so
    // a failure recorded meanwhile is kept for the next one.
    let owed = satchel_core::sync::flag_reads::owed(pool, account_id, remote_folder_id).await?;
    let (folder_type, folder_name) =
        sqlx::query_as::<_, (String, String)>("SELECT folder_type, name FROM folders WHERE id = ?")
            .bind(context.folder_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
    let full_every =
        satchel_core::sync::folder_reconcile::full_flag_read_interval(&folder_type, &folder_name);
    // The marker baseline needs one full INBOX read made after the download:
    // an incremental one never looks at the older mail the backfill brought.
    let inbox = remote_folder_id.eq_ignore_ascii_case("INBOX");
    let awaits_marker_baseline = inbox
        && inbox_download_complete(state, context.folder_id)
        && !satchel_core::sync::workflow_markers::has_snapshot_baseline(pool, account_id).await?;
    let since = (!awaits_marker_baseline)
        .then(|| state.flag_baseline(remote_folder_id, full_every, now))
        .flatten();
    let Some(flag_snapshot) = provider
        .sync_message_state_snapshot_since(remote_folder_id, since, &owed)
        .await
        .map_err(|error| error.to_string())?
    else {
        return Ok(SnapshotProgress::default());
    };
    let crate::providers::traits::FlagSnapshot {
        snapshot,
        highest_modseq,
        incremental,
        vanished,
    } = flag_snapshot;
    let mut flags_deferred = false;
    let (progress, skipped_stale_generation) =
        if context.account.provider.eq_ignore_ascii_case("gmail") {
            (
                reconcile_gmail_snapshot(pool, provider, context, &snapshot.states, state, queue)
                    .await?,
                false,
            )
        } else {
            // INBOX speaks for the account: every Done and Snooze starts there.
            if let Some(support) = snapshot.custom_keywords.filter(|_| inbox) {
                satchel_core::sync::workflow_markers::record_inbox_keyword_support(
                    pool, account_id, support,
                )
                .await?;
            }
            let changes = match vanished.as_ref() {
                Some(vanished) => {
                    satchel_core::sync::folder_reconcile::reconcile_imap_folder_delta(
                        pool,
                        account_id,
                        context.folder_id,
                        remote_folder_id,
                        &snapshot.states,
                        vanished,
                        snapshot.remote_uidvalidity,
                    )
                    .await?
                }
                None => {
                    reconcile_imap_folder_snapshot(
                        pool,
                        account_id,
                        context.folder_id,
                        remote_folder_id,
                        &snapshot.states,
                        snapshot.remote_uidvalidity,
                    )
                    .await?
                }
            };
            flags_deferred = changes.flags_deferred;
            let markers_applied =
                satchel_core::sync::workflow_markers::replay_workflow_marker_observations(
                    pool, account_id,
                )
                .await?;
            // From this snapshot on, IMAP snoozes set on other devices are
            // adopted; the ones it found were only seen. It waits for the
            // initial download: older mail can carry a keyword years old.
            if awaits_marker_baseline && !incremental && !changes.skipped_stale_generation {
                satchel_core::sync::workflow_markers::mark_snapshot_baseline(pool, account_id)
                    .await?;
            }
            (
                SnapshotProgress {
                    changed: changes.relocated_threads,
                    flags_changed: changes.flag_threads,
                    markers_applied,
                    ..SnapshotProgress::default()
                },
                changes.skipped_stale_generation,
            )
        };
    if skipped_stale_generation {
        // This run's sync recorded the folder's generation moments ago.
        if state.mark_volatile_generation(remote_folder_id) {
            tracing::info!(
                account_id,
                folder = remote_folder_id,
                snapshot_uidvalidity = ?snapshot.remote_uidvalidity,
                "folder changed UIDVALIDITY within one run; snapshots paused until it holds still"
            );
        }
        persist_sync_cursors(pool, account_id, state, queue, None).await?;
    } else {
        // Every ID the listing found absent is owed durably by now, so the
        // listing has nothing left to add. Ordinary polls look up what is
        // still owed without listing the folder again.
        let mut completed = state.clone();
        completed.folder_snapshot_at.insert(
            remote_folder_id.to_string(),
            chrono::Utc::now().to_rfc3339(),
        );
        completed.pending_snapshots.remove(remote_folder_id);
        completed.resolved_snapshot_copies.remove(remote_folder_id);
        completed.record_flag_baseline(
            remote_folder_id,
            snapshot.remote_uidvalidity,
            highest_modseq,
            incremental,
            flags_deferred,
            now,
        );
        if let Some(owed) = completed.snapshot_resolutions.get(remote_folder_id) {
            tracing::info!(
                account_id,
                folder = remote_folder_id,
                owed = owed.len(),
                "folder snapshot completed with IDs still owed"
            );
        }
        persist_sync_cursors(pool, account_id, &completed, queue, None).await?;
        *state = completed;
        // Read, and applied or covered by the full read a deferral forces.
        satchel_core::sync::flag_reads::settle(pool, account_id, remote_folder_id, &owed).await?;
    }
    Ok(progress)
}

/// Look up only the IDs a completed snapshot left owed. Lookups are
/// account-wide, so listing the folder again would add nothing; an ID whose
/// holder has not let go yet costs no request at all.
async fn resolve_owed_snapshot_ids(
    pool: &SqlitePool,
    provider: &dyn crate::providers::traits::MailProvider,
    context: &FolderIngestContext<'_>,
    state: &mut ImapSyncState,
    queue: &SyncQueue,
) -> Result<SnapshotProgress, String> {
    let owed = state
        .snapshot_resolutions
        .get(context.folder_remote_id)
        .map(|ids| ids.iter().cloned().collect::<BTreeSet<_>>())
        .unwrap_or_default()
        .into_iter()
        .collect::<Vec<_>>();
    let mut progress = SnapshotProgress::default();
    for ids in owed.chunks(100) {
        resolve_owed_ids(pool, provider, context, state, queue, ids, &mut progress).await?;
    }
    Ok(progress)
}

/// A missing Gmail label copy is not proof of global deletion. Resolve absent
/// copies and unfinished known deliveries outside write transactions, with
/// bounded batches. Never pass Gmail presence lists to the IMAP reconciler.
async fn reconcile_gmail_snapshot(
    pool: &SqlitePool,
    provider: &dyn crate::providers::traits::MailProvider,
    context: &FolderIngestContext<'_>,
    states: &[crate::providers::traits::RemoteMessageState],
    state: &mut ImapSyncState,
    queue: &SyncQueue,
) -> Result<SnapshotProgress, String> {
    let folder = context.folder_remote_id;
    let candidates = gmail_snapshot_candidates(
        pool,
        &context.account.id,
        context.folder_id,
        states,
        state.resolved_snapshot_copies.get(folder),
        state.snapshot_resolutions.get(folder),
    )
    .await?;
    let mut progress = SnapshotProgress::default();
    for absent in candidates.chunks(100) {
        // Persist before lookup/ingest. Do not lose the identity when a later
        // folder/backfill stores a partial replacement before this is retried.
        state
            .snapshot_resolutions
            .entry(folder.to_string())
            .or_default()
            .extend(absent.iter().cloned());
        persist_sync_cursors(pool, &context.account.id, state, queue, None).await?;
        resolve_owed_ids(pool, provider, context, state, queue, absent, &mut progress).await?;
    }
    retry_quarantined_elsewhere(pool, provider, context, state, queue, &mut progress).await?;
    if state
        .snapshot_resolutions
        .get(context.folder_remote_id)
        .is_some_and(HashSet::is_empty)
    {
        state.snapshot_resolutions.remove(context.folder_remote_id);
    }
    Ok(progress)
}

/// Index the presence listing once and walk the local folder once. Hold only
/// unresolved IDs in memory, then page those in stable order without holding a
/// database connection across provider lookups and writes.
async fn gmail_snapshot_candidates(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    states: &[crate::providers::traits::RemoteMessageState],
    resolved: Option<&HashSet<String>>,
    owed: Option<&HashSet<String>>,
) -> Result<Vec<String>, String> {
    let present = states
        .iter()
        .map(|state| state.remote_id.as_str())
        .collect::<HashSet<_>>();
    let mut candidates: BTreeSet<String> = owed.into_iter().flatten().cloned().collect();
    {
        let mut local = sqlx::query_scalar::<_, String>(
            "SELECT remote_id FROM messages
             WHERE account_id = ? AND folder_id = ? AND NULLIF(remote_id, '') IS NOT NULL",
        )
        .bind(account_id)
        .bind(folder_id)
        .fetch(pool);
        while let Some(id) = local.try_next().await.map_err(|error| error.to_string())? {
            if !present.contains(id.as_str()) && !resolved.is_some_and(|ids| ids.contains(&id)) {
                candidates.insert(id);
            }
        }
    }
    // Quarantine retries bypass presence/resolved filters. Exhausted work
    // stays out until explicitly rearmed.
    let retry: Vec<String> = sqlx::query_scalar(
        "SELECT q.remote_id FROM sync_quarantine q
         WHERE q.account_id = ? AND q.attempts < ? AND EXISTS (
             SELECT 1 FROM messages m WHERE m.account_id = q.account_id
             AND m.remote_id = q.remote_id AND m.folder_id = ?
         )",
    )
    .bind(account_id)
    .bind(satchel_core::db::sync_quarantine::MAX_INGEST_ATTEMPTS)
    .bind(folder_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    candidates.extend(retry);
    Ok(candidates.into_iter().collect())
}

/// Retry work joins every Gmail snapshot, so a rearmed relabel heals within a
/// day even though its own folder is rarely snapshotted. Its stale copy sits
/// in another folder, though, and the ID is owed there: its failures, its
/// hold and the report name that folder, not the one being snapshotted.
async fn retry_quarantined_elsewhere(
    pool: &SqlitePool,
    provider: &dyn crate::providers::traits::MailProvider,
    context: &FolderIngestContext<'_>,
    state: &mut ImapSyncState,
    queue: &SyncQueue,
    progress: &mut SnapshotProgress,
) -> Result<(), String> {
    let copies: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT DISTINCT f.id, COALESCE(NULLIF(f.remote_id, ''), f.full_path), q.remote_id
         FROM sync_quarantine q
         JOIN messages m ON m.account_id = q.account_id AND m.remote_id = q.remote_id
         JOIN folders f ON f.id = m.folder_id
         WHERE q.account_id = ? AND q.attempts < ? AND NOT EXISTS (
             SELECT 1 FROM messages t WHERE t.account_id = q.account_id
             AND t.remote_id = q.remote_id AND t.folder_id = ?
         )
         ORDER BY 2, 3",
    )
    .bind(&context.account.id)
    .bind(satchel_core::db::sync_quarantine::MAX_INGEST_ATTEMPTS)
    .bind(context.folder_id)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    // Lookups are account-wide: one folder per ID is enough.
    let mut seen = HashSet::new();
    let mut by_folder: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (folder_id, remote_folder_id, id) in copies {
        if seen.insert(id.clone()) {
            by_folder
                .entry((folder_id, remote_folder_id))
                .or_default()
                .push(id);
        }
    }
    for ((folder_id, remote_folder_id), ids) in by_folder {
        let stale = FolderIngestContext {
            folder_id: &folder_id,
            folder_remote_id: &remote_folder_id,
            ..*context
        };
        for ids in ids.chunks(100) {
            // Owed durably before the lookup, like any snapshot ID.
            state
                .snapshot_resolutions
                .entry(remote_folder_id.clone())
                .or_default()
                .extend(ids.iter().cloned());
            persist_sync_cursors(pool, &context.account.id, state, queue, None).await?;
            resolve_owed_ids(pool, provider, &stale, state, queue, ids, progress).await?;
        }
    }
    Ok(())
}

/// Look up `ids`, each already owed durably by this folder, and apply what
/// Gmail says. The queue, the quarantine and earlier failures hold an ID
/// without a request; the in-transaction checks still guard every write.
async fn resolve_owed_ids(
    pool: &SqlitePool,
    provider: &dyn crate::providers::traits::MailProvider,
    context: &FolderIngestContext<'_>,
    state: &mut ImapSyncState,
    queue: &SyncQueue,
    ids: &[String],
    progress: &mut SnapshotProgress,
) -> Result<(), String> {
    let account_id = &context.account.id;
    let folder = context.folder_remote_id;
    let pinned: HashSet<String> =
        pending_remote_message_refs(pool, account_id, PendingMutations::All)
            .await?
            .into_iter()
            .map(|(_, id)| id)
            .collect();
    let exhausted: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT remote_id FROM sync_quarantine
         WHERE account_id = ? AND attempts >= ?
           AND remote_id IN (SELECT value FROM json_each(?))",
    )
    .bind(account_id)
    .bind(satchel_core::db::sync_quarantine::MAX_INGEST_ATTEMPTS)
    .bind(serde_json::to_string(ids).map_err(|error| error.to_string())?)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?
    .into_iter()
    .collect();
    let now = chrono::Utc::now();
    let mut due = Vec::new();
    for id in ids {
        let holder = if pinned.contains(id) {
            Some(SnapshotDeferral::PendingMutation)
        } else if exhausted.contains(id) {
            Some(SnapshotDeferral::Quarantined)
        } else if state.resolution_held(folder, id, now) {
            Some(SnapshotDeferral::Held)
        } else {
            None
        };
        match holder {
            Some(reason) => {
                progress.deferred.insert(id.clone(), reason);
            }
            None => due.push(id.clone()),
        }
    }
    for ids in due.chunks(3) {
        // Await the whole network batch before any database write begins.
        let lookups =
            futures::future::join_all(ids.iter().map(|id| provider.resolve_snapshot_message(id)))
                .await;
        for (id, lookup) in ids.iter().zip(lookups) {
            let mut source_copy_remains = false;
            let resolution = match lookup {
                // The quota is account-wide: every further lookup would be
                // refused too. Completed IDs are already retired.
                Err(error) if error.is_rate_limited() => return Err(error.to_string()),
                Err(error) => SnapshotResolution::Deferred(SnapshotDeferral::Failed(error)),
                Ok(Some(message)) => {
                    source_copy_remains = gmail_target_mailbox_ids(&message.mailbox_ids)
                        .iter()
                        .any(|label| label.as_str() == folder);
                    crate::sync::message_ingest::upsert_gmail_snapshot_message(
                        context.app,
                        pool,
                        account_id,
                        &context.account.email,
                        &context.account.display_name,
                        context.config,
                        &message,
                        context.events,
                        context.account.ingest_cutoff.as_deref(),
                    )
                    .await?
                }
                Ok(None) => {
                    match crate::sync::gmail_reconcile::gmail_live_drafts_behind(
                        pool, provider, account_id, id,
                    )
                    .await?
                    {
                        Err(error) if error.is_rate_limited() => return Err(error.to_string()),
                        Err(error) => SnapshotResolution::Deferred(SnapshotDeferral::Failed(error)),
                        Ok(live_drafts) => {
                            crate::sync::gmail_reconcile::reconcile_gmail_snapshot_deletion(
                                pool,
                                account_id,
                                id,
                                &live_drafts,
                            )
                            .await?
                        }
                    }
                }
            };
            let threads = match resolution {
                SnapshotResolution::Resolved(threads) => threads,
                SnapshotResolution::Deferred(reason) => {
                    // Still owed and durable since before the lookup. The
                    // rest of the folder must not wait for this ID.
                    let mut deferred = state.clone();
                    let held = match &reason {
                        SnapshotDeferral::Failed(error) => deferred.record_resolution_failure(
                            folder,
                            id,
                            error,
                            chrono::Utc::now(),
                        ),
                        // The pre-check passed it, so its target ran out now.
                        SnapshotDeferral::Quarantined => true,
                        SnapshotDeferral::PendingMutation | SnapshotDeferral::Held => false,
                    };
                    if held {
                        deferred
                            .unreported_holds
                            .entry(folder.to_string())
                            .or_default()
                            .insert(id.clone());
                        tracing::warn!(
                            account_id = %account_id,
                            folder,
                            remote_id = %id,
                            ?reason,
                            "owed snapshot ID keeps its old place until its retry time"
                        );
                    } else {
                        tracing::info!(
                            account_id = %account_id,
                            folder,
                            remote_id = %id,
                            ?reason,
                            "snapshot ID deferred"
                        );
                    }
                    if held || matches!(reason, SnapshotDeferral::Failed(_)) {
                        persist_sync_cursors(pool, account_id, &deferred, queue, None).await?;
                    }
                    *state = deferred;
                    progress.deferred.insert(id.clone(), reason);
                    continue;
                }
            };
            progress.changed.extend(threads);
            // The target transaction committed before retiring this ID.
            // A crash in between only replays one safe resolution. Persist
            // each success so a later failure/deadline cannot starve work
            // beyond the first page, including already deleted messages.
            let mut progressed = state.clone();
            // Only a pending snapshot excludes resolved copies, and only its
            // completion forgets them. Recorded by a listing-free pass, the
            // copy would hide the ID from the next snapshot after it left.
            if source_copy_remains && state.pending_snapshots.contains(folder) {
                progressed
                    .resolved_snapshot_copies
                    .entry(folder.to_string())
                    .or_default()
                    .insert(id.clone());
            }
            progressed.retire_resolution(folder, id);
            persist_sync_cursors(pool, account_id, &progressed, queue, None).await?;
            *state = progressed;
        }
    }
    Ok(())
}

/// Persist the folder cursors reached so far, plus any remote mutation this
/// batch earned.
///
/// Written after every folder instead of once at the end of the account: a
/// single unusable message in the last folder used to discard the progress of
/// every folder before it, so the next run refetched everything and failed at
/// the same message again.
///
/// `mutation` shares the transaction because a queued server-side deletion is
/// only correct together with the cursor that recorded the download. An abort
/// before the commit leaves neither, and the next run fetches the batch again.
async fn persist_sync_cursors(
    pool: &SqlitePool,
    account_id: &str,
    state: &ImapSyncState,
    queue: &SyncQueue,
    mutation: Option<&QueuedAction>,
) -> Result<(), String> {
    let encoded = serde_json::to_string(state).map_err(|err| err.to_string())?;
    let now = chrono::Utc::now().to_rfc3339();
    let mut tx = begin_sync_write(pool, account_id).await?;
    sqlx::query("UPDATE accounts SET sync_state = ?, updated_at = ? WHERE id = ?")
        .bind(encoded)
        .bind(&now)
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
    if let Some(mutation) = mutation {
        queue.enqueue_in_transaction(&mut tx, mutation).await?;
    }
    tx.commit().await.map_err(|err| err.to_string())?;
    if mutation.is_some() {
        queue.wake_worker();
    }
    Ok(())
}

async fn reset_imap_folder(
    pool: &SqlitePool,
    account_id: &str,
    folder_id: &str,
    remote_id: &str,
    uidvalidity: u32,
    state: &mut ImapSyncState,
    now: &str,
) -> Result<HashSet<String>, String> {
    let mut tx = begin_sync_write(pool, account_id).await?;
    let thread_ids = reset_local_provider_folder_with_generation_tx(
        &mut tx,
        account_id,
        folder_id,
        uidvalidity,
        now,
    )
    .await?;
    sqlx::query("DELETE FROM sync_quarantine WHERE account_id = ? AND folder_id = ?")
        .bind(account_id)
        .bind(folder_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
    state.cursors.remove(remote_id);
    state.folder_snapshot_at.remove(remote_id);
    state.flag_baselines.remove(remote_id);
    sqlx::query("UPDATE accounts SET sync_state = ?, updated_at = ? WHERE id = ?")
        .bind(serde_json::to_string(state).map_err(|error| error.to_string())?)
        .bind(now)
        .bind(account_id)
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
    tx.commit().await.map_err(|error| error.to_string())?;
    Ok(thread_ids)
}

/// Queue the server-side removal of exactly the UIDLs this run committed.
///
/// POP3 identifies mail by UIDL and has no folders, so the refs carry the one
/// mailbox the protocol offers. `Pop3Provider::delete_messages` maps them back
/// to session numbers when the queue worker runs.
fn pop3_delete_mutation(account_id: &str, uidls: &[String]) -> Result<QueuedAction, String> {
    let refs = uidls
        .iter()
        .map(|uidl| MessageRef {
            remote_id: uidl.clone(),
            source_folder: Some(POP3_FOLDER.to_string()),
            source_uidvalidity: None,
        })
        .collect::<Vec<_>>();
    let payload = serde_json::to_value(RemoteMutationPayload::Delete { refs })
        .map_err(|err| err.to_string())?;
    Ok(QueuedAction::new(
        account_id.to_string(),
        ACTION_REMOTE_MUTATION,
        payload,
    ))
}

/// Persist bounded batches, then quarantine failed savepoints.
/// Only committed messages without quarantine history authorize POP3 deletion.
async fn ingest_messages_into_folder(
    pool: &SqlitePool,
    context: &FolderIngestContext<'_>,
    folder_id: &str,
    folder_remote_id: &str,
    folder_type: &str,
    messages: &[MessageEnvelope],
    outcome: &mut FolderIngestOutcome,
) -> Result<(), String> {
    let account = context.account;
    let repository = SyncQuarantineRepository::new(pool);
    let quarantine = repository
        .load_folder(&account.id, folder_id)
        .await
        .map_err(|error| error.to_string())?;
    let mut candidates = Vec::new();
    for message in messages {
        // An exhausted Gmail relabel follows the same skip policy. Its old copy
        // survives without holding the cursor: snapshots delete only after a
        // 404 and replace only after every target committed. A day later the
        // quarantine is rearmed, so the copy can still heal.
        if quarantine.is_exhausted(&message.remote_id) {
            outcome.skipped += 1;
        } else {
            candidates.push(message.clone());
        }
    }
    let messages = candidates;
    let results = upsert_provider_messages(
        context.app,
        pool,
        &account.provider,
        &account.id,
        &account.email,
        &account.display_name,
        context.config,
        folder_id,
        folder_remote_id,
        folder_type,
        &messages,
        context.events,
        account.ingest_cutoff.as_deref(),
    )
    .await?;
    for (message, result) in messages.iter().zip(results) {
        match result {
            Ok(was_stored) => {
                outcome.ingested += 1;
                if quarantine.contains(&message.remote_id) {
                    repository
                        .clear(&account.id, folder_id, &message.remote_id)
                        .await
                        .map_err(|error| error.to_string())?;
                } else if was_stored {
                    outcome.persisted.push(message.remote_id.clone());
                }
            }
            Err(error) => {
                outcome.failed += 1;
                let attempts = repository
                    .record_failure(&account.id, folder_id, &message.remote_id, &error)
                    .await
                    .map_err(|error| error.to_string())?;
                if attempts >= satchel_core::db::sync_quarantine::MAX_INGEST_ATTEMPTS {
                    outcome.exhausted += 1;
                    tracing::warn!(account_id = %account.id, folder_id, remote_id = %message.remote_id,
                        attempts, "message ingest used up its attempts and is skipped from now on: {error}");
                } else {
                    tracing::warn!(account_id = %account.id, folder_id, remote_id = %message.remote_id,
                        attempts, "message ingest failed and was quarantined: {error}");
                }
            }
        }
    }
    Ok(())
}

/// Full lookups for messages a flag-only change names but this device does
/// not hold. Spent from `budget`, which belongs to the whole account run, and
/// stored in small groups so work done survives a later failure or timeout.
/// `unsettled` carries the cursor to resume from and the failure, if any.
struct UnknownResolution {
    ingested: usize,
    unsettled: Option<(Option<String>, Option<String>)>,
}

async fn resolve_unknown_flag_messages(
    pool: &SqlitePool,
    provider: &dyn crate::providers::traits::MailProvider,
    context: &FolderIngestContext<'_>,
    unknown: Vec<crate::providers::traits::RemoteFlagUpdate>,
    budget: &mut usize,
    externally_changed_threads: &mut HashSet<String>,
) -> Result<UnknownResolution, String> {
    let mut resolution = UnknownResolution {
        ingested: 0,
        unsettled: None,
    };
    let mut group = Vec::<MessageEnvelope>::new();
    let mut group_resume = None::<Option<String>>;
    for update in unknown {
        if *budget == 0 {
            resolution.unsettled = Some((update.resume_cursor, None));
            break;
        }
        *budget -= 1;
        group_resume.get_or_insert_with(|| update.resume_cursor.clone());
        match provider.resolve_snapshot_message(&update.remote_id).await {
            Ok(Some(message)) => group.push(message),
            Ok(None) => {}
            Err(err) => {
                resolution.unsettled = Some((update.resume_cursor, Some(err.to_string())));
                break;
            }
        }
        if group.len() >= UNKNOWN_FLAG_GROUP {
            if !flush_unknown_group(
                pool,
                context,
                &mut group,
                &mut resolution.ingested,
                externally_changed_threads,
            )
            .await?
            {
                resolution.unsettled = Some((group_resume.take().flatten(), None));
                return Ok(resolution);
            }
            group_resume = None;
        }
    }
    if !flush_unknown_group(
        pool,
        context,
        &mut group,
        &mut resolution.ingested,
        externally_changed_threads,
    )
    .await?
    {
        // The group's first cursor precedes every message that failed to
        // store, and any lookup failure that ended the loop stays on record.
        let failure = resolution.unsettled.take().and_then(|(_, failure)| failure);
        resolution.unsettled = Some((group_resume.flatten(), failure));
    }
    Ok(resolution)
}

/// Look up again the messages whose flags a concurrent local change held
/// back, and apply what the server says now. Returns the changed threads.
async fn recheck_held_flags(
    pool: &SqlitePool,
    provider: &dyn crate::providers::traits::MailProvider,
    account_id: &str,
) -> Result<HashSet<String>, String> {
    use satchel_core::sync::flag_rechecks;
    let ids =
        flag_rechecks::due(pool, account_id, chrono::Utc::now(), FLAG_RECHECKS_PER_RUN).await?;
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let fetched_at = chrono::Utc::now().to_rfc3339();
    let states = provider
        .fetch_flag_states_by_id(&ids)
        .await
        .map_err(|err| err.to_string())?;
    let mut tx = begin_sync_write(pool, account_id).await?;
    let applied = satchel_core::sync::folder_reconcile::apply_remote_flag_updates_in_transaction(
        &mut tx,
        account_id,
        &states,
        &fetched_at,
    )
    .await?;
    flag_rechecks::settle_in_transaction(&mut tx, account_id, &ids, &applied.stale).await?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(applied.changed_threads.into_iter().collect())
}

/// Ingest one group; `false` when a message of it failed and must be retried.
async fn flush_unknown_group(
    pool: &SqlitePool,
    context: &FolderIngestContext<'_>,
    group: &mut Vec<MessageEnvelope>,
    ingested: &mut usize,
    externally_changed_threads: &mut HashSet<String>,
) -> Result<bool, String> {
    if group.is_empty() {
        return Ok(true);
    }
    let outcome = ingest_folder_batch(
        pool,
        context,
        std::mem::take(group),
        externally_changed_threads,
    )
    .await?;
    *ingested += outcome.ingested;
    Ok(outcome.cursor_may_advance())
}

async fn ingest_folder_batch(
    pool: &SqlitePool,
    context: &FolderIngestContext<'_>,
    messages: Vec<MessageEnvelope>,
    externally_changed_threads: &mut HashSet<String>,
) -> Result<FolderIngestOutcome, String> {
    let account = context.account;
    let mut outcome = FolderIngestOutcome::default();
    if account.provider.eq_ignore_ascii_case("gmail") {
        let mut targets = std::collections::BTreeMap::<String, Vec<MessageEnvelope>>::new();
        for message in messages {
            // Account-wide history must land in actual labels, even when a
            // different folder's cursor observed it. Ingest owns stale-copy
            // cleanup in the target savepoint, never before it.
            let threads = sqlx::query_scalar::<_, String>(
                "SELECT DISTINCT thread_id FROM messages WHERE account_id = ?
                 AND remote_id = ? AND thread_id IS NOT NULL",
            )
            .bind(&account.id)
            .bind(&message.remote_id)
            .fetch_all(pool)
            .await
            .map_err(|error| error.to_string())?;
            externally_changed_threads.extend(threads);
            let labels = gmail_target_mailbox_ids(&message.mailbox_ids);
            for label in labels {
                targets.entry(label).or_default().push(message.clone());
            }
        }
        for (label, messages) in targets {
            let (folder_id, folder_type) =
                ensure_gmail_label_folder(pool, &account.id, &label).await?;
            ingest_messages_into_folder(
                pool,
                context,
                &folder_id,
                &label,
                &folder_type,
                &messages,
                &mut outcome,
            )
            .await?;
        }
    } else {
        ingest_messages_into_folder(
            pool,
            context,
            context.folder_id,
            context.folder_remote_id,
            context.folder_type,
            &messages,
            &mut outcome,
        )
        .await?;
    }
    Ok(outcome)
}

async fn write_sync_status<'q>(
    pool: &SqlitePool,
    account_id: &str,
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
) -> Result<(), String> {
    // Desktop only needs the local account lock for an individual statement.
    #[cfg(not(target_os = "android"))]
    {
        let _ = account_id;
        query
            .execute(pool)
            .await
            .map_err(|error| error.to_string())?;
        Ok(())
    }
    #[cfg(target_os = "android")]
    {
        let mut tx = begin_sync_write(pool, account_id).await?;
        query
            .execute(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
        tx.commit().await.map_err(|error| error.to_string())
    }
}

/// What a status write does to the account's auth-park mark, in the same
/// transaction, so a crash cannot leave a park with no error shown.
#[derive(Clone, Copy)]
enum ParkChange<'a> {
    Keep,
    Park(&'a str),
    Unpark,
}

async fn write_sync_status_with_park<'q>(
    pool: &SqlitePool,
    account_id: &str,
    query: sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>,
    park: ParkChange<'_>,
) -> Result<(), String> {
    let mut tx = begin_sync_write(pool, account_id).await?;
    query
        .execute(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
    match park {
        ParkChange::Keep => {}
        ParkChange::Park(config) => {
            crate::sync::auth_park::park_in(&mut tx, account_id, config)
                .await
                .map_err(|error| error.to_string())?;
        }
        ParkChange::Unpark => {
            crate::sync::auth_park::unpark_in(&mut tx, account_id)
                .await
                .map_err(|error| error.to_string())?;
        }
    }
    tx.commit().await.map_err(|error| error.to_string())
}

async fn stamp_inbox_fetch(
    pool: &SqlitePool,
    account_id: &str,
    started_at: &str,
    advance_cutoff: bool,
) -> Result<(), String> {
    write_sync_status(
        pool,
        account_id,
        sqlx::query(
            "UPDATE accounts
         SET last_sync_at = ?1,
             incoming_effects_cutoff = CASE
                 WHEN ?2 AND (julianday(incoming_effects_cutoff) IS NULL
                             OR julianday(?1) > julianday(incoming_effects_cutoff)
                             OR julianday(incoming_effects_cutoff) > julianday(?3)) THEN ?1
                 ELSE COALESCE(incoming_effects_cutoff, last_sync_at, '') END,
             updated_at = ?3
         WHERE id = ?4",
        )
        .bind(started_at)
        .bind(advance_cutoff)
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(account_id),
    )
    .await?;
    Ok(())
}

/// Whether any folder's stored cursor still has deferred history.
async fn any_folder_history_behind(pool: &SqlitePool, account_id: &str) -> Result<bool, String> {
    let raw: Option<String> = sqlx::query_scalar("SELECT sync_state FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?
        .flatten();
    let state =
        serde_json::from_str::<ImapSyncState>(raw.as_deref().unwrap_or("{}")).unwrap_or_default();
    Ok(state.cursors.values().any(|cursor| history_behind(cursor)))
}

/// Record each committed Inbox fetch. Advance the incoming effects cutoff
/// once deferred new mail and any generation recovery have caught up.
async fn finalize_folder_ingest(
    pool: &SqlitePool,
    account: &MailAccountRow,
    folder_id: &str,
    ingest: &FolderIngestOutcome,
    next_cursor: Option<&str>,
    inbox_fetch_started_at: Option<&str>,
    now: &str,
) -> Result<Vec<String>, String> {
    if !ingest.cursor_may_advance() {
        return Ok(Vec::new());
    }
    let is_imap = account.provider.eq_ignore_ascii_case("imap");
    // A Gmail history run that stopped early left mail for later runs; the
    // incoming-effects cutoff must not move past it.
    let incremental_complete = if is_imap {
        next_cursor.is_some_and(imap_incremental_complete)
    } else {
        // The Inbox being current says nothing about a label whose history is
        // still deferred; the cutoff waits for every folder.
        !next_cursor.is_some_and(history_behind)
            && !any_folder_history_behind(pool, &account.id).await?
    };
    let recovery_complete = is_imap
        && incremental_complete
        && next_cursor.is_some_and(|cursor| !backfill_pending(cursor));
    if let Some(started_at) = inbox_fetch_started_at {
        // A reset can put recently received mail below the tail window. Keep its
        // cutoff until those pages land, using the saved headers to identify replays.
        let advance_cutoff = incremental_complete
            && (recovery_complete
                || !is_imap
                || !imap_generation_recovery_pending(pool, folder_id).await?);
        stamp_inbox_fetch(pool, &account.id, started_at, advance_cutoff).await?;
    }
    if recovery_complete {
        return finish_imap_generation_recovery(pool, folder_id, now).await;
    }
    Ok(Vec::new())
}

/// Lists the account's folders; when the quota is due, reads it on the same
/// session and stores it. A quota that cannot be stored is logged, never a
/// reason to fail the sync.
async fn list_folders_and_pace_quota(
    pool: &SqlitePool,
    account_id: &str,
    provider: &dyn satchel_core::providers::traits::MailProvider,
) -> satchel_core::sync::errors::SyncResult<Vec<RemoteFolder>> {
    let quotas = satchel_core::db::account_quota::AccountQuotaRepository::new(pool);
    let now = chrono::Utc::now();
    let due = quotas.due(account_id, now).await.unwrap_or_else(|error| {
        tracing::warn!(%account_id, %error, "could not read when the quota was last checked");
        false
    });
    if !due {
        return provider.sync_folders().await;
    }
    let (folders, probe) = provider.sync_folders_with_quota().await?;
    if let satchel_core::providers::quota::QuotaProbe::Failed(reason) = &probe {
        tracing::info!(%account_id, %reason, "mailbox quota unavailable this time");
    }
    if let Err(error) = quotas.record(account_id, &probe, now).await {
        tracing::warn!(%account_id, %error, "could not store the mailbox quota");
    }
    Ok(folders)
}

const ACCOUNT_SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10 * 60);

async fn account_run_with_deadline<T>(
    duration: std::time::Duration,
    run: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    tokio::time::timeout(duration, run).await.map_err(|_| {
        format!(
            "account sync timed out after {} seconds",
            duration.as_secs()
        )
    })?
}

/// The stored config of an active account, for code that only needs to tell
/// whether it changed.
pub(crate) async fn stored_account_config(
    pool: &SqlitePool,
    account_id: &str,
) -> sqlx::Result<Option<String>> {
    Ok(MailAccountRow::load(pool, account_id)
        .await?
        .map(|account| account.config))
}

/// Serialize one complete account snapshot, then release the lock so due
/// outbox work gets a turn before the next account. The deadline starts only
/// once the local lock and the mobile permit are held.
pub(crate) async fn account_run_exclusive<T>(
    account_id: &str,
    run: impl std::future::Future<Output = T>,
) -> T {
    #[cfg(mobile)]
    let _mobile_work_guard = acquire_mobile_mailbox_work_permit().await;
    let result = {
        let _run_guard = crate::sync::leases::lock_for_sync_run(account_id).await;
        run.await
    };
    crate::sync::leases::wake_waiting_mutation(account_id);
    result
}

/// Execute one mailbox synchronization request.
///
/// `folders` controls whether the provider's complete folder set or only the
/// cached Inbox is visited. The optional app handle and event bus are adapters
/// for app-side observability; ingestion and all SQLite ordering stay shared.
pub(crate) async fn sync_mailboxes(
    pool: &SqlitePool,
    request: MailboxSyncRequest<'_>,
) -> Result<MailboxSyncSummary, String> {
    // IDLE watching itself is not work. Its triggered mailbox runs, foreground
    // requests, Dock actions and notification refreshes all enter here.
    let _work = request
        .app
        .map(|app| app.state::<crate::AppState>().sync_activity.start_work());
    let MailboxSyncRequest {
        events,
        app,
        accounts,
        folders: folder_selection,
        manual,
    } = request;
    let account_ids = if let AccountSelection::One(account_id) = accounts {
        sqlx::query_scalar::<_, String>(
            "SELECT id FROM accounts WHERE provider IN ('imap', 'pop3', 'gmail', 'outlook') AND is_active = 1 AND id = ?",
        )
        .bind(account_id)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query_scalar::<_, String>(
            "SELECT id FROM accounts WHERE provider IN ('imap', 'pop3', 'gmail', 'outlook') AND is_active = 1",
        )
        .fetch_all(pool)
        .await
    }
    .map_err(|err| err.to_string())?;

    let mut summary = MailboxSyncSummary::default();

    // An exception granted in another process (the app, while this is a
    // mobile background worker) has to be known before the first handshake.
    if let Err(error) = satchel_core::providers::tls_trust::refresh(pool).await {
        tracing::warn!(error = %error, "certificate exceptions could not be loaded");
    }

    for account_id in account_ids {
        let result = account_run_exclusive(&account_id, async {
            #[cfg(target_os = "android")]
            let Some(lease) = CrossProcessSyncLease::acquire(pool, &account_id).await?
            else {
                tracing::debug!(
                    account_id = %account_id,
                    "mailbox sync is already running in another Android process"
                );
                return Ok(());
            };

            let run = sync_one_account(
                pool,
                &account_id,
                app,
                events,
                folder_selection,
                manual,
                &mut summary,
            );

            #[cfg(target_os = "android")]
            {
                let result = lease.run(run).await;
                lease.release().await;
                result
            }
            #[cfg(not(target_os = "android"))]
            run.await
        })
        .await;
        if let Err(error) = result {
            #[cfg(target_os = "android")]
            if CrossProcessSyncLease::was_lost(&error) {
                tracing::debug!(%account_id, "mailbox sync stopped after losing its lease");
                continue;
            }
            tracing::warn!(%account_id, %error, "account sync could not finish");
            let now = chrono::Utc::now().to_rfc3339();
            summary.accounts_failed += 1;
            summary.failures.push(encoded_account_sync_failure(
                &account_id,
                &account_id,
                &error,
                &now,
            ));
        }
    }

    // A server that presents a valid certificate again needs no exception.
    if let Err(error) = satchel_core::providers::tls_trust::settle(pool).await {
        tracing::warn!(error = %error, "certificate exceptions could not be settled");
    }

    if let Some(app) = app {
        if let Err(error) =
            crate::commands::mobile_notifications::reconcile_mail_notifications(app, pool).await
        {
            tracing::warn!(%error, "active mail notifications could not be reconciled after sync");
        }
    }

    // Re-publish any durable intents left behind by a process exit between
    // message ingestion and native delivery. The renderer uses the message id,
    // so a concurrent retry updates the same system notification.
    if let Some(events) = events {
        if let Err(error) = crate::commands::notifications::publish_pending_mail_notifications(
            pool,
            events.as_ref(),
            None,
        )
        .await
        {
            tracing::warn!(%error, "pending mail notifications could not be published");
        }
    }

    Ok(summary)
}

async fn sync_one_account(
    pool: &SqlitePool,
    account_id: &str,
    app: Option<&AppHandle>,
    events: Option<&Arc<EventBus>>,
    folder_selection: FolderSelection,
    manual: bool,
    summary: &mut MailboxSyncSummary,
) -> Result<(), String> {
    let result = account_run_with_deadline(ACCOUNT_SYNC_TIMEOUT, async {
        // Re-reading under the lock prevents a concurrent run from restoring a
        // stale cursor.
        let Some(mut account) = MailAccountRow::load(pool, account_id)
            .await
            .map_err(|err| err.to_string())?
        else {
            return Ok(());
        };
        // Seeded local demo account should not block or pollute real sync runs.
        if crate::sync::is_seeded_demo_account(&account.id, &account.email) {
            return Ok(());
        }
        // Rejected credentials are not tried again by anything automatic. The
        // stored error stays, and is reported so a clean-looking run does not
        // clear the banner.
        let parked = crate::sync::auth_park::is_parked_for(pool, &account.id, &account.config).await;
        if !manual && parked {
            let failure = sqlx::query_scalar::<_, Option<String>>(
                "SELECT last_sync_error FROM accounts WHERE id = ?",
            )
            .bind(&account.id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .flatten();
            if let Some(failure) = failure {
                summary.accounts_failed += 1;
                summary.accounts_parked += 1;
                summary.failures.push(failure);
            }
            return Ok(());
        }
        // The Inbox is polled every few seconds; the log hears about a
        // failure when it starts or changes, and about the recovery.
        let (previously_failed, previous_failure, failing_since) =
            sqlx::query_as::<_, (Option<String>, Option<String>, Option<String>)>(
                "SELECT sync_status, last_sync_error, sync_failing_since FROM accounts WHERE id = ?",
            )
            .bind(&account.id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .map(|(status, error, since)| (status.as_deref() == Some("error"), error, since))
            .unwrap_or_default();

        let sync_started_at = chrono::Utc::now().to_rfc3339();
        write_sync_status(pool, &account.id, sqlx::query(
            "UPDATE accounts
             SET sync_status = CASE WHEN ?4 THEN sync_status ELSE 'syncing' END,
                 last_sync_error = CASE WHEN ?4 THEN last_sync_error END,
                 last_sync_error_at = CASE WHEN ?4 THEN last_sync_error_at END,
                 sync_progress_json = ?1,
                 updated_at = ?2
             WHERE id = ?3",
        )
        .bind(serde_json::json!({"phase": "starting"}).to_string())
        .bind(&sync_started_at)
        .bind(&account.id)
        .bind(parked)).await?; // a parked retry stays "error": an exit mid-run must not strand "syncing"

        // Before new mail meets the rules: is Satchel's Sieve script still the
        // one the server runs? A forward Satchel leaves to the server depends
        // on it. At most every few minutes, and never holding the sync up long.
        if account.provider == "imap" {
            satchel_core::server_rules::service::verify_if_due(pool, &account.id).await;
        }
        // The provider's record of a rejected login, read after the run.
        let rejection = std::sync::Mutex::new(None::<satchel_core::providers::traits::CredentialRejection>);
        let rejected = || {
            rejection
                .lock()
                .ok()
                .and_then(|slot| slot.as_ref().and_then(|slot| slot.get()))
        };
        // Keep the provider and ingest future off the stack of the deadline
        // and lease wrappers.
        let account_sync_result: Result<(usize, usize, bool, usize, usize), String> = Box::pin(async {
            replay_ingest_effects(pool, &account.id).await?;
            replay_ingested_workflow_markers(pool, &account.id, events).await?;
            let config = crate::utils::oauth::refresh_account_config(pool, &account.id, &account.provider, &account.config).await.map_err(|err| err.encoded())?;

            // Built once for a run of up to ten minutes; it renews an expiring
            // token from the stored account.
            let provider =
                provider_for_stored_account(
                    pool,
                    &account.id,
                    &account.provider,
                    &config,
                    &account.email,
                    stored_body_window_days(pool).await,
                )?;
            if let Ok(mut slot) = rejection.lock() {
                *slot = provider.credential_rejection();
            }

            // Durable queue of the running app when there is one, so a fresh
            // deletion wakes the worker instead of waiting for its next poll.
            let queue = app
                .and_then(|app| app.try_state::<crate::AppState>())
                .map(|state| state.queue.clone())
                .unwrap_or_else(|| Arc::new(SyncQueue::new()));
            let pop3_deletes_after_fetch = account.provider.eq_ignore_ascii_case("pop3")
                && crate::providers::pop3::deletes_after_fetch(&config)?;

            if account.provider.eq_ignore_ascii_case("outlook")
                && account.outlook_immutable_ids_migrated == 0
            {
                migrate_outlook_remote_ids(pool, &account.id, provider.as_ref()).await?;
                account.outlook_immutable_ids_migrated = 1;
            }

            let mut state: ImapSyncState = account
                .sync_state
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();

            // An exhausted Gmail relabel leaves its stale copy in the old
            // label. Give it another attempt after a while, so the copy can
            // heal once the cause is gone: every Gmail snapshot picks up
            // quarantine retries, and DRAFT is snapshotted on every full sync.
            if account.provider.eq_ignore_ascii_case("gmail") {
                let rearmed = SyncQuarantineRepository::new(pool)
                    .rearm_exhausted(
                        &account.id,
                        chrono::Utc::now() - chrono::Duration::hours(HELD_RETRY_AFTER_HOURS),
                    )
                    .await
                    .map_err(|error| error.to_string())?;
                if rearmed > 0 {
                    tracing::info!(account_id = %account.id, rearmed,
                        "exhausted Gmail messages get another attempt");
                }
            }

            // The frequent Inbox path already has the provider's stable remote
            // folder id in SQLite after the first complete sync. Re-listing all
            // folders every 15 seconds is surprisingly expensive on Outlook
            // (the Graph adapter also resolves six well-known folders) and
            // defeats the point of a lightweight freshness check.
            let cached_inbox = if folder_selection == FolderSelection::Inbox {
                satchel_core::db::folders::preferred_folder_of_type(pool, &account.id, "inbox")
                    .await
                    .map_err(|err| err.to_string())?
                    .map(|folder| RemoteFolder {
                        id: folder.remote_path,
                        name: folder.name,
                        kind: Some("inbox".to_string()),
                    })
            } else {
                None
            };
            // Only a real listing says what the server declares (SPECIAL-USE).
            let folders_listed = cached_inbox.is_none();
            let mut folders = match cached_inbox {
                Some(folder) => vec![folder],
                None => list_folders_and_pace_quota(pool, &account.id, provider.as_ref())
                    .await
                    .map_err(|error| error.to_string())?,
            };
            if folder_selection == FolderSelection::All
                && !account.provider.eq_ignore_ascii_case("pop3")
                && !folders
                    .iter()
                    .any(|folder| crate::workflow::states::is_aside_folder(&folder.name))
            {
                match provider
                    .create_folder(crate::workflow::states::ASIDE_FOLDER_NAME)
                    .await
                {
                    Ok(()) => {
                        // Gmail and Outlook assign opaque remote ids at creation
                        // time. Refresh, but keep syncing the existing folders
                        // if the provider is only eventually consistent.
                        match provider.sync_folders().await {
                            Ok(refreshed) if !refreshed.is_empty() => folders = refreshed,
                            Ok(_) => summary.failures.push(
                                crate::commands::error::CommandError::new(
                                    "backend.errors.asideFolderCreatedRefreshPending",
                                )
                                .with_param("account", account.email.clone())
                                .encoded(),
                            ),
                            Err(err) => summary.failures.push(
                                crate::commands::error::CommandError::new(
                                    "backend.errors.asideFolderCreatedRefreshFailed",
                                )
                                .with_param("account", account.email.clone())
                                .with_param("message", err.to_string())
                                .encoded(),
                            ),
                        }
                    }
                    Err(err) => {
                        // A convenience workflow folder must never take the
                        // entire mailbox offline. The next sync retries; an
                        // already-existing race is also discovered then.
                        summary.failures.push(
                            crate::commands::error::CommandError::new(
                                "backend.errors.asideFolderUnavailable",
                            )
                            .with_param("account", account.email.clone())
                            .with_param("message", err.to_string())
                            .encoded(),
                        );
                    }
                }
            }
            if folders.is_empty() {
                if folder_selection == FolderSelection::All {
                    reconcile_missing_remote_folders(pool, &account.id, &account.provider,
                        &HashSet::new(), &sync_started_at).await?;
                }
                return Ok((0, 0, false, 0, 0));
            }

            // New mail is the latency-sensitive part of a complete sync too.
            // Keep Inbox first so a slower label/folder backfill cannot delay
            // its ingestion and notification.
            let available_folder_ids: HashSet<String> =
                folders.iter().map(|folder| folder.id.clone()).collect();
            let folder_names: HashMap<String, String> = folders
                .iter()
                .map(|folder| (folder.id.clone(), folder.name.clone()))
                .collect();
            prepare_folders_for_sync(&account.provider, &mut folders, folder_selection);
            if folder_selection == FolderSelection::Inbox && folders.is_empty() {
                return Err(format!("{}: inbox folder not found", account.email));
            }

            let mut folders_synced = 0usize;
            let mut messages_synced = 0usize;
            let mut unknown_flag_budget = UNKNOWN_FLAG_RESOLUTIONS_PER_RUN;
            let mut has_backfill_pending = false;
            let mut backfill_remaining_messages = 0usize;
            let mut backfill_total_messages = 0usize;
            // (local id, remote id, name) of folders to snapshot, and of
            // folders whose completed snapshot left IDs owed.
            let mut snapshot_folders = Vec::<(String, String, String)>::new();
            let mut owed_folders = Vec::<(String, String, String)>::new();
            let mut snapshot_sync_complete = true;
            let mut externally_changed_threads = HashSet::new();
            let mut marker_changed_threads = HashSet::<String>::new();
            let mut flag_changed_threads = HashSet::<String>::new();
            let mut folder_fetch_failures = Vec::<String>::new();
            let mut blocked_folders = Vec::<String>::new();
            let mut blocked_messages = 0usize;

            let total_folders = folders.len();
            for (folder_index, folder) in folders.into_iter().enumerate() {
                // A rejected login ends the run: every further folder would
                // log in again and be refused the same way.
                if rejected().is_some() {
                    break;
                }
                let folder_id = match satchel_core::db::folders::resolve_provider_folder_id(
                    pool,
                    &account.id,
                    &folder.id,
                )
                .await
                {
                    Ok(id) => id,
                    Err(err) => {
                        let failure = encoded_folder_sync_failure(&account.email, &folder.name, err);
                        folder_fetch_failures.push(failure.clone());
                        summary.failures.push(failure);
                        continue;
                    }
                };
                let now = chrono::Utc::now().to_rfc3339();
                let folder_type = provider_folder_type(
                    &account.provider,
                    &folder.name,
                    &folder.id,
                    folder.kind.as_deref(),
                );
                let should_snapshot_folder =
                    should_snapshot_folder(&account.provider, folder_type, &folder.name);
                let snapshot_due = should_snapshot_folder
                    && folder_snapshot_due(
                        &account.provider,
                        folder_type,
                        &folder.name,
                        state.folder_snapshot_at.get(&folder.id).map(String::as_str),
                        chrono::Utc::now(),
                    );
                write_sync_status(pool, &account.id, sqlx::query(
                    "UPDATE accounts
                     SET sync_progress_json = ?, updated_at = ?
                     WHERE id = ?",
                )
                .bind(
                    serde_json::json!({
                        "phase": "folder",
                        "folder": folder.name,
                        "folder_index": folder_index + 1,
                        "folder_total": total_folders,
                    })
                    .to_string(),
                )
                .bind(&now)
                .bind(&account.id)).await?;

                sqlx::query(
                    "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, message_count, unread_count, sync_enabled, sort_order, special_use, created_at, updated_at)
                     VALUES (?, ?, ?, ?, ?, ?, NULL, 0, 0, 1, 0, ?, ?, ?)
                     ON CONFLICT(id) DO UPDATE SET
                        name = excluded.name,
                        full_path = excluded.full_path,
                        folder_type = excluded.folder_type,
                        remote_id = excluded.remote_id,
                        special_use = CASE WHEN ? THEN excluded.special_use ELSE folders.special_use END,
                        updated_at = excluded.updated_at",
                )
                .bind(&folder_id)
                .bind(&account.id)
                .bind(&folder.name)
                .bind(&folder.id)
                .bind(folder_type)
                .bind(&folder.id)
                .bind(folders_listed && kind_folder_type(folder.kind.as_deref()) == Some(folder_type))
                .bind(&now)
                .bind(&now)
                .bind(folders_listed)
                .execute(pool)
                .await
                .map_err(|err| err.to_string())?;

                // Read before the sync writes the fresh generation below: a
                // cursor from before the cursor carried one has no generation
                // of its own, and this row is then the only witness.
                let stored_uidvalidity =
                    sqlx::query_scalar::<_, Option<i64>>("SELECT uidvalidity FROM folders WHERE id = ?")
                        .bind(&folder_id)
                        .fetch_optional(pool)
                        .await
                        .map_err(|err| err.to_string())?
                        .flatten()
                        .and_then(|value| u32::try_from(value).ok());
                let checkpoint = if account.provider.eq_ignore_ascii_case("imap") {
                    imap_checkpoint(state.cursors.get(&folder.id).cloned(), stored_uidvalidity)
                } else {
                    SyncCheckpoint {
                        cursor: state.cursors.get(&folder.id).cloned(),
                    }
                };
                let inbox_fetch_started_at = (folder_type == "inbox")
                    .then(|| crate::commands::notifications::notification_cutoff_at(chrono::Utc::now()));
                let fetch_started_at = chrono::Utc::now().to_rfc3339();
                let mut batch = match provider.sync_messages(&folder.id, checkpoint).await
                {
                    Ok(batch) => batch,
                    Err(err) => {
                        if snapshot_due {
                            snapshot_sync_complete = false;
                        }
                        let failure = encoded_folder_sync_failure(&account.email, &folder.name, err);
                        folder_fetch_failures.push(failure.clone());
                        summary.failures.push(failure);
                        continue;
                    }
                };

                if account.provider.eq_ignore_ascii_case("imap") && folder_selection == FolderSelection::All {
                    reconcile_imap_folder_rename(pool, &account.id, &folder_id, &available_folder_ids, &batch).await?;
                }

                // IMAP UIDs are meaningful only inside the mailbox's current
                // UIDVALIDITY generation. Persist the generation even for an
                // empty batch so blocked moves never fall back to a stale
                // folder snapshot.
                if account.provider.eq_ignore_ascii_case("imap") && !batch.reset_folder {
                    sqlx::query(
                        "UPDATE folders SET uidvalidity = ?, updated_at = ? WHERE id = ?",
                    )
                    .bind(batch.remote_uidvalidity.map(i64::from))
                    .bind(&now)
                    .bind(&folder_id)
                    .execute(pool)
                    .await
                    .map_err(|err| err.to_string())?;
                }

                if batch.reset_folder {
                    let uidvalidity = batch.remote_uidvalidity.ok_or_else(|| {
                        format!("IMAP reset for {} has no UIDVALIDITY", folder.id)
                    })?;
                    externally_changed_threads.extend(reset_imap_folder(
                        pool, &account.id, &folder_id, &folder.id, uidvalidity, &mut state, &now,
                    ).await?);
                }

                if state.snapshot_after_batch(&folder.id, batch.reset_folder, snapshot_due, batch.snapshot_required) {
                    snapshot_folders.push((folder_id.clone(), folder.id.clone(), folder.name.clone()));
                } else if account.provider.eq_ignore_ascii_case("gmail")
                    && state.owes_resolutions(&folder.id)
                {
                    owed_folders.push((folder_id.clone(), folder.id.clone(), folder.name.clone()));
                }

                // Flag-only changes touch stored copies in place; a message not
                // stored here is fetched in full like any other new mail.
                if !batch.flag_updates.is_empty() {
                    let mut tx = begin_sync_write(pool, &account.id).await?;
                    let applied =
                        satchel_core::sync::folder_reconcile::apply_remote_flag_updates_in_transaction(
                            &mut tx,
                            &account.id,
                            &batch.flag_updates,
                            &fetch_started_at,
                        )
                        .await?;
                    // Flags a concurrent local change kept from applying are
                    // looked up on their own; the cursor does not wait.
                    satchel_core::sync::flag_rechecks::hold_in_transaction(
                        &mut tx,
                        &account.id,
                        &applied.stale,
                    )
                    .await?;
                    tx.commit().await.map_err(|err| err.to_string())?;
                    // Only a flag change; the thread keeps the place the user gave it.
                    flag_changed_threads.extend(applied.changed_threads);
                    // A bounded number of full lookups per account run, stored
                    // in groups. What is not settled leaves the cursor before
                    // its history record.
                    let resolution = resolve_unknown_flag_messages(
                        pool,
                        provider.as_ref(),
                        &FolderIngestContext {
                            app,
                            events,
                            account: &account,
                            config: &config,
                            folder_id: &folder_id,
                            folder_remote_id: &folder.id,
                            folder_type,
                        },
                        applied.unknown,
                        &mut unknown_flag_budget,
                        &mut externally_changed_threads,
                    )
                    .await?;
                    messages_synced += resolution.ingested;
                    // A lookup that did not finish leaves the cursor before
                    // its record.
                    if let Some((resume, failure)) = resolution.unsettled {
                        batch.next.cursor =
                            resume.or_else(|| state.cursors.get(&folder.id).cloned());
                        if let Some(failure) = failure {
                            batch.interruption.get_or_insert(failure);
                        }
                    }
                }

                let next_cursor = batch.next.cursor.take();

                externally_changed_threads.extend(
                    reconcile_remote_message_removals(pool, &account.id, &batch.removals).await?,
                );

                let ingest = ingest_folder_batch(
                    pool,
                    &FolderIngestContext {
                        app,
                        events,
                        account: &account,
                        config: &config,
                        folder_id: &folder_id,
                        folder_remote_id: &folder.id,
                        folder_type,
                    },
                    std::mem::take(&mut batch.messages),
                    &mut externally_changed_threads,
                )
                .await?;
                messages_synced += ingest.ingested;
                // Let a failing replacement retry before snapshots run. This
                // lasts at most MAX_INGEST_ATTEMPTS runs: an exhausted message
                // counts as skipped, not failed.
                if account.provider.eq_ignore_ascii_case("gmail") && ingest.failed > 0 {
                    snapshot_sync_complete = false;
                }

                // The cursor is written per folder, right after its own batch.
                // A failed savepoint retains the cursor until it succeeds or
                // exhausts quarantine, so healthy neighbors cannot hide it.
                let pop3_delete = (pop3_deletes_after_fetch && !ingest.persisted.is_empty())
                    .then(|| pop3_delete_mutation(&account.id, &ingest.persisted))
                    .transpose()?;
                if ingest.cursor_may_advance() {
                    if let Some(cursor) = next_cursor.as_ref() {
                        if let Some((remaining, total)) = backfill_stats(cursor) {
                            backfill_remaining_messages += remaining;
                            backfill_total_messages += total;
                        }
                        if backfill_pending(cursor) {
                            has_backfill_pending = true;
                        }
                        state.cursors.insert(folder.id.clone(), cursor.clone());
                    }
                } else {
                    blocked_folders.push(folder.name.clone());
                    blocked_messages += ingest.failed;
                }
                // Healthy POP3 messages may be deleted even while the old
                // cursor is retained for a failing message.
                persist_sync_cursors(
                    pool, &account.id, &state, queue.as_ref(), pop3_delete.as_ref(),
                ).await?;
                externally_changed_threads.extend(finalize_folder_ingest(
                    pool, &account, &folder_id, &ingest, next_cursor.as_deref(),
                    inbox_fetch_started_at.as_deref(), &now,
                ).await?);
                if ingest.failed > ingest.exhausted {
                    summary.failures.push(encoded_quarantined_messages(
                        &account.email,
                        &folder.name,
                        ingest.failed - ingest.exhausted,
                    ));
                }
                if ingest.exhausted > 0 {
                    summary.failures.push(encoded_skipped_messages(
                        &account.email,
                        &folder.name,
                        ingest.exhausted,
                    ));
                }
                if ingest.skipped > 0 {
                    tracing::info!(
                        account_id = %account.id,
                        folder = %folder.name,
                        skipped = ingest.skipped,
                        "quarantined messages were not ingested again"
                    );
                }
                if let Some(error) = batch.interruption {
                    let failure = encoded_folder_sync_failure(&account.email, &folder.name, error);
                    folder_fetch_failures.push(failure.clone());
                    summary.failures.push(failure);
                }

                folders_synced += 1;
            }

            if folder_selection == FolderSelection::All {
                externally_changed_threads.extend(
                    reconcile_missing_remote_folders(
                        pool,
                        &account.id,
                        &account.provider,
                        &available_folder_ids,
                        &sync_started_at,
                    )
                    .await?,
                );
            }

            if snapshot_sync_complete {
                // Snapshots list their folder. Owed IDs need lookups only.
                let passes = snapshot_folders.into_iter().map(|folder| (folder, true))
                    .chain(owed_folders.into_iter().map(|folder| (folder, false)));
                for ((folder_id, remote_folder_id, folder_name), listed) in passes {
                    if rejected().is_some() {
                        break;
                    }
                    let context = FolderIngestContext {
                        app, events, account: &account, config: &config,
                        folder_id: &folder_id, folder_remote_id: &remote_folder_id,
                        folder_type: "", // Gmail derives each target's type; other providers do not ingest here.
                    };
                    let result = if listed {
                        reconcile_folder_snapshot(pool, provider.as_ref(), &context, &mut state, queue.as_ref()).await
                    } else {
                        resolve_owed_snapshot_ids(pool, provider.as_ref(), &context, &mut state, queue.as_ref()).await
                    };
                    match result {
                        // Deferred IDs stay owed; the folder itself synced.
                        // Their holds wait in the state for a full sync.
                        Ok(progress) => {
                            externally_changed_threads.extend(progress.changed);
                            marker_changed_threads.extend(progress.markers_applied);
                            flag_changed_threads.extend(progress.flags_changed);
                        }
                        #[cfg(target_os = "android")]
                        Err(err) if CrossProcessSyncLease::was_lost(&err) => return Err(err),
                        Err(err) => summary.failures.push(encoded_folder_sync_failure(
                            &account.email, &folder_name, err,
                        )),
                    }
                }
            }
            if account.provider.eq_ignore_ascii_case("gmail") && rejected().is_none() {
                match recheck_held_flags(pool, provider.as_ref(), &account.id).await {
                    Ok(changed) => flag_changed_threads.extend(changed),
                    // They stay held for the next run.
                    Err(err) => {
                        tracing::warn!(account_id = %account.id, %err, "flag recheck deferred")
                    }
                }
            }
            if account.provider.eq_ignore_ascii_case("gmail") {
                let removed = repair_gmail_archive_duplicates(pool, &account.id).await?;
                if removed > 0 {
                    tracing::info!(
                        account_id = %account.id,
                        removed,
                        "removed synthetic archive copies of labelled Gmail messages"
                    );
                }
            }
            if account.provider.eq_ignore_ascii_case("imap") {
                let collapsed = deduplicate_cached_draft_autosaves(pool, &account.id).await?;
                if collapsed > 0 {
                    tracing::info!(
                        account_id = %account.id,
                        collapsed,
                        "collapsed cached IMAP draft autosave revisions"
                    );
                }
                let superseded = reconcile_sent_draft_autosaves(pool, &account.id).await?;
                if !superseded.is_empty() {
                    refresh_provider_thread_projections(
                        pool,
                        &superseded.iter().cloned().collect::<Vec<_>>(),
                    )
                    .await?;
                    externally_changed_threads.extend(superseded);
                }
            }
            reconcile_external_workflow_states(pool, &externally_changed_threads).await?;
            if snapshot_sync_complete {
                repair_stale_done_threads_in_inbox(pool, &account.id).await?;
            }
            if let Some(events) = events {
                externally_changed_threads.extend(marker_changed_threads);
                externally_changed_threads.extend(flag_changed_threads);
                if !externally_changed_threads.is_empty() {
                    events.publish(AppEvent::ThreadsUpdated(externally_changed_threads.into_iter().collect()));
                }
            }

            // Forget cursors for folders the provider no longer returns. A left
            // behind cursor keeps reporting its backfill as pending, and nothing
            // will ever finish it — which pins the frontend to its 5-second
            // catch-up poll for good.
            if folder_selection == FolderSelection::All {
                let retained: HashSet<String> = sqlx::query_scalar(
                    "SELECT COALESCE(remote_id, full_path) FROM folders WHERE account_id = ? AND folder_type != 'local'"
                ).bind(&account.id).fetch_all(pool).await.map_err(|error| error.to_string())?
                    .into_iter().collect();
                state.retain_folders(&retained);
                // Inbox polls drop their summary, so holds wait for a full
                // sync, which reports each once. Durable with the write below.
                let holds = std::mem::take(&mut state.unreported_holds);
                for (folder, held) in holds.into_iter().collect::<BTreeMap<_, _>>() {
                    let name = folder_names.get(&folder).unwrap_or(&folder);
                    summary.failures.push(encoded_held_snapshot_messages(
                        &account.email, name, held.len(),
                    ));
                }
            }

            // The retained cursor set and the snapshot timestamps are the last
            // state change of this run; the status write below no longer carries
            // cursors, they are already durable per folder.
            persist_sync_cursors(pool, &account.id, &state, queue.as_ref(), None).await?;

            // Reported as the account's own failure, not as a folder's.
            if let Some(message) = rejected() {
                return Err(message);
            }

            if !folder_fetch_failures.is_empty() {
                return Err(folder_fetch_failures.join("; "));
            }

            if !blocked_folders.is_empty() {
                let failure = encoded_folder_ingest_failure(
                    &account.email,
                    &blocked_folders,
                    blocked_messages,
                );
                // Also carried in the summary: the account error wraps this as
                // plain text, and the frontend needs the key and its parameters.
                summary.failures.push(failure.clone());
                return Err(failure);
            }

            let now = chrono::Utc::now().to_rfc3339();
            write_sync_status_with_park(pool, &account.id, sqlx::query(
                "UPDATE accounts
                 SET sync_status = 'idle',
                     last_sync_error = NULL,
                     last_sync_error_at = NULL,
                     sync_failing_since = NULL,
                     sync_progress_json = ?,
                     updated_at = ?
                 WHERE id = ?",
            )
                .bind(serde_json::json!({"phase": "complete"}).to_string())
                .bind(&now)
                .bind(&account.id), ParkChange::Unpark).await?;

            Ok((
                folders_synced,
                messages_synced,
                has_backfill_pending,
                backfill_remaining_messages,
                backfill_total_messages,
            ))
        })
        .await;

        match account_sync_result {
            Ok((
                folders_synced,
                messages_synced,
                has_backfill_pending,
                backfill_remaining_messages,
                backfill_total_messages,
            )) => {
                if previously_failed {
                    tracing::info!(account_id = %account.id, provider = %account.provider,
                        "account sync recovered");
                }
                summary.accounts_synced += 1;
                summary.folders_synced += folders_synced;
                summary.messages_synced += messages_synced;
                if has_backfill_pending {
                    summary.backfill_pending_accounts += 1;
                }
                summary.backfill_remaining_messages += backfill_remaining_messages;
                summary.backfill_total_messages += backfill_total_messages;
            }
            Err(error) => {
                #[cfg(target_os = "android")]
                if CrossProcessSyncLease::was_lost(&error) {
                    return Err(error);
                }
                let park = if rejected().is_some() {
                    ParkChange::Park(&account.config)
                } else {
                    ParkChange::Keep
                };
                let now = chrono::Utc::now().to_rfc3339();
                let since = failing_since.clone().unwrap_or_else(|| now.clone());
                let failure =
                    encoded_account_sync_failure(&account.email, &account.id, &error, &since);
                // The UI shows the translated form; the log is where the
                // server's own words and the timing survive.
                if previously_failed && previous_failure.as_deref() == Some(failure.as_str()) {
                    tracing::debug!(account_id = %account.id, "account sync still failing");
                } else {
                    tracing::warn!(account_id = %account.id, provider = %account.provider,
                        error = %error, "account sync failed");
                }
                write_sync_status_with_park(pool, &account.id, sqlx::query(
                    "UPDATE accounts
                     SET sync_status = 'error',
                         last_sync_error = ?,
                         last_sync_error_at = ?,
                         sync_failing_since = ?,
                         sync_progress_json = ?,
                         updated_at = ?
                     WHERE id = ?",
                )
                .bind(&failure)
                .bind(&now)
                .bind(&since)
                .bind(serde_json::json!({"phase": "error"}).to_string())
                .bind(&now)
                .bind(&account.id), park).await?;
                summary.accounts_failed += 1;
                if matches!(park, ParkChange::Park(_)) {
                    summary.accounts_parked += 1;
                }
                summary.failures.push(failure);
            }
        }

        Ok(())
    }).await;
    if let Err(error) = result {
        #[cfg(target_os = "android")]
        if CrossProcessSyncLease::was_lost(&error) {
            return Err(error);
        }
        tracing::warn!(account_id = %account_id, error = %error, "account sync failed");
        let now = chrono::Utc::now().to_rfc3339();
        let since = sqlx::query_scalar::<_, Option<String>>(
            "SELECT sync_failing_since FROM accounts WHERE id = ?",
        )
        .bind(account_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_else(|| now.clone());
        let failure = encoded_account_sync_failure(account_id, account_id, &error, &since);
        write_sync_status(
            pool,
            account_id,
            sqlx::query(
                "UPDATE accounts SET sync_status = 'error', last_sync_error = ?,
            last_sync_error_at = ?, sync_failing_since = ?, sync_progress_json = ?,
            updated_at = ? WHERE id = ?",
            )
            .bind(&failure)
            .bind(&now)
            .bind(&since)
            .bind(serde_json::json!({"phase": "error"}).to_string())
            .bind(&now)
            .bind(account_id),
        )
        .await?;
        summary.accounts_failed += 1;
        summary.failures.push(failure);
    }
    Ok(())
}

/// How much history the user wants kept with its body, if they have said.
///
/// `None` leaves the decision to the account config and the platform default —
/// three months on a phone, everything on a desktop. A stored 0 is the user
/// turning the limit off and has to survive as `Some(0)`, or the fallback would
/// quietly re-impose the very window they switched away from.
pub(crate) async fn stored_body_window_days(pool: &SqlitePool) -> Option<u32> {
    let raw: Option<String> =
        sqlx::query_scalar("SELECT value FROM app_settings WHERE key = 'sync.body_window_days'")
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    raw?.trim().parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::{
        encoded_account_sync_failure, ingest_folder_batch, persist_sync_cursors,
        prepare_folders_for_sync, FolderIngestContext, FolderSelection, ImapSyncState,
        MailAccountRow,
    };
    use crate::providers::traits::{MessageEnvelope, RemoteFolder};
    use satchel_core::db::connection_state::ConnectionStateRepository;
    use satchel_core::db::sync_quarantine::MAX_INGEST_ATTEMPTS;
    use sqlx::sqlite::SqlitePoolOptions;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn inbox_scope_keeps_only_inbox_while_full_sync_prioritizes_it() {
        let folders = || {
            vec![
                RemoteFolder {
                    id: "archive".into(),
                    name: "Archive".into(),
                    kind: Some("archive".into()),
                },
                RemoteFolder {
                    id: "inbox-id".into(),
                    name: "Posteingang".into(),
                    kind: Some("inbox".into()),
                },
                RemoteFolder {
                    id: "sent".into(),
                    name: "Gesendet".into(),
                    kind: Some("sent".into()),
                },
            ]
        };

        let mut full = folders();
        prepare_folders_for_sync("outlook", &mut full, FolderSelection::All);
        assert_eq!(full[0].kind.as_deref(), Some("inbox"));
        assert_eq!(full.len(), 3);

        let mut inbox = folders();
        prepare_folders_for_sync("outlook", &mut inbox, FolderSelection::Inbox);
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].kind.as_deref(), Some("inbox"));
    }

    async fn sync_pool() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        seed_sync_pool(&pool).await;
        pool
    }

    async fn seed_sync_pool(pool: &sqlx::SqlitePool) {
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
        for (id, name) in [("inbox", "INBOX"), ("archive", "Archive")] {
            sqlx::query(
                "INSERT INTO folders
                 (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, ?, 'inbox', ?, '', '')",
            )
            .bind(id)
            .bind(name)
            .bind(name)
            .bind(name)
            .execute(pool)
            .await
            .expect("folder");
        }
    }

    #[tokio::test]
    async fn gmail_snapshot_membership_scans_the_local_folder_once() {
        use crate::providers::traits::RemoteMessageState;
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let pool = sync_pool().await;
        sqlx::query(
            "WITH RECURSIVE ids(n) AS (VALUES (1) UNION ALL SELECT n+1 FROM ids WHERE n < 20000)
             INSERT INTO messages (id, account_id, folder_id, remote_id, from_address, to_addresses, date, created_at, updated_at)
             SELECT printf('m%05d', n), 'account', 'inbox', printf('r%05d', n), 'a@a.test', '[]', '', '', '' FROM ids",
        ).execute(&pool).await.unwrap();
        let present: Vec<_> = (1..=10000)
            .map(|n| RemoteMessageState {
                remote_id: format!("r{n:05}"),
                is_read: None,
                is_starred: None,
                workflow_marker: None,
            })
            .collect();
        let ops = Arc::new(AtomicUsize::new(0));
        {
            let mut connection = pool.acquire().await.unwrap();
            let ops = ops.clone();
            connection
                .lock_handle()
                .await
                .unwrap()
                .set_progress_handler(1000, move || {
                    ops.fetch_add(1000, Ordering::Relaxed);
                    true
                });
        }
        let resolved = HashSet::from(["r10001".into(), "r10002".into()]);
        let owed = HashSet::from(["r10002".into(), "vanished-copy".into()]);
        let candidates = super::gmail_snapshot_candidates(
            &pool,
            "account",
            "inbox",
            &present,
            Some(&resolved),
            Some(&owed),
        )
        .await
        .unwrap();
        assert_eq!(candidates.len(), 10000);
        assert_eq!(candidates[0], "r10002");
        assert_eq!(candidates.last().unwrap(), "vanished-copy");
        assert!(
            ops.load(Ordering::Relaxed) < 400_000,
            "local folder scan grew beyond one pass"
        );
    }

    fn account_row() -> MailAccountRow {
        MailAccountRow {
            id: "account".into(),
            display_name: "Account".into(),
            email: "account@example.com".into(),
            provider: "imap".into(),
            config: "{}".into(),
            sync_state: None,
            outlook_immutable_ids_migrated: 1,
            ingest_cutoff: None,
        }
    }

    fn envelope(remote_id: &str) -> MessageEnvelope {
        serde_json::from_value(serde_json::json!({
            "remote_id": remote_id,
            "remote_thread_id": null,
            "subject": "Subject",
            "snippet": "",
            "from_address": "sender@example.com",
            "from_name": null,
            "to_addresses": [],
            "cc_addresses": [],
            "date_rfc3339": "2026-01-01T00:00:00Z",
            "body_text": null,
            "body_html": null,
        }))
        .expect("envelope")
    }

    async fn ingest(
        pool: &sqlx::SqlitePool,
        account: &MailAccountRow,
        folder_id: &str,
        messages: Vec<MessageEnvelope>,
    ) -> super::FolderIngestOutcome {
        let mut externally_changed_threads = HashSet::new();
        ingest_folder_batch(
            pool,
            &FolderIngestContext {
                app: None,
                events: None,
                account,
                config: &crate::commands::accounts::AccountConfig::from_plaintext("{}"),
                folder_id,
                folder_remote_id: "INBOX",
                folder_type: "inbox",
            },
            messages,
            &mut externally_changed_threads,
        )
        .await
        .expect("ingest")
    }

    async fn stored_cursors(pool: &sqlx::SqlitePool) -> HashMap<String, String> {
        let raw: Option<String> = sqlx::query_scalar("SELECT sync_state FROM accounts")
            .fetch_one(pool)
            .await
            .expect("sync state");
        serde_json::from_str::<ImapSyncState>(raw.as_deref().unwrap_or("{}"))
            .expect("sync state json")
            .cursors
    }

    #[tokio::test]
    async fn a_cursor_write_rejects_an_expired_and_a_superseded_lease() {
        use crate::sync::leases::CrossProcessSyncLease;
        use crate::sync::queue::SyncQueue;

        let pool = sync_pool().await;
        let queue = SyncQueue::new();
        let old = CrossProcessSyncLease::acquire(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        sqlx::query("UPDATE account_sync_leases SET lease_expires_at = '2000-01-01T00:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();

        let mut stale = ImapSyncState::default();
        stale.cursors.insert("INBOX".into(), "stale".into());
        let result = old
            .run(persist_sync_cursors(&pool, "account", &stale, &queue, None))
            .await;
        assert!(CrossProcessSyncLease::was_lost(&result.unwrap_err()));

        let successor = CrossProcessSyncLease::acquire(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        let mut current = ImapSyncState::default();
        current.cursors.insert("INBOX".into(), "current".into());
        successor
            .run(persist_sync_cursors(
                &pool, "account", &current, &queue, None,
            ))
            .await
            .unwrap();

        let result = old
            .run(persist_sync_cursors(&pool, "account", &stale, &queue, None))
            .await;
        assert!(CrossProcessSyncLease::was_lost(&result.unwrap_err()));
        assert_eq!(stored_cursors(&pool).await, current.cursors);
        old.release().await;
        successor.release().await;
    }

    /// One unusable message used to abort the account before any cursor was
    /// written — including the cursors of every folder that had synced fine.
    #[tokio::test]
    async fn a_failing_message_does_not_discard_other_folder_cursors() {
        let pool = sync_pool().await;
        let account = account_row();
        let mut state = ImapSyncState::default();

        let healthy = ingest(&pool, &account, "inbox", vec![envelope("1")]).await;
        assert_eq!(healthy.ingested, 1);
        assert!(healthy.cursor_may_advance());
        state.cursors.insert("INBOX".into(), "cursor-1".into());
        persist_sync_cursors(
            &pool,
            &account.id,
            &state,
            &crate::sync::queue::SyncQueue::new(),
            None,
        )
        .await
        .expect("persist cursor");

        // Second folder: its row is missing, so the message insert trips the
        // foreign key on `folder_id`.
        let broken = ingest(&pool, &account, "missing-folder", vec![envelope("2")]).await;
        assert_eq!(broken.ingested, 0);
        assert_eq!(broken.failed, 1);
        assert!(!broken.cursor_may_advance());

        assert_eq!(
            stored_cursors(&pool).await.get("INBOX").map(String::as_str),
            Some("cursor-1")
        );
        let quarantined: Vec<(String, i64)> =
            sqlx::query_as("SELECT remote_id, attempts FROM sync_quarantine")
                .fetch_all(&pool)
                .await
                .expect("quarantine");
        assert_eq!(quarantined, vec![("2".to_string(), 1)]);
    }

    #[tokio::test]
    async fn an_exhausted_quarantine_entry_is_skipped_and_the_cursor_advances() {
        let pool = sync_pool().await;
        let account = account_row();
        sqlx::query(
            "INSERT INTO sync_quarantine
             (account_id, folder_id, remote_id, attempts, last_error, first_failed_at, last_failed_at)
             VALUES ('account', 'missing-folder', '2', ?, 'broken', '', '')",
        )
        .bind(MAX_INGEST_ATTEMPTS)
        .execute(&pool)
        .await
        .expect("quarantine seed");

        let outcome = ingest(&pool, &account, "missing-folder", vec![envelope("2")]).await;

        assert_eq!(outcome.skipped, 1);
        assert_eq!(outcome.failed, 0);
        assert!(outcome.cursor_may_advance());
        let attempts: i64 = sqlx::query_scalar("SELECT attempts FROM sync_quarantine")
            .fetch_one(&pool)
            .await
            .expect("attempts");
        assert_eq!(attempts, MAX_INGEST_ATTEMPTS);
    }

    #[tokio::test]
    async fn a_batch_with_unexhausted_failures_keeps_its_cursor() {
        let pool = sync_pool().await;
        let account = account_row();
        sqlx::query(
            "CREATE TRIGGER reject_broken_messages BEFORE INSERT ON messages
             WHEN new.remote_id LIKE 'broken-%'
             BEGIN SELECT RAISE(ABORT, 'message rejected'); END",
        )
        .execute(&pool)
        .await
        .expect("trigger");
        let messages = (0..10)
            .map(|index| {
                envelope(&if index < 8 {
                    format!("broken-{index}")
                } else {
                    format!("{index}")
                })
            })
            .collect::<Vec<_>>();

        let outcome = ingest(&pool, &account, "inbox", messages).await;

        assert_eq!(outcome.ingested, 2);
        assert_eq!(outcome.failed, 8);
        assert!(!outcome.cursor_may_advance());
    }

    #[tokio::test]
    async fn one_failed_message_in_a_small_batch_is_retried_until_exhausted() {
        let server = Pop3Fake::spawn(vec![(1, "uidl-1"), (2, "broken-2"), (3, "uidl-3")]).await;
        let pool = pop3_pool(server.port, true).await;
        sqlx::query(
            "CREATE TRIGGER reject_broken_messages BEFORE INSERT ON messages
            WHEN new.remote_id = 'broken-2' BEGIN SELECT RAISE(ABORT, 'busy'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        for attempt in 1..=MAX_INGEST_ATTEMPTS {
            sync_pop3_account(&pool).await;
            let attempts: i64 = sqlx::query_scalar(
                "SELECT attempts FROM sync_quarantine WHERE remote_id = 'broken-2'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(attempts, attempt);
        }
        sync_pop3_account(&pool).await;
        let attempts: i64 =
            sqlx::query_scalar("SELECT attempts FROM sync_quarantine WHERE remote_id = 'broken-2'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(attempts, MAX_INGEST_ATTEMPTS);
        assert!(!stored_cursors(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_failed_inbox_fetch_keeps_the_notification_cutoff() {
        let server = Pop3Fake::spawn(vec![(1, "fail-listing")]).await;
        let pool = pop3_pool(server.port, true).await;
        let cutoff = "2026-01-01T00:00:00Z";
        let last_sync = "2026-01-01T00:01:00Z";
        sqlx::query("UPDATE accounts SET last_sync_at = ?, incoming_effects_cutoff = ?")
            .bind(last_sync)
            .bind(cutoff)
            .execute(&pool)
            .await
            .unwrap();
        let summary = sync_pop3_account(&pool).await;
        assert!(!summary.failures.is_empty());
        assert_eq!(summary.accounts_failed, 1);
        let actual: (String, String) =
            sqlx::query_as("SELECT last_sync_at, incoming_effects_cutoff FROM accounts")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(actual, (last_sync.into(), cutoff.into()));
    }

    #[tokio::test]
    async fn account_deadline_releases_the_run_lock() {
        let lock = crate::sync::leases::sync_run_lock("deadline-test");
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            super::account_run_with_deadline(std::time::Duration::from_millis(50), async {
                let _guard = lock.lock().await;
                std::future::pending::<Result<(), String>>().await
            }),
        )
        .await;
        assert!(result.is_ok(), "account run escaped its deadline");
        assert!(result.unwrap().unwrap_err().contains("timed out"));
        assert!(lock.try_lock().is_ok());
    }

    #[tokio::test]
    async fn waiting_for_the_account_lock_does_not_count_against_the_deadline() {
        let lock = crate::sync::leases::sync_run_lock("deadline-wait-test");
        let held = lock.clone().lock_owned().await;
        let release = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
            drop(held);
        });
        let result = super::account_run_exclusive("deadline-wait-test", async {
            super::account_run_with_deadline(std::time::Duration::from_millis(50), async {
                Ok::<_, String>("ran")
            })
            .await
        })
        .await;
        release.await.unwrap();
        assert_eq!(result, Ok("ran"));
    }

    #[tokio::test]
    async fn receive_time_filters_notifications_without_changing_the_displayed_date() {
        let pool = sync_pool().await;
        let account = account_row();
        let now = chrono::Utc::now();
        let cutoff = (now - chrono::TimeDelta::minutes(5)).to_rfc3339();
        sqlx::query("UPDATE accounts SET last_sync_at = ?")
            .bind(cutoff)
            .execute(&pool)
            .await
            .unwrap();
        let mut message = envelope("received");
        message.date_rfc3339 = (now - chrono::TimeDelta::minutes(10)).to_rfc3339();
        message.received_at_rfc3339 = Some(now.to_rfc3339());
        let display_date = message.date_rfc3339.clone();
        let outcome = ingest(&pool, &account, "inbox", vec![message]).await;
        assert_eq!(outcome.ingested, 1);
        let (date, received_at, state): (String, String, String) = sqlx::query_as(
            "SELECT m.date, m.received_at, o.state FROM messages m JOIN notification_outbox o ON o.message_id = m.id")
            .fetch_one(&pool).await.unwrap();
        assert_eq!(date, display_date);
        assert_eq!(received_at, now.to_rfc3339());
        assert_eq!(state, "pending");
    }

    #[tokio::test]
    async fn successful_inbox_fetch_uses_its_start_time_as_the_cutoff() {
        let pool = sync_pool().await;
        let started_at = "2026-10-12T10:00:00Z";
        super::stamp_inbox_fetch(&pool, "account", started_at, true)
            .await
            .unwrap();
        let actual: (String, String) =
            sqlx::query_as("SELECT last_sync_at, incoming_effects_cutoff FROM accounts")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(actual, (started_at.into(), started_at.into()));
    }

    #[tokio::test]
    async fn a_gmail_history_run_that_stopped_early_keeps_the_incoming_effects_cutoff() {
        let pool = sync_pool().await;
        sqlx::query("UPDATE accounts SET provider = 'gmail', incoming_effects_cutoff = '2026-10-01T00:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();
        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        let outcome = super::FolderIngestOutcome::default();
        let cutoff = |pool: sqlx::SqlitePool| async move {
            sqlx::query_scalar::<_, String>("SELECT incoming_effects_cutoff FROM accounts")
                .fetch_one(&pool)
                .await
                .unwrap()
        };
        // 301 messages touched, 300 handled: the rest arrives on a later run.
        let behind = r#"{"history_id":"20","history_behind":true}"#;
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &outcome,
            Some(behind),
            Some("2026-10-12T10:00:00Z"),
            "now",
        )
        .await
        .unwrap();
        assert_eq!(cutoff(pool.clone()).await, "2026-10-01T00:00:00Z");
        let done = r#"{"history_id":"30"}"#;
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &outcome,
            Some(done),
            Some("2026-10-12T10:05:00Z"),
            "now",
        )
        .await
        .unwrap();
        assert_eq!(cutoff(pool.clone()).await, "2026-10-12T10:05:00Z");

        // A custom label still has deferred history: a current Inbox must not
        // move the cutoff past it.
        let state = super::ImapSyncState {
            cursors: [("label".to_string(), behind.to_string())].into(),
            ..Default::default()
        };
        super::persist_sync_cursors(
            &pool,
            "account",
            &state,
            &crate::sync::queue::SyncQueue::new(),
            None,
        )
        .await
        .unwrap();
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &outcome,
            Some(done),
            Some("2026-10-12T10:10:00Z"),
            "now",
        )
        .await
        .unwrap();
        assert_eq!(cutoff(pool.clone()).await, "2026-10-12T10:05:00Z");
        super::persist_sync_cursors(
            &pool,
            "account",
            &super::ImapSyncState::default(),
            &crate::sync::queue::SyncQueue::new(),
            None,
        )
        .await
        .unwrap();
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &outcome,
            Some(done),
            Some("2026-10-12T10:15:00Z"),
            "now",
        )
        .await
        .unwrap();
        assert_eq!(cutoff(pool).await, "2026-10-12T10:15:00Z");
    }

    #[tokio::test]
    async fn successful_inbox_fetch_preserves_a_later_cutoff() {
        let pool = sync_pool().await;
        let later = "2020-01-01T01:00:00+01:00";
        sqlx::query("UPDATE accounts SET incoming_effects_cutoff = ?")
            .bind(later)
            .execute(&pool)
            .await
            .unwrap();
        let started_at = "2019-12-31T23:59:00Z";
        super::stamp_inbox_fetch(&pool, "account", started_at, true)
            .await
            .unwrap();
        let actual: (String, String) =
            sqlx::query_as("SELECT last_sync_at, incoming_effects_cutoff FROM accounts")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(actual, (started_at.into(), later.into()));

        // The clock was set far ahead on a previous run and has been corrected.
        sqlx::query("UPDATE accounts SET incoming_effects_cutoff = '2999-01-01'")
            .execute(&pool)
            .await
            .unwrap();
        super::stamp_inbox_fetch(&pool, "account", started_at, true)
            .await
            .unwrap();
        let cutoff: String = sqlx::query_scalar("SELECT incoming_effects_cutoff FROM accounts")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(cutoff, started_at);
    }

    #[tokio::test]
    async fn a_transient_ingest_failure_is_stored_on_the_next_run() {
        let server = Pop3Fake::spawn(vec![(1, "uidl-1"), (2, "broken-2"), (3, "uidl-3")]).await;
        let pool = pop3_pool(server.port, true).await;
        sqlx::query(
            "CREATE TRIGGER reject_one_message BEFORE INSERT ON messages
            WHEN new.remote_id = 'broken-2' BEGIN SELECT RAISE(ABORT, 'busy'); END",
        )
        .execute(&pool)
        .await
        .unwrap();
        let first = sync_pop3_account(&pool).await;
        assert_eq!(first.accounts_failed, 1);
        assert!(stored_cursors(&pool).await.is_empty());
        sqlx::query("DROP TRIGGER reject_one_message")
            .execute(&pool)
            .await
            .unwrap();
        let second = sync_pop3_account(&pool).await;
        assert_eq!(second.accounts_failed, 0);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 3);
        let quarantined: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_quarantine")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(quarantined, 0);
        assert!(!stored_cursors(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn reset_retries_do_not_keep_a_cursor_from_the_previous_generation() {
        let pool = sync_pool().await;
        let mut state = ImapSyncState::default();
        state
            .cursors
            .insert("INBOX".into(), "old-generation".into());
        state
            .cursors
            .insert("Archive".into(), "archive-cursor".into());
        state
            .folder_snapshot_at
            .insert("INBOX".into(), "old-snapshot".into());
        let quarantine = satchel_core::db::sync_quarantine::SyncQuarantineRepository::new(&pool);
        quarantine
            .record_failure("account", "inbox", "42", "busy")
            .await
            .unwrap();
        super::reset_imap_folder(&pool, "account", "inbox", "INBOX", 2, &mut state, "now")
            .await
            .unwrap();
        let stored = stored_cursors(&pool).await;
        assert!(!stored.contains_key("INBOX"));
        assert_eq!(
            stored.get("Archive").map(String::as_str),
            Some("archive-cursor")
        );
        assert!(!state.folder_snapshot_at.contains_key("INBOX"));
        assert!(!quarantine
            .load_folder("account", "inbox")
            .await
            .unwrap()
            .contains("42"));
    }

    #[tokio::test]
    async fn imap_generation_recovery_keeps_late_page_thread_metadata_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(dir.path().join("satchel.db"))
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .connect_with(options.clone())
            .await
            .unwrap();
        seed_sync_pool(&pool).await;

        let account = account_row();
        let old_cutoff = (chrono::Utc::now() - chrono::TimeDelta::minutes(5)).to_rfc3339();
        sqlx::query("UPDATE accounts SET last_sync_at = ?")
            .bind(&old_cutoff)
            .execute(&pool)
            .await
            .unwrap();
        let mut late = envelope("42");
        late.message_id_header = Some("<survives@example.test>".into());
        late.remote_uidvalidity = Some(7);
        late.received_at_rfc3339 = Some(chrono::Utc::now().to_rfc3339());
        let mut vanished = envelope("43");
        vanished.message_id_header = Some("<vanishes@example.test>".into());
        vanished.remote_uidvalidity = Some(7);
        ingest(&pool, &account, "inbox", vec![late.clone(), vanished]).await;
        sqlx::raw_sql(
            "INSERT INTO threads (id,account_id,subject,last_message_date,created_at,updated_at)
             VALUES ('legacy-thread','account','Subject','','','');
             UPDATE messages SET thread_id = 'legacy-thread' WHERE remote_id = '42';
             INSERT INTO tags (id,name) VALUES ('saved','Saved');
             INSERT INTO topics (id,name,created_at,updated_at) VALUES ('topic','Topic','','');
             INSERT INTO thread_tags (thread_id,tag_id)
                SELECT thread_id,'saved' FROM messages;
             INSERT INTO workflow_events (id,thread_id,from_state,to_state,reason,created_at)
                SELECT 'event-' || remote_id,thread_id,'inbox','todo','user','' FROM messages;
             INSERT INTO topic_items (topic_id,item_type,item_id,added_at)
                SELECT 'topic','thread',thread_id,'' FROM messages;",
        )
        .execute(&pool)
        .await
        .unwrap();

        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.ingest_cutoff.as_deref(), Some(old_cutoff.as_str()));
        let mut state = ImapSyncState::default();
        super::reset_imap_folder(&pool, "account", "inbox", "INBOX", 8, &mut state, "now")
            .await
            .unwrap();
        let mut first = envelope("42"); // This UID now belongs to a different message.
        first.remote_uidvalidity = Some(8);
        let first = ingest(&pool, &account, "inbox", vec![first]).await;
        let partial = r#"{"high_uid":42,"uidvalidity":8,"backfill_next_seq":2}"#;
        let queue = super::SyncQueue::new();
        state.cursors.insert("INBOX".into(), partial.into());
        persist_sync_cursors(&pool, "account", &state, &queue, None)
            .await
            .unwrap();
        let partial_started_at = "2099-01-01T00:00:00Z";
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &first,
            Some(partial),
            Some(partial_started_at),
            "now",
        )
        .await
        .unwrap();
        pool.close().await;

        let pool = SqlitePoolOptions::new()
            .connect_with(options)
            .await
            .unwrap();
        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.ingest_cutoff.as_deref(), Some(old_cutoff.as_str()));
        let status = ConnectionStateRepository::new(&pool)
            .snapshot()
            .await
            .unwrap();
        assert_eq!(status.last_sync_at.as_deref(), Some(partial_started_at));
        assert_eq!(
            stored_cursors(&pool).await.get("INBOX").map(String::as_str),
            Some(partial)
        );
        let reused_uid_thread: String =
            sqlx::query_scalar("SELECT thread_id FROM messages WHERE remote_id = '42'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_ne!(reused_uid_thread, "legacy-thread");
        late.remote_id = "2".into();
        late.remote_uidvalidity = Some(8);
        let outcome = ingest(&pool, &account, "inbox", vec![late]).await;
        let complete = r#"{"high_uid":42,"uidvalidity":8,"backfill_next_seq":0}"#;
        state.cursors.insert("INBOX".into(), complete.into());
        persist_sync_cursors(&pool, "account", &state, &queue, None)
            .await
            .unwrap();
        let complete_started_at = "2099-01-01T00:01:00Z";
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &outcome,
            Some(complete),
            Some(complete_started_at),
            "now",
        )
        .await
        .unwrap();
        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.ingest_cutoff.as_deref(), Some(complete_started_at));
        let restored: (String, String, String, String) = sqlx::query_as(
            "SELECT m.thread_id, e.id, i.topic_id, n.state FROM messages m
             JOIN thread_tags t ON t.thread_id = m.thread_id AND t.tag_id = 'saved'
             JOIN workflow_events e ON e.thread_id = m.thread_id
             JOIN topic_items i ON i.item_id = m.thread_id AND i.item_type = 'thread'
             JOIN notification_outbox n ON n.message_id = m.id WHERE m.remote_id = '2'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            restored,
            (
                "legacy-thread".into(),
                "event-42".into(),
                "topic".into(),
                "dismissed".into()
            )
        );
        let remaining: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM imap_generation_recovery),
                    (SELECT COUNT(*) FROM thread_tags),
                    (SELECT COUNT(*) FROM workflow_events),
                    (SELECT COUNT(*) FROM topic_items)",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(remaining, (0, 1, 1, 1));
    }

    #[tokio::test]
    async fn imap_incremental_pages_keep_deferred_mail_eligible_for_rules_and_notifications() {
        let pool = sync_pool().await;
        let cutoff = "2026-01-01T00:00:00Z";
        let started_at = "2026-01-01T00:10:00Z";
        sqlx::query("UPDATE accounts SET last_sync_at = ?")
            .bind(cutoff)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            r#"INSERT INTO rules (id,name,trigger_type,trigger_config,actions,is_active,created_at,updated_at)
             VALUES ('rule','Prioritise','on_receive','{"from_contains":"sender"}','["set_priority:2"]',1,'','')"#,
        ).execute(&pool).await.unwrap();
        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.ingest_cutoff.as_deref(), Some(cutoff));
        let pending = r#"{"high_uid":1,"incremental_pending":1,"backfill_next_seq":2}"#;
        let mut early = envelope("1");
        early.from_address = "other@example.test".into();
        let first = ingest(&pool, &account, "inbox", vec![early]).await;
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &first,
            Some(pending),
            Some(started_at),
            started_at,
        )
        .await
        .unwrap();

        let status = ConnectionStateRepository::new(&pool)
            .snapshot()
            .await
            .unwrap();
        assert_eq!(status.last_sync_at.as_deref(), Some(started_at));
        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.ingest_cutoff.as_deref(), Some(cutoff));
        let mut deferred = envelope("2");
        deferred.received_at_rfc3339 = Some("2026-01-01T00:05:00Z".into());
        let outcome = ingest(&pool, &account, "inbox", vec![deferred]).await;
        let (rule_applied, notification): (bool, String) = sqlx::query_as(
            "SELECT EXISTS(SELECT 1 FROM threads t WHERE t.id = m.thread_id AND t.priority = 2), n.state
             FROM messages m JOIN notification_outbox n ON n.message_id = m.id WHERE m.remote_id = '2'",
        ).fetch_one(&pool).await.unwrap();
        assert_eq!((rule_applied, notification.as_str()), (true, "pending"));

        let caught_up = r#"{"high_uid":2,"incremental_pending":0,"backfill_next_seq":2}"#;
        let caught_up_at = "2026-01-01T00:11:00Z";
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &outcome,
            Some(caught_up),
            Some(caught_up_at),
            caught_up_at,
        )
        .await
        .unwrap();
        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.ingest_cutoff.as_deref(), Some(caught_up_at));
    }

    #[tokio::test]
    async fn an_initial_partial_inbox_sync_preserves_first_sync_cutoff_fallbacks() {
        let pool = sync_pool().await;
        let now = chrono::Utc::now();
        let created_at = (now - chrono::TimeDelta::minutes(10)).to_rfc3339();
        sqlx::query("UPDATE accounts SET created_at = ?")
            .bind(&created_at)
            .execute(&pool)
            .await
            .unwrap();
        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        let started_at = now.to_rfc3339();
        super::finalize_folder_ingest(
            &pool,
            &account,
            "inbox",
            &super::FolderIngestOutcome::default(),
            Some(r#"{"high_uid":1,"incremental_pending":1}"#),
            Some(&started_at),
            &started_at,
        )
        .await
        .unwrap();

        let account = MailAccountRow::load(&pool, "account")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(account.ingest_cutoff.as_deref(), Some(created_at.as_str()));
        let mut deferred = envelope("2");
        // The notification trigger's first-sync fallback is fifteen minutes.
        deferred.received_at_rfc3339 = Some((now - chrono::TimeDelta::minutes(12)).to_rfc3339());
        ingest(&pool, &account, "inbox", vec![deferred]).await;
        let state: String = sqlx::query_scalar("SELECT state FROM notification_outbox")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "pending");
    }

    #[tokio::test]
    async fn one_failed_savepoint_keeps_the_cursor_until_a_retry_succeeds() {
        let pool = sync_pool().await;
        let account = account_row();
        sqlx::query("CREATE TRIGGER reject_one BEFORE INSERT ON messages WHEN new.remote_id = 'broken' BEGIN SELECT RAISE(ABORT, 'busy'); END").execute(&pool).await.unwrap();
        let first = ingest(
            &pool,
            &account,
            "inbox",
            vec![
                envelope("healthy-1"),
                envelope("broken"),
                envelope("healthy-2"),
            ],
        )
        .await;
        assert_eq!(first.ingested, 2);
        assert!(!first.cursor_may_advance());
        sqlx::query("DROP TRIGGER reject_one")
            .execute(&pool)
            .await
            .unwrap();
        let second = ingest(
            &pool,
            &account,
            "inbox",
            vec![
                envelope("healthy-1"),
                envelope("broken"),
                envelope("healthy-2"),
            ],
        )
        .await;
        assert!(second.cursor_may_advance());
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM messages")
                .fetch_one(&pool)
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_quarantine")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
    }

    /// A scriptable POP3 server that records every command it is sent.
    ///
    /// Deletion is the one POP3 operation that cannot be taken back, so the
    /// tests below assert on the wire rather than on our own bookkeeping.
    struct Pop3Fake {
        port: u16,
        commands: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    }

    impl Pop3Fake {
        async fn spawn(messages: Vec<(u32, &'static str)>) -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let port = listener.local_addr().expect("address").port();
            let commands = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let log = commands.clone();
            tokio::spawn(async move {
                let mut first_connection = true;
                while let Ok((socket, _)) = listener.accept().await {
                    let log = log.clone();
                    let mut messages = messages.clone();
                    if !first_connection && messages.iter().any(|(_, uidl)| *uidl == "oversized") {
                        // POP3 numbers belong to the session, so a reconnect
                        // must use the latest mapping for the same UIDLs.
                        messages.reverse();
                        for (index, (number, _)) in messages.iter_mut().enumerate() {
                            *number = index as u32 + 1;
                        }
                    }
                    first_connection = false;
                    tokio::spawn(async move { serve_pop3(socket, messages, log).await });
                }
            });
            Self { port, commands }
        }

        fn commands(&self) -> Vec<String> {
            self.commands.lock().expect("commands").clone()
        }
    }

    async fn serve_pop3(
        socket: tokio::net::TcpStream,
        messages: Vec<(u32, &'static str)>,
        log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

        let (reader, mut writer) = socket.into_split();
        let mut reader = tokio::io::BufReader::new(reader);
        if writer.write_all(b"+OK fake ready\r\n").await.is_err() {
            return;
        }
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            let command = line.trim().to_string();
            log.lock().expect("commands").push(command.clone());
            if command.starts_with("UIDL") && messages.iter().any(|(_, id)| *id == "fail-listing") {
                return;
            }
            let login_refusal = messages.iter().find_map(|(_, id)| match *id {
                "reject-auth" => Some("-ERR [AUTH] invalid password\r\n"),
                "reject-busy" => Some("-ERR [IN-USE] mailbox locked\r\n"),
                _ => None,
            });
            let response = if command.starts_with("PASS") && login_refusal.is_some() {
                login_refusal.unwrap_or_default().to_string()
            } else if command.starts_with("UIDL") {
                let mut body = String::from("+OK listing\r\n");
                for (number, uidl) in &messages {
                    body.push_str(&format!("{number} {uidl}\r\n"));
                }
                body.push_str(".\r\n");
                body
            } else if let Some(number) = command.strip_prefix("RETR ") {
                match number.trim().parse::<u32>().ok().and_then(|number| {
                    messages
                        .iter()
                        .find(|(candidate, _)| *candidate == number)
                        .map(|(_, uidl)| *uidl)
                }) {
                    Some("refused") => "-ERR message unavailable\r\n".to_string(),
                    // Leave the line and response open. A client waiting to
                    // drain either will stall this sync.
                    Some("oversized") => format!("+OK message\r\n{}", "x".repeat(1024 * 1024)),
                    Some("truncated") => {
                        let _ = writer.write_all(b"+OK message\r\nSubject: partial").await;
                        return;
                    }
                    Some(uidl) => format!(
                        "+OK message\r\nMessage-ID: <{uidl}@example.test>\r\n\
                         From: Sender <sender@example.test>\r\n\
                         To: me@example.test\r\n\
                         Subject: {uidl}\r\n\
                         Date: Thu, 01 Jan 2026 00:00:00 +0000\r\n\r\nBody\r\n.\r\n"
                    ),
                    None => "-ERR no such message\r\n".to_string(),
                }
            } else {
                "+OK\r\n".to_string()
            };
            if writer.write_all(response.as_bytes()).await.is_err() {
                return;
            }
            if command.starts_with("QUIT") {
                return;
            }
        }
    }

    async fn pop3_pool(port: u16, leave_on_server: bool) -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        let config = serde_json::json!({
            "pop3": {
                "host": "127.0.0.1",
                "port": port,
                "tls": false,
                "plaintext_test_server": true,
                "username": "me@example.test",
                "password": "secret",
                "leave_on_server": leave_on_server,
            }
        })
        .to_string();
        satchel_core::utils::crypto::seed_master_key_for_tests();
        let config =
            crate::commands::accounts::encrypt_account_config("pop3-account", &config).unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('pop3-account', 'Pop', 'me@example.test', 'pop3', ?, '', '', '')",
        )
        .bind(config)
        .execute(&pool)
        .await
        .expect("account");
        pool
    }

    async fn sync_pop3_account(pool: &sqlx::SqlitePool) -> super::MailboxSyncSummary {
        super::sync_mailboxes(
            pool,
            super::MailboxSyncRequest {
                events: None,
                app: None,
                accounts: super::AccountSelection::One("pop3-account"),
                folders: FolderSelection::All,
                manual: false,
            },
        )
        .await
        .expect("sync")
    }

    async fn queued_delete_refs(pool: &sqlx::SqlitePool) -> Vec<Vec<String>> {
        let payloads: Vec<String> =
            sqlx::query_scalar("SELECT payload FROM sync_queue WHERE action_type = ?")
                .bind(super::ACTION_REMOTE_MUTATION)
                .fetch_all(pool)
                .await
                .expect("queue rows");
        payloads
            .iter()
            .filter_map(|payload| {
                match serde_json::from_str::<super::RemoteMutationPayload>(payload).ok()? {
                    super::RemoteMutationPayload::Delete { refs } => Some(
                        refs.into_iter()
                            .map(|message| message.remote_id)
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                }
            })
            .collect()
    }

    /// The fetch session must never delete: only the ingest knows whether a
    /// message survived the trip into SQLite.
    #[tokio::test]
    async fn pop3_deletes_only_what_was_persisted() {
        let server = Pop3Fake::spawn(vec![(1, "uidl-1"), (2, "broken-2"), (3, "uidl-3")]).await;
        let pool = pop3_pool(server.port, false).await;
        sqlx::query(
            "CREATE TRIGGER reject_broken_messages BEFORE INSERT ON messages
             WHEN new.remote_id LIKE 'broken-%'
             BEGIN SELECT RAISE(ABORT, 'message rejected'); END",
        )
        .execute(&pool)
        .await
        .expect("trigger");

        sync_pop3_account(&pool).await;

        assert!(!server
            .commands()
            .iter()
            .any(|command| command.starts_with("DELE")));
        assert_eq!(
            queued_delete_refs(&pool).await,
            vec![vec!["uidl-1".to_string(), "uidl-3".to_string()]]
        );
        let quarantined: Vec<String> = sqlx::query_scalar("SELECT remote_id FROM sync_quarantine")
            .fetch_all(&pool)
            .await
            .expect("quarantine");
        assert_eq!(quarantined, vec!["broken-2".to_string()]);
    }

    #[tokio::test]
    async fn pop3_reconnects_and_never_retries_or_deletes_rejected_messages() {
        let server = Pop3Fake::spawn(vec![
            (1, "uidl-1"),
            (2, "oversized"),
            (3, "refused"),
            (4, "uidl-4"),
            (5, "uidl-5"),
        ])
        .await;
        let pool = pop3_pool(server.port, false).await;

        let first =
            tokio::time::timeout(std::time::Duration::from_secs(5), sync_pop3_account(&pool))
                .await
                .expect("sync must progress without draining the oversized response");
        assert_eq!(first.messages_synced, 3);
        assert!(first.failures.is_empty());
        assert_eq!(sync_pop3_account(&pool).await.messages_synced, 0);
        let commands = server.commands();
        let retrievals: Vec<_> = commands
            .iter()
            .filter(|cmd| cmd.starts_with("RETR"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            retrievals,
            ["RETR 1", "RETR 2", "RETR 1", "RETR 2", "RETR 3"]
        );
        let aborted = commands.iter().position(|cmd| cmd == "RETR 2").unwrap();
        assert!(commands[aborted + 1].starts_with("USER "));
        assert!(!commands.iter().any(|cmd| cmd.starts_with("DELE")));
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT remote_id FROM messages ORDER BY remote_id")
                .fetch_all(&pool)
                .await
                .unwrap(),
            ["uidl-1", "uidl-4", "uidl-5"]
        );
        assert_eq!(
            queued_delete_refs(&pool).await,
            vec![vec!["uidl-1", "uidl-5", "uidl-4"]]
        );
    }

    #[tokio::test]
    async fn pop3_commits_the_partial_batch_before_reporting_a_disconnect() {
        let server = Pop3Fake::spawn(vec![(1, "uidl-1"), (2, "truncated")]).await;
        let pool = pop3_pool(server.port, false).await;

        let first = sync_pop3_account(&pool).await;
        assert!(first
            .failures
            .iter()
            .any(|error| error.contains("truncated")));
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT remote_id FROM messages")
                .fetch_all(&pool)
                .await
                .unwrap(),
            ["uidl-1"]
        );
        assert_eq!(queued_delete_refs(&pool).await, vec![vec!["uidl-1"]]);

        let second = sync_pop3_account(&pool).await;
        assert!(!second.failures.is_empty());
        let commands = server.commands();
        assert_eq!(commands.iter().filter(|cmd| *cmd == "RETR 1").count(), 1);
        assert_eq!(commands.iter().filter(|cmd| *cmd == "RETR 2").count(), 2);
    }

    /// Automatic runs leave rejected credentials alone and keep the stored
    /// error on screen; a person's sync tries again and clears the mark.
    #[tokio::test]
    async fn a_parked_account_is_only_retried_by_a_person() {
        let server = Pop3Fake::spawn(vec![]).await;
        let pool = pop3_pool(server.port, true).await;
        let config: String =
            sqlx::query_scalar("SELECT config FROM accounts WHERE id = 'pop3-account'")
                .fetch_one(&pool)
                .await
                .unwrap();
        sqlx::query(
            "UPDATE accounts SET sync_status = 'error', last_sync_error = 'stored failure'
             WHERE id = 'pop3-account'",
        )
        .execute(&pool)
        .await
        .unwrap();
        crate::sync::auth_park::park(&pool, "pop3-account", &config).await;

        let automatic = sync_pop3_account(&pool).await;
        assert_eq!(automatic.failures, ["stored failure"]);
        assert!(server.commands().is_empty(), "automatic sync logged in");
        let status: (String, Option<String>) = sqlx::query_as(
            "SELECT sync_status, last_sync_error FROM accounts WHERE id = 'pop3-account'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, ("error".into(), Some("stored failure".into())));

        let manual = super::sync_mailboxes(
            &pool,
            super::MailboxSyncRequest {
                events: None,
                app: None,
                accounts: super::AccountSelection::One("pop3-account"),
                folders: FolderSelection::All,
                manual: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(manual.accounts_synced, 1);
        assert!(!server.commands().is_empty());
        assert!(!crate::sync::auth_park::is_parked(&pool, "pop3-account").await);
    }

    async fn account_status(pool: &sqlx::SqlitePool) -> (String, Option<String>) {
        sqlx::query_as(
            "SELECT sync_status, last_sync_error FROM accounts WHERE id = 'pop3-account'",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// A rejected password parks the account together with the error the
    /// banner shows; a retry keeps both until the server answers.
    #[tokio::test]
    async fn a_rejected_login_parks_with_its_error_and_keeps_it_through_a_retry() {
        let server = Pop3Fake::spawn(vec![(1, "reject-auth")]).await;
        let pool = pop3_pool(server.port, true).await;

        let first = sync_pop3_account(&pool).await;
        assert_eq!(first.accounts_failed, 1);
        let (status, error) = account_status(&pool).await;
        assert_eq!(status, "error");
        let error = error.expect("the banner has an error");
        assert!(crate::sync::auth_park::is_parked(&pool, "pop3-account").await);

        // The next automatic run neither logs in nor loses the error.
        let logins = || {
            server
                .commands()
                .iter()
                .filter(|command| command.starts_with("PASS"))
                .count()
        };
        assert_eq!(logins(), 1);
        let second = sync_pop3_account(&pool).await;
        assert_eq!(second.failures, std::slice::from_ref(&error));
        assert_eq!(logins(), 1);

        // A person's retry logs in once more; the error is still the parked one.
        let retry = super::sync_mailboxes(
            &pool,
            super::MailboxSyncRequest {
                events: None,
                app: None,
                accounts: super::AccountSelection::One("pop3-account"),
                folders: FolderSelection::All,
                manual: true,
            },
        )
        .await
        .unwrap();
        assert_eq!(retry.accounts_failed, 1);
        assert_eq!(logins(), 2);
        assert!(crate::sync::auth_park::is_parked(&pool, "pop3-account").await);
        assert!(account_status(&pool).await.1.is_some());
    }

    #[tokio::test]
    async fn a_login_refused_for_another_reason_does_not_park() {
        let server = Pop3Fake::spawn(vec![(1, "reject-busy")]).await;
        let pool = pop3_pool(server.port, true).await;

        let summary = sync_pop3_account(&pool).await;
        assert_eq!(summary.accounts_failed, 1);
        assert!(!crate::sync::auth_park::is_parked(&pool, "pop3-account").await);
        sync_pop3_account(&pool).await;
        let passes = server
            .commands()
            .iter()
            .filter(|command| command.starts_with("PASS"))
            .count();
        assert_eq!(passes, 2, "a transient refusal is retried");
    }

    #[tokio::test]
    async fn pop3_leaves_mail_alone_when_configured() {
        let server = Pop3Fake::spawn(vec![(1, "uidl-1")]).await;
        let pool = pop3_pool(server.port, true).await;

        sync_pop3_account(&pool).await;

        assert!(queued_delete_refs(&pool).await.is_empty());
        assert!(!server
            .commands()
            .iter()
            .any(|command| command.starts_with("DELE")));
    }

    /// The queue row and the cursor are one write. Losing it means the mail is
    /// fetched again, which is harmless; keeping half of it would delete mail
    /// nobody can prove arrived.
    #[tokio::test]
    async fn pop3_delete_and_cursor_commit_together() {
        let server = Pop3Fake::spawn(vec![(1, "uidl-1"), (2, "uidl-2")]).await;
        let pool = pop3_pool(server.port, false).await;
        sqlx::query(
            "CREATE TRIGGER reject_remote_mutations BEFORE INSERT ON sync_queue
             WHEN new.action_type = 'remote_mutation'
             BEGIN SELECT RAISE(ABORT, 'queue rejected'); END",
        )
        .execute(&pool)
        .await
        .expect("trigger");

        let summary = super::sync_mailboxes(
            &pool,
            super::MailboxSyncRequest {
                events: None,
                app: None,
                accounts: super::AccountSelection::One("pop3-account"),
                folders: FolderSelection::All,
                manual: false,
            },
        )
        .await
        .expect("sync");
        assert_eq!(summary.accounts_failed, 1);
        assert!(queued_delete_refs(&pool).await.is_empty());
        assert!(stored_cursors(&pool).await.is_empty());

        sqlx::query("DROP TRIGGER reject_remote_mutations")
            .execute(&pool)
            .await
            .expect("drop trigger");
        sync_pop3_account(&pool).await;

        let retrieved = server
            .commands()
            .iter()
            .filter(|command| command.starts_with("RETR "))
            .count();
        assert_eq!(retrieved, 4);
        assert_eq!(
            queued_delete_refs(&pool).await,
            vec![vec!["uidl-1".to_string(), "uidl-2".to_string()]]
        );
    }

    #[test]
    fn account_failures_cross_the_ui_boundary_as_message_keys() {
        let failure = encoded_account_sync_failure(
            "person@example.test",
            "account-1",
            "provider refused",
            "2026-10-14T11:00:00Z",
        );

        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&failure).unwrap(),
            serde_json::json!({
                "key": "backend.errors.accountSyncFailed",
                "params": {
                    "account": "person@example.test",
                    "accountId": "account-1",
                    "message": "provider refused",
                    "since": "2026-10-14T11:00:00Z"
                }
            })
        );
    }

    async fn failing_since(pool: &sqlx::SqlitePool) -> Option<String> {
        sqlx::query_scalar("SELECT sync_failing_since FROM accounts")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    // A two-day outage used to read as "failed just now" on every attempt.
    #[tokio::test]
    async fn a_run_of_failures_keeps_the_moment_it_began() {
        let server = Pop3Fake::spawn(vec![(1, "fail-listing")]).await;
        let pool = pop3_pool(server.port, true).await;

        let first = sync_pop3_account(&pool).await;
        let began = failing_since(&pool)
            .await
            .expect("set on the first failure");
        let second = sync_pop3_account(&pool).await;

        assert_eq!(failing_since(&pool).await.as_deref(), Some(began.as_str()));
        for summary in [&first, &second] {
            let account_failure = summary
                .failures
                .iter()
                .map(|raw| serde_json::from_str::<serde_json::Value>(raw).unwrap())
                .find(|failure| failure["key"] == "backend.errors.accountSyncFailed")
                .expect("an account failure");
            assert_eq!(account_failure["params"]["since"], began.as_str());
        }
    }

    #[tokio::test]
    async fn a_successful_sync_ends_the_run_of_failures() {
        let server = Pop3Fake::spawn(vec![(1, "uidl-1")]).await;
        let pool = pop3_pool(server.port, true).await;
        sqlx::query("UPDATE accounts SET sync_status = 'error', sync_failing_since = ?")
            .bind("2026-10-14T11:00:00Z")
            .execute(&pool)
            .await
            .unwrap();

        let summary = sync_pop3_account(&pool).await;

        assert!(summary.failures.is_empty(), "{:?}", summary.failures);
        assert_eq!(failing_since(&pool).await, None);
    }
}

#[cfg(test)]
mod quota_pacing_tests {
    use super::list_folders_and_pace_quota;
    use crate::providers::traits::{
        FlagUpdate, MailProvider, MessageRef, OutgoingMessage, RemoteFolder, SyncBatch,
        SyncCheckpoint,
    };
    use satchel_core::providers::quota::{MailboxQuota, QuotaProbe, QuotaUsage};
    use satchel_core::sync::errors::SyncResult;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts which listing the sync asked for; the quota is always 95 % full.
    #[derive(Default)]
    struct CountingProvider {
        plain: AtomicUsize,
        with_quota: AtomicUsize,
    }

    fn inbox() -> Vec<RemoteFolder> {
        vec![RemoteFolder {
            id: "INBOX".into(),
            name: "INBOX".into(),
            kind: Some("inbox".into()),
        }]
    }

    #[async_trait::async_trait]
    impl MailProvider for CountingProvider {
        async fn sync_folders(&self) -> SyncResult<Vec<RemoteFolder>> {
            self.plain.fetch_add(1, Ordering::SeqCst);
            Ok(inbox())
        }
        async fn sync_folders_with_quota(&self) -> SyncResult<(Vec<RemoteFolder>, QuotaProbe)> {
            self.with_quota.fetch_add(1, Ordering::SeqCst);
            Ok((
                inbox(),
                QuotaProbe::Read(MailboxQuota {
                    storage: Some(QuotaUsage {
                        used: 95,
                        limit: 100,
                    }),
                    messages: None,
                }),
            ))
        }
        async fn sync_messages(&self, _: &str, _: SyncCheckpoint) -> SyncResult<SyncBatch> {
            unreachable!()
        }
        async fn send(&self, _: OutgoingMessage) -> SyncResult<()> {
            unreachable!()
        }
        async fn set_flags(&self, _: &[MessageRef], _: FlagUpdate) -> SyncResult<()> {
            unreachable!()
        }
        async fn move_messages(&self, _: &[MessageRef], _: &str) -> SyncResult<()> {
            unreachable!()
        }
        async fn delete_messages(&self, _: &[MessageRef]) -> SyncResult<()> {
            unreachable!()
        }
    }

    async fn pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref,
                                   created_at, updated_at)
             VALUES ('acc', 'Work', 'me@example.test', 'imap', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn the_quota_rides_on_one_full_sync_and_then_waits() {
        let pool = pool().await;
        let provider = CountingProvider::default();

        for _ in 0..3 {
            let folders = list_folders_and_pace_quota(&pool, "acc", &provider)
                .await
                .unwrap();
            assert_eq!(folders.len(), 1);
        }

        assert_eq!(provider.with_quota.load(Ordering::SeqCst), 1);
        assert_eq!(provider.plain.load(Ordering::SeqCst), 2);
        let used: Option<i64> = sqlx::query_scalar(
            "SELECT storage_used_bytes FROM account_quota WHERE account_id = 'acc'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(used, Some(95));
    }

    #[tokio::test]
    async fn a_stale_reading_is_refreshed_on_the_next_full_sync() {
        let pool = pool().await;
        let provider = CountingProvider::default();
        list_folders_and_pace_quota(&pool, "acc", &provider)
            .await
            .unwrap();
        let stale = (chrono::Utc::now()
            - satchel_core::db::account_quota::QUOTA_REFRESH_INTERVAL
            - chrono::Duration::minutes(1))
        .to_rfc3339();
        sqlx::query("UPDATE account_quota SET checked_at = ?")
            .bind(stale)
            .execute(&pool)
            .await
            .unwrap();

        list_folders_and_pace_quota(&pool, "acc", &provider)
            .await
            .unwrap();
        assert_eq!(provider.with_quota.load(Ordering::SeqCst), 2);
    }
}

// Provider fixtures in sync and body refetch share process-wide URL overrides.
#[cfg(test)]
pub(crate) static PROVIDER_HTTP_FIXTURES: tokio::sync::Mutex<()> =
    tokio::sync::Mutex::const_new(());

#[cfg(test)]
#[path = "mailbox_sync/consistency_tests.rs"]
mod consistency_tests;
