//! Steps of the one-shot repair of Gmail unread-state drift. Each step runs on
//! the caller's connection; the caller owns the order, the early exits and the
//! projection refresh between the writes and the marker.

use sqlx::SqliteConnection;

/// Whether the repair already ran and left its marker.
pub async fn already_repaired(conn: &mut SqliteConnection) -> Result<bool, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, String>(
        "SELECT value FROM app_settings WHERE key = 'repair.unread_state_v2_at'",
    )
    .fetch_optional(conn)
    .await?
    .map(|value| !value.trim().is_empty())
    .unwrap_or(false))
}

/// Collect the Gmail messages that sit in the UNREAD label folder into a temp
/// table; how many there are.
pub async fn collect_gmail_unread_refs(conn: &mut SqliteConnection) -> Result<i64, sqlx::Error> {
    sqlx::query(
        "CREATE TEMP TABLE IF NOT EXISTS satchel_gmail_unread_refs (
            account_id TEXT NOT NULL,
            remote_id TEXT NOT NULL,
            PRIMARY KEY (account_id, remote_id)
         )",
    )
    .execute(&mut *conn)
    .await?;
    clear_gmail_unread_refs(&mut *conn).await?;
    sqlx::query(
        "INSERT OR IGNORE INTO satchel_gmail_unread_refs (account_id, remote_id)
         SELECT DISTINCT unread_messages.account_id, TRIM(unread_messages.remote_id)
         FROM messages unread_messages
         JOIN accounts ON accounts.id = unread_messages.account_id
         JOIN folders unread_folders ON unread_folders.id = unread_messages.folder_id
         WHERE accounts.provider = 'gmail'
           AND TRIM(COALESCE(unread_messages.remote_id, '')) != ''
           AND (
             UPPER(COALESCE(unread_folders.remote_id, '')) = 'UNREAD'
             OR UPPER(COALESCE(unread_folders.name, '')) = 'UNREAD'
             OR UPPER(COALESCE(unread_folders.full_path, '')) = 'UNREAD'
           )",
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query_scalar("SELECT COUNT(*) FROM satchel_gmail_unread_refs")
        .fetch_one(conn)
        .await
}

pub async fn clear_gmail_unread_refs(conn: &mut SqliteConnection) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM satchel_gmail_unread_refs")
        .execute(conn)
        .await?;
    Ok(())
}

/// Set Gmail messages unread or read to match the collected references; rows
/// changed. Only meaningful while the references are not empty.
pub async fn align_gmail_with_refs(
    conn: &mut SqliteConnection,
    now: &str,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE messages
         SET is_read = CASE
             WHEN EXISTS (
                SELECT 1 FROM satchel_gmail_unread_refs unread_refs
                WHERE unread_refs.account_id = messages.account_id
                  AND unread_refs.remote_id = TRIM(messages.remote_id)
             )
             THEN 0 ELSE 1 END,
             updated_at = ?
         WHERE account_id IN (SELECT id FROM accounts WHERE provider = 'gmail')
           AND TRIM(COALESCE(remote_id, '')) != ''
           AND is_read != CASE
             WHEN EXISTS (
                SELECT 1 FROM satchel_gmail_unread_refs unread_refs
                WHERE unread_refs.account_id = messages.account_id
                  AND unread_refs.remote_id = TRIM(messages.remote_id)
             )
             THEN 0 ELSE 1 END",
    )
    .bind(now)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Mark the messages of done threads read; rows changed.
pub async fn mark_done_threads_read(
    conn: &mut SqliteConnection,
    now: &str,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE messages
         SET is_read = 1, updated_at = ?
         WHERE is_read = 0
           AND thread_id IN (SELECT id FROM threads WHERE workflow_state = 'done')",
    )
    .bind(now)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Mark the messages in archive, sent, drafts, trash and spam folders read
