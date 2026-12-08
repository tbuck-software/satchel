//! UIDs that need an authoritative flag read. A flag write the server refused
//! changes no modseq, so CONDSTORE and QRESYNC would never report it and the
//! optimistic local flag would outlive it. The failed write records its UIDs in
//! the transaction that fails it; the folder's next snapshot fetches just those.

use sqlx::{Sqlite, SqlitePool, Transaction};

/// Most UIDs a single snapshot reads on this account's behalf.
const READ_LIMIT: i64 = 2000;

/// Record the UIDs of a failed flag write, inside the transaction that fails
/// it. Other payloads, and rows of other providers, record nothing.
pub async fn record_failed_flag_write(
    tx: &mut Transaction<'_, Sqlite>,
    account_id: &str,
    payload: &str,
) -> Result<(), String> {
    let Ok(payload) = serde_json::from_str::<serde_json::Value>(payload) else {
        return Ok(());
    };
    if payload["kind"] != "flags" {
        return Ok(());
    }
    let now = chrono::Utc::now().to_rfc3339();
    for message in payload["refs"].as_array().into_iter().flatten() {
        let (Some(folder), Some(uid)) = (
            message["source_folder"]
                .as_str()
                .map(str::trim)
                .filter(|f| !f.is_empty()),
            message["remote_id"].as_str(),
        ) else {
            continue;
        };
        sqlx::query(
            "INSERT OR IGNORE INTO imap_flag_reads_owed
             (account_id, folder_remote_id, uid, created_at)
             SELECT id, ?, ?, ? FROM accounts WHERE id = ? AND provider = 'imap'",
        )
        .bind(folder)
        .bind(uid)
        .bind(&now)
        .bind(account_id)
        .execute(&mut **tx)
        .await
        .map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The UIDs of `folder` owed a flag read.
pub async fn owed(pool: &SqlitePool, account_id: &str, folder: &str) -> Result<Vec<u32>, String> {
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT uid FROM imap_flag_reads_owed
         WHERE account_id = ? AND folder_remote_id = ? LIMIT ?",
    )
    .bind(account_id)
    .bind(folder)
    .bind(READ_LIMIT)
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    let mut uids: Vec<u32> = rows.iter().filter_map(|uid| uid.parse().ok()).collect();
    uids.sort_unstable();
    Ok(uids)
}

/// Forget UIDs a completed snapshot has read.
pub async fn settle(
    pool: &SqlitePool,
    account_id: &str,
    folder: &str,
    uids: &[u32],
) -> Result<(), String> {
    for chunk in uids.chunks(500) {
        let mut query = sqlx::QueryBuilder::<Sqlite>::new(
            "DELETE FROM imap_flag_reads_owed WHERE account_id = ",
        );
        query.push_bind(account_id);
        query.push(" AND folder_remote_id = ");
        query.push_bind(folder);
        query.push(" AND uid IN (");
        let mut separated = query.separated(", ");
        for uid in chunk {
            separated.push_bind(uid.to_string());
        }
        separated.push_unseparated(")");
        query
            .build()
            .execute(pool)
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        for (id, provider) in [("imap", "imap"), ("gmail", "gmail")] {
            sqlx::query(
                "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
                 VALUES (?, 'n', ?, ?, '{}', '', '', '')",
            )
            .bind(id)
            .bind(format!("{id}@example.test"))
            .bind(provider)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool
    }

    const FLAGS: &str = r#"{"kind":"flags","refs":[{"remote_id":"7","source_folder":"INBOX","source_uidvalidity":1},{"remote_id":"9","source_folder":"Archive","source_uidvalidity":2}],"read":true}"#;

    #[tokio::test]
    async fn a_failed_flag_write_owes_only_its_own_folders_and_uids() {
        let pool = pool().await;
        let mut tx = pool.begin().await.unwrap();
        record_failed_flag_write(&mut tx, "imap", FLAGS)
            .await
            .unwrap();
        record_failed_flag_write(&mut tx, "imap", r#"{"kind":"workflow_move","refs":[]}"#)
            .await
            .unwrap();
        record_failed_flag_write(&mut tx, "gmail", FLAGS)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(owed(&pool, "imap", "INBOX").await.unwrap(), [7]);
        assert_eq!(owed(&pool, "imap", "Archive").await.unwrap(), [9]);
        assert!(owed(&pool, "imap", "Sent").await.unwrap().is_empty());
        assert!(owed(&pool, "gmail", "INBOX").await.unwrap().is_empty());

        settle(&pool, "imap", "INBOX", &[7]).await.unwrap();
        assert!(owed(&pool, "imap", "INBOX").await.unwrap().is_empty());
        assert_eq!(owed(&pool, "imap", "Archive").await.unwrap(), [9]);
    }
}
