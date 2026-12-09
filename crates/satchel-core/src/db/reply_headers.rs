//! Backfill of the header facts a notification's inline Reply needs, from the
//! source a message still has. Without stored headers they stay unknown.

use futures::future::BoxFuture;
use sqlx::{SqliteConnection, SqlitePool};

use super::data_repairs::{off_runtime, DataRepair, Prepared};

/// A header block longer than this is not read.
const HEADER_LIMIT: usize = 64 * 1024;

pub const REPLY_HEADERS: DataRepair = DataRepair {
    name: "reply_headers",
    block: reply_headers_block,
    prepare: Some(reply_headers_prepare),
};

struct Facts {
    from_mailbox_count: Option<i64>,
    list_id: Option<String>,
    list_unsubscribe: Option<String>,
    /// Stored with the facts: once the headers count as seen, nothing else
    /// would say this is a chat.
    chat: Option<crate::chat::ChatHeaders>,
}

struct Work {
    last: Option<i64>,
    /// Message id and the source bytes the facts were read from.
    rows: Vec<(String, Vec<u8>, Facts)>,
}

/// `None` unless `raw` holds a complete header block.
fn facts(raw: &[u8], truncated: bool) -> Option<Facts> {
    let text = String::from_utf8_lossy(raw);
    let mut block = String::new();
    let mut complete = !truncated;
    for line in text.lines() {
        if line.trim_end_matches('\r').is_empty() {
            complete = true;
            break;
        }
        block.push_str(line);
        block.push('\n');
    }
    if !complete {
        return None;
    }
    // A second From field names another sender: not countable.
    let from_fields = block
        .lines()
        .filter(|line| {
            line.split_once(':')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("From"))
        })
        .count();
    if from_fields == 0 {
        return None;
    }
    let header = |name| crate::providers::imap::parse_header_value(&block, name);
    Some(Facts {
        from_mailbox_count: header("From")
            .filter(|_| from_fields == 1)
            .as_deref()
            .and_then(crate::providers::traits::from_mailbox_count),
        list_id: crate::providers::traits::list_id_from_headers(&block),
        list_unsubscribe: header("List-Unsubscribe"),
        chat: crate::chat::parse_chat_headers(&block),
    })
}

async fn read_block<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
    cursor: &str,
    limit: i64,
) -> Result<Work, sqlx::Error> {
    let after: i64 = cursor.parse().unwrap_or(0);
    let rows: Vec<(i64, String, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT rowid, id,
                CASE WHEN from_mailbox_count IS NULL THEN
                    substr(CAST(COALESCE(original_source, raw_headers) AS BLOB), 1, ?)
                END
         FROM messages WHERE rowid > ? ORDER BY rowid LIMIT ?",
    )
    .bind(HEADER_LIMIT as i64)
    .bind(after)
    .bind(limit)
    .fetch_all(executor)
    .await?;
    let last = rows.last().map(|row| row.0);
    let rows = off_runtime(move || {
        rows.into_iter()
            .filter_map(|(_, id, raw)| {
                let raw = raw?;
                let facts = facts(&raw, raw.len() >= HEADER_LIMIT)?;
                Some((id, raw, facts))
            })
            .collect()
    })
    .await?;
    Ok(Work { last, rows })
}

fn reply_headers_prepare<'c>(
    pool: &'c SqlitePool,
    cursor: &'c str,
    limit: i64,
) -> BoxFuture<'c, Result<Prepared, sqlx::Error>> {
    Box::pin(async move { Ok(Box::new(read_block(pool, cursor, limit).await?) as Prepared) })
}