/// (by type, or by a name that says so); rows changed.
pub async fn mark_resolved_folders_read(
    conn: &mut SqliteConnection,
    now: &str,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "UPDATE messages
         SET is_read = 1, updated_at = ?
         WHERE is_read = 0
           AND folder_id IN (
             SELECT id
             FROM folders
             WHERE folder_type IN ('archive', 'sent', 'drafts', 'trash', 'spam')
                OR LOWER(COALESCE(name, '')) LIKE '%archive%'
                OR LOWER(COALESCE(name, '')) LIKE '%archiv%'
                OR LOWER(COALESCE(name, '')) LIKE '%sent%'
                OR LOWER(COALESCE(name, '')) LIKE '%draft%'
                OR LOWER(COALESCE(name, '')) LIKE '%trash%'
                OR LOWER(COALESCE(name, '')) LIKE '%deleted%'
                OR LOWER(COALESCE(name, '')) LIKE '%spam%'
                OR LOWER(COALESCE(name, '')) LIKE '%junk%'
                OR LOWER(COALESCE(name, '')) LIKE '%blocked%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%archive%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%archiv%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%sent%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%draft%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%trash%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%deleted%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%spam%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%junk%'
                OR LOWER(COALESCE(full_path, '')) LIKE '%blocked%'
           )",
    )
    .bind(now)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Every thread that has messages, for the projection refresh.
pub async fn threads_with_messages(
    conn: &mut SqliteConnection,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar::<_, String>(
        "SELECT DISTINCT threads.id
             FROM threads
             JOIN messages ON messages.thread_id = threads.id",
    )
    .fetch_all(conn)
    .await
}

/// Leave the marker that stops the repair from running again.
pub async fn record_repaired(conn: &mut SqliteConnection, now: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO app_settings (key, value, updated_at)
         VALUES ('repair.unread_state_v2_at', ?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(now)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::sqlite::SqlitePoolOptions;

    use super::*;

    async fn seeded() -> sqlx::SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory pool");
        crate::db::init(&pool).await.expect("migrations");
        for statement in [
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@gmail.com', 'gmail', '{}', '', '2026-01-01', '2026-01-01')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('inbox', 'acc', 'INBOX', 'INBOX', 'inbox', 'INBOX', '2026-01-01', '2026-01-01'),
                    ('unread', 'acc', 'UNREAD', 'UNREAD', 'custom', 'UNREAD', '2026-01-01', '2026-01-01')",
            "INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at)
             VALUES ('th', 'acc', 'Hi', '2026-06-01', 'inbox', 'inbox', '2026-01-01', '2026-01-01')",
            // g1 is still labelled UNREAD at Gmail but stored read; g2 is stored unread with no label.
            "INSERT INTO messages (id, account_id, folder_id, thread_id, remote_id, is_read, from_address, to_addresses, date, created_at, updated_at)
             VALUES ('g1', 'acc', 'inbox', 'th', 'r1', 1, 'a@b.c', '[]', '2026-06-01', '2026-01-01', '2026-01-01'),
                    ('g1-label', 'acc', 'unread', 'th', 'r1', 0, 'a@b.c', '[]', '2026-06-01', '2026-01-01', '2026-01-01'),
                    ('g2', 'acc', 'inbox', 'th', 'r2', 0, 'a@b.c', '[]', '2026-06-01', '2026-01-01', '2026-01-01')",
        ] {
            sqlx::query(statement).execute(&pool).await.expect("seed");
        }
        pool
    }

    #[tokio::test]
    async fn the_repair_aligns_gmail_with_its_unread_references_and_leaves_a_marker() {
        let pool = seeded().await;
        let mut conn = pool.acquire().await.unwrap();
        assert!(!already_repaired(&mut conn).await.unwrap());

        assert_eq!(collect_gmail_unread_refs(&mut conn).await.unwrap(), 1);
        let changed = align_gmail_with_refs(&mut conn, "2026-07-01")
            .await
            .unwrap();
        assert!(changed >= 2, "g1 becomes unread, g2 read: {changed}");
        clear_gmail_unread_refs(&mut conn).await.unwrap();
        assert_eq!(threads_with_messages(&mut conn).await.unwrap(), vec!["th"]);

        let read: Vec<(String, i64)> =
            sqlx::query_as("SELECT id, is_read FROM messages WHERE id IN ('g1', 'g2') ORDER BY id")
                .fetch_all(&mut *conn)
                .await
                .unwrap();
        assert_eq!(read, vec![("g1".to_string(), 0), ("g2".to_string(), 1)]);

        record_repaired(&mut conn, "2026-07-01").await.unwrap();
        assert!(already_repaired(&mut conn).await.unwrap());
    }

    #[tokio::test]
    async fn a_database_without_unread_references_is_left_alone() {
        let pool = seeded().await;
        sqlx::query("DELETE FROM messages WHERE id = 'g1-label'")
            .execute(&pool)
            .await
            .unwrap();
        let mut conn = pool.acquire().await.unwrap();
        assert_eq!(collect_gmail_unread_refs(&mut conn).await.unwrap(), 0);
    }
}
