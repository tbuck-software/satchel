//! Reads behind the `.eml` and mbox export, including the identity checks
//! publication repeats under the writer lock.

use sqlx::{FromRow, QueryBuilder, Sqlite, SqliteConnection, SqlitePool};

use super::remote_content::ContentReference;

/// Page metadata and the editable fields used only when exporting drafts.
/// Original source blobs are loaded individually, never as a whole page.
#[derive(Debug, FromRow)]
pub struct MessageExportRow {
    #[sqlx(flatten)]
    pub reference: ContentReference,
    pub id: String,
    pub date: String,
    pub from_address: String,
    pub from_name: String,
    pub to_addresses: Option<String>,
    pub cc_addresses: Option<String>,
    pub bcc_addresses: Option<String>,
    pub reply_to: Option<String>,
    pub subject: Option<String>,
    pub body_text: Option<String>,
    pub body_html: Option<String>,
    pub message_id_header: Option<String>,
    pub in_reply_to: Option<String>,
    pub references_header: Option<String>,
    pub draft_attachments_json: Option<String>,
    pub has_attachments: i64,
    pub is_draft: i64,
}

#[derive(Debug, FromRow)]
pub struct ExportPageRow {
    #[sqlx(flatten)]
    pub reference: ContentReference,
    pub id: String,
    pub date: String,
    pub from_address: String,
    pub subject: Option<String>,
    pub row_key: i64,
    pub is_draft: i64,
}

/// Which rows a staged export wrote, as far as publication can ask again.
#[derive(Debug, Clone, Copy)]
pub enum ExportScope<'a> {
    Mailbox(Option<&'a str>),
    Message(&'a str),
}

/// The newest message row there is when an export begins.
pub async fn message_watermark(pool: &SqlitePool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COALESCE(MAX(rowid), 0) FROM messages")
        .fetch_one(pool)
        .await
}

/// One page of messages after `cursor` (date, id), in mbox order.
pub async fn page(
    pool: &SqlitePool,
    account_id: Option<&str>,
    cursor: Option<&(String, String)>,
    limit: i64,
) -> Result<Vec<ExportPageRow>, sqlx::Error> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT m.id, m.date, m.from_address, m.subject, m.id AS message_id,
         m.account_id, m.folder_id, m.remote_id, m.remote_uidvalidity, m.created_at, a.provider,
         COALESCE(f.remote_id, f.full_path) AS source_folder, f.uidvalidity AS folder_uidvalidity,
         m.rowid AS row_key, COALESCE(m.is_draft, 0) AS is_draft
         FROM messages m JOIN accounts a ON a.id = m.account_id
         LEFT JOIN folders f ON f.id = m.folder_id WHERE a.kind = 'email'",
    );
    if let Some(account) = account_id {
        query.push(" AND m.account_id = ");
        query.push_bind(account);
    }
    // Keyset rather than OFFSET: a message inserted mid-export must not shift
    // the window and drop a row.
    if let Some((date, id)) = cursor {
        query.push(" AND (m.date > ");
        query.push_bind(date.clone());
        query.push(" OR (m.date = ");
        query.push_bind(date.clone());
        query.push(" AND m.id > ");
        query.push_bind(id.clone());
        query.push("))");
    }
    query.push(" ORDER BY m.date ASC, m.id ASC LIMIT ");
    query.push_bind(limit);

    query
        .build_query_as::<ExportPageRow>()
        .fetch_all(pool)
        .await
}

/// Everything the export of one message needs, except its original source.
pub async fn message(pool: &SqlitePool, id: &str) -> Result<MessageExportRow, sqlx::Error> {
    sqlx::query_as(
        "SELECT m.id, m.date, m.from_address, COALESCE(m.from_name, '') AS from_name,
        m.to_addresses, m.cc_addresses, m.bcc_addresses, m.reply_to, m.subject, m.body_text, m.body_html,
        m.message_id_header, m.in_reply_to, m.references_header, m.draft_attachments_json,
        m.has_attachments, m.is_draft, m.id AS message_id, m.account_id, m.folder_id,
        m.remote_id, m.remote_uidvalidity, m.created_at, a.provider,
        COALESCE(f.remote_id, f.full_path) AS source_folder, f.uidvalidity AS folder_uidvalidity
        FROM messages m JOIN accounts a ON a.id = m.account_id
        LEFT JOIN folders f ON f.id = m.folder_id WHERE m.id = ?",
    )
    .bind(id)
    .fetch_one(pool)
    .await
}

#[derive(Debug, FromRow)]
pub struct AttachmentRow {
    pub id: String,
    pub filename: Option<String>,
    pub content_type: String,
    pub content_id: Option<String>,
    pub is_inline: i64,
    /// The cached copy, or the stored one.
    pub path: Option<String>,
}

pub async fn attachments(
    pool: &SqlitePool,
    message_id: &str,
) -> Result<Vec<AttachmentRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, filename, content_type, content_id, is_inline,
                COALESCE(cached_path, storage_path) AS path
         FROM attachments WHERE message_id = ? ORDER BY id",
    )
    .bind(message_id)
    .fetch_all(pool)
    .await
}

/// `None` for a folder that is gone, `Some(None)` for one without a generation.
pub async fn folder_uidvalidity(
    conn: &mut SqliteConnection,
    folder_id: &str,
) -> Result<Option<Option<i64>>, sqlx::Error> {
    sqlx::query_scalar("SELECT uidvalidity FROM folders WHERE id = ?")
        .bind(folder_id)
        .fetch_optional(conn)
        .await
}

