//! Persistence of provider labels (Gmail labels, Outlook categories, IMAP
//! folders offered as labels).

use sqlx::{Executor, FromRow, Sqlite};

#[derive(Debug, Clone, FromRow)]
pub struct ProviderLabelRow {
    pub id: String,
    pub account_id: String,
    pub provider: String,
    pub remote_id: String,
    pub name: String,
    pub color: Option<String>,
    pub kind: Option<String>,
    pub visible: i64,
    pub updated_at: String,
}

/// An account's provider and its stored (sealed) config.
#[derive(Debug, FromRow)]
pub struct StoredAccountFeatureRow {
    pub id: String,
    pub provider: String,
    pub config: String,
}

/// A label to store.
pub struct LabelWrite<'a> {
    pub id: &'a str,
    pub account_id: &'a str,
    pub provider: &'a str,
    pub remote_id: &'a str,
    pub name: &'a str,
    pub color: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub visible: bool,
    pub updated_at: &'a str,
}

const LABEL_COLUMNS: &str =
    "SELECT id, account_id, provider, remote_id, name, color, kind, visible, updated_at
             FROM provider_labels";

/// One account's labels, or every label, by name.
pub async fn list<'e, E>(
    executor: E,
    account_id: Option<&str>,
) -> Result<Vec<ProviderLabelRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    match account_id {
        Some(account_id) => {
            sqlx::query_as::<_, ProviderLabelRow>(&format!(
                "{LABEL_COLUMNS} WHERE account_id = ? ORDER BY name ASC"
            ))
            .bind(account_id)
            .fetch_all(executor)
            .await
        }
        None => {
            sqlx::query_as::<_, ProviderLabelRow>(&format!("{LABEL_COLUMNS} ORDER BY name ASC"))
                .fetch_all(executor)
                .await
        }
    }
}

/// The most recently updated label of the account with this name.
pub async fn latest_by_name<'e, E>(
    executor: E,
    account_id: &str,
    name: &str,
) -> Result<ProviderLabelRow, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, ProviderLabelRow>(&format!(
        "{LABEL_COLUMNS} WHERE account_id = ? AND name = ? ORDER BY updated_at DESC LIMIT 1"
    ))
    .bind(account_id)
    .bind(name)
    .fetch_one(executor)
    .await
}

pub async fn account_feature_row<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<StoredAccountFeatureRow, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, StoredAccountFeatureRow>(
        "SELECT id, provider, config FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(executor)
    .await
}

/// `(remote id, name, folder type)` of the account's folders, by name.
pub async fn folder_candidates<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<Vec<(Option<String>, String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, (Option<String>, String, String)>(
        "SELECT remote_id, name, folder_type FROM folders WHERE account_id = ? ORDER BY name ASC",
    )
    .bind(account_id)
    .fetch_all(executor)
    .await
}

/// Insert the label, or refresh the one the account already has for the remote id.
pub async fn upsert<'e, E>(executor: E, label: &LabelWrite<'_>) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "INSERT INTO provider_labels (id, account_id, provider, remote_id, name, color, kind, visible, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(account_id, remote_id) DO UPDATE SET
            name = excluded.name,
            color = excluded.color,
            kind = excluded.kind,
            visible = excluded.visible,
            updated_at = excluded.updated_at",
    )
    .bind(label.id)
    .bind(label.account_id)
    .bind(label.provider)
    .bind(label.remote_id)
    .bind(label.name)
    .bind(label.color)
    .bind(label.kind)
    .bind(if label.visible { 1 } else { 0 })
    .bind(label.updated_at)
    .execute(executor)
    .await?;
    Ok(())
}
