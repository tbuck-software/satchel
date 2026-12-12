use serde::{Deserialize, Serialize};
use sqlx::{Sqlite, SqlitePool, Transaction};

use crate::db::sender_sweep::SweepScope;
use crate::mail_actions::{ReadUndoReceipt, ThreadReadResult};
use crate::sync::queue::SyncQueue;
use crate::sync::workflow_markers::enqueue_explicit_workflow_marker_in_transaction;
use crate::sync::{
    queue::QueuedAction,
    remote_mutations::{
        cancel_scheduled_workflow_moves_in_transaction, prepare_thread_workflow_moves,
        prepare_thread_workflow_moves_in_transaction, remote_move_thread_id_from_json,
        PreparedWorkflowMove,
    },
};
use crate::workflow::{
    engine::WorkflowEngine, remote_marker::WorkflowMarker, states::WorkflowState,
};

// The UI exposes Undo for nine seconds. Six seconds of backend margin prevent
// timer jitter or a briefly suspended mobile webview from racing the worker.
const WORKFLOW_UNDO_DELAY_SECONDS: i64 = 15;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/workflow/", optional_fields = nullable))]
pub struct TransitionInput {
    pub thread_id: String,
    pub from: WorkflowState,
    pub to: WorkflowState,
    #[serde(default)]
    pub snooze_until: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/workflow/")
)]
pub struct TransitionDto {
    pub thread_id: String,
    pub from: WorkflowState,
    pub to: WorkflowState,
    pub at: String,
    /// Snooze time as committed, the 2 h default included. For the event bus only.
    #[serde(skip)]
    #[cfg_attr(feature = "ipc-types", ts(skip))]
    pub wake_at: Option<String>,
    #[serde(skip)]
    #[cfg_attr(feature = "ipc-types", ts(skip))]
    read: Option<ThreadReadResult>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/workflow/", optional_fields = nullable))]
pub struct BatchTransitionEntry {
    pub thread_id: String,
    pub from: WorkflowState,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/workflow/", optional_fields = nullable))]
pub struct BatchTransitionInput {
    pub threads: Vec<BatchTransitionEntry>,
    pub to: WorkflowState,
    #[serde(default)]
    pub snooze_until: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/workflow/")
)]
pub struct FailedTransitionDto {
    pub thread_id: String,
    /// Stable reason; the UI branches on this, never on `error`.
    pub code: TransitionFailureCode,
    /// Authoritative state, set with `StateChanged`.
    pub found: Option<WorkflowState>,
    /// Message key (a JSON `{key, params}` payload when it has params) for every code but `Other`, whose raw detail is for diagnostics.
    pub error: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/workflow/")
)]
pub enum TransitionFailureCode {
    NotFound,
    StateChanged,
    MovePending,
    Finalizing,
    InvalidTransition,
    Other,
}

const INVALID_TRANSITION_KEY: &str = "backend.errors.workflowInvalidTransition";
const NOT_FOUND_KEY: &str = "backend.errors.threadNotFound";
const STATE_CHANGED_KEY: &str = "backend.errors.workflowStateChanged";

/// Why one transition was refused. `Display` keeps the strings callers of the
/// single-thread API have always seen.
#[derive(Debug)]
pub enum TransitionError {
    NotFound,
    StateChanged {
        expected: WorkflowState,
        found: WorkflowState,
    },
    MovePending,
    Finalizing,
    InvalidTransition,
    SweepIneligible,
    Other(String),
}

impl From<String> for TransitionError {
    fn from(error: String) -> Self {
        Self::Other(error)
    }
}

impl std::fmt::Display for TransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("thread not found"),
            Self::StateChanged { expected, found } => write!(
                f,
                "workflow state changed concurrently (expected {}, found {})",
                expected.as_db_value(),
                found.as_db_value(),
            ),
            Self::MovePending => f.write_str("backend.errors.mailMovePending"),
            Self::Finalizing => f.write_str("backend.errors.mailMoveFinalizing"),
            Self::InvalidTransition => f.write_str(INVALID_TRANSITION_KEY),
            Self::SweepIneligible => {
                f.write_str("thread is no longer eligible for this sender sweep")
            }
            Self::Other(error) => f.write_str(error),
        }
    }
}