fn reply_headers_block<'c>(
    connection: &'c mut SqliteConnection,
    cursor: &'c str,
    limit: i64,
    prepared: Option<Prepared>,
) -> BoxFuture<'c, Result<Option<String>, sqlx::Error>> {
    Box::pin(async move {
        let work = match prepared.and_then(|work| work.downcast::<Work>().ok()) {
            Some(work) => *work,
            None => read_block(&mut *connection, cursor, limit).await?,
        };
        // Read outside this transaction: write only if the message still has
        // the source the facts came from.
        for (id, raw, facts) in work.rows {
            let chat = facts.chat.as_ref();
            sqlx::query(
                "UPDATE messages SET from_mailbox_count = ?,
                        list_id = COALESCE(list_id, ?),
                        list_unsubscribe = COALESCE(list_unsubscribe, ?),
                        list_headers_seen = 1,
                        chat_version = COALESCE(chat_version, ?),
                        chat_group_id = COALESCE(chat_group_id, ?),
                        chat_group_name = COALESCE(chat_group_name, ?)
                 WHERE id = ? AND from_mailbox_count IS NULL
                   AND substr(CAST(COALESCE(original_source, raw_headers) AS BLOB), 1, ?) = ?",
            )
            .bind(facts.from_mailbox_count)
            .bind(facts.list_id)
            .bind(facts.list_unsubscribe)
            .bind(chat.map(|chat| chat.version.as_str()))
            .bind(chat.and_then(|chat| chat.group_id.as_deref()))
            .bind(chat.and_then(|chat| chat.group_name.as_deref()))
            .bind(id)
            .bind(HEADER_LIMIT as i64)
            .bind(raw)
            .execute(&mut *connection)
            .await?;
        }
        Ok(work.last.map(|last| last.to_string()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::data_repairs::{is_pending, run_repair, RepairRun};

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    #[tokio::test]
    async fn the_repair_fills_from_stored_source_and_resumes_from_its_cursor() {
        let pool = pool().await;
        let long = format!("From: a@x.test\r\nX-Pad: {}", "p".repeat(HEADER_LIMIT));
        let rows: [(&str, Option<&str>, Option<&str>); 7] = [
            ("headers", Some("From: Ann <a@x.test>\r\nSubject: s"), None),
            (
                "source",
                None,
                Some("From: a@x.test\r\nList-Id: <dev.x.test>\r\n\r\nFrom: b@x.test"),
            ),
            ("two", Some("From: a@x.test, b@x.test"), None),
            ("twice", Some("From: a@x.test\nFrom: b@x.test"), None),
            ("none", None, None),
            ("partial", Some("Subject: s"), None),
            ("long", None, Some(&long)),
        ];
        for (id, headers, source) in rows {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses,
                                       raw_headers, original_source, date, created_at, updated_at)
                 VALUES (?, 'a', 'f', 'a@x.test', '[]', ?, ?, '', '', '')",
            )
            .bind(id)
            .bind(headers)
            .bind(source.map(str::as_bytes))
            .execute(&pool)
            .await
            .unwrap();
        }
        assert!(is_pending(&pool, &REPLY_HEADERS).await.unwrap());
        let first = run_repair(&pool, &REPLY_HEADERS, 2, Some(1), |_| {})
            .await
            .unwrap();
        assert_eq!(first, RepairRun::Paused { blocks: 1 });
        run_repair(&pool, &REPLY_HEADERS, 2, None, |_| {})
            .await
            .unwrap();
        assert!(!is_pending(&pool, &REPLY_HEADERS).await.unwrap());

        let stored: Vec<(String, Option<i64>, Option<String>, Option<i64>)> = sqlx::query_as(
            "SELECT id, from_mailbox_count, list_id, list_headers_seen FROM messages
             ORDER BY rowid",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let got: Vec<_> = stored
            .iter()
            .map(|(id, count, list, seen)| (id.as_str(), *count, list.as_deref(), *seen))
            .collect();
        assert_eq!(
            got,
            [
                ("headers", Some(1), None, Some(1)),
                ("source", Some(1), Some("dev.x.test"), Some(1)),
                ("two", Some(2), None, Some(1)),
                ("twice", None, None, Some(1)),
                ("none", None, None, None),
                ("partial", None, None, None),
                ("long", None, None, None),
            ]
        );
    }

    #[tokio::test]
    async fn the_repair_stores_the_chat_headers_it_read() {
        let pool = pool().await;
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses,
                                   raw_headers, date, created_at, updated_at)
             VALUES ('chat', 'a', 'f', 'a@x.test', '[]', ?, '', '', '')",
        )
        .bind("From: a@x.test\r\nChat-Version: 1.0\r\nChat-Group-ID: abcDEF123_-x\r\nChat-Group-Name: Team")
        .execute(&pool)
        .await
        .unwrap();
        run_repair(&pool, &REPLY_HEADERS, 10, None, |_| {})
            .await
            .unwrap();
        let stored: (Option<String>, Option<String>, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT chat_version, chat_group_id, chat_group_name, list_headers_seen
             FROM messages WHERE id = 'chat'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            stored,
            (
                Some("1.0".into()),
                Some("abcDEF123_-x".into()),
                Some("Team".into()),
                Some(1)
            )
        );
    }

    /// The block is read before the write transaction: a source replaced in
    /// between, or another message under the same rowid, takes nothing from it.
    #[tokio::test]
    async fn facts_are_written_only_to_the_source_they_were_read_from() {
        let pool = pool().await;
        for id in ["same", "rewritten", "replaced"] {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, from_address, to_addresses,
                                       raw_headers, date, created_at, updated_at)
                 VALUES (?, 'a', 'f', 'a@x.test', '[]', 'From: a@x.test', '', '', '')",
            )
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let prepared = reply_headers_prepare(&pool, "", 10).await.unwrap();
        sqlx::query(
            "UPDATE messages SET raw_headers = 'From: a@x.test, b@x.test' WHERE id = 'rewritten'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let rowid: i64 = sqlx::query_scalar("SELECT rowid FROM messages WHERE id = 'replaced'")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE messages SET id = 'other' WHERE rowid = ?")
            .bind(rowid)
            .execute(&pool)
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        reply_headers_block(&mut tx, "", 10, Some(prepared))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let filled: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM messages WHERE from_mailbox_count IS NOT NULL ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(filled, ["same"]);
    }
}
