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
}

struct Work {
    last: Option<i64>,
    rows: Vec<(i64, Facts)>,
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
    })
}

async fn read_block<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
    cursor: &str,
    limit: i64,
) -> Result<Work, sqlx::Error> {
    let after: i64 = cursor.parse().unwrap_or(0);
    let rows: Vec<(i64, Option<Vec<u8>>)> = sqlx::query_as(
        "SELECT rowid,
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
            .filter_map(|(rowid, raw)| {
                let raw = raw?;
                Some((rowid, facts(&raw, raw.len() >= HEADER_LIMIT)?))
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
        for (rowid, facts) in work.rows {
            sqlx::query(
                "UPDATE messages SET from_mailbox_count = ?,
                        list_id = COALESCE(list_id, ?),
                        list_unsubscribe = COALESCE(list_unsubscribe, ?),
                        list_headers_seen = 1
                 WHERE rowid = ? AND from_mailbox_count IS NULL",
            )
            .bind(facts.from_mailbox_count)
            .bind(facts.list_id)
            .bind(facts.list_unsubscribe)
            .bind(rowid)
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
}
