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

/// One reason a pending row stops being worth a banner. The SQL that decides
/// each case lives here, so no caller hands the repository a fragment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DismissalReason {
    /// The account is resting under its visibility schedule. Not part of
    /// [`Self::IN_ORDER`]: mail carrying a one-time code still gets its
    /// banner, and finding the code takes the message body, not SQL. The
    /// caller applies it first, through [`pending_resting`] and
    /// [`dismiss_listed`].
    AccountResting,
    MessageGone,
    AccountInactive,
    NotInbox,
    OwnSent,
    AlreadyRead,
    MutedThread,
    MutedSender,
    SpamMoved,
}

impl DismissalReason {
    /// In the order they apply, after [`Self::AccountResting`]: the first
    /// match owns the row, so the most specific reason wins.
    pub const IN_ORDER: [Self; 8] = [
        Self::MessageGone,
        Self::AccountInactive,
        Self::NotInbox,
        Self::OwnSent,
        Self::AlreadyRead,
        Self::MutedThread,
        Self::MutedSender,
        Self::SpamMoved,
    ];

    /// `(detail, predicate)`: both are evaluated per row. The detail is what
    /// makes the Diagnose entry name the folder or sender that decided the
    /// case instead of repeating the reason code.
    fn sql(self) -> (&'static str, String) {
        match self {
            Self::AccountResting => (
                "(SELECT account_id FROM messages WHERE id = notification_outbox.message_id)",
                format!(
                    "EXISTS (SELECT 1 FROM messages m WHERE m.id = notification_outbox.message_id AND NOT ({}))",
                    crate::db::account_visibility::visible_account_sql("m.account_id")
                ),
            ),
            Self::MessageGone => (
                "notification_outbox.message_id",
                "NOT EXISTS (SELECT 1 FROM messages m
                                WHERE m.id = notification_outbox.message_id)".to_string(),
            ),
            Self::AccountInactive => (
                "(SELECT m.account_id FROM messages m
                  WHERE m.id = notification_outbox.message_id)",
                "NOT EXISTS (SELECT 1 FROM messages m
                                JOIN accounts a ON a.id = m.account_id
                                WHERE m.id = notification_outbox.message_id
                                  AND a.is_active = 1)".to_string(),
            ),
            Self::NotInbox => (
                "(SELECT COALESCE(NULLIF(f.folder_type, ''), f.full_path, m.folder_id)
                  FROM messages m LEFT JOIN folders f ON f.id = m.folder_id
                  WHERE m.id = notification_outbox.message_id)",
                "NOT EXISTS (SELECT 1 FROM messages m
                                JOIN folders f ON f.id = m.folder_id
                                WHERE m.id = notification_outbox.message_id
                                  AND LOWER(COALESCE(f.folder_type, '')) = 'inbox')".to_string(),
            ),
            Self::OwnSent => (
                "(SELECT CASE WHEN COALESCE(m.is_sent, 0) <> 0 THEN 'is_sent' ELSE 'is_draft' END
                  FROM messages m WHERE m.id = notification_outbox.message_id)",
                "EXISTS (SELECT 1 FROM messages m
                            WHERE m.id = notification_outbox.message_id
                              AND (COALESCE(m.is_sent, 0) <> 0 OR COALESCE(m.is_draft, 0) <> 0))".to_string(),
            ),
            Self::AlreadyRead => (
                "(SELECT m.from_address FROM messages m
                  WHERE m.id = notification_outbox.message_id)",
                "EXISTS (SELECT 1 FROM messages m
                            WHERE m.id = notification_outbox.message_id
                              AND COALESCE(m.is_read, 0) <> 0)".to_string(),
            ),
            Self::MutedThread => (
                "(SELECT m.thread_id FROM messages m
                  WHERE m.id = notification_outbox.message_id)",
                "EXISTS (SELECT 1 FROM messages m
                            JOIN threads t ON t.id = m.thread_id
                            WHERE m.id = notification_outbox.message_id
                              AND COALESCE(t.is_muted, 0) <> 0)".to_string(),
            ),
            Self::MutedSender => (
                "(SELECT m.from_address FROM messages m
                  WHERE m.id = notification_outbox.message_id)",
                "EXISTS (
                      SELECT 1 FROM messages m
                      JOIN blocked_senders b
                        ON (b.account_id IS NULL OR b.account_id = m.account_id)
                       AND (
                         (b.pattern_type = 'address'
                          AND LOWER(TRIM(b.pattern)) = LOWER(TRIM(m.from_address)))
                         OR
                         (b.pattern_type = 'domain'
                          AND INSTR(TRIM(m.from_address), '@') > 0
                          AND LOWER(LTRIM(LTRIM(TRIM(b.pattern), '*'), '@')) =
                              LOWER(SUBSTR(TRIM(m.from_address),
                                           INSTR(TRIM(m.from_address), '@') + 1)))
                       )
                      WHERE m.id = notification_outbox.message_id)".to_string(),
            ),
            Self::SpamMoved => (
                "(SELECT printf('%.3f', v.score) FROM spam_verdicts v
                  WHERE v.message_id = notification_outbox.message_id)",
                "EXISTS (SELECT 1 FROM spam_verdicts v
                            WHERE v.message_id = notification_outbox.message_id
                              AND v.moved_at IS NOT NULL)".to_string(),
            ),
        }
    }
}

