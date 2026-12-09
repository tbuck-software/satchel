//! Account lookups behind searching and fetching on the provider's server.

use sqlx::{Executor, Sqlite};

/// `(provider, stored config, email, display name, label)` of the account.
pub type SearchAccount = (String, String, String, String, Option<String>);

/// `(provider, email, display name, stored config)` of the account.
pub type FetchAccount = (String, String, String, String);

pub async fn search_account<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<SearchAccount, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT provider, config, email, display_name, label FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(executor)
    .await
}

/// Whether the account keeps Done and Snoozed local (no provider labels).
pub async fn is_local_only<'e, E>(executor: E, account_id: &str) -> Result<bool, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM account_workflow_sync WHERE account_id = ? AND mode = 'local_only')",
    )
    .bind(account_id)
    .fetch_one(executor)
    .await
}

pub async fn fetch_account<'e, E>(
    executor: E,
    account_id: &str,
) -> Result<FetchAccount, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT provider, email, display_name, config FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(account_id)
    .fetch_one(executor)
    .await
}

/// `(id, remote id, folder type)` of the account's folders whose remote id is
/// one of `remote_ids`; callers pass a non-empty list.
pub async fn folders_by_remote_ids<'e, E>(
    executor: E,
    account_id: &str,
    remote_ids: &[String],
) -> Result<Vec<(String, String, String)>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    let mut query = sqlx::QueryBuilder::<Sqlite>::new(
        "SELECT id, remote_id, folder_type FROM folders WHERE account_id = ",
    );
    query.push_bind(account_id.to_string());
    query.push(" AND remote_id IN (");
    let mut ids = query.separated(", ");
    for remote_id in remote_ids {
        ids.push_bind(remote_id.clone());
    }
    query.push(")");
    query.build_query_as().fetch_all(executor).await
}
