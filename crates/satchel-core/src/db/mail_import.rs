//! Writes behind the `.eml`, `.msg` and mbox import.

use sqlx::{Executor, Sqlite, SqlitePool};

/// The folder imported mail lands in: the account's archive, else a local
/// `Imported` folder that is not synced.
pub async fn ensure_import_folder(pool: &SqlitePool, account_id: &str) -> Result<String, String> {
    if let Some(folder) = super::folders::preferred_folder_of_type(pool, account_id, "archive")
        .await
        .map_err(|err| err.to_string())?
    {
        return Ok(folder.id);
    }
    let now = chrono::Utc::now().to_rfc3339();
    let id = super::folders::resolve_provider_folder_id(pool, account_id, "Imported")
        .await
        .map_err(|err| err.to_string())?;
    sqlx::query(
        "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, message_count, unread_count, sync_enabled, sort_order, created_at, updated_at)
         VALUES (?, ?, 'Imported', 'Imported', 'archive', 'Imported', NULL, 0, 0, 0, 99, ?, ?)
         ON CONFLICT DO NOTHING",
    )
    .bind(&id)
    .bind(account_id)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|err| err.to_string())?;
    Ok(id)
}

/// Whether the account already holds a message with this `Message-ID`.
pub async fn message_exists<'e, E>(
    executor: E,
    account_id: &str,
    message_id_header: &str,
) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let found = sqlx::query_scalar::<_, i64>(
        "SELECT 1 FROM messages WHERE account_id = ? AND message_id_header = ? LIMIT 1",
    )
    .bind(account_id)
    .bind(message_id_header)
    .fetch_optional(executor)
    .await?;
    Ok(found.is_some())
}

/// One imported message with the thread it starts. Values are stored as given.
pub struct ImportedMessage<'a> {
    pub thread_id: &'a str,
    pub message_id: &'a str,
    /// Local stand-in for the provider id; also stored as `remote_uid`.
    pub remote_id: &'a str,
    pub account_id: &'a str,
    pub folder_id: &'a str,
    pub message_id_header: &'a str,
    pub from_address: &'a str,
    pub from_name: Option<&'a str>,
    /// JSON arrays.
    pub to_addresses: &'a str,
    pub cc_addresses: &'a str,
    pub participants: &'a str,
    pub subject: &'a str,
    pub date: &'a str,
    pub body_text: &'a str,
    pub body_html: Option<&'a str>,
    pub original_body_html: Option<&'a str>,
    pub original_source: &'a [u8],
    pub snippet: &'a str,
    pub raw_headers: &'a str,
    pub list_id: Option<String>,
    pub imported_at: &'a str,
}

pub struct ImportedAttachment {
    pub id: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub content_id: Option<String>,
    pub is_inline: bool,
    pub size: i64,
    pub cached_path: Option<String>,
    pub remote_part_id: String,
}