/// Dismiss every pending row `reason` matches (all of them, or one message's),
/// writing `code: detail` as the note. Rows affected.
pub async fn dismiss<'e, E>(
    executor: E,
    now: &str,
    message_id: Option<&str>,
    reason: DismissalReason,
    code: &str,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    dismiss_scoped(executor, now, message_id, None, reason, code).await
}

/// Like [`dismiss`], limited to the messages in `ids_json` (a JSON array of
/// message ids). For a reason the caller decides partly outside SQL: the
/// predicate still has to match when the row is written.
pub async fn dismiss_listed<'e, E>(
    executor: E,
    now: &str,
    ids_json: &str,
    reason: DismissalReason,
    code: &str,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    dismiss_scoped(executor, now, None, Some(ids_json), reason, code).await
}

async fn dismiss_scoped<'e, E>(
    executor: E,
    now: &str,
    message_id: Option<&str>,
    ids_json: Option<&str>,
    reason: DismissalReason,
    code: &str,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let (detail, predicate) = reason.sql();
    let sql = format!(
        "UPDATE notification_outbox
         SET state = 'dismissed', dispatch_token = NULL, dispatch_at = NULL,
             delivered_at = ?,
             last_error = ? || ': ' || COALESCE({detail}, '?')
         WHERE state = 'pending'
           AND (? IS NULL OR message_id = ?)
           AND (? IS NULL OR message_id IN (SELECT value FROM json_each(?)))
           AND ({predicate})"
    );
    Ok(sqlx::query(&sql)
        .bind(now)
        .bind(code)
        .bind(message_id)
        .bind(message_id)
        .bind(ids_json)
        .bind(ids_json)
        .execute(executor)
        .await?
        .rows_affected())
}

