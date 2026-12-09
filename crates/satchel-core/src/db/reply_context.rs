//! Lookups behind answering a message from outside the app (banner replies,
//! the headless worker): what the message is, where it sits, and what became
//! of its queued reply.

use sqlx::{Executor, FromRow, Sqlite, SqliteConnection};

/// A message's list columns, in the order the caller reads them.
pub type ListColumns = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<i64>,
    Option<i64>,
    Option<String>,
);

/// An Outlook message whose list headers were never read.
#[derive(FromRow)]
pub struct ListHeaderTarget {
    pub account_id: String,
    pub config: String,
    pub remote_id: String,
    pub from_address: String,
    pub date: String,
    pub received_at: Option<String>,
    pub folder_type: String,
    /// Incoming from someone else: its key may be kept.
    pub from_a_peer: bool,
}

#[derive(FromRow)]
pub struct ReplyTargetRow {
    pub account_id: String,
    pub thread_id: Option<String>,
    pub subject: Option<String>,
    pub from_address: String,
    pub reply_to: Option<String>,
    pub from_mailbox_count: Option<i64>,
    pub chat_version: Option<String>,
}

/// Headers read from the provider for a message.
pub struct FoundListHeaders<'a> {
    pub list_id: Option<&'a str>,
    pub list_unsubscribe: Option<&'a str>,
    pub size: Option<i64>,
    pub from_mailbox_count: Option<i64>,
    pub chat_version: Option<&'a str>,
    pub chat_group_id: Option<&'a str>,
    pub chat_group_name: Option<&'a str>,
}

/// `list_id, list_unsubscribe, raw_headers, provider_size, list_headers_seen,
/// provider` of the message's account.
pub async fn list_columns<'e, E>(
    executor: E,
    message_id: &str,
) -> Result<Option<ListColumns>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT list_id, list_unsubscribe, raw_headers, provider_size, list_headers_seen,
                (SELECT provider FROM accounts WHERE accounts.id = messages.account_id)
         FROM messages WHERE id = ?",
    )
    .bind(message_id)
    .fetch_optional(executor)
    .await
}

pub async fn outlook_list_header_target<'e, E>(
    executor: E,
    message_id: &str,
) -> Result<Option<ListHeaderTarget>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT a.id AS account_id, a.config, m.remote_id, m.from_address, m.date,
                m.received_at, COALESCE(f.folder_type, '') AS folder_type,
                COALESCE(m.is_draft, 0) = 0
                  AND LOWER(TRIM(m.from_address)) <> LOWER(TRIM(a.email)) AS from_a_peer
         FROM messages m JOIN accounts a ON a.id = m.account_id
         LEFT JOIN folders f ON f.id = m.folder_id
         WHERE m.id = ? AND a.provider = 'outlook' AND a.kind = 'email'
           AND m.remote_id IS NOT NULL AND m.list_id IS NULL AND m.list_headers_seen IS NULL",
    )
    .bind(message_id)
    .fetch_optional(executor)
    .await
}

/// Record the headers as seen.
pub async fn store_list_headers(
    conn: &mut SqliteConnection,
    message_id: &str,
    found: &FoundListHeaders<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE messages SET list_headers_seen = 1, list_id = ?,
                list_unsubscribe = COALESCE(?, list_unsubscribe),
                provider_size = COALESCE(?, provider_size),
                from_mailbox_count = ?,
                chat_version = COALESCE(?, chat_version),
                chat_group_id = COALESCE(?, chat_group_id),
                chat_group_name = COALESCE(?, chat_group_name)
         WHERE id = ?",
    )
    .bind(found.list_id)
    .bind(found.list_unsubscribe)
    .bind(found.size)
    .bind(found.from_mailbox_count)
    .bind(found.chat_version)
    .bind(found.chat_group_id)
    .bind(found.chat_group_name)
    .bind(message_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Every address the person owns, lowercased: accounts and aliases.
pub async fn own_addresses_lowercased<'e, E>(executor: E) -> Result<Vec<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar::<_, String>(
        "SELECT LOWER(TRIM(email)) FROM accounts
         UNION SELECT LOWER(TRIM(email)) FROM account_aliases",
    )
    .fetch_all(executor)
    .await
}

pub async fn reply_target<'e, E>(
    executor: E,
    message_id: &str,
) -> Result<Option<ReplyTargetRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, ReplyTargetRow>(
        "SELECT account_id, thread_id, subject, from_address, reply_to, from_mailbox_count,
                chat_version
         FROM messages WHERE id = ? LIMIT 1",
    )
    .bind(message_id)
    .fetch_optional(executor)
    .await
}

pub async fn account_kind<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT kind FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(executor)
        .await
}

/// `(account id, thread id, subject)` of the message.
pub async fn message_account_thread_subject<'e, E>(
    executor: E,
    message_id: &str,
) -> Result<Option<(String, Option<String>, Option<String>)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as("SELECT account_id, thread_id, subject FROM messages WHERE id = ?")
        .bind(message_id)
        .fetch_optional(executor)
        .await
}

pub async fn thread_account<'e, E>(
    executor: E,
    thread_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT account_id FROM threads WHERE id = ?")
        .bind(thread_id)
        .fetch_optional(executor)
        .await
}

pub async fn email_account_exists<'e, E>(executor: E, account_id: &str) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id = ? AND kind = 'email')")
        .bind(account_id)
        .fetch_one(executor)
        .await
}

pub async fn thread_in_account_exists<'e, E>(
    executor: E,
    thread_id: &str,
    account_id: &str,
) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM threads WHERE id = ? AND account_id = ?)")
        .bind(thread_id)
        .bind(account_id)
        .fetch_one(executor)
        .await
}

/// The queued action's status; `None` once it is gone.
pub async fn queue_status<'e, E>(executor: E, queue_id: &str) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT status FROM sync_queue WHERE id = ?")
        .bind(queue_id)
        .fetch_optional(executor)
        .await
}

/// When the queued action's undo window ends (`None`: gone, or unscheduled).
pub async fn queue_scheduled_for<'e, E>(
    executor: E,
    queue_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT scheduled_for FROM sync_queue WHERE id = ?",
        )
        .bind(queue_id)
        .fetch_optional(executor)
        .await?
        .flatten(),
    )
}

/// The account of the message, if it is still in that thread.
pub async fn message_account_in_thread<'e, E>(
    executor: E,
    message_id: &str,
    thread_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT account_id FROM messages WHERE id = ? AND thread_id = ?")
        .bind(message_id)
        .bind(thread_id)
        .fetch_optional(executor)
        .await
}

/// `message_id` when that message is in the thread.
pub async fn message_id_in_thread<'e, E>(
    executor: E,
    message_id: Option<&str>,
    thread_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT id FROM messages WHERE id = ? AND thread_id = ?")
        .bind(message_id)
        .bind(thread_id)
        .fetch_optional(executor)
        .await
}