impl TransitionError {
    fn into_failure(self, thread_id: String) -> FailedTransitionDto {
        let (code, found) = match &self {
            Self::NotFound => (TransitionFailureCode::NotFound, None),
            Self::StateChanged { found, .. } => (TransitionFailureCode::StateChanged, Some(*found)),
            Self::MovePending => (TransitionFailureCode::MovePending, None),
            Self::Finalizing => (TransitionFailureCode::Finalizing, None),
            Self::InvalidTransition => (TransitionFailureCode::InvalidTransition, None),
            Self::SweepIneligible | Self::Other(_) => (TransitionFailureCode::Other, None),
        };
        // Keys, with the states as structured params; `Other` keeps its raw detail.
        let error = match &self {
            Self::NotFound => NOT_FOUND_KEY.to_string(),
            Self::StateChanged { expected, found } => serde_json::json!({
                "key": STATE_CHANGED_KEY,
                "params": { "expected": expected.as_db_value(), "found": found.as_db_value() },
            })
            .to_string(),
            _ => self.to_string(),
        };
        FailedTransitionDto {
            thread_id,
            code,
            found,
            error,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/workflow/")
)]
pub struct BatchTransitionDto {
    pub applied: Vec<String>,
    pub failed: Vec<FailedTransitionDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "ipc-types", ts(optional = nullable))]
    pub read: Vec<ThreadReadResult>,
    /// State committed per applied thread. For the event bus only.
    #[serde(skip)]
    #[cfg_attr(feature = "ipc-types", ts(skip))]
    pub committed: Vec<TransitionDto>,
}

#[derive(Default)]
struct ProviderPlans {
    inbox_aside: Vec<PreparedWorkflowMove>,
    aside_inbox: Vec<PreparedWorkflowMove>,
    inbox_archive: Vec<PreparedWorkflowMove>,
    aside_archive: Vec<PreparedWorkflowMove>,
    archive_inbox: Vec<PreparedWorkflowMove>,
    archive_aside: Vec<PreparedWorkflowMove>,
}

async fn prepare_provider_plans(
    pool: &SqlitePool,
    input: &TransitionInput,
) -> Result<ProviderPlans, String> {
    let mut plans = ProviderPlans::default();
    match (input.from, input.to) {
        (WorkflowState::Done, WorkflowState::Aside) => {
            plans.archive_aside =
                prepare_thread_workflow_moves(pool, &input.thread_id, "archive", "aside").await?;
            // If the scheduled archive can still be cancelled, its provider
            // source is usually Inbox and this is the replacement operation.
            plans.inbox_aside =
                prepare_thread_workflow_moves(pool, &input.thread_id, "inbox", "aside").await?;
        }
        (WorkflowState::Done, _) => {
            plans.archive_inbox =
                prepare_thread_workflow_moves(pool, &input.thread_id, "archive", "inbox").await?;
            // A completed thread can originate in Aside. Cancelling its
            // pending archive leaves it there, so restoring must remove that
            // marker rather than assuming Inbox.
            plans.aside_inbox =
                prepare_thread_workflow_moves(pool, &input.thread_id, "aside", "inbox").await?;
        }
        (WorkflowState::Aside, WorkflowState::Done) => {
            plans.aside_archive =
                prepare_thread_workflow_moves(pool, &input.thread_id, "aside", "archive").await?;
            // When Aside itself is still undoable, cancelling it means the
            // provider copy never left Inbox.
            plans.inbox_archive =
                prepare_thread_workflow_moves(pool, &input.thread_id, "inbox", "archive").await?;
        }
        (WorkflowState::Aside, _) => {
            plans.aside_inbox =
                prepare_thread_workflow_moves(pool, &input.thread_id, "aside", "inbox").await?;
        }
        (_, WorkflowState::Aside) => {
            plans.inbox_aside =
                prepare_thread_workflow_moves(pool, &input.thread_id, "inbox", "aside").await?;
        }
        (_, WorkflowState::Done) => {
            plans.inbox_archive =
                prepare_thread_workflow_moves(pool, &input.thread_id, "inbox", "archive").await?;
        }
        _ => {}
    }
    Ok(plans)
}