/// Pending rows whose account is resting (all of them, or one message's):
/// message id and thread id.
pub async fn pending_resting<'e, E>(
    executor: E,
    message_id: Option<&str>,
) -> Result<Vec<(String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let sql = format!(
        "SELECT o.message_id, m.thread_id
         FROM notification_outbox o
         JOIN messages m ON m.id = o.message_id
         WHERE o.state = 'pending'
           AND (? IS NULL OR o.message_id = ?)
           AND NOT ({})",
        crate::db::account_visibility::visible_account_sql("m.account_id")
    );
    sqlx::query_as(&sql)
        .bind(message_id)
        .bind(message_id)
        .fetch_all(executor)
        .await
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

#[cfg(test)]
mod tests {
    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;

    async fn pool_with_two_pending_rows() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        crate::db::init(&pool).await.expect("migrations");
        for statement in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@example.test', 'imap', '{}', '', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'acc', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01')",
            "INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at)
             VALUES ('th', 'acc', 'Hi', '2026-06-01', 'inbox', 'inbox', '2026-01-01', '2026-01-01')",
            "INSERT INTO messages (id, account_id, folder_id, thread_id, remote_id, is_read, from_address, to_addresses, date, created_at, updated_at)
             VALUES ('read', 'acc', 'inbox', 'th', '1', 1, 'a@b.c', '[]', '2026-06-01', '2026-01-01', '2026-01-01'),
                    ('unread', 'acc', 'inbox', 'th', '2', 0, 'd@e.f', '[]', '2026-06-01', '2026-01-01', '2026-01-01')",
            "INSERT OR REPLACE INTO notification_outbox (message_id, state, created_at)
             VALUES ('read', 'pending', '2026-06-01'), ('unread', 'pending', '2026-06-01')",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("seed");
        }
        pool
    }

    async fn note(pool: &sqlx::SqlitePool, id: &str) -> (String, Option<String>) {
        sqlx::query_as("SELECT state, last_error FROM notification_outbox WHERE message_id = ?")
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_reason_dismisses_only_the_rows_it_matches_and_names_the_case() {
        let pool = pool_with_two_pending_rows().await;
        let affected = dismiss(
            &pool,
            "2026-07-01",
            None,
            DismissalReason::AlreadyRead,
            "filter_already_read",
        )
        .await
        .unwrap();
        assert_eq!(affected, 1);
        assert_eq!(
            note(&pool, "read").await,
            (
                "dismissed".to_string(),
                Some("filter_already_read: a@b.c".to_string())
            )
        );
        assert_eq!(note(&pool, "unread").await.0, "pending");
    }

    #[tokio::test]
    async fn a_reason_that_matches_nothing_leaves_every_row_pending() {
        let pool = pool_with_two_pending_rows().await;
        for reason in [
            DismissalReason::MessageGone,
            DismissalReason::AccountInactive,
            DismissalReason::NotInbox,
            DismissalReason::OwnSent,
            DismissalReason::MutedThread,
            DismissalReason::MutedSender,
            DismissalReason::SpamMoved,
            DismissalReason::AccountResting,
        ] {
            let affected = dismiss(&pool, "2026-07-01", None, reason, "code")
                .await
                .unwrap();
            assert_eq!(affected, 0, "{reason:?}");
        }
    }

    #[tokio::test]
    async fn resting_rows_are_listed_and_dismissed_only_as_listed() {
        let pool = pool_with_two_pending_rows().await;
        assert!(pending_resting(&pool, None).await.unwrap().is_empty());
        sqlx::query(
            "INSERT INTO app_settings (key, value, updated_at)
             VALUES ('account.visibility.acc', '{\"mode\":\"manual\"}', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut resting = pending_resting(&pool, None).await.unwrap();
        resting.sort();
        assert_eq!(
            resting,
            vec![
                ("read".to_string(), "th".to_string()),
                ("unread".to_string(), "th".to_string())
            ]
        );
        assert_eq!(pending_resting(&pool, Some("read")).await.unwrap().len(), 1);

        let affected = dismiss_listed(
            &pool,
            "2026-07-01",
            r#"["unread"]"#,
            DismissalReason::AccountResting,
            "filter_account_resting",
        )
        .await
        .unwrap();
        assert_eq!(affected, 1);
        assert_eq!(
            note(&pool, "unread").await,
            (
                "dismissed".to_string(),
                Some("filter_account_resting: acc".to_string())
            )
        );
        assert_eq!(note(&pool, "read").await.0, "pending");
    }

    #[tokio::test]
    async fn a_message_scope_keeps_the_other_rows() {
        let pool = pool_with_two_pending_rows().await;
        sqlx::query("UPDATE messages SET is_read = 1")
            .execute(&pool)
            .await
            .unwrap();
        let affected = dismiss(
            &pool,
            "2026-07-01",
            Some("unread"),
            DismissalReason::AlreadyRead,
            "filter_already_read",
        )
        .await
        .unwrap();
        assert_eq!(affected, 1);
        assert_eq!(note(&pool, "read").await.0, "pending");
    }
}
