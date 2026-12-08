//! Upkeep of Sent-copy jobs that carry no `message_id`.
//!
//! Jobs queued before the field existed cannot be settled by Sent ingest. The
//! data repair reads the id from the stored message; a message without one can
//! never be verified, so its held job ends after [`UNVERIFIABLE_DAYS`].

use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use futures::future::BoxFuture;
use sqlx::{SqliteConnection, SqlitePool};

use super::remote_mutations::{header_of, ACTION_REMOTE_MUTATION};
use crate::db::data_repairs::{DataRepair, Prepared};

/// How long a held copy that nothing can verify waits for the user. Retries
/// are over within hours, and the mail stays in the local Sent record, so a
/// month leaves time to choose "file again" without keeping the row for ever.
pub const UNVERIFIABLE_DAYS: i64 = 30;

/// Base64 characters decoded to find the header block.
const HEADER_PREFIX: i64 = 87_384;

const UNLABELLED: &str = "action_type = ? AND json_valid(payload)
    AND json_extract(payload, '$.kind') = 'append_sent'
    AND json_extract(payload, '$.message_id') IS NULL";

fn message_id(raw_prefix: &str) -> Option<String> {
    let raw = base64::engine::general_purpose::STANDARD
        .decode(raw_prefix)
        .ok()?;
    header_of(&raw, "Message-ID")
}

pub const APPEND_SENT_MESSAGE_IDS: DataRepair = DataRepair {
    name: "append_sent_message_ids",
    block: message_ids_block,
    prepare: None,
};

fn message_ids_block<'c>(
    connection: &'c mut SqliteConnection,
    cursor: &'c str,
    limit: i64,
    _prepared: Option<Prepared>,
) -> BoxFuture<'c, Result<Option<String>, sqlx::Error>> {
    Box::pin(async move {
        let after: i64 = cursor.parse().unwrap_or(0);
        let rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(&format!(
            "SELECT rowid, account_id, status, substr(json_extract(payload, '$.raw_base64'), 1, ?)
             FROM sync_queue WHERE rowid > ? AND {UNLABELLED} ORDER BY rowid LIMIT ?"
        ))
        .bind(HEADER_PREFIX)
        .bind(after)
        .bind(ACTION_REMOTE_MUTATION)
        .bind(limit.min(16))
        .fetch_all(&mut *connection)
        .await?;
        let Some(last) = rows.last().map(|row| row.0) else {
            return Ok(None);
        };
        for (rowid, account_id, status, raw) in rows {
            let Some(id) = raw.as_deref().and_then(message_id) else {
                continue;
            };
            // A copy synced before the repair will not be ingested again.
            let filed = status != "sending"
                && crate::db::sent_copies::synced_sent_copy(&mut *connection, &account_id, &id)
                    .await?
                    .is_some();
            if filed {
                sqlx::query("DELETE FROM sync_queue WHERE rowid = ?")
                    .bind(rowid)
                    .execute(&mut *connection)
                    .await?;
            } else {
                sqlx::query(
                    "UPDATE sync_queue SET payload = json_set(payload, '$.message_id', ?)
                     WHERE rowid = ?",
                )
                .bind(id)
                .bind(rowid)
                .execute(&mut *connection)
                .await?;
            }
        }
        Ok(Some(last.to_string()))
    })
}

