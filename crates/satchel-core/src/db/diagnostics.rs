//! Read-only queries behind the Diagnose pane: sync queue, notification outbox,
//! sync leases and rate-limit blocks. Rows come back as stored; the caller
//! shapes the reply.

use sqlx::{Executor, FromRow, Sqlite};

#[derive(Debug, Clone, FromRow)]
pub struct AccountStatusRow {
    pub id: String,
    pub email: String,
    pub display_name: String,
    pub provider: String,
    pub sync_status: String,
    pub last_sync_at: Option<String>,
    pub last_sync_error: Option<String>,
    pub last_sync_error_at: Option<String>,
    pub last_oauth_error: Option<String>,
    pub last_oauth_error_at: Option<String>,
}

#[derive(Debug, FromRow)]
pub struct StatusCountRow {
    pub status: String,
    pub entries: i64,
    pub total_retries: i64,
    pub max_retries: i64,
}

#[derive(Debug, FromRow)]
pub struct QueueEntryRow {
    pub id: String,
    pub account_id: String,
    pub action_type: String,
    pub status: String,
    pub error: Option<String>,
    pub attempts: i64,
    pub next_due: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, FromRow)]
pub struct OutboxEntryRow {
    pub message_id: String,
    pub state: String,
    pub created_at: String,
    pub delivered_at: Option<String>,
    pub last_error: Option<String>,
    pub subject: Option<String>,
    pub from_name: Option<String>,
    pub from_address: Option<String>,
    pub date: Option<String>,
    pub account_id: Option<String>,
}

#[derive(Debug, FromRow)]
pub struct SyncLeaseRow {
    pub account_id: String,
    pub email: Option<String>,
    pub owner_token: String,
    pub lease_expires_at: String,
    pub updated_at: String,
    pub expired: i64,
}

/// `(account id, email, blocked until, updated at, streak)`.
pub type RateLimitRow = (String, String, String, String, Option<String>);

const STATUS_COUNT_SQL: &str = "SELECT COALESCE(status, 'pending') AS status,
        COUNT(1) AS entries,
        COALESCE(SUM(retry_count), 0) AS total_retries,
        COALESCE(MAX(retry_count), 0) AS max_retries
 FROM sync_queue";

const QUEUE_ENTRY_SQL: &str = "SELECT id, account_id, action_type,
        COALESCE(status, 'pending') AS status,
        last_error AS error,
        COALESCE(retry_count, 0) AS attempts,
        next_retry_at AS next_due,
        updated_at
 FROM sync_queue";

/// Rows from the last day, grouped on the reason code in front of the colon.
/// A `not_bundled_fallback` on a delivered row counts too: the banner was
/// shown, but a click on it did nothing, which reads the same from outside.
const OUTBOX_REASON_SQL: &str = "SELECT
        TRIM(CASE WHEN INSTR(last_error, ':') > 0
                  THEN SUBSTR(last_error, 1, INSTR(last_error, ':') - 1)
                  ELSE last_error END) AS reason,
        COUNT(1) AS entries
 FROM notification_outbox
 WHERE last_error IS NOT NULL AND TRIM(last_error) <> ''
   AND julianday(COALESCE(delivered_at, created_at)) >= julianday('now', '-1 day')
 GROUP BY 1
 ORDER BY 2 DESC, 1";

pub async fn active_accounts<'e, E>(executor: E) -> Result<Vec<AccountStatusRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, AccountStatusRow>(
        "SELECT id, email, display_name, provider,
                COALESCE(sync_status, 'idle') AS sync_status,
                last_sync_at, last_sync_error, last_sync_error_at,
                last_oauth_error, last_oauth_error_at
         FROM accounts
         WHERE is_active = 1
         ORDER BY email ASC",
    )
    .fetch_all(executor)
    .await
}

/// Queue entries per status. `notifications` picks the entries whose id matches
/// `id_pattern` (notification quick actions) instead of those that do not.
pub async fn status_counts<'e, E>(
    executor: E,
    id_pattern: &str,
    notifications: bool,
) -> Result<Vec<StatusCountRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let matcher = if notifications { "LIKE" } else { "NOT LIKE" };
    let sql = format!("{STATUS_COUNT_SQL} WHERE id {matcher} ? GROUP BY 1 ORDER BY 1");
    sqlx::query_as::<_, StatusCountRow>(&sql)
        .bind(id_pattern)
        .fetch_all(executor)
        .await
}

