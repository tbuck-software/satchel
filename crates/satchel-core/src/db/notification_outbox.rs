//! The durable queue of new-mail banners (`notification_outbox`): claiming rows
//! for delivery, settling them, and dismissing what no longer applies. Policy
//! (which mail deserves a banner, what a reason code means) stays with the
//! caller; the reason notes written here are passed in.

use sqlx::{Executor, Sqlite};

/// A claimed row joined with its message and account: event id, thread id,
/// account id, account email, sender name, sender address, subject, snippet.
pub type ClaimedRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
);

/// One reason a pending row stops being worth a banner.
///
/// `detail` and `predicate` are SQL fragments evaluated per row, and must be
/// constants of the program, never user input. Keeping the detail in SQL is
/// what makes the Diagnose entry name the folder or the sender that decided
/// the case instead of repeating the reason code.
pub struct DismissalRule<'a> {
    pub code: &'static str,
    pub detail: &'static str,
    pub predicate: &'a str,
}

/// Dismiss every pending row the rule matches (all of them, or one message's),
/// writing `code: detail` as the reason. Rows affected.
pub async fn dismiss_with_rule<'e, E>(
    executor: E,
    now: &str,
    message_id: Option<&str>,
    rule: &DismissalRule<'_>,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let sql = format!(
        "UPDATE notification_outbox
         SET state = 'dismissed', dispatch_token = NULL, dispatch_at = NULL,
             delivered_at = ?,
             last_error = '{code}: ' || COALESCE({detail}, '?')
         WHERE state = 'pending'
           AND (? IS NULL OR message_id = ?)
           AND ({predicate})",
        code = rule.code,
        detail = rule.detail,
        predicate = rule.predicate,
    );
    Ok(sqlx::query(&sql)
        .bind(now)
        .bind(message_id)
        .bind(message_id)
        .execute(executor)
        .await?
        .rows_affected())
}

/// Dismiss rows that waited longer than `retention_hours` for a readable
/// policy; their note starts with `since_prefix` followed by a timestamp.
pub async fn expire_policy_backlog<'e, E>(
    executor: E,
    now: &str,
    note: &str,
    since_prefix: &str,
    retention_hours: i64,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query(
        "UPDATE notification_outbox
         SET state = 'dismissed', dispatch_token = NULL, dispatch_at = NULL,
             delivered_at = ?, last_error = ?
         WHERE state = 'pending'
           AND last_error LIKE ? || '%'
           AND julianday(substr(last_error, ?, 20)) < julianday('now', ?)",
    )
    .bind(now)
    .bind(note)
    .bind(since_prefix)
    .bind(since_prefix.len() as i64 + 1)
    .bind(format!("-{retention_hours} hours"))
    .execute(executor)
    .await?
    .rows_affected())
}

/// Hand claimed rows back after a failed policy read; a note that already
/// starts with `since_prefix` is kept.
pub async fn release_for_policy_failure<'e, E>(
    executor: E,
    dispatch_token: &str,
    since_prefix: &str,
    note: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "UPDATE notification_outbox
         SET state = 'pending', dispatch_token = NULL, dispatch_at = NULL,
             last_error = CASE WHEN last_error LIKE ? || '%' THEN last_error ELSE ? END
         WHERE state = 'dispatching' AND dispatch_token = ?",
    )
    .bind(since_prefix)
    .bind(note)
    .bind(dispatch_token)
    .execute(executor)
    .await?;
    Ok(())
}

/// Hand claimed rows back, still pending.
pub async fn release_claim<'e, E>(executor: E, dispatch_token: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "UPDATE notification_outbox
                     SET state = 'pending', dispatch_token = NULL, dispatch_at = NULL
                     WHERE state = 'dispatching' AND dispatch_token = ?",
    )
    .bind(dispatch_token)
    .execute(executor)
    .await?;
    Ok(())
}

/// Delete settled rows older than a week.
pub async fn trim_settled<'e, E>(executor: E) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "DELETE FROM notification_outbox
         WHERE state <> 'pending'
           AND julianday(COALESCE(delivered_at, created_at)) < julianday('now', '-7 days')",
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Keep the newest 2000 dismissed rows, a ring buffer for the Diagnose pane.
pub async fn trim_dismissed_history<'e, E>(executor: E) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "DELETE FROM notification_outbox
         WHERE state = 'dismissed'
           AND message_id NOT IN (
             SELECT message_id FROM notification_outbox
             WHERE state = 'dismissed'
             ORDER BY created_at DESC, message_id DESC
             LIMIT 2000
           )",
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Dismiss rows for mail that arrived before the session started.
pub async fn dismiss_before_session<'e, E>(
    executor: E,
    now: &str,
    note: &str,
    message_id: Option<&str>,
    session_started_at: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "UPDATE notification_outbox
         SET state = 'dismissed', dispatch_token = NULL, dispatch_at = NULL,
             delivered_at = ?, last_error = ?
         WHERE state IN ('pending', 'dispatching')
           AND (? IS NULL OR message_id = ?)
           AND EXISTS (SELECT 1 FROM messages m
                       WHERE m.id = notification_outbox.message_id
                         AND (julianday(COALESCE(m.received_at, m.date)) IS NULL OR julianday(COALESCE(m.received_at, m.date)) < julianday(?)))",
    )
    .bind(now)
    .bind(note)
    .bind(message_id)
    .bind(message_id)
    .bind(session_started_at)
    .execute(executor)
    .await?;
    Ok(())
}