/// End held jobs older than [`UNVERIFIABLE_DAYS`] whose message has no
/// Message-ID. Jobs the repair can still label are left to it.
pub async fn expire_unverifiable_sent_copies(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> Result<u64, sqlx::Error> {
    let cutoff = (now - Duration::days(UNVERIFIABLE_DAYS)).to_rfc3339();
    let rows: Vec<(String, Option<String>)> = sqlx::query_as(&format!(
        "SELECT id, substr(json_extract(payload, '$.raw_base64'), 1, ?)
         FROM sync_queue WHERE status = 'failed' AND julianday(created_at) < julianday(?)
           AND {UNLABELLED}"
    ))
    .bind(HEADER_PREFIX)
    .bind(cutoff)
    .bind(ACTION_REMOTE_MUTATION)
    .fetch_all(pool)
    .await?;
    let mut removed = 0;
    for (id, raw) in rows {
        if raw.as_deref().and_then(message_id).is_some() {
            continue;
        }
        removed += sqlx::query("DELETE FROM sync_queue WHERE id = ? AND status = 'failed'")
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected();
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::data_repairs::{run_repair, RepairRun};

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('a','A','a@example.test','imap','{}','','2026-01-01','2026-01-01');
             INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES ('sent','a','Sent','Sent','sent','Sent','2026-01-01','2026-01-01');
             INSERT INTO messages (id, account_id, folder_id, message_id_header, remote_id, from_address, to_addresses, date, created_at, updated_at)
             VALUES ('m','a','sent','<filed@example.test>','7','a@example.test','[]','2026-01-01','2026-01-01','2026-01-01');",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    async fn legacy_job(pool: &SqlitePool, id: &str, status: &str, created_at: &str, raw: &str) {
        let payload = serde_json::json!({
            "kind": "append_sent",
            "raw_base64": base64::engine::general_purpose::STANDARD.encode(raw),
            "folder_hint": null,
        });
        sqlx::query(
            "INSERT INTO sync_queue (id, account_id, action_type, payload, status, retry_count, created_at, updated_at)
             VALUES (?, 'a', 'remote_mutation', ?, ?, 0, ?, ?)",
        )
        .bind(id)
        .bind(payload.to_string())
        .bind(status)
        .bind(created_at)
        .bind(created_at)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn jobs(pool: &SqlitePool) -> Vec<(String, Option<String>)> {
        sqlx::query_as(
            "SELECT id, json_extract(payload, '$.message_id') FROM sync_queue ORDER BY id",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn the_repair_labels_old_jobs_and_settles_those_already_in_sent() {
        let pool = pool().await;
        let at = "2026-01-01T00:00:00+00:00";
        let waiting = "Message-ID: <waiting@example.test>\r\n\r\nbody";
        legacy_job(
            &pool,
            "filed",
            "failed",
            at,
            "Message-ID: <filed@example.test>\r\n\r\nx",
        )
        .await;
        legacy_job(&pool, "waiting", "failed", at, waiting).await;
        legacy_job(&pool, "bare", "failed", at, "Subject: no id\r\n\r\nbody").await;

        let run = run_repair(&pool, &APPEND_SENT_MESSAGE_IDS, 1, None, |_| {})
            .await
            .unwrap();

        assert!(matches!(run, RepairRun::Completed { .. }));
        assert_eq!(
            jobs(&pool).await,
            [
                ("bare".into(), None),
                ("waiting".into(), Some("<waiting@example.test>".into())),
            ]
        );
    }

    #[tokio::test]
    async fn only_old_held_jobs_without_a_message_id_expire() {
        let pool = pool().await;
        let now: DateTime<Utc> = "2026-03-01T00:00:00Z".parse().unwrap();
        let old = "2026-01-01T00:00:00+00:00";
        let young = "2026-02-20T00:00:00+00:00";
        let bare = "Subject: no id\r\n\r\nbody";
        legacy_job(&pool, "old", "failed", old, bare).await;
        legacy_job(&pool, "young", "failed", young, bare).await;
        legacy_job(&pool, "queued", "pending", old, bare).await;
        legacy_job(
            &pool,
            "labelable",
            "failed",
            old,
            "Message-ID: <x@y>\r\n\r\nb",
        )
        .await;

        assert_eq!(
            expire_unverifiable_sent_copies(&pool, now).await.unwrap(),
            1
        );

        let left: Vec<_> = jobs(&pool).await.into_iter().map(|job| job.0).collect();
        assert_eq!(left, ["labelable", "queued", "young"]);
    }
}