async fn prepare_provider_plans_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    input: &TransitionInput,
) -> Result<ProviderPlans, String> {
    let mut plans = ProviderPlans::default();
    match (input.from, input.to) {
        (WorkflowState::Done, WorkflowState::Aside) => {
            plans.archive_aside = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "archive",
                "aside",
            )
            .await?;
            plans.inbox_aside = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "inbox",
                "aside",
            )
            .await?;
        }
        (WorkflowState::Done, _) => {
            plans.archive_inbox = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "archive",
                "inbox",
            )
            .await?;
            plans.aside_inbox = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "aside",
                "inbox",
            )
            .await?;
        }
        (WorkflowState::Aside, WorkflowState::Done) => {
            plans.aside_archive = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "aside",
                "archive",
            )
            .await?;
            plans.inbox_archive = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "inbox",
                "archive",
            )
            .await?;
        }
        (WorkflowState::Aside, _) => {
            plans.aside_inbox = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "aside",
                "inbox",
            )
            .await?;
        }
        (_, WorkflowState::Aside) => {
            plans.inbox_aside = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "inbox",
                "aside",
            )
            .await?;
        }
        (_, WorkflowState::Done) => {
            plans.inbox_archive = prepare_thread_workflow_moves_in_transaction(
                tx,
                &input.thread_id,
                "inbox",
                "archive",
            )
            .await?;
        }
        _ => {}
    }
    Ok(plans)
}

pub async fn transition_threads_inner(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: BatchTransitionInput,
) -> BatchTransitionDto {
    transition_threads_with_read_undo(pool, queue, input, Vec::new()).await
}

pub async fn transition_threads_with_read_undo(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: BatchTransitionInput,
    read_undo: Vec<ReadUndoReceipt>,
) -> BatchTransitionDto {
    transition_batch(pool, queue, input, read_undo, None).await
}

pub(crate) async fn transition_batch(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: BatchTransitionInput,
    read_undo: Vec<ReadUndoReceipt>,
    sweep: Option<&SweepScope<'_>>,
) -> BatchTransitionDto {
    let mut read_undo: std::collections::HashMap<_, _> = read_undo
        .into_iter()
        .filter(|receipt| receipt.is_read)
        .map(|receipt| (receipt.thread_id.clone(), receipt))
        .collect();
    let mut result = BatchTransitionDto::default();
    for entry in input.threads {
        let receipt = read_undo.remove(&entry.thread_id);
        let single = TransitionInput {
            thread_id: entry.thread_id.clone(),
            from: entry.from,
            to: input.to,
            snooze_until: input.snooze_until.clone(),
        };
        match transition_thread_configured(
            pool,
            queue,
            single,
            None,
            WORKFLOW_UNDO_DELAY_SECONDS,
            receipt.as_ref(),
            sweep,
        )
        .await
        {
            Ok((mut transition, _)) => {
                result.applied.push(entry.thread_id);
                result.read.extend(transition.read.take());
                result.committed.push(transition);
            }
            Err(TransitionError::SweepIneligible) => {}
            Err(error) => result.failed.push(error.into_failure(entry.thread_id)),
        }
    }
    result
}