/// Store the message, its thread and its attachments in one transaction. The
/// thread arrives done and the message read.
///
/// `false` when the account already holds the `Message-ID`: nothing is stored.
/// Asked under the write lock, so two imports of one mail cannot both pass.
pub async fn store(
    pool: &SqlitePool,
    message: &ImportedMessage<'_>,
    attachments: &[ImportedAttachment],
) -> Result<bool, String> {
    let has_attachments = !attachments.is_empty();
    let now = message.imported_at;

    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|err| err.to_string())?;
    if message_exists(&mut *tx, message.account_id, message.message_id_header)
        .await
        .map_err(|err| err.to_string())?
    {
        tx.rollback().await.map_err(|err| err.to_string())?;
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO threads (id, account_id, subject, last_message_date, message_count, unread_count, has_attachments, participants, snippet, workflow_state, workflow_changed_at, snooze_until, due_date, priority, board_column, board_position, created_at, updated_at)
         VALUES (?, ?, ?, ?, 1, 0, ?, ?, ?, 'done', ?, NULL, NULL, 0, 'done', 1, ?, ?)",
    )
    .bind(message.thread_id)
    .bind(message.account_id)
    .bind(message.subject)
    .bind(message.date)
    .bind(if has_attachments { 1 } else { 0 })
    .bind(message.participants)
    .bind(message.snippet)
    .bind(now)
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;

    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, in_reply_to, references_header, from_address, from_name, to_addresses, cc_addresses, bcc_addresses, reply_to, subject, date, body_text, body_html, original_body_html, original_source, snippet, is_read, is_starred, is_draft, is_sent, has_attachments, remote_uid, remote_id, raw_size, raw_headers, list_id, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, NULL, NULL, ?, ?, ?, ?, ?, ?, ?, 1, 0, 0, 0, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(message.message_id)
    .bind(message.account_id)
    .bind(message.folder_id)
    .bind(message.thread_id)
    .bind(message.message_id_header)
    .bind(message.from_address)
    .bind(message.from_name)
    .bind(message.to_addresses)
    .bind(message.cc_addresses)
    .bind(message.subject)
    .bind(message.date)
    .bind(message.body_text)
    .bind(message.body_html)
    .bind(message.original_body_html)
    .bind(message.original_source)
    .bind(message.snippet)
    .bind(if has_attachments { 1 } else { 0 })
    .bind(message.remote_id)
    .bind(message.remote_id)
    .bind(message.original_source.len() as i64)
    .bind(message.raw_headers)
    .bind(message.list_id.as_deref())
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(|err| err.to_string())?;

    for attachment in attachments {
        sqlx::query(
            "INSERT INTO attachments (id, message_id, filename, content_type, size, content_id, storage_path, is_inline, created_at, cached_path, remote_uid, remote_part_id, listing_rules)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&attachment.id)
        .bind(message.message_id)
        .bind(attachment.filename.as_deref().map(crate::utils::filename::safe_attachment_name))
        .bind(&attachment.content_type)
        .bind(attachment.size)
        .bind(attachment.content_id.as_deref())
        .bind(attachment.cached_path.as_deref())
        .bind(if attachment.is_inline { 1 } else { 0 })
        .bind(now)
        .bind(attachment.cached_path.as_deref())
        .bind(message.remote_id)
        .bind(&attachment.remote_part_id)
        .bind(super::signed_attachments::LISTING_RULES)
        .execute(&mut *tx)
        .await
        .map_err(|err| err.to_string())?;
    }
    super::attachment_flag::refresh(&mut tx, message.message_id)
        .await
        .map_err(|err| err.to_string())?;
    tx.commit().await.map_err(|err| err.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn seeded() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('account', 'Account', 'a@example.test', 'imap', '{}', 'ref', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    fn message<'a>(folder_id: &'a str) -> ImportedMessage<'a> {
        ImportedMessage {
            thread_id: "thread",
            message_id: "message",
            remote_id: "import-1",
            account_id: "account",
            folder_id,
            message_id_header: "<one@example.test>",
            from_address: "sender@example.test",
            from_name: None,
            to_addresses: "[]",
            cc_addresses: "[]",
            participants: "[]",
            subject: "Subject",
            date: "2026-01-01T00:00:00+00:00",
            body_text: "Body",
            body_html: None,
            original_body_html: None,
            original_source: b"raw",
            snippet: "Body",
            raw_headers: "",
            list_id: None,
            imported_at: "2026-01-02T00:00:00+00:00",
        }
    }

    fn attachment(id: &str) -> ImportedAttachment {
        ImportedAttachment {
            id: id.into(),
            filename: Some("../a.txt".into()),
            content_type: "text/plain".into(),
            content_id: None,
            is_inline: false,
            size: 3,
            cached_path: Some("/cached".into()),
            remote_part_id: "2".into(),
        }
    }

    async fn count(pool: &SqlitePool, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(pool).await.unwrap()
    }

    #[tokio::test]
    async fn the_import_folder_is_created_once_and_not_synced() {
        let pool = seeded().await;
        let first = ensure_import_folder(&pool, "account").await.unwrap();
        let second = ensure_import_folder(&pool, "account").await.unwrap();
        assert_eq!(first, second);
        assert_eq!(count(&pool, "SELECT COUNT(*) FROM folders").await, 1);
        assert_eq!(count(&pool, "SELECT sync_enabled FROM folders").await, 0);
    }

    #[tokio::test]
    async fn a_stored_message_is_found_by_its_message_id() {
        let pool = seeded().await;
        let folder = ensure_import_folder(&pool, "account").await.unwrap();
        assert!(!message_exists(&pool, "account", "<one@example.test>")
            .await
            .unwrap());
        assert!(store(&pool, &message(&folder), &[attachment("att")])
            .await
            .unwrap());
        assert!(message_exists(&pool, "account", "<one@example.test>")
            .await
            .unwrap());
        assert!(!message_exists(&pool, "other", "<one@example.test>")
            .await
            .unwrap());
        assert_eq!(
            count(&pool, "SELECT has_attachments FROM messages").await,
            1
        );
        assert_eq!(count(&pool, "SELECT raw_size FROM messages").await, 3);
        let name: String = sqlx::query_scalar("SELECT filename FROM attachments")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(
            name,
            crate::utils::filename::safe_attachment_name("../a.txt")
        );
    }

    #[tokio::test]
    async fn the_same_message_is_not_stored_twice() {
        let pool = seeded().await;
        let folder = ensure_import_folder(&pool, "account").await.unwrap();
        assert!(store(&pool, &message(&folder), &[]).await.unwrap());
        let again = ImportedMessage {
            thread_id: "thread-2",
            message_id: "message-2",
            ..message(&folder)
        };
        assert!(!store(&pool, &again, &[attachment("att")]).await.unwrap());
        for (sql, expected) in [
            ("SELECT COUNT(*) FROM threads", 1),
            ("SELECT COUNT(*) FROM messages", 1),
            ("SELECT COUNT(*) FROM attachments", 0),
        ] {
            assert_eq!(count(&pool, sql).await, expected, "{sql}");
        }
    }

    #[tokio::test]
    async fn a_failed_attachment_leaves_nothing_behind() {
        let pool = seeded().await;
        let folder = ensure_import_folder(&pool, "account").await.unwrap();
        let duplicate = [attachment("att"), attachment("att")];
        assert!(store(&pool, &message(&folder), &duplicate).await.is_err());
        for sql in [
            "SELECT COUNT(*) FROM threads",
            "SELECT COUNT(*) FROM messages",
            "SELECT COUNT(*) FROM attachments",
        ] {
            assert_eq!(count(&pool, sql).await, 0, "{sql}");
        }
    }
}
