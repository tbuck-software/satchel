//! Persistence of the phone links that wake this desktop's mail through the
//! push relay (`desktop_push_links`). Credentials are stored sealed; sealing
//! and the relay calls stay with the caller.

use sqlx::{Executor, Sqlite};

/// A link the delivery loop still has work for: id, sealed credential,
/// approved, and how many wake-ups are owed.
pub type DueLink = (String, String, bool, i64);

/// The sealed credential of a link; an error when it is gone.
pub async fn credential<'e, E>(executor: E, id: &str) -> Result<String, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT credential FROM desktop_push_links WHERE id=?")
        .bind(id)
        .fetch_one(executor)
        .await
}

pub async fn delete<'e, E>(executor: E, id: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("DELETE FROM desktop_push_links WHERE id=?")
        .bind(id)
        .execute(executor)
        .await?;
    Ok(())
}

pub async fn exists<'e, E>(executor: E, id: &str) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM desktop_push_links WHERE id=?)")
        .bind(id)
        .fetch_one(executor)
        .await
}

/// Keep a pairing the phone is about to approve; an existing link stays.
pub async fn insert_ignoring_existing<'e, E>(
    executor: E,
    id: &str,
    name: &str,
    sealed_credential: &str,
) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("INSERT OR IGNORE INTO desktop_push_links(id,name,credential) VALUES(?,?,?)")
        .bind(id)
        .bind(name)
        .bind(sealed_credential)
        .execute(executor)
        .await?;
    Ok(())
}

pub async fn approve<'e, E>(executor: E, id: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE desktop_push_links SET approved=1 WHERE id=?")
        .bind(id)
        .execute(executor)
        .await?;
    Ok(())
}

/// `(id, name)` of the approved links, by name.
pub async fn approved<'e, E>(executor: E) -> Result<Vec<(String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as("SELECT id,name FROM desktop_push_links WHERE approved=1 ORDER BY name,id")
        .fetch_all(executor)
        .await
}

/// Links with wake-ups owed or not yet approved.
pub async fn due<'e, E>(executor: E) -> Result<Vec<DueLink>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, DueLink>(
        "SELECT id,credential,approved,pending FROM desktop_push_links WHERE pending>0 OR approved=0",
    )
    .fetch_all(executor)
    .await
}

/// Subtract the wake-ups just delivered.
pub async fn settle_pending<'e, E>(executor: E, id: &str, delivered: i64) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query("UPDATE desktop_push_links SET pending=pending-? WHERE id=?")
        .bind(delivered)
        .bind(id)
        .execute(executor)
        .await?;
    Ok(())
}
