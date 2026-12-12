//! Keeping downloaded attachment files when IMAP moves a message.
//!
//! The moved copy is a new message under a new UID, so its attachments start
//! without a local file, and an attachment opened before archiving had to be
//! downloaded again.

use std::path::Path;

use satchel_core::db::remote_content::{attachment_cache_path, ContentReference};
use satchel_core::email::mime_type::normalize_mime_type;
use satchel_core::utils::filename::safe_attachment_name;
use sqlx::FromRow;

#[derive(FromRow)]
struct CachedPair {
    source_id: String,
    path: String,
    source_name: Option<String>,
    source_type: String,
    target_id: String,
    target_name: Option<String>,
    target_type: String,
}

/// Give the moved copy `target_id` the files already downloaded for
/// `source_id`. Call it only for a pair the move has proven, in the
/// transaction that removes the source.
///
/// Part, type, content ID and byte size must agree as well. A file that cannot
/// be taken over is downloaded again later; it never fails the move.
pub(crate) async fn carry_cached_attachments(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    source_id: &str,
    target_id: &str,
) -> Result<(), String> {
    let pairs: Vec<CachedPair> = sqlx::query_as(
        "SELECT s.id AS source_id, s.cached_path AS path, s.filename AS source_name,
                s.content_type AS source_type,
                t.id AS target_id, t.filename AS target_name, t.content_type AS target_type
         FROM attachments s
         JOIN attachments t ON t.message_id = ? AND t.remote_part_id = s.remote_part_id
         WHERE s.message_id = ? AND s.cached_path IS NOT NULL AND t.cached_path IS NULL
           AND t.content_id IS s.content_id AND t.size = s.size
           AND t.listing_rules = s.listing_rules",
    )
    .bind(target_id)
    .bind(source_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(|err| err.to_string())?;
    if pairs.is_empty() {
        return Ok(());
    }
    let source = ContentReference::load_on(tx, source_id).await?;
    let target = ContentReference::load_on(tx, target_id).await?;
    if source.validate_cached_read().is_err() || target.validate_cached_read().is_err() {
        return Ok(());
    }
    for pair in pairs {
        // A download stores a part without a name as `attachment`, and its type normalized.
        let name = |name: Option<&str>| safe_attachment_name(name.unwrap_or("attachment"));
        let filename = name(pair.target_name.as_deref());
        if filename != name(pair.source_name.as_deref())
            || normalize_mime_type(&pair.target_type) != normalize_mime_type(&pair.source_type)
            || !source.owns_attachment_cache(&pair.path, &pair.source_id)
        {
            continue;
        }
        let path = Path::new(&pair.path);
        let Some(directory) = path.parent() else {
            continue;
        };
        // The file name proves which message owns the file, so the copy needs its own.
        let carried = attachment_cache_path(
            directory,
            &target.attachment_cache_id(&pair.target_id),
            &format!("{}-{filename}", uuid::Uuid::new_v4()),
        );
        if let Err(error) = link_or_copy(path, &carried).await {
            tracing::debug!(%error, "cached attachment not carried to the moved message");
            continue;
        }
        sqlx::query("UPDATE attachments SET cached_path = ? WHERE id = ?")
            .bind(carried.to_string_lossy().as_ref())
            .bind(&pair.target_id)
            .execute(&mut **tx)
            .await
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}

/// The old name stays valid until the orphan sweep: the file may still be open
/// in another app, and a rolled-back move keeps its source. Android refuses
/// hard links in app storage.
async fn link_or_copy(from: &Path, to: &Path) -> std::io::Result<()> {
    if !tokio::fs::symlink_metadata(from).await?.is_file() {
        return Err(std::io::Error::other("not a regular file"));
    }
    if tokio::fs::hard_link(from, to).await.is_ok() {
        return Ok(());
    }
    tokio::fs::copy(from, to).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    use satchel_core::db::remote_content::{attachment_cache_path, ContentReference};
    use sqlx::SqlitePool;

    use crate::providers::traits::MessageRef;
    use crate::sync::imap_workflow_target::finalize_persisted_imap_workflow_target_projection;

    /// `source` in the inbox with a downloaded PDF, `target` its archived copy.
    async fn moved_mail(directory: &Path) -> (SqlitePool, PathBuf) {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@example.com', 'imap', '{}', '', '', '');
             INSERT INTO folders (id, account_id, name, full_path, remote_id, folder_type, uidvalidity, created_at, updated_at)
             VALUES ('inbox', 'acc', 'INBOX', 'INBOX', 'INBOX', 'inbox', 7, '', ''),
                    ('archive', 'acc', 'Archive', 'Archive', 'Archive', 'archive', 9, '', '');
             INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at)
             VALUES ('thread', 'acc', 'Invoice', '', '', '');
             INSERT INTO messages (id, account_id, folder_id, thread_id, message_id_header, remote_id, remote_uidvalidity, from_address, to_addresses, date, created_at, updated_at)
             VALUES ('source', 'acc', 'inbox', 'thread', '<a@example.com>', '1', 7, 'a@example.com', '[]', '', '', ''),
                    ('target', 'acc', 'archive', 'thread', '<a@example.com>', '5', 9, 'a@example.com', '[]', '', '', '');
             INSERT INTO attachments (id, message_id, filename, content_type, size, remote_uid, remote_part_id, listing_rules, created_at)
             VALUES ('old', 'source', 'invoice.pdf', 'application/pdf', 5, '1', 'mime-1', 1, ''),
                    ('new', 'target', 'invoice.pdf', 'application/pdf', 5, '5', 'mime-1', 1, '');
             INSERT INTO sync_queue (id, account_id, action_type, payload, status, created_at, updated_at)
             VALUES ('move', 'acc', 'remote_mutation', '{}', 'sending', '', '');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let source = ContentReference::load(&pool, "source").await.unwrap();
        let file = attachment_cache_path(
            directory,
            &source.attachment_cache_id("old"),
            "1-invoice.pdf",
        );
        std::fs::write(&file, b"bytes").unwrap();
        sqlx::query("UPDATE attachments SET cached_path = ? WHERE id = 'old'")
            .bind(file.to_str())
            .execute(&pool)
            .await
            .unwrap();
        (pool, file)
    }

    /// Finish the move and return the archived copy's file.
    async fn finish_move(pool: &SqlitePool) -> Option<String> {
        finalize_persisted_imap_workflow_target_projection(
            pool,
            "acc",
            "thread",
            &[MessageRef {
                remote_id: "1".into(),
                source_folder: Some("INBOX".into()),
                source_uidvalidity: Some(7),
            }],
            "archive",
            Some(&HashSet::from(["5".to_string()])),
            None,
            "move",
            &serde_json::json!({}),
        )
        .await
        .expect("the move completes");
        let left: Vec<String> = sqlx::query_scalar("SELECT id FROM messages")
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(left, ["target"]);
        sqlx::query_scalar("SELECT cached_path FROM attachments WHERE id = 'new'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn an_archived_mail_keeps_the_attachment_opened_before() {
        let directory = tempfile::tempdir().unwrap();
        let (pool, old_file) = moved_mail(directory.path()).await;

        let path = finish_move(&pool).await.expect("carried file");

        let target = ContentReference::load(&pool, "target").await.unwrap();
        assert!(target.owns_attachment_cache(&path, "new"));
        // The orphan sweep removes the old name; the carried file stays.
        std::fs::remove_file(old_file).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"bytes");
    }

    #[tokio::test]
    async fn a_part_that_differs_is_not_carried() {
        for change in [
            "UPDATE attachments SET size = 6 WHERE id = 'new'",
            "UPDATE attachments SET filename = 'other.pdf' WHERE id = 'new'",
            "UPDATE attachments SET content_type = 'text/html' WHERE id = 'new'",
            "UPDATE attachments SET content_id = 'x' WHERE id = 'new'",
            "UPDATE attachments SET remote_part_id = 'mime-2' WHERE id = 'new'",
            "UPDATE attachments SET listing_rules = 0 WHERE id = 'old'",
            // A file that belongs to another attachment.
            "UPDATE attachments SET cached_path = cached_path || '/../x' WHERE id = 'old'",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let (pool, _) = moved_mail(directory.path()).await;
            sqlx::query(change).execute(&pool).await.unwrap();
            assert_eq!(finish_move(&pool).await, None, "{change}");
        }
    }

    #[tokio::test]
    async fn a_missing_file_does_not_fail_the_move() {
        let directory = tempfile::tempdir().unwrap();
        let (pool, file) = moved_mail(directory.path()).await;
        std::fs::remove_file(file).unwrap();
        assert_eq!(finish_move(&pool).await, None);
    }
}
