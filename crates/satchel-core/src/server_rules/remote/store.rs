//! What Satchel keeps about an account's server-side rules, and the queueing
//! of a sync.

use sqlx::{FromRow, SqlitePool};

use super::ForeignRule;
use crate::sync::queue::{QueuedAction, SyncQueue, ACTION_SERVER_RULES_SYNC};

#[derive(Debug, Clone, PartialEq)]
pub struct AccountState {
    pub account_id: String,
    pub enabled: bool,
    pub generation: i64,
    pub synced_generation: i64,
    pub last_sync_at: Option<String>,
    /// A message key.
    pub last_error: Option<String>,
    /// Lower-cased verified forwarding addresses read by the last sync.
    pub forward_addresses: Vec<String>,
    pub foreign_rules: Vec<ForeignRule>,
}

impl AccountState {
    pub fn empty(account_id: &str) -> Self {
        Self {
            account_id: account_id.to_string(),
            enabled: false,
            generation: 0,
            synced_generation: 0,
            last_sync_at: None,
            last_error: None,
            forward_addresses: Vec::new(),
            foreign_rules: Vec::new(),
        }
    }
}

#[derive(Debug, FromRow)]
struct AccountRow {
    account_id: String,
    enabled: i64,
    generation: i64,
    synced_generation: i64,
    last_sync_at: Option<String>,
    last_error: Option<String>,
    forward_addresses: String,
    foreign_rules: String,
}

impl From<AccountRow> for AccountState {
    fn from(row: AccountRow) -> Self {
        Self {
            account_id: row.account_id,
            enabled: row.enabled != 0,
            generation: row.generation,
            synced_generation: row.synced_generation,
            last_sync_at: row.last_sync_at,
            last_error: row.last_error,
            forward_addresses: serde_json::from_str(&row.forward_addresses).unwrap_or_default(),
            foreign_rules: serde_json::from_str(&row.foreign_rules).unwrap_or_default(),
        }
    }
}

const ACCOUNT_COLUMNS: &str = "account_id, enabled, generation, synced_generation, last_sync_at, \
    last_error, forward_addresses, foreign_rules";

pub async fn get_account(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<Option<AccountState>, sqlx::Error> {
    Ok(sqlx::query_as::<_, AccountRow>(&format!(
        "SELECT {ACCOUNT_COLUMNS} FROM provider_rule_accounts WHERE account_id = ?"
    ))
    .bind(account_id)
    .fetch_optional(pool)
    .await?
    .map(Into::into))
}

pub async fn list_accounts(pool: &SqlitePool) -> Result<Vec<AccountState>, sqlx::Error> {
    Ok(sqlx::query_as::<_, AccountRow>(&format!(
        "SELECT {ACCOUNT_COLUMNS} FROM provider_rule_accounts"
    ))
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(Into::into)
    .collect())
}

/// Write what a sync found. The wish (`enabled`) and the counters of requested
/// changes are not touched: they belong to [`request_sync`].
pub async fn save_sync_result(pool: &SqlitePool, state: &AccountState) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE provider_rule_accounts
         SET synced_generation = MAX(synced_generation, ?), last_sync_at = ?, last_error = ?,
             forward_addresses = ?, foreign_rules = ?, updated_at = ?
         WHERE account_id = ?",
    )
    .bind(state.synced_generation)
    .bind(&state.last_sync_at)
    .bind(&state.last_error)
    .bind(serde_json::to_string(&state.forward_addresses).unwrap_or_else(|_| "[]".into()))
    .bind(serde_json::to_string(&state.foreign_rules).unwrap_or_else(|_| "[]".into()))
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(&state.account_id)
    .execute(pool)
    .await?;
    Ok(())
}

#[derive(Debug, Clone, Default, PartialEq, Eq, FromRow)]
pub struct Link {
    pub account_id: String,
    pub rule_id: String,
    pub remote_id: Option<String>,
    pub fingerprint: String,
    pub last_error: Option<String>,
    pub forward_to: Option<String>,
    pub forward_trigger_type: Option<String>,
    pub forward_trigger_config: Option<String>,
    pub forward_since: Option<String>,
}

impl Link {
    pub fn new(account_id: &str, rule_id: &str) -> Self {
        Self {
            account_id: account_id.to_string(),
            rule_id: rule_id.to_string(),
            ..Self::default()
        }
    }

    pub fn clear_forward(&mut self) {
        self.forward_to = None;
        self.forward_trigger_type = None;
        self.forward_trigger_config = None;
        self.forward_since = None;
    }
}

const LINK_COLUMNS: &str = "account_id, rule_id, remote_id, fingerprint, last_error, forward_to, \
    forward_trigger_type, forward_trigger_config, forward_since";

