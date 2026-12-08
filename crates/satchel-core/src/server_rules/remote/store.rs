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
    pub foreign_rules: Vec<ForeignRule>,
    /// Remote ids of Satchel's copies, and of other rules that stop
    /// processing ahead of them, in the order the last sync left them
    /// (Outlook). A different order on the provider is a drift.
    pub confirmed_order: Vec<String>,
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
            foreign_rules: Vec::new(),
            confirmed_order: Vec::new(),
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
    foreign_rules: String,
    confirmed_order: String,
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
            foreign_rules: serde_json::from_str(&row.foreign_rules).unwrap_or_default(),
            confirmed_order: serde_json::from_str(&row.confirmed_order).unwrap_or_default(),
        }
    }
}

const ACCOUNT_COLUMNS: &str = "account_id, enabled, generation, synced_generation, last_sync_at, \
    last_error, foreign_rules, confirmed_order";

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
             foreign_rules = ?, confirmed_order = ?, updated_at = ?
         WHERE account_id = ?",
    )
    .bind(state.synced_generation)
    .bind(&state.last_sync_at)
    .bind(&state.last_error)
    .bind(serde_json::to_string(&state.foreign_rules).unwrap_or_else(|_| "[]".into()))
    .bind(serde_json::to_string(&state.confirmed_order).unwrap_or_else(|_| "[]".into()))
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(&state.account_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// A copy of a Satchel rule at the provider, or an attempt to make one.
#[derive(Debug, Clone, Default, PartialEq, Eq, FromRow)]
pub struct Link {
    pub account_id: String,
    pub rule_id: String,
    /// Set only for a copy Satchel created and saw confirmed, or adopted
    /// from its own create attempt.
    pub remote_id: Option<String>,
    /// Hash of the canonical form of what the copy held when Satchel last
    /// wrote or accepted it: a different form on the provider is a drift.
    pub fingerprint: String,
    pub last_error: Option<String>,
    /// JSON list of the ids the provider held before an unconfirmed create.
    pub attempt_before: Option<String>,
    /// Canonical form (JSON) of what that create sent.
    pub attempt_canonical: Option<String>,
    pub conflict: Option<String>,
}

pub const CONFLICT_DRIFTED: &str = "drifted";
pub const CONFLICT_RESTORE: &str = "restore";
pub const CONFLICT_UNRESOLVED: &str = "unresolved";
/// The person stopped managing the rule on this account: no copy, and none is
/// made until the rule is chosen anew.
pub const CONFLICT_RELEASED: &str = "released";

impl Link {
    pub fn new(account_id: &str, rule_id: &str) -> Self {
        Self {
            account_id: account_id.to_string(),
            rule_id: rule_id.to_string(),
            ..Self::default()
        }
    }

    pub fn has_attempt(&self) -> bool {
        self.attempt_before.is_some()
    }

    pub fn attempt_ids(&self) -> Vec<String> {
        self.attempt_before
            .as_deref()
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default()
    }

    pub fn begin_attempt(&mut self, before: &[String], canonical: &serde_json::Value) {
        self.attempt_before = Some(serde_json::to_string(before).unwrap_or_else(|_| "[]".into()));
        self.attempt_canonical = Some(canonical.to_string());
    }

    pub fn end_attempt(&mut self) {
        self.attempt_before = None;
        self.attempt_canonical = None;
    }

    /// Whether the provider may still hold a copy of this rule that Satchel
    /// has to remove: the removal is not confirmed yet.
    pub fn holds_copy(&self) -> bool {
        self.remote_id.is_some() || self.has_attempt()
    }
}

const LINK_COLUMNS: &str = "account_id, rule_id, remote_id, fingerprint, last_error, \
    attempt_before, attempt_canonical, conflict";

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

pub async fn get_link(
    pool: &SqlitePool,
    account_id: &str,
    rule_id: &str,
) -> Result<Option<Link>, sqlx::Error> {
    sqlx::query_as::<_, Link>(&format!(
        "SELECT {LINK_COLUMNS} FROM provider_rule_links WHERE account_id = ? AND rule_id = ?"
    ))
    .bind(account_id)
    .bind(rule_id)
    .fetch_optional(pool)
    .await
}

pub async fn save_link(pool: &SqlitePool, link: &Link) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO provider_rule_links (account_id, rule_id, remote_id, fingerprint, last_error,
             attempt_before, attempt_canonical, conflict, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(account_id, rule_id) DO UPDATE SET
             remote_id = excluded.remote_id, fingerprint = excluded.fingerprint,
             last_error = excluded.last_error, attempt_before = excluded.attempt_before,
             attempt_canonical = excluded.attempt_canonical, conflict = excluded.conflict,
             updated_at = excluded.updated_at",
    )
    .bind(&link.account_id)
    .bind(&link.rule_id)
    .bind(&link.remote_id)
    .bind(&link.fingerprint)
    .bind(&link.last_error)
    .bind(&link.attempt_before)
    .bind(&link.attempt_canonical)
    .bind(&link.conflict)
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

/// Ask for a sync of the account inside the caller's transaction: the wish
/// is recorded (when `enabled` is given) and a queue row for the new
/// generation is written with it, so a change and its sync request are both
/// durable or neither is. A change made while a sync runs gets its own row,
/// which runs after it. The caller wakes the worker after the commit.
pub async fn request_sync_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    queue: &SyncQueue,
    account_id: &str,
    enabled: Option<bool>,
) -> Result<(), String> {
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
    .execute(&mut **tx)
    .await
    .map_err(|error| error.to_string())?;
    let generation: i64 =
        sqlx::query_scalar("SELECT generation FROM provider_rule_accounts WHERE account_id = ?")
            .bind(account_id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|error| error.to_string())?;
    let mut action = QueuedAction::new(
        account_id.to_string(),
        ACTION_SERVER_RULES_SYNC,
        serde_json::json!({ "generation": generation }),
    );
    action.id = format!("server-rules-{account_id}-{generation}");
    queue.enqueue_in_transaction(tx, &action).await
}