/// `(rowid, id, account_id, created_at, remote_uidvalidity)`.
pub type IdentityRow = (i64, String, String, String, Option<i64>);

/// Identities of the non-draft mail in `scope` with `cursor < rowid <=
/// watermark`, in rowid order.
pub async fn identity_page(
    conn: &mut SqliteConnection,
    scope: ExportScope<'_>,
    cursor: i64,
    watermark: i64,
    limit: i64,
) -> Result<Vec<IdentityRow>, sqlx::Error> {
    let mut query = QueryBuilder::<Sqlite>::new(
        "SELECT m.rowid, m.id, m.account_id, m.created_at, m.remote_uidvalidity
                 FROM messages m JOIN accounts a ON a.id = m.account_id
                 WHERE a.kind = 'email' AND COALESCE(m.is_draft, 0) = 0 AND m.rowid > ",
    );
    query.push_bind(cursor);
    query.push(" AND m.rowid <= ");
    query.push_bind(watermark);
    match scope {
        ExportScope::Mailbox(Some(account)) => {
            query.push(" AND m.account_id = ");
            query.push_bind(account);
        }
        ExportScope::Mailbox(None) => {}
        ExportScope::Message(id) => {
            query.push(" AND m.id = ");
            query.push_bind(id);
        }
    }
    query.push(" ORDER BY m.rowid LIMIT ");
    query.push_bind(limit);
    query.build_query_as().fetch_all(conn).await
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
        for statement in [
            "INSERT INTO accounts
             (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('a', 'A', 'a@example.test', 'imap', '{}', 'ref', '', ''),
                    ('b', 'B', 'b@example.test', 'imap', '{}', 'ref', '', '')",
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
             VALUES ('folder', 'a', 'Inbox', 'INBOX', 'inbox', '', ''),
                    ('other', 'b', 'Inbox', 'INBOX', 'inbox', '', '')",
            "INSERT INTO threads
             (id, account_id, subject, last_message_date, workflow_state, created_at, updated_at)
             VALUES ('ta', 'a', 'S', '', 'inbox', '', ''), ('tb', 'b', 'S', '', 'inbox', '', '')",
            "INSERT INTO messages
             (id, account_id, folder_id, thread_id, from_address, to_addresses, date, is_draft,
              created_at, updated_at)
             VALUES ('m2', 'a', 'folder', 'ta', 'x@example.test', '[]', '2026-01-02', 0, '', ''),
                    ('m1', 'a', 'folder', 'ta', 'x@example.test', '[]', '2026-01-02', 0, '', ''),
                    ('m0', 'b', 'other', 'tb', 'x@example.test', '[]', '2026-01-01', 0, '', ''),
                    ('draft', 'a', 'folder', 'ta', 'x@example.test', '[]', '2026-01-03', 1, '', '')",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }
        pool
    }

    #[tokio::test]
    async fn pages_follow_date_then_id_and_honour_the_account() {
        let pool = seeded().await;
        let ids = |rows: &[ExportPageRow]| {
            rows.iter()
                .map(|row| row.id.clone())
                .collect::<Vec<String>>()
        };
        let first = page(&pool, None, None, 2).await.unwrap();
        assert_eq!(ids(&first), ["m0", "m1"]);
        let cursor = (first[1].date.clone(), first[1].id.clone());
        let rest = page(&pool, None, Some(&cursor), 10).await.unwrap();
        assert_eq!(ids(&rest), ["m2", "draft"]);
        let account = page(&pool, Some("b"), None, 10).await.unwrap();
        assert_eq!(ids(&account), ["m0"]);
        assert_eq!(message(&pool, "m1").await.unwrap().from_name, "");
        assert!(message(&pool, "missing").await.is_err());
    }

    #[tokio::test]
    async fn identity_pages_stay_in_scope_below_the_watermark() {
        let pool = seeded().await;
        let watermark = message_watermark(&pool).await.unwrap();
        assert_eq!(watermark, 4);
        let mut conn = pool.acquire().await.unwrap();
        let ids =
            |rows: Vec<IdentityRow>| rows.into_iter().map(|row| row.1).collect::<Vec<String>>();
        let all = identity_page(&mut conn, ExportScope::Mailbox(None), 0, watermark, 10)
            .await
            .unwrap();
        assert_eq!(ids(all), ["m2", "m1", "m0"]);
        let account = identity_page(&mut conn, ExportScope::Mailbox(Some("a")), 1, watermark, 10)
            .await
            .unwrap();
        assert_eq!(ids(account), ["m1"]);
        let one = identity_page(&mut conn, ExportScope::Message("m0"), 0, i64::MAX, 10)
            .await
            .unwrap();
        assert_eq!(ids(one), ["m0"]);
        assert_eq!(
            folder_uidvalidity(&mut conn, "folder").await.unwrap(),
            Some(None)
        );
        assert_eq!(folder_uidvalidity(&mut conn, "gone").await.unwrap(), None);
    }

    #[tokio::test]
    async fn attachments_prefer_the_cached_path() {
        let pool = seeded().await;
        sqlx::query(
            "INSERT INTO attachments
             (id, message_id, filename, content_type, storage_path, cached_path, created_at)
             VALUES ('b', 'm1', 'b.txt', 'text/plain', '/stored', NULL, ''),
                    ('a', 'm1', 'a.txt', 'text/plain', '/stored', '/cached', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let paths: Vec<Option<String>> = attachments(&pool, "m1")
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.path)
            .collect();
        assert_eq!(paths, [Some("/cached".into()), Some("/stored".into())]);
    }
}