pub async fn links(pool: &SqlitePool, account_id: &str) -> Result<Vec<Link>, sqlx::Error> {
    sqlx::query_as::<_, Link>(&format!(
        "SELECT {LINK_COLUMNS} FROM provider_rule_links WHERE account_id = ? ORDER BY rule_id"
    ))
    .bind(account_id)
    .fetch_all(pool)
    .await
}

pub async fn all_links(pool: &SqlitePool) -> Result<Vec<Link>, sqlx::Error> {
    sqlx::query_as::<_, Link>(&format!(
        "SELECT {LINK_COLUMNS} FROM provider_rule_links ORDER BY account_id, rule_id"
    ))
    .fetch_all(pool)
    .await
}

pub async fn save_link(pool: &SqlitePool, link: &Link) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO provider_rule_links (account_id, rule_id, remote_id, fingerprint, last_error,
             forward_to, forward_trigger_type, forward_trigger_config, forward_since, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(account_id, rule_id) DO UPDATE SET
             remote_id = excluded.remote_id, fingerprint = excluded.fingerprint,
             last_error = excluded.last_error, forward_to = excluded.forward_to,
             forward_trigger_type = excluded.forward_trigger_type,
             forward_trigger_config = excluded.forward_trigger_config,
             forward_since = excluded.forward_since, updated_at = excluded.updated_at",
    )
    .bind(&link.account_id)
    .bind(&link.rule_id)
    .bind(&link.remote_id)
    .bind(&link.fingerprint)
    .bind(&link.last_error)
    .bind(&link.forward_to)
    .bind(&link.forward_trigger_type)
    .bind(&link.forward_trigger_config)
    .bind(&link.forward_since)
    .bind(chrono::Utc::now().to_rfc3339())
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete_link(
    pool: &SqlitePool,
    account_id: &str,
    rule_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM provider_rule_links WHERE account_id = ? AND rule_id = ?")
        .bind(account_id)
        .bind(rule_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Ask for a sync of the account: the wish is recorded (when `enabled` is
/// given) and a queue row for the new generation is written in one
/// transaction. A change made while a sync runs gets its own row, which runs
/// after it.
pub async fn request_sync(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account_id: &str,
    enabled: Option<bool>,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO provider_rule_accounts (account_id, enabled, generation, updated_at)
         VALUES (?1, COALESCE(?2, 0), 1, ?3)
         ON CONFLICT(account_id) DO UPDATE SET
             enabled = COALESCE(?2, enabled), generation = generation + 1, updated_at = ?3",
    )
    .bind(account_id)
    .bind(enabled.map(i64::from))
    .bind(&now)
    .execute(&mut *tx)
    .await
    .map_err(|error| error.to_string())?;
    let generation: i64 =
        sqlx::query_scalar("SELECT generation FROM provider_rule_accounts WHERE account_id = ?")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(|error| error.to_string())?;
    let mut action = QueuedAction::new(
        account_id.to_string(),
        ACTION_SERVER_RULES_SYNC,
        serde_json::json!({ "generation": generation }),
    );
    action.id = format!("server-rules-{account_id}-{generation}");
    queue.enqueue_in_transaction(&mut tx, &action).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    queue.wake_worker();
    Ok(())
}

/// A rule changed: every account whose server rules are on, or still hold a
/// copy to remove, syncs.
pub async fn request_sync_for_changed_rules(
    pool: &SqlitePool,
    queue: &SyncQueue,
) -> Result<(), String> {
    let accounts: Vec<String> = sqlx::query_scalar(
        "SELECT a.account_id FROM provider_rule_accounts a
         JOIN accounts ON accounts.id = a.account_id AND accounts.is_active = 1
         WHERE a.enabled = 1
            OR EXISTS (SELECT 1 FROM provider_rule_links l
                       WHERE l.account_id = a.account_id AND l.remote_id IS NOT NULL)",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    for account in accounts {
        request_sync(pool, queue, &account, None).await?;
    }
    Ok(())
}

/// A forward the provider may be running for a rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveForward {
    pub to: String,
    pub trigger_type: String,
    pub trigger_config: String,
    pub since: String,
}

/// The forward of `rule_id` that account's provider may run, if any: from the
/// first attempt to create it until its removal is confirmed.
pub async fn live_forward<'e, E>(
    executor: E,
    account_id: &str,
    rule_id: &str,
) -> Result<Option<LiveForward>, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = sqlx::Sqlite>,
{
    let row: Option<(String, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT forward_to, forward_trigger_type, forward_trigger_config, forward_since
         FROM provider_rule_links
         WHERE account_id = ? AND rule_id = ? AND forward_to IS NOT NULL",
    )
    .bind(account_id)
    .bind(rule_id)
    .fetch_optional(executor)
    .await?;
    Ok(
        row.map(|(to, trigger_type, trigger_config, since)| LiveForward {
            to,
            trigger_type: trigger_type.unwrap_or_default(),
            trigger_config: trigger_config.unwrap_or_default(),
            since: since.unwrap_or_default(),
        }),
    )
}