pub async fn transition_thread_inner(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: TransitionInput,
) -> Result<TransitionDto, String> {
    transition_thread_configured(
        pool,
        queue,
        input,
        None,
        WORKFLOW_UNDO_DELAY_SECONDS,
        None,
        None,
    )
    .await
    .map(|(transition, _)| transition)
    .map_err(|error| error.to_string())
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub async fn transition_thread_for_notification(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: TransitionInput,
    queue_prefix: &str,
) -> Result<Vec<String>, String> {
    transition_thread_configured(pool, queue, input, Some(queue_prefix), 0, None, None)
        .await
        .map(|(_, queued_ids)| queued_ids)
        .map_err(|error| error.to_string())
}

async fn transition_thread_configured(
    pool: &SqlitePool,
    queue: &SyncQueue,
    input: TransitionInput,
    queue_prefix: Option<&str>,
    undo_delay_seconds: i64,
    read_undo: Option<&ReadUndoReceipt>,
    sweep: Option<&SweepScope<'_>>,
) -> Result<(TransitionDto, Vec<String>), TransitionError> {
    let engine = WorkflowEngine;
    engine
        .validate_transition(input.from, input.to)
        .map_err(|err| {
            tracing::debug!(%err, "workflow transition refused");
            TransitionError::InvalidTransition
        })?;

    // Provider planning may provision a missing local projection target (for
    // example Gmail's synthetic archive). The actual state CAS, queue mutation
    // and workflow event are still committed atomically below.
    // Preflight provisions any missing local target. Refs are deliberately
    // discarded and read again under the write reservation below.
    prepare_provider_plans(pool, &input).await?;
    let now = chrono::Utc::now().to_rfc3339();
    let scheduled_for = chrono::Utc::now() + chrono::Duration::seconds(undo_delay_seconds);
    let default_snooze;
    let snooze_until = if input.to == WorkflowState::Snoozed {
        match input
            .snooze_until
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            Some(value) => Some(value),
            None => {
                default_snooze = (chrono::Utc::now() + chrono::Duration::hours(2)).to_rfc3339();
                Some(default_snooze.as_str())
            }
        }
    } else {
        None
    };

    // IMMEDIATE serializes this decision against the worker's queue claim.
    // Whichever side reserves the write lock first wins: Undo deletes a still
    // scheduled row, or it observes the already-claimed in-flight move.
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    if let Some(scope) = sweep {
        let eligible = scope
            .eligible_targets(&mut tx, std::slice::from_ref(&input.thread_id))
            .await
            .map_err(|error| error.to_string())?;
        if eligible.is_empty() {
            return Err(TransitionError::SweepIneligible);
        }
    }
    let undo_requested: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM mail_action_threads t JOIN mail_action_receipts r ON r.id = t.receipt_id WHERE t.thread_id = ? AND r.state = 'requested')")
        .bind(&input.thread_id).fetch_one(&mut *tx).await.map_err(|e| e.to_string())?;
    if undo_requested {
        return Err(TransitionError::MovePending);
    }
    if workflow_move_reconciliation_in_progress(&mut tx, &input.thread_id).await? {
        return Err(TransitionError::Finalizing);
    }
    let plans = prepare_provider_plans_in_transaction(&mut tx, &input).await?;
    let changed = sqlx::query(
        "UPDATE threads
         SET workflow_state = ?, board_column = ?, workflow_changed_at = ?, snooze_until = ?, updated_at = ?
         WHERE id = ? AND workflow_state = ?",
    )
    .bind(input.to.as_db_value())
    .bind(input.to.as_db_value())
    .bind(&now)
    .bind(snooze_until)
    .bind(&now)
    .bind(&input.thread_id)
    .bind(input.from.as_db_value())
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?
    .rows_affected();
    if changed != 1 {
        let current =
            sqlx::query_scalar::<_, String>("SELECT workflow_state FROM threads WHERE id = ?")
                .bind(&input.thread_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|err| err.to_string())?;
        return match current {
            Some(current) => match WorkflowState::from_db_value(&current) {
                Some(found) => Err(TransitionError::StateChanged {
                    expected: input.from,
                    found,
                }),
                None => Err(TransitionError::Other(format!(
                    "workflow state changed concurrently (expected {}, found {current})",
                    input.from.as_db_value(),
                ))),
            },
            None => Err(TransitionError::NotFound),
        };
    }

    let cancelled_aside = if input.from == WorkflowState::Aside {
        cancel_scheduled_workflow_moves_in_transaction(&mut tx, &input.thread_id, "aside").await?
    } else {
        Vec::new()
    };
    let cancelled_archive = if input.from == WorkflowState::Done {
        cancel_scheduled_workflow_moves_in_transaction(&mut tx, &input.thread_id, "archive").await?
    } else {
        Vec::new()
    };

    let selected = match (input.from, input.to) {
        (WorkflowState::Done, WorkflowState::Aside) if !cancelled_archive.is_empty() => {
            // If Done originated in Aside, cancelling Archive leaves the mail
            // exactly where the requested target already is.
            if cancelled_archive
                .iter()
                .any(|plan| plan.source_folder_type == "aside")
            {
                Vec::new()
            } else {
                plans.inbox_aside
            }
        }
        (WorkflowState::Done, WorkflowState::Aside) => plans.archive_aside,
        (WorkflowState::Done, _) if !cancelled_archive.is_empty() => {
            if cancelled_archive
                .iter()
                .any(|plan| plan.source_folder_type == "aside")
            {
                plans.aside_inbox
            } else {
                Vec::new()
            }
        }
        (WorkflowState::Done, _) => plans.archive_inbox,
        (WorkflowState::Aside, WorkflowState::Done) if !cancelled_aside.is_empty() => {
            plans.inbox_archive
        }
        (WorkflowState::Aside, WorkflowState::Done) => plans.aside_archive,
        (WorkflowState::Aside, _) if !cancelled_aside.is_empty() => Vec::new(),
        (WorkflowState::Aside, _) => plans.aside_inbox,
        (_, WorkflowState::Aside) => plans.inbox_aside,
        (_, WorkflowState::Done) => plans.inbox_archive,
        _ => Vec::new(),
    };

    // Done includes Read. Both intents commit together, with source-folder
    // flags queued before the move changes the UID. A separate read request
    // afterwards would find the move scheduled and be rejected. It runs after
    // the cancellations above: a still-scheduled move into Aside would
    // otherwise count as pending too.
    let read = if input.to == WorkflowState::Done {
        crate::mail_actions::set_threads_read_in_transaction(
            &mut tx,
            queue,
            std::slice::from_ref(&input.thread_id),
            true,
            queue_prefix,
        )
        .await?
    } else if let Some(receipt) = read_undo.filter(|_| input.from == WorkflowState::Done) {
        // Once the forward move is canceled, restore still-current flags
        // before any reverse move can change their provider identities.
        crate::mail_actions::undo_threads_read_in_transaction(
            &mut tx,
            queue,
            std::slice::from_ref(receipt),
        )
        .await?
    } else {
        Default::default()
    };
    let mut queued_ids = read.queued;
    // Done and Snooze go to the server as a keyword or label (ADR 0009),
    // queued ahead of the moves: MOVE carries a keyword along, while the
    // source UID it is set on stops existing once the move ran.
    queued_ids.extend(
        enqueue_explicit_workflow_marker_in_transaction(
            &mut tx,
            queue,
            &input.thread_id,
            &WorkflowMarker::for_state(input.to, snooze_until),
            queue_prefix,
        )
        .await?,
    );
    for plan in selected {
        let account_id = plan.account_id.clone();
        let mut action: QueuedAction = plan.into_action(&input.thread_id, scheduled_for)?;
        if let Some(prefix) = queue_prefix {
            action.id = crate::sync::remote_mutations::stable_queue_id(prefix, "move", &account_id);
        }
        queued_ids.push(action.id.clone());
        queue.enqueue_in_transaction(&mut tx, &action).await?;
    }

    sqlx::query(
        "INSERT INTO workflow_events (id, thread_id, from_state, to_state, reason, created_at)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(queue_prefix.map_or_else(
        || format!("wf-{}", uuid::Uuid::new_v4()),
        |prefix| format!("{prefix}:workflow-event"),
    ))
    .bind(&input.thread_id)
    .bind(input.from.as_db_value())
    .bind(input.to.as_db_value())
    .bind("manual")
    .bind(&now)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;

    tx.commit().await.map_err(|err| err.to_string())?;
    if !queued_ids.is_empty() {
        queue.wake_worker();
    }

    Ok((
        TransitionDto {
            thread_id: input.thread_id,
            from: input.from,
            to: input.to,
            at: now,
            wake_at: snooze_until.map(str::to_owned),
            read: read.threads.into_iter().next(),
        },
        queued_ids,
    ))
}