/// The newest queue entries that failed or carry an error, outside the
/// `id_pattern` family.
pub async fn recent_failures<'e, E>(
    executor: E,
    id_pattern: &str,
    limit: i64,
) -> Result<Vec<QueueEntryRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, QueueEntryRow>(&format!(
        "{QUEUE_ENTRY_SQL}
         WHERE id NOT LIKE ?
           AND (status = 'failed' OR last_error IS NOT NULL)
         ORDER BY updated_at DESC
         LIMIT ?"
    ))
    .bind(id_pattern)
    .bind(limit)
    .fetch_all(executor)
    .await
}

/// The newest queue entries inside the `id_pattern` family.
pub async fn recent_matching<'e, E>(
    executor: E,
    id_pattern: &str,
    limit: i64,
) -> Result<Vec<QueueEntryRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, QueueEntryRow>(&format!(
        "{QUEUE_ENTRY_SQL}
         WHERE id LIKE ?
         ORDER BY updated_at DESC
         LIMIT ?"
    ))
    .bind(id_pattern)
    .bind(limit)
    .fetch_all(executor)
    .await
}

/// Gmail accounts with an active block; `until_prefix` and `streak_prefix` are
/// the `app_settings` key prefixes the sync layer writes them under.
pub async fn gmail_rate_limits<'e, E>(
    executor: E,
    until_prefix: &str,
    streak_prefix: &str,
) -> Result<Vec<RateLimitRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT a.id, a.email, until.value, until.updated_at, streak.value
         FROM accounts a
         JOIN app_settings until ON until.key = ? || a.id
         LEFT JOIN app_settings streak ON streak.key = ? || a.id
         WHERE a.provider = 'gmail' AND julianday(until.value) > julianday('now')
         ORDER BY a.email, a.id",
    )
    .bind(until_prefix)
    .bind(streak_prefix)
    .fetch_all(executor)
    .await
}

pub async fn outbox_counts_by_state<'e, E>(executor: E) -> Result<Vec<(String, i64)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, (String, i64)>(
        "SELECT state, COUNT(1) FROM notification_outbox GROUP BY 1 ORDER BY 1",
    )
    .fetch_all(executor)
    .await
}

pub async fn outbox_reasons_last_day<'e, E>(executor: E) -> Result<Vec<(String, i64)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, (String, i64)>(OUTBOX_REASON_SQL)
        .fetch_all(executor)
        .await
}

/// The newest outbox rows. LEFT JOIN: `filter_message_gone` rows have no
/// message any more, and the FK cascade may or may not have caught up.
pub async fn recent_outbox<'e, E>(
    executor: E,
    limit: i64,
) -> Result<Vec<OutboxEntryRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, OutboxEntryRow>(
        "SELECT o.message_id, o.state, o.created_at, o.delivered_at, o.last_error,
                m.subject, m.from_name, m.from_address, m.date, m.account_id
         FROM notification_outbox o
         LEFT JOIN messages m ON m.id = o.message_id
         ORDER BY COALESCE(o.delivered_at, o.created_at) DESC, o.message_id DESC
         LIMIT ?",
    )
    .bind(limit)
    .fetch_all(executor)
    .await
}

pub async fn sync_leases<'e, E>(executor: E) -> Result<Vec<SyncLeaseRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, SyncLeaseRow>(
        "SELECT l.account_id, a.email, l.owner_token, l.lease_expires_at, l.updated_at,
                CASE WHEN julianday(l.lease_expires_at) IS NULL
                       OR julianday(l.lease_expires_at) < julianday('now')
                     THEN 1 ELSE 0 END AS expired
         FROM account_sync_leases l
         LEFT JOIN accounts a ON a.id = l.account_id
         ORDER BY l.lease_expires_at DESC",
    )
    .fetch_all(executor)
    .await
}
