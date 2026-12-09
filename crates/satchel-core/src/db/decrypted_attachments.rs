//! Attachment rows for the parts of a decrypted message, cached on disk.

use std::collections::HashMap;

use sqlx::{Executor, Sqlite, SqliteConnection};

/// A decrypted part to publish as an attachment row.
pub struct DecryptedAttachmentRow<'a> {
    pub id: &'a str,
    pub message_id: &'a str,
    pub filename: &'a str,
    pub content_type: &'a str,
    pub size: i64,
    pub content_id: Option<&'a str>,
    pub is_inline: bool,
    pub cached_path: &'a str,
    pub created_at: &'a str,
}

/// `attachment id -> cached path` of the message's attachment rows.
pub async fn cached_paths<'e, E>(
    executor: E,
    message_id: &str,
) -> Result<HashMap<String, Option<String>>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT id, cached_path FROM attachments WHERE message_id = ?",
    )
    .bind(message_id)
    .fetch_all(executor)
    .await?
    .into_iter()
    .collect())
}

/// Insert the row, or update the existing one. It carries no remote part: the
/// decoder numbers parts of the plaintext, and the same number names a part of
/// the encrypted message on the server, which sync would match to it.
pub async fn publish(
    conn: &mut SqliteConnection,
    row: &DecryptedAttachmentRow<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO attachments
             (id, message_id, filename, content_type, size, content_id, storage_path, is_inline,
              cached_path, remote_uid, remote_part_id, created_at, listing_rules)
             VALUES (?, ?, ?, ?, ?, ?, NULL, ?, ?, NULL, NULL, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
               filename = excluded.filename,
               content_type = excluded.content_type,
               size = excluded.size,
               content_id = excluded.content_id,
               is_inline = excluded.is_inline,
               cached_path = excluded.cached_path,
               remote_uid = NULL, remote_part_id = NULL, content_base64 = NULL,
               listing_rules = excluded.listing_rules",
    )
    .bind(row.id)
    .bind(row.message_id)
    .bind(row.filename)
    .bind(row.content_type)
    .bind(row.size)
    .bind(row.content_id)
    .bind(if row.is_inline { 1 } else { 0 })
    .bind(row.cached_path)
    .bind(row.created_at)
    .bind(crate::db::signed_attachments::LISTING_RULES)
    .execute(conn)
    .await?;
    Ok(())
}