async fn workflow_move_reconciliation_in_progress(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
) -> Result<bool, String> {
    let payloads = sqlx::query_scalar::<_, String>(&format!(
        "SELECT payload FROM sync_queue
         WHERE action_type = 'remote_mutation'
           AND +status IN ('pending', 'sending', 'failed')
           AND {} = ?",
        crate::sync::remote_mutations::QUEUED_MOVE_THREAD_ID
    ))
    .bind(thread_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    Ok(payloads
        .into_iter()
        .filter_map(|payload| remote_move_thread_id_from_json(&payload))
        .any(|queued_thread_id| queued_thread_id == thread_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;
    async fn seeded_pool() -> SqlitePool {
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
        for (id, name, kind) in [
            ("inbox", "INBOX", "inbox"),
            ("sent", "Sent", "sent"),
            ("drafts", "Drafts", "drafts"),
            ("aside", "Aside", "aside"),
            ("archive", "Archive", "archive"),
        ] {
            sqlx::query(
                "INSERT INTO folders
                 (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, ?, ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(name)
            .bind(name)
            .bind(kind)
            .bind(name)
            .bind(&now)
            .bind(&now)
            .execute(&pool)
            .await
            .expect("folder");
        }
        sqlx::query(
            "INSERT INTO threads
             (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at)
             VALUES ('thread', 'account', 'Subject', ?, 'inbox', 'inbox', ?, ?)",
        )
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("thread");
        for (id, folder, remote) in [
            ("message-inbox", "inbox", "101"),
            ("message-sent", "sent", "202"),
            ("message-draft", "drafts", "303"),
        ] {
            sqlx::query(
                "INSERT INTO messages
                 (id, account_id, folder_id, thread_id, from_address, to_addresses, date, remote_id, created_at, updated_at)
                 VALUES (?, 'account', ?, 'thread', 'sender@example.com', '[]', ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(folder)
            .bind(&now)
            .bind(remote)
            .bind(&now)
            .bind(&now)
            .execute(&pool)
            .await
            .expect("message");
        }
        pool
    }

    async fn queued_kinds(pool: &SqlitePool) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT json_extract(payload, '$.kind'), status FROM sync_queue ORDER BY rowid",
        )
        .fetch_all(pool)
        .await
        .expect("queue")
    }

    #[tokio::test]
    async fn done_queues_its_keyword_before_the_archive_move_and_undo_takes_both_back() {
        let pool = seeded_pool().await;
        let queue = SyncQueue::new();
        transition_thread_inner(
            &pool,
            &queue,
            TransitionInput {
                thread_id: "thread".into(),
                from: WorkflowState::Inbox,
                to: WorkflowState::Done,
                snooze_until: None,
            },
        )
        .await
        .expect("done");
        assert_eq!(
            queued_kinds(&pool).await,
            vec![
                ("flags".into(), "pending".into()),
                ("workflow_marker".into(), "pending".into()),
                ("workflow_move".into(), "scheduled".into()),
            ]
        );

        // Undo inside the window: the move is cancelled and the marker that
        // never left is withdrawn; the server is never told.
        transition_thread_inner(
            &pool,
            &queue,
            TransitionInput {
                thread_id: "thread".into(),
                from: WorkflowState::Done,
                to: WorkflowState::Inbox,
                snooze_until: None,
            },
        )
        .await
        .expect("undo");
        let kinds = queued_kinds(&pool).await;
        assert!(!kinds.iter().any(|(kind, _)| kind == "workflow_move"));
        assert!(!kinds.iter().any(|(kind, _)| kind == "workflow_marker"));
    }

    #[tokio::test]
    async fn snooze_carries_its_wake_time_to_the_server() {
        let pool = seeded_pool().await;
        let queue = SyncQueue::new();
        transition_thread_inner(
            &pool,
            &queue,
            TransitionInput {
                thread_id: "thread".into(),
                from: WorkflowState::Inbox,
                to: WorkflowState::Snoozed,
                snooze_until: Some("2030-01-02T09:00:00+01:00".into()),
            },
        )
        .await
        .expect("snooze");
        let (marker, refs): (String, i64) = sqlx::query_as(
            "SELECT json_extract(payload, '$.marker'), json_array_length(json_extract(payload, '$.threads[0].refs'))
             FROM sync_queue WHERE json_extract(payload, '$.kind') = 'workflow_marker'",
        )
        .fetch_one(&pool)
        .await
        .expect("marker");
        // IMAP carries the snooze, its first generation; the time stays in
        // the row for this device's own wake.
        assert_eq!(marker, "snoozed:1:2030-01-02T08:00:00+00:00");
        // Inbox, Sent and Drafts copies: every copy another client may show.
        assert_eq!(refs, 3);
        // Recorded once the server accepts it, not when queued.
        let seen: Option<String> =
            sqlx::query_scalar("SELECT remote_workflow_marker FROM threads WHERE id = 'thread'")
                .fetch_one(&pool)
                .await
                .expect("thread");
        assert_eq!(seen, None);
    }

    #[tokio::test]
    async fn archiving_from_a_rule_or_sweep_marks_the_thread_done_on_the_server() {
        let pool = seeded_pool().await;
        let queue = SyncQueue::new();
        crate::mail_actions::move_threads(
            &pool,
            &queue,
            &["thread".to_string()],
            crate::mail_actions::MoveTarget::Archive,
        )
        .await
        .expect("archive");
        let kinds = queued_kinds(&pool)
            .await
            .into_iter()
            .map(|(kind, _)| kind)
            .collect::<Vec<_>>();
        // Done for the whole batch first, then each thread's read and move.
        assert_eq!(kinds, vec!["workflow_marker", "flags", "workflow_move"]);
    }

    #[tokio::test]
    async fn reserved_plan_discards_refs_read_before_the_worker_finished() {
        let pool = seeded_pool().await;
        let input = TransitionInput {
            thread_id: "thread".into(),
            from: WorkflowState::Aside,
            to: WorkflowState::Inbox,
            snooze_until: None,
        };
        let stale = prepare_provider_plans(&pool, &input)
            .await
            .expect("preflight plan");
        assert!(stale.aside_inbox.is_empty());

        // This is the worker finishing Inbox -> Aside in the preflight window.
        sqlx::query("UPDATE messages SET folder_id = 'aside' WHERE id = 'message-inbox'")
            .execute(&pool)
            .await
            .expect("worker projection");
        let mut tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("transition reservation");
        let fresh = prepare_provider_plans_in_transaction(&mut tx, &input)
            .await
            .expect("reserved plan");
        assert_eq!(fresh.aside_inbox.len(), 1);
        assert_eq!(fresh.aside_inbox[0].refs[0].remote_id, "101");
        assert_eq!(
            fresh.aside_inbox[0].refs[0].source_folder.as_deref(),
            Some("Aside")
        );
        tx.rollback().await.expect("rollback test reservation");
    }
}
