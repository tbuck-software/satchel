//! Bookkeeping of the S/MIME metadata repair: which stored messages still need
//! their signature looked at again, and when the last attempt was made.

use sqlx::{Executor, Sqlite, SqliteConnection};

/// Up to 20 of the messages that carry a PKCS#7 signature part but have no
/// verdict yet, and were not tried since `retry_before`: `(message id, thread
/// id)`.
pub async fn repair_candidates<'e, E>(
    executor: E,
    message_ids: &[String],
    retry_before: &str,
) -> Result<Vec<(String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let placeholders = vec!["?"; message_ids.len()].join(",");
    let sql = format!(
        "SELECT DISTINCT m.id, m.thread_id
         FROM messages m
         JOIN attachments a ON a.message_id = m.id
         WHERE m.id IN ({placeholders})
           AND m.smime_signed IS NULL
           AND (m.smime_repair_attempted_at IS NULL OR m.smime_repair_attempted_at < ?)
           AND LOWER(a.content_type) IN (
             'application/pkcs7-signature',
             'application/x-pkcs7-signature'
           )
         LIMIT 20"
    );
    let mut query = sqlx::query_as::<_, (String, String)>(&sql);
    for id in message_ids {
        query = query.bind(id);
    }
    query.bind(retry_before).fetch_all(executor).await
}

pub async fn record_attempt(
    conn: &mut SqliteConnection,
    message_id: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE messages SET smime_repair_attempted_at = ? WHERE id = ?")
        .bind(now)
        .bind(message_id)
        .execute(conn)
        .await?;
    Ok(())
}
