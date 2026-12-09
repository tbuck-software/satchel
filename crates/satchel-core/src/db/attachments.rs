//! Attachment rows as the attachment commands read and update them.

use sqlx::{Executor, FromRow, QueryBuilder, Sqlite, SqliteConnection};

use super::signed_attachments::{DECRYPTED_BESIDE_ROOT_SIGNATURE, HIDDEN_BESIDE_ROOT_SIGNATURE};

/// One attachment of a listing with the message and account columns its
/// cache identity needs.
#[derive(Debug, Clone, FromRow)]
pub struct AttachmentListingRow {
    pub id: String,
    pub message_id: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub size: Option<i64>,
    pub content_id: Option<String>,
    pub is_inline: i64,
    pub cached_path: Option<String>,
    pub provider: String,
    pub remote_id: Option<String>,
    pub remote_uidvalidity: Option<i64>,
    pub decrypted_beside_root_signature: bool,
}

/// An attachment with the account it is fetched through.
#[derive(Debug, FromRow)]
pub struct AttachmentTarget {
    pub id: String,
    pub filename: Option<String>,
    pub mime: String,
    pub cached_path: Option<String>,
    pub account_id: String,
    pub provider_kind: String,
    pub config: String,
    pub remote_part_id: Option<String>,
    pub account_email: String,
    pub message_id: String,
    pub content_base64: Option<String>,
    pub size: Option<i64>,
}

/// Listing rows of `message_ids` (one chunk), ordered for stable `cid:` lookup.
pub async fn listing_rows<'e, E>(
    executor: E,
    message_ids: &[String],
) -> Result<Vec<AttachmentListingRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let mut query = QueryBuilder::new(format!(
        "SELECT a.id, a.message_id, a.filename, a.content_type, a.size, a.content_id, a.is_inline, a.cached_path,
                acc.provider, m.remote_id, m.remote_uidvalidity,
                {DECRYPTED_BESIDE_ROOT_SIGNATURE} AS decrypted_beside_root_signature
         FROM attachments a JOIN messages m ON m.id = a.message_id
         JOIN accounts acc ON acc.id = m.account_id WHERE a.message_id IN ("
    ));
    let mut ids = query.separated(", ");
    for id in message_ids {
        ids.push_bind(id);
    }
    // Beside a root signature, rows from older listing rules may name parts
    // from outside the signed entity; they wait for their rebuild. `id` breaks
    // filename ties: the renderer resolves `cid:` references by position.
    query.push(format!(
        ") AND NOT {HIDDEN_BESIDE_ROOT_SIGNATURE} ORDER BY a.message_id, a.filename, a.id"
    ));
    query.build_query_as().fetch_all(executor).await
}

pub async fn message_id<'e, E>(
    executor: E,
    attachment_id: &str,
) -> Result<Option<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT message_id FROM attachments WHERE id = ?")
        .bind(attachment_id)
        .fetch_optional(executor)
        .await
}

pub async fn target<'e, E>(
    executor: E,
    attachment_id: &str,
) -> Result<Option<AttachmentTarget>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT a.id, a.filename, a.content_type AS mime, a.cached_path, m.account_id,
                acc.provider AS provider_kind, acc.config, a.remote_part_id,
                acc.email AS account_email, m.id AS message_id, a.content_base64, a.size
         FROM attachments a
         JOIN messages m ON m.id = a.message_id
         JOIN accounts acc ON acc.id = m.account_id
         WHERE a.id = ?",
    )
    .bind(attachment_id)
    .fetch_optional(executor)
    .await
}

/// The raw source of an imported message, `None` when it kept none.
pub async fn original_source<'e, E>(
    executor: E,
    message_id: &str,
) -> Result<Option<Vec<u8>>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT original_source FROM messages WHERE id = ?")
        .bind(message_id)
        .fetch_one(executor)
        .await
}

/// Inline images without a local copy: how many, and their size in bytes.
/// `decrypted_pattern` is a `LIKE` pattern of ids to leave out.
pub async fn missing_inline_images<'e, E>(
    executor: E,
    decrypted_pattern: &str,
) -> Result<(i64, i64), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT COUNT(*), COALESCE(SUM(COALESCE(size, 0)), 0)
         FROM attachments
         WHERE is_inline = 1 AND cached_path IS NULL AND content_type LIKE 'image/%'
           AND id NOT LIKE ?",
    )
    .bind(decrypted_pattern)
    .fetch_one(executor)
    .await
}

pub async fn cached_inline_images<'e, E>(
    executor: E,
    decrypted_pattern: &str,
) -> Result<i64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM attachments
         WHERE is_inline = 1 AND cached_path IS NOT NULL AND content_type LIKE 'image/%'
           AND id NOT LIKE ?",
    )
    .bind(decrypted_pattern)
    .fetch_one(executor)
    .await
}

/// Ids of inline images to fetch, newest message first.
pub async fn inline_backfill_queue<'e, E>(
    executor: E,
    decrypted_pattern: &str,
) -> Result<Vec<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT a.id
         FROM attachments a
         JOIN messages m ON m.id = a.message_id
         WHERE a.is_inline = 1
           AND a.cached_path IS NULL
           AND a.content_type LIKE 'image/%'
           AND a.id NOT LIKE ?
         ORDER BY m.date DESC",
    )
    .bind(decrypted_pattern)
    .fetch_all(executor)
    .await
}

/// Final filename and type after a fetch.
pub async fn set_name_and_type(
    conn: &mut SqliteConnection,
    id: &str,
    filename: &str,
    content_type: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE attachments SET filename = ?, content_type = ? WHERE id = ?")
        .bind(filename)
        .bind(content_type)
        .bind(id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Rows changed: 1 when the attachment belongs to the message.
pub async fn set_cache(
    conn: &mut SqliteConnection,
    id: &str,
    message_id: &str,
    path: &str,
    size: i64,
) -> Result<u64, sqlx::Error> {
    let result = sqlx::query(
        "UPDATE attachments SET cached_path = ?, size = ? WHERE id = ? AND message_id = ?",
    )
    .bind(path)
    .bind(size)
    .bind(id)
    .bind(message_id)
    .execute(conn)
    .await?;
    Ok(result.rows_affected())
}
