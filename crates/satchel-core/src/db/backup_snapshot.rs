//! Writing and checking database snapshots for backup and restore. Restore
//! staging itself lives in [`crate::backup`].

use std::path::Path;

use sqlx::{
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
    SqlitePool,
};

/// Open a database file read-only, without touching the live pool.
pub async fn open_readonly(path: &Path) -> Result<SqlitePool, String> {
    let options = SqliteConnectOptions::new().filename(path).read_only(true);
    SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .map_err(|err| format!("{}: {err}", path.display()))
}

/// What a backup database is worth knowing before it is chosen.
#[derive(Debug)]
pub struct DatabaseFacts {
    pub accounts: i64,
    pub messages: i64,
    pub schema_version: i64,
    pub search_index_ok: bool,
}

/// Integrity check, row counts and schema version. An unverified backup is a
/// guess.
///
/// `PRAGMA integrity_check` reads every page, so this belongs where the wait is
/// expected — writing a backup and restoring one — not in the listing.
pub async fn inspect_database(path: &Path) -> Result<DatabaseFacts, String> {
    let pool = open_readonly(path).await?;
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check;")
        .fetch_one(&pool)
        .await
        .map_err(|err| err.to_string())?;
    if integrity != "ok" {
        pool.close().await;
        return Err(format!("integrity check failed: {integrity}"));
    }
    let accounts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM accounts")
        .fetch_one(&pool)
        .await
        .map_err(|err| err.to_string())?;
    let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
        .fetch_one(&pool)
        .await
        .map_err(|err| err.to_string())?;
    let schema_version = crate::backup::schema_version(&pool).await?;
    let search_index_ok = super::backup_search_index_intact(&pool, schema_version).await;
    pool.close().await;
    Ok(DatabaseFacts {
        accounts,
        messages,
        schema_version,
        search_index_ok: search_index_ok.map_err(|err| err.to_string())?,
    })
}

/// Write one compacted copy of the database behind `pool` to `target`, with the
/// WAL already folded in.
pub async fn vacuum_into(pool: &SqlitePool, target: &Path) -> Result<(), sqlx::Error> {
    sqlx::query("VACUUM INTO ?")
        .bind(target.to_string_lossy().as_ref())
        .execute(pool)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_snapshot_is_inspected_and_opened_read_only() {
        let profile = tempfile::tempdir().unwrap();
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(profile.path().join("satchel.db"))
                    .create_if_missing(true),
            )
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
        let target = profile.path().join("it's a snapshot.db");
        vacuum_into(&pool, &target).await.unwrap();
        assert!(
            vacuum_into(&pool, &target).await.is_err(),
            "an existing snapshot is never overwritten"
        );

        let facts = inspect_database(&target).await.unwrap();
        assert_eq!((facts.accounts, facts.messages), (1, 0));
        assert_eq!(
            facts.schema_version,
            crate::backup::schema_version(&pool).await.unwrap()
        );
        assert!(facts.search_index_ok);

        let readonly = open_readonly(&target).await.unwrap();
        assert!(sqlx::query("DELETE FROM accounts")
            .execute(&readonly)
            .await
            .is_err());
        readonly.close().await;
        pool.close().await;
    }
}
