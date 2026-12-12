use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::{FromRow, Sqlite, SqlitePool, Transaction};

use super::{enqueue, ensure_no_pending_move, Message, RemoteMutationPayload, SyncQueue};
use crate::db::threads::refresh_thread_projection_tx;
use crate::providers::traits::MessageRef;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/mail_actions/"))]
pub struct ReadUndoReceipt {
    pub thread_id: String,
    pub account_id: String,
    pub token: String,
    pub is_read: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/mail_actions/"))]
pub struct ThreadReadResult {
    pub thread_id: String,
    pub unread_count: u32,
    pub undo: Option<ReadUndoReceipt>,
}

#[derive(Default)]
pub struct ReadOutcome {
    pub threads: Vec<ThreadReadResult>,
    pub queued: Vec<String>,
}

#[derive(FromRow)]
struct Account {
    id: String,
    provider: String,
    kind: String,
}

async fn thread_account(
    tx: &mut Transaction<'_, Sqlite>,
    thread_id: &str,
) -> Result<Option<Account>, String> {
    sqlx::query_as(
        "SELECT a.id, a.provider, a.kind
         FROM threads t JOIN accounts a ON a.id = t.account_id WHERE t.id = ?",
    )
    .bind(thread_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|error| error.to_string())
}

/// Mark a selection read or unread, returning the committed projection and
/// the receipt of the actual changes. Queue insertion is part of the write.
pub async fn set_threads_read(
    pool: &SqlitePool,
    queue: &SyncQueue,
    ids: &[String],
    is_read: bool,
    prefix: Option<&str>,
) -> Result<ReadOutcome, String> {
    if ids.is_empty() {
        return Ok(ReadOutcome::default());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    let outcome = set_threads_read_in_transaction(&mut tx, queue, ids, is_read, prefix).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    if !outcome.queued.is_empty() {
        queue.wake_worker();
    }
    Ok(outcome)
}

pub async fn set_threads_read_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    ids: &[String],
    is_read: bool,
    prefix: Option<&str>,
) -> Result<ReadOutcome, String> {
    ensure_no_pending_move(tx, ids).await?;
    let mut batch = ReadBatch::default();
    let mut seen = HashSet::new();
    for id in ids.iter().filter(|id| seen.insert(id.as_str())) {
        let account = thread_account(tx, id)
            .await?
            .ok_or_else(|| sqlx::Error::RowNotFound.to_string())?;
        batch.apply(tx, id, account, is_read, None).await?;
    }
    batch.enqueue(tx, queue, prefix).await
}

pub async fn undo_threads_read(
    pool: &SqlitePool,
    queue: &SyncQueue,
    receipts: &[ReadUndoReceipt],
) -> Result<ReadOutcome, String> {
    if receipts.is_empty() {
        return Ok(ReadOutcome::default());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    let outcome = undo_threads_read_in_transaction(&mut tx, queue, receipts).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    if !outcome.queued.is_empty() {
        queue.wake_worker();
    }
    Ok(outcome)
}

pub async fn undo_threads_read_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    queue: &SyncQueue,
    receipts: &[ReadUndoReceipt],
) -> Result<ReadOutcome, String> {
    let mut batch = ReadBatch::default();
    for receipt in receipts {
        let Some(account) = thread_account(tx, &receipt.thread_id)
            .await?
            .filter(|account| account.id == receipt.account_id)
        else {
            continue;
        };
        batch
            .apply(
                tx,
                &receipt.thread_id,
                account,
                !receipt.is_read,
                Some(&receipt.token),
            )
            .await?;
    }
    batch.enqueue(tx, queue, None).await
}

#[derive(Default)]
struct ReadBatch {
    threads: Vec<ThreadReadResult>,
    refs: HashMap<(String, bool), Vec<MessageRef>>,
}

impl ReadBatch {
    async fn apply(
        &mut self,
        tx: &mut Transaction<'_, Sqlite>,
        thread_id: &str,
        account: Account,
        is_read: bool,
        undo_token: Option<&str>,
    ) -> Result<(), String> {
        let token = undo_token
            .is_none()
            .then(|| uuid::Uuid::new_v4().to_string());
        let now = chrono::Utc::now().to_rfc3339();
        // Reasserting the same flag is a new intent too. Supersede an
        // earlier receipt without including these rows in the new Undo.
        if undo_token.is_none() {
            sqlx::query(
                "UPDATE messages SET read_undo_token = NULL
                 WHERE thread_id = ? AND account_id = ? AND COALESCE(is_read, 0) = ?
                   AND read_undo_token IS NOT NULL",
            )
            .bind(thread_id)
            .bind(&account.id)
            .bind(is_read)
            .execute(&mut **tx)
            .await
            .map_err(|error| error.to_string())?;
        }
        // The opposite of is_read is the previous value for every changed
        // row. The token tags that exact set and is cleared by any later
        // read change, including changes made outside this command.
        let changed: Vec<String> = sqlx::query_scalar(
            "UPDATE messages SET is_read = ?, read_undo_token = ?, updated_at = ?
             WHERE thread_id = ? AND account_id = ? AND COALESCE(is_read, 0) = ?
               AND (? IS NULL OR read_undo_token = ?)
             RETURNING id",
        )
        .bind(is_read)
        .bind(&token)
        .bind(&now)
        .bind(thread_id)
        .bind(&account.id)
        .bind(!is_read)
        .bind(undo_token)
        .bind(undo_token)
        .fetch_all(&mut **tx)
        .await
        .map_err(|error| error.to_string())?;

        if undo_token.is_some() && !changed.is_empty() {
            ensure_no_pending_move(tx, &[thread_id.to_owned()]).await?;
        }
        // A local change (e.g. mute) may never have reached the provider.
        // Forward actions assert the full selection. Undo only writes back
        // the messages still owned by this receipt.
        if (undo_token.is_none() || !changed.is_empty())
            && account.kind == "email"
            && !account.provider.eq_ignore_ascii_case("pop3")
        {
            let restricted_ids = undo_token
                .map(|_| serde_json::to_string(&changed))
                .transpose()
                .map_err(|error| error.to_string())?;
            let rows = sqlx::query_as::<_, Message>(
                "SELECT m.thread_id, m.id, m.remote_id,
                        COALESCE(f.remote_id, f.full_path) AS source_folder,
                        f.uidvalidity AS source_uidvalidity, f.folder_type
                 FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE m.account_id = ? AND f.account_id = m.account_id AND m.thread_id = ?
                   AND (? IS NULL OR m.id IN (SELECT value FROM json_each(?)))",
            )
            .bind(&account.id)
            .bind(thread_id)
            .bind(&restricted_ids)
            .bind(&restricted_ids)
            .fetch_all(&mut **tx)
            .await
            .map_err(|error| error.to_string())?;
            self.refs
                .entry((account.id.clone(), is_read))
                .or_default()
                .extend(rows.iter().filter_map(Message::remote_ref));
        }

        let synthetic_thread = if changed.is_empty() && undo_token.is_none() {
            // Legacy or synthetic threads without messages still have a
            // thread-level unread count. There are no message changes to undo.
            sqlx::query(
                "UPDATE threads
                 SET unread_count = CASE WHEN ? THEN 0 ELSE MAX(1, unread_count) END, updated_at = ?
                 WHERE id = ? AND account_id = ?
                   AND NOT EXISTS (SELECT 1 FROM messages WHERE thread_id = threads.id)",
            )
            .bind(is_read)
            .bind(&now)
            .bind(thread_id)
            .bind(&account.id)
            .execute(&mut **tx)
            .await
            .map_err(|error| error.to_string())?
            .rows_affected()
                != 0
        } else {
            false
        };
        if !synthetic_thread && (!changed.is_empty() || undo_token.is_none()) {
            refresh_thread_projection_tx(tx, thread_id, &now)
                .await
                .map_err(|error| error.to_string())?;
        }

        let unread_count =
            sqlx::query_scalar("SELECT unread_count FROM threads WHERE id = ? AND account_id = ?")
                .bind(thread_id)
                .bind(&account.id)
                .fetch_one(&mut **tx)
                .await
                .map_err(|error| error.to_string())?;
        self.threads.push(ThreadReadResult {
            thread_id: thread_id.to_owned(),
            unread_count,
            undo: token
                .filter(|_| !changed.is_empty())
                .map(|token| ReadUndoReceipt {
                    thread_id: thread_id.to_owned(),
                    account_id: account.id,
                    token,
                    is_read,
                }),
        });
        Ok(())
    }

    async fn enqueue(
        self,
        tx: &mut Transaction<'_, Sqlite>,
        queue: &SyncQueue,
        prefix: Option<&str>,
    ) -> Result<ReadOutcome, String> {
        let mut queued = Vec::new();
        for ((account, is_read), refs) in self.refs {
            if refs.is_empty() {
                continue;
            }
            let payload = RemoteMutationPayload::Flags {
                refs,
                read: Some(is_read),
                starred: None,
                superseded: Vec::new(),
            };
            queued.push(enqueue(tx, queue, &account, payload, prefix).await?);
        }
        Ok(ReadOutcome {
            threads: self.threads,
            queued,
        })
    }
}