/// [`request_sync_in_transaction`] in a transaction of its own.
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
    request_sync_in_transaction(&mut tx, queue, account_id, enabled).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    queue.wake_worker();
    Ok(())
}

/// Accounts that need a sync when a rule changes: those whose server rules
/// are on, or that still hold a copy (or an unconfirmed attempt) to remove.
pub async fn accounts_to_sync(
    executor: &mut sqlx::SqliteConnection,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT a.account_id FROM provider_rule_accounts a
         JOIN accounts ON accounts.id = a.account_id AND accounts.is_active = 1
         WHERE a.enabled = 1
            OR EXISTS (SELECT 1 FROM provider_rule_links l
                       WHERE l.account_id = a.account_id
                         AND (l.remote_id IS NOT NULL OR l.attempt_before IS NOT NULL))",
    )
    .fetch_all(executor)
    .await
}

/// A rule changed, inside the caller's transaction: every such account syncs.
pub async fn request_sync_for_changed_rules_in_transaction(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    queue: &SyncQueue,
) -> Result<(), String> {
    let accounts = accounts_to_sync(tx)
        .await
        .map_err(|error| error.to_string())?;
    for account in accounts {
        request_sync_in_transaction(tx, queue, &account, None).await?;
    }
    Ok(())
}

/// [`request_sync_for_changed_rules_in_transaction`] in a transaction of its
/// own (the periodic look and folder changes).
pub async fn request_sync_for_changed_rules(
    pool: &SqlitePool,
    queue: &SyncQueue,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    request_sync_for_changed_rules_in_transaction(&mut tx, queue).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    queue.wake_worker();
    Ok(())
}

/// The rules the person chose to run at the provider.
pub async fn opted_in_rule_ids(
    pool: &SqlitePool,
) -> Result<std::collections::BTreeSet<String>, sqlx::Error> {
    Ok(
        sqlx::query_scalar::<_, String>("SELECT id FROM rules WHERE run_on_server = 1")
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect(),
    )
}

/// What the person decided about a copy that needs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resolution {
    /// Satchel's version replaces the one at the provider.
    Restore,
    /// Satchel stops managing the copy and leaves it as it is.
    Release,
}

/// Apply a [`Resolution`] and queue the sync that carries it out, in one
/// transaction. Returns `false` when the rule has no copy that needs a
/// decision.
pub async fn resolve_conflict(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account_id: &str,
    rule_id: &str,
    resolution: Resolution,
) -> Result<bool, String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    let conflict: Option<String> = sqlx::query_scalar(
        "SELECT conflict FROM provider_rule_links WHERE account_id = ? AND rule_id = ?",
    )
    .bind(account_id)
    .bind(rule_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| error.to_string())?
    .flatten();
    let allowed = matches!(
        (conflict.as_deref(), resolution),
        (Some(CONFLICT_DRIFTED), _) | (Some(CONFLICT_UNRESOLVED), Resolution::Release)
    );
    if !allowed {
        return Ok(false);
    }
    match resolution {
        Resolution::Release => {
            sqlx::query(
                "UPDATE provider_rule_links
                 SET conflict = ?, remote_id = NULL, fingerprint = '', last_error = NULL,
                     attempt_before = NULL, attempt_canonical = NULL, updated_at = ?
                 WHERE account_id = ? AND rule_id = ?",
            )
            .bind(CONFLICT_RELEASED)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(account_id)
            .bind(rule_id)
            .execute(&mut *tx)
            .await
        }
        Resolution::Restore => {
            sqlx::query(
                "UPDATE provider_rule_links SET conflict = ?, updated_at = ?
                 WHERE account_id = ? AND rule_id = ?",
            )
            .bind(CONFLICT_RESTORE)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(account_id)
            .bind(rule_id)
            .execute(&mut *tx)
            .await
        }
    }
    .map_err(|error| error.to_string())?;
    request_sync_in_transaction(&mut tx, queue, account_id, None).await?;
    tx.commit().await.map_err(|error| error.to_string())?;
    queue.wake_worker();
    Ok(true)
}

/// Whether a rule the provider runs for the person (a Gmail filter, an
/// Outlook rule) files mail into this folder. The provider hands back no
/// marks, so such mail is recognised by where it landed: it still owes the
/// rules that run only here their first look.
pub async fn rule_files_into(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
    folder_id: &str,
) -> Result<bool, sqlx::Error> {
    let found: i64 = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM provider_rule_links l
             JOIN rules r ON r.id = l.rule_id
             WHERE l.account_id = ?1 AND (l.remote_id IS NOT NULL OR l.attempt_before IS NOT NULL)
               AND r.is_active = 1 AND r.run_on_server = 1
               AND EXISTS (SELECT 1 FROM json_each(r.actions) WHERE value = 'move_to_folder:' || ?2))",
    )
    .bind(account_id)
    .bind(folder_id)
    .fetch_one(conn)
    .await?;
    Ok(found != 0)
}

/// [`rule_files_into`] for a folder known by its provider id (a Gmail label).
pub async fn rule_files_into_remote(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
    remote_id: &str,
) -> Result<bool, sqlx::Error> {
    let folder: Option<String> =
        sqlx::query_scalar("SELECT id FROM folders WHERE account_id = ? AND remote_id = ? LIMIT 1")
            .bind(account_id)
            .bind(remote_id)
            .fetch_optional(&mut *conn)
            .await?;
    match folder {
        Some(folder) => rule_files_into(conn, account_id, &folder).await,
        None => Ok(false),
    }
}
