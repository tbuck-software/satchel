//! Google contact groups as last listed. Which cards are in one is
//! `contact_cards.contact_groups`.

use sqlx::{SqliteConnection, SqlitePool};

use crate::contact_cards::remote::RemoteGroup;

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ContactGroup {
    pub account_id: String,
    pub resource_name: String,
    pub name: String,
    /// Google's own (starred, family, ...): shown, never changed.
    #[sqlx(rename = "is_system")]
    pub system: bool,
    pub etag: Option<String>,
}

const SELECT: &str = "SELECT account_id, resource_name, name, is_system, etag FROM contact_groups";

pub async fn list(pool: &SqlitePool) -> Result<Vec<ContactGroup>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{SELECT} ORDER BY account_id, is_system, name COLLATE NOCASE, resource_name"
    ))
    .fetch_all(pool)
    .await
}

pub async fn get(
    conn: &mut SqliteConnection,
    account_id: &str,
    resource_name: &str,
) -> Result<Option<ContactGroup>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{SELECT} WHERE account_id = ? AND resource_name = ?"
    ))
    .bind(account_id)
    .bind(resource_name)
    .fetch_optional(conn)
    .await
}

pub async fn upsert(
    conn: &mut SqliteConnection,
    account_id: &str,
    group: &RemoteGroup,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT OR REPLACE INTO contact_groups (account_id, resource_name, name, is_system, etag)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(account_id)
    .bind(&group.resource_name)
    .bind(&group.name)
    .bind(group.system)
    .bind(group.etag.as_deref())
    .execute(conn)
    .await?;
    Ok(())
}

/// A complete listing of one account's groups replaces what was there.
pub async fn replace(
    pool: &SqlitePool,
    account_id: &str,
    groups: &[RemoteGroup],
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM contact_groups WHERE account_id = ?")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    for group in groups {
        upsert(&mut tx, account_id, group).await?;
    }
    tx.commit().await
}

/// Forget a group that is gone, and take it off every state of the account's
/// cards, without moving their revisions.
pub async fn remove(
    pool: &SqlitePool,
    account_id: &str,
    resource_name: &str,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    sqlx::query("DELETE FROM contact_groups WHERE account_id = ? AND resource_name = ?")
        .bind(account_id)
        .bind(resource_name)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE contact_cards SET contact_groups =
             (SELECT json_group_array(value) FROM json_each(contact_cards.contact_groups) WHERE value <> ?1)
         WHERE account_id = ?2 AND instr(contact_groups, ?1) > 0",
    )
    .bind(resource_name)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    for column in ["base_json", "conflict_json", "create_payload"] {
        sqlx::query(&format!(
            "UPDATE contact_cards SET {column} = json_set({column}, '$.groups', json(
                 (SELECT json_group_array(value) FROM json_each(contact_cards.{column}, '$.groups') WHERE value <> ?1)))
             WHERE account_id = ?2 AND instr({column}, ?1) > 0"
        ))
        .bind(resource_name)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    }
    // The stored person too: a later change of groups is checked against it.
    sqlx::query(
        "UPDATE contact_cards SET remote_raw = json_set(remote_raw, '$.memberships', json(
             (SELECT json_group_array(json(value)) FROM json_each(contact_cards.remote_raw, '$.memberships')
              WHERE json_extract(value, '$.contactGroupMembership.contactGroupResourceName') IS NOT ?1)))
         WHERE account_id = ?2 AND instr(remote_raw, ?1) > 0 AND json_valid(remote_raw)",
    )
    .bind(resource_name)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}