/// Re-pend claims that were never acknowledged within ten minutes. Rows
/// affected.
pub async fn recover_timed_out_claims<'e, E>(executor: E, note: &str) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query(
        "UPDATE notification_outbox
         SET state = 'pending', dispatch_token = NULL, dispatch_at = NULL,
             last_error = ?
         WHERE state = 'dispatching'
           AND julianday(dispatch_at) < julianday('now', '-10 minutes')",
    )
    .bind(note)
    .execute(executor)
    .await?
    .rows_affected())
}

/// Claim up to 500 pending rows (of one message, and not before `skip_before`
/// when set); the claimed message ids.
pub async fn claim_pending<'e, E>(
    executor: E,
    dispatch_token: &str,
    now: &str,
    message_id: Option<&str>,
    skip_before: Option<&str>,
) -> Result<Vec<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar::<_, String>(
        "UPDATE notification_outbox
         SET state = 'dispatching', dispatch_token = ?, dispatch_at = ?
         WHERE message_id IN (
           SELECT message_id
           FROM notification_outbox
           WHERE state = 'pending'
             AND (? IS NULL OR message_id = ?)
             AND (? IS NULL OR EXISTS (
                 SELECT 1 FROM messages m
                 WHERE m.id = notification_outbox.message_id
                   AND julianday(COALESCE(m.received_at, m.date)) >= julianday(?)
             ))
           ORDER BY created_at, message_id
           LIMIT 500
         )
         RETURNING message_id",
    )
    .bind(dispatch_token)
    .bind(now)
    .bind(message_id)
    .bind(message_id)
    .bind(skip_before)
    .bind(skip_before)
    .fetch_all(executor)
    .await
}

/// The rows a claim took, with what a banner needs from message and account.
pub async fn claimed_rows<'e, E>(
    executor: E,
    dispatch_token: &str,
) -> Result<Vec<ClaimedRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, ClaimedRow>(
        "SELECT o.message_id, m.thread_id, m.account_id, a.email,
                m.from_name, m.from_address, m.subject, m.snippet
         FROM notification_outbox o
         JOIN messages m ON m.id = o.message_id
         JOIN accounts a ON a.id = m.account_id
         WHERE o.state = 'dispatching' AND o.dispatch_token = ?
         ORDER BY m.date, o.message_id
         LIMIT 500",
    )
    .bind(dispatch_token)
    .fetch_all(executor)
    .await
}

/// Of the message ids (a JSON array), those whose alert is stale: the message
/// is gone, read, filed, done, or its account is inactive.
pub async fn stale_alert_ids<'e, E>(executor: E, ids_json: &str) -> Result<Vec<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT ids.value
             FROM json_each(?) ids
             LEFT JOIN messages m ON m.id = ids.value
             LEFT JOIN accounts a ON a.id = m.account_id
             LEFT JOIN folders f ON f.id = m.folder_id
             LEFT JOIN threads t ON t.id = m.thread_id
             WHERE m.id IS NULL
                OR a.id IS NULL
                OR a.is_active = 0
                OR m.is_read <> 0
                OR t.workflow_state = 'done'
                OR (a.kind = 'email' AND LOWER(COALESCE(f.folder_type, '')) <> 'inbox')",
    )
    .bind(ids_json)
    .fetch_all(executor)
    .await
}

/// A banner was shown.
pub async fn mark_delivered<'e, E>(
    executor: E,
    message_id: &str,
    now: &str,
    note: Option<&str>,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "UPDATE notification_outbox
             SET state = 'delivered', dispatch_token = NULL, dispatch_at = NULL,
                 delivered_at = ?, last_error = ?
             WHERE message_id = ? AND state IN ('pending', 'dispatching')",
    )
    .bind(now)
    .bind(note)
    .bind(message_id)
    .execute(executor)
    .await?;
    Ok(())
}

/// Delivery was refused outright; nothing was shown.
pub async fn mark_dismissed<'e, E>(
    executor: E,
    message_id: &str,
    now: &str,
    note: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "UPDATE notification_outbox
         SET state = 'dismissed', dispatch_token = NULL, dispatch_at = NULL,
             delivered_at = ?, last_error = ?
         WHERE message_id = ? AND state IN ('pending', 'dispatching')",
    )
    .bind(now)
    .bind(note)
    .bind(message_id)
    .execute(executor)
    .await?;
    Ok(())
}

/// A delivery attempt failed; back to pending with the reason.
pub async fn mark_failed<'e, E>(
    executor: E,
    message_id: &str,
    note: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "UPDATE notification_outbox
         SET state = 'pending', dispatch_token = NULL, dispatch_at = NULL,
             last_error = ?
         WHERE message_id = ? AND state IN ('pending', 'dispatching')",
    )
    .bind(note)
    .bind(message_id)
    .execute(executor)
    .await?;
    Ok(())
}
