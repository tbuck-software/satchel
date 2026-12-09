//! Reads behind the tray: the badge count and the threads the popover briefs.
//! Every query hides accounts that are resting under their visibility policy.

use sqlx::{Executor, FromRow, Sqlite};

use crate::db::account_visibility::visible_account_sql;

#[derive(Debug, Clone, FromRow)]
pub struct TrayThreadRow {
    pub id: String,
    pub sender_name: String,
    pub sender_address: String,
    pub subject: String,
    pub received_at: String,
    pub is_unread: bool,
}

/// Count actionable unread conversations in the real primary inbox.
///
/// The stored thread unread count intentionally survives `done`, but a done
/// conversation must not contribute to the app badge. Likewise, IMAP folders
/// below `INBOX.*` are regular folders, not the primary inbox.
pub async fn open_unread_count<'e, E>(executor: E) -> Result<i64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(&format!(
        "SELECT COUNT(1)
         FROM threads
         WHERE workflow_state = 'inbox'
           AND unread_count > 0
           AND COALESCE(is_muted, 0) = 0
           AND {}
           AND EXISTS (
             SELECT 1
             FROM messages inbox_messages
             JOIN folders inbox_folders ON inbox_folders.id = inbox_messages.folder_id
             WHERE inbox_messages.thread_id = threads.id
               AND inbox_messages.is_read = 0
               AND (
                 LOWER(TRIM(inbox_folders.name)) = 'inbox'
                 OR (
                   LOWER(inbox_folders.folder_type) = 'inbox'
                   AND LOWER(TRIM(COALESCE(inbox_folders.full_path, inbox_folders.name))) NOT LIKE 'inbox.%'
                   AND LOWER(TRIM(COALESCE(inbox_folders.full_path, inbox_folders.name))) NOT LIKE 'inbox/%'
                 )
               )
           )",
        visible_account_sql("threads.account_id")
    ))
    .fetch_one(executor)
    .await
}

/// Whether the thread exists and its account is not resting.
pub async fn thread_is_visible<'e, E>(executor: E, thread_id: &str) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(&format!(
        "SELECT EXISTS (SELECT 1 FROM threads WHERE id = ? AND {})",
        visible_account_sql("threads.account_id")
    ))
    .bind(thread_id)
    .fetch_one(executor)
    .await
}

/// Of the thread ids (a JSON array), those that exist and are visible, in the
/// array's order.
pub async fn visible_thread_ids<'e, E>(
    executor: E,
    ids_json: &str,
) -> Result<Vec<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(&format!(
        "SELECT threads.id FROM json_each(?) pending JOIN threads ON threads.id = pending.value
         WHERE {} ORDER BY CAST(pending.key AS INTEGER)",
        visible_account_sql("threads.account_id")
    ))
    .bind(ids_json)
    .fetch_all(executor)
    .await
}

/// The thread's latest sender and subject; `None` when it is gone or hidden.
pub async fn tray_thread<'e, E>(
    executor: E,
    thread_id: &str,
) -> Result<Option<TrayThreadRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, TrayThreadRow>(&format!(
        "SELECT
                threads.id,
                COALESCE(NULLIF(TRIM(latest.from_name), ''), NULLIF(TRIM(latest.from_address), ''), '') AS sender_name,
                COALESCE(latest.from_address, '') AS sender_address,
                COALESCE(NULLIF(TRIM(threads.subject), ''), '') AS subject,
                threads.last_message_date AS received_at,
                threads.unread_count > 0 AS is_unread
             FROM threads
             LEFT JOIN messages latest ON latest.id = (
                 SELECT messages.id
                 FROM messages
                 WHERE messages.thread_id = threads.id
                 ORDER BY messages.date DESC, messages.id DESC
                 LIMIT 1
             )
             WHERE threads.id = ? AND {}",
        visible_account_sql("threads.account_id")
    ))
    .bind(thread_id)
    .fetch_optional(executor)
    .await
}

/// The thread's workflow state; `None` when there is no such thread.
pub async fn workflow_state<'e, E>(
    executor: E,
    thread_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT workflow_state FROM threads WHERE id = ?")
        .bind(thread_id)
        .fetch_optional(executor)
        .await
}
