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
    /// When the person confirmed Gmail's own matching for this account.
    pub gmail_matching_ack_at: Option<String>,
    /// Gmail's verified forwarding addresses, lower-cased, as last read.
    pub forwarding_addresses: Vec<String>,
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
            gmail_matching_ack_at: None,
            forwarding_addresses: Vec::new(),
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
    gmail_matching_ack_at: Option<String>,
    forwarding_addresses: Option<String>,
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
            gmail_matching_ack_at: row.gmail_matching_ack_at,
            forwarding_addresses: row
                .forwarding_addresses
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default(),
        }
    }
}

const ACCOUNT_COLUMNS: &str = "account_id, enabled, generation, synced_generation, last_sync_at, \
    last_error, foreign_rules, confirmed_order, gmail_matching_ack_at, forwarding_addresses";

pub async fn get_account(
    executor: impl sqlx::SqliteExecutor<'_>,
    account_id: &str,
) -> Result<Option<AccountState>, sqlx::Error> {
    Ok(sqlx::query_as::<_, AccountRow>(&format!(
        "SELECT {ACCOUNT_COLUMNS} FROM provider_rule_accounts WHERE account_id = ?"
    ))
    .bind(account_id)
    .fetch_optional(executor)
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
             foreign_rules = ?, confirmed_order = ?, forwarding_addresses = ?, updated_at = ?
         WHERE account_id = ?",
    )
    .bind(state.synced_generation)
    .bind(&state.last_sync_at)
    .bind(&state.last_error)
    .bind(serde_json::to_string(&state.foreign_rules).unwrap_or_else(|_| "[]".into()))
    .bind(serde_json::to_string(&state.confirmed_order).unwrap_or_else(|_| "[]".into()))
    .bind(json_list(&state.forwarding_addresses))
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
    /// Writes so far; 0 for a link that is not stored yet. A write goes
    /// through only if the stored revision is still the one that was read.
    pub revision: i64,
    /// JSON list of the folder ids the confirmed copy files mail into.
    pub destinations: Option<String>,
    /// The same for a create that may have landed.
    pub attempt_destinations: Option<String>,
    /// Names the create in flight, so the record of its forward and the proof
    /// that it landed belong to this attempt and no other.
    pub attempt_id: Option<String>,
    /// The display name, unique to the attempt, that a create sent.
    pub attempt_marker: Option<String>,
    /// Fingerprint of a forwarding rule the provider refused: not sent again
    /// until the rule changes or the person asks.
    pub forward_refused: Option<String>,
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

    pub fn begin_attempt(
        &mut self,
        before: &[String],
        canonical: &serde_json::Value,
        destinations: &[String],
    ) {
        self.attempt_before = Some(serde_json::to_string(before).unwrap_or_else(|_| "[]".into()));
        self.attempt_canonical = Some(canonical.to_string());
        self.attempt_destinations = Some(json_list(destinations));
        self.attempt_id = Some(uuid::Uuid::new_v4().to_string());
    }

    pub fn end_attempt(&mut self) {
        self.attempt_id = None;
        self.attempt_before = None;
        self.attempt_canonical = None;
        self.attempt_destinations = None;
        self.attempt_marker = None;
    }

    /// The copy is confirmed with the id the provider gave.
    pub fn confirm_copy(
        &mut self,
        remote_id: String,
        fingerprint: String,
        destinations: &[String],
    ) {
        self.remote_id = Some(remote_id);
        self.fingerprint = fingerprint;
        self.destinations = Some(json_list(destinations));
        self.forward_refused = None;
        self.end_attempt();
        self.conflict = None;
    }

    /// The provider no longer holds the copy.
    pub fn forget_copy(&mut self) {
        self.remote_id = None;
        self.fingerprint.clear();
        self.destinations = None;
        self.conflict = None;
    }

    /// Whether the provider may still hold a copy of this rule that Satchel
    /// has to remove: the removal is not confirmed yet.
    pub fn holds_copy(&self) -> bool {
        self.remote_id.is_some() || self.has_attempt()
    }
}

fn json_list(items: &[String]) -> String {
    serde_json::to_string(items).unwrap_or_else(|_| "[]".into())
}

const LINK_COLUMNS: &str = "account_id, rule_id, remote_id, fingerprint, last_error, \
    attempt_before, attempt_canonical, conflict, revision, destinations, attempt_destinations, \
    attempt_id, attempt_marker, forward_refused";

pub async fn links(
    executor: impl sqlx::SqliteExecutor<'_>,
    account_id: &str,
) -> Result<Vec<Link>, sqlx::Error> {
    sqlx::query_as::<_, Link>(&format!(
        "SELECT {LINK_COLUMNS} FROM provider_rule_links WHERE account_id = ? ORDER BY rule_id"
    ))
    .bind(account_id)
    .fetch_all(executor)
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

/// Write a link if nobody else wrote it since it was read; `false` means a
/// newer decision exists and the caller must not carry on from this copy.
pub async fn save_link(pool: &SqlitePool, link: &mut Link) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    save_link_on(&mut conn, link).await
}

/// [`save_link`] on a connection of the caller's (inside its transaction).
pub async fn save_link_on(
    conn: &mut sqlx::SqliteConnection,
    link: &mut Link,
) -> Result<bool, sqlx::Error> {
    let now = chrono::Utc::now().to_rfc3339();
    let written = if link.revision == 0 {
        sqlx::query(
            "INSERT INTO provider_rule_links (account_id, rule_id, remote_id, fingerprint, last_error,
                 attempt_before, attempt_canonical, conflict, destinations, attempt_destinations,
                 updated_at, attempt_id, attempt_marker, forward_refused, revision)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1)
             ON CONFLICT(account_id, rule_id) DO NOTHING",
        )
    } else {
        sqlx::query(
            "UPDATE provider_rule_links
             SET remote_id = ?3, fingerprint = ?4, last_error = ?5, attempt_before = ?6,
                 attempt_canonical = ?7, conflict = ?8, destinations = ?9,
                 attempt_destinations = ?10, updated_at = ?11, attempt_id = ?12,
                 attempt_marker = ?13, forward_refused = ?14, revision = revision + 1
             WHERE account_id = ?1 AND rule_id = ?2 AND revision = ?15",
        )
    }
    .bind(&link.account_id)
    .bind(&link.rule_id)
    .bind(&link.remote_id)
    .bind(&link.fingerprint)
    .bind(&link.last_error)
    .bind(&link.attempt_before)
    .bind(&link.attempt_canonical)
    .bind(&link.conflict)
    .bind(&link.destinations)
    .bind(&link.attempt_destinations)
    .bind(&now)
    .bind(&link.attempt_id)
    .bind(&link.attempt_marker)
    .bind(&link.forward_refused);
    let written = if link.revision == 0 {
        written
    } else {
        written.bind(link.revision)
    }
    .execute(conn)
    .await?
    .rows_affected()
        > 0;
    if written {
        link.revision += 1;
    }
    Ok(written)
}

/// Delete a link that is still as it was read; `false` when it changed.
pub async fn delete_link(pool: &SqlitePool, link: &Link) -> Result<bool, sqlx::Error> {
    if link.revision == 0 {
        return Ok(true);
    }
    Ok(sqlx::query(
        "DELETE FROM provider_rule_links WHERE account_id = ? AND rule_id = ? AND revision = ?",
    )
    .bind(&link.account_id)
    .bind(&link.rule_id)
    .bind(link.revision)
    .execute(pool)
    .await?
    .rows_affected()
        > 0)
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
    let held: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM restored_rule_accounts WHERE account_id = ?)",
    )
    .bind(account_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|error| error.to_string())?;
    if held {
        // Periodic verification or reauthentication must not rebuild a
        // write job from the same settings the restore held.
        return Ok(());
    }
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

/// A choice in the server rules settings releases the hold and queues a fresh
/// reconciliation together, so normal recovery applies from this point on.
pub async fn request_reviewed_sync(
    pool: &SqlitePool,
    queue: &SyncQueue,
    account_id: &str,
    enabled: Option<bool>,
) -> Result<(), String> {
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|error| error.to_string())?;
    sqlx::query("DELETE FROM restored_rule_accounts WHERE account_id = ?")
        .bind(account_id)
        .execute(&mut *tx)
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
         WHERE (a.enabled = 1
                AND (accounts.provider != 'gmail' OR a.gmail_matching_ack_at IS NOT NULL))
            OR EXISTS (SELECT 1 FROM provider_rule_links l
                       WHERE l.account_id = a.account_id
                         AND (l.remote_id IS NOT NULL OR l.attempt_before IS NOT NULL))
            OR EXISTS (SELECT 1 FROM provider_rule_forwards f
                       WHERE f.account_id = a.account_id AND f.until IS NULL
                         AND f.remote_id IS NOT NULL)",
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
    executor: impl sqlx::SqliteExecutor<'_>,
) -> Result<std::collections::BTreeSet<String>, sqlx::Error> {
    Ok(
        sqlx::query_scalar::<_, String>("SELECT id FROM rules WHERE run_on_server = 1")
            .fetch_all(executor)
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
    /// Forget a create whose answer was lost and make the copy anew.
    Retry,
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
        (
            Some(CONFLICT_DRIFTED),
            Resolution::Restore | Resolution::Release
        ) | (
            Some(CONFLICT_UNRESOLVED),
            Resolution::Release | Resolution::Retry
        )
    );
    if !allowed {
        return Ok(false);
    }
    // A forward whose rule Satchel never learned cannot be accounted for: a
    // second create could forward every message twice.
    if resolution == Resolution::Retry {
        let unknown: i64 = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM provider_rule_forwards
             WHERE account_id = ? AND rule_id = ? AND remote_id IS NULL AND until IS NULL)",
        )
        .bind(account_id)
        .bind(rule_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| error.to_string())?;
        if unknown != 0 {
            return Ok(false);
        }
    }
    match resolution {
        Resolution::Release => {
            sqlx::query(
                "UPDATE provider_rule_links
                 SET conflict = ?, remote_id = NULL, fingerprint = '', last_error = NULL,
                     attempt_before = NULL, attempt_canonical = NULL, destinations = NULL,
                     attempt_destinations = NULL, attempt_id = NULL, attempt_marker = NULL,
                     forward_refused = NULL, revision = revision + 1, updated_at = ?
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
                "UPDATE provider_rule_links
                 SET conflict = ?, revision = revision + 1, updated_at = ?
                 WHERE account_id = ? AND rule_id = ?",
            )
            .bind(CONFLICT_RESTORE)
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(account_id)
            .bind(rule_id)
            .execute(&mut *tx)
            .await
        }
        Resolution::Retry => {
            sqlx::query(
                "UPDATE provider_rule_links
                 SET conflict = NULL, attempt_before = NULL, attempt_canonical = NULL,
                     attempt_destinations = NULL, attempt_id = NULL, attempt_marker = NULL,
                     last_error = NULL,
                     revision = revision + 1, updated_at = ?
                 WHERE account_id = ? AND rule_id = ?",
            )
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
/// rules that run only here their first look. Only the destination of the
/// copy the provider holds counts (or of a create that may have landed), never
/// what the rule says now.
pub async fn rule_files_into(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
    folder_id: &str,
) -> Result<bool, sqlx::Error> {
    let found: i64 = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM provider_rule_links l
             WHERE l.account_id = ?1
               AND ((l.remote_id IS NOT NULL
                     AND EXISTS (SELECT 1 FROM json_each(COALESCE(l.destinations, '[]'))
                                 WHERE value = ?2))
                 OR (l.attempt_before IS NOT NULL
                     AND EXISTS (SELECT 1 FROM json_each(COALESCE(l.attempt_destinations, '[]'))
                                 WHERE value = ?2))))",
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

/// The ids of all local rules, active or not: a stored decision about a rule
/// ends only when the rule is deleted.
pub async fn existing_rule_ids(
    executor: impl sqlx::SqliteExecutor<'_>,
) -> Result<std::collections::BTreeSet<String>, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, String>("SELECT id FROM rules")
        .fetch_all(executor)
        .await?
        .into_iter()
        .collect())
}

/// Record that the person confirmed Gmail's own matching for the account.
pub async fn acknowledge_gmail_matching(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<(), sqlx::Error> {
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO provider_rule_accounts (account_id, gmail_matching_ack_at, updated_at)
         VALUES (?1, ?2, ?2)
         ON CONFLICT(account_id) DO UPDATE SET gmail_matching_ack_at = ?2, updated_at = ?2",
    )
    .bind(account_id)
    .bind(&now)
    .execute(pool)
    .await?;
    Ok(())
}

/// Rules whose forward the person has not confirmed for the provider.
pub async fn unconfirmed_forward_rule_ids(
    executor: impl sqlx::SqliteExecutor<'_>,
) -> Result<std::collections::BTreeSet<String>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT id, actions, server_forward_ack FROM rules",
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|(_, actions, ack)| {
            forward_action(actions).is_some_and(|forward| !is_confirmed(ack.as_deref(), &forward))
        })
        .map(|(id, _, _)| id)
        .collect())
}

/// What a confirmation is about: the kind of forward and the destination.
pub fn forward_key(action: &str) -> Option<String> {
    match crate::rules::RuleAction::parse(action)? {
        crate::rules::RuleAction::Forward { to, keep_copy } => Some(format!(
            "{}:{}",
            if keep_copy {
                "forward"
            } else {
                "forward_no_copy"
            },
            crate::rules::destination_key(&to)
        )),
        _ => None,
    }
}

/// Whether the stored confirmation `ack` covers the forward action.
pub fn is_confirmed(ack: Option<&str>, forward: &str) -> bool {
    let key = forward_key(forward);
    key.is_some() && ack.and_then(forward_key) == key
}

/// The forward in a stored action list, as stored.
pub fn forward_action(actions: &str) -> Option<String> {
    serde_json::from_str::<Vec<String>>(actions)
        .unwrap_or_default()
        .into_iter()
        .find(|action| {
            matches!(
                crate::rules::RuleAction::parse(action),
                Some(crate::rules::RuleAction::Forward { .. })
            )
        })
}

/// Record the person's confirmation that `forward` of the rule may run at the
/// provider. `false` when the rule no longer says that.
pub async fn confirm_server_forward(
    conn: &mut sqlx::SqliteConnection,
    rule_id: &str,
    forward: &str,
) -> Result<bool, sqlx::Error> {
    let actions: Option<String> = sqlx::query_scalar("SELECT actions FROM rules WHERE id = ?")
        .bind(rule_id)
        .fetch_optional(&mut *conn)
        .await?;
    let current = actions.as_deref().and_then(forward_action);
    let Some(current) = current.filter(|current| is_confirmed(Some(forward), current)) else {
        return Ok(false);
    };
    sqlx::query("UPDATE rules SET server_forward_ack = ? WHERE id = ?")
        .bind(forward_key(&current))
        .bind(rule_id)
        .execute(conn)
        .await?;
    Ok(true)
}

/// The person asks again: forwarding rules the provider refused are sent once
/// more.
pub async fn clear_forward_refusals(
    conn: &mut sqlx::SqliteConnection,
    account_id: Option<&str>,
    rule_id: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE provider_rule_links SET forward_refused = NULL, revision = revision + 1
         WHERE forward_refused IS NOT NULL
           AND (?1 IS NULL OR account_id = ?1) AND (?2 IS NULL OR rule_id = ?2)",
    )
    .bind(account_id)
    .bind(rule_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Whether a forward of this rule to this destination may still run at the
/// provider: then no second one is made.
pub async fn forward_may_run(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
    rule_id: &str,
    to: &str,
) -> Result<bool, sqlx::Error> {
    let key = crate::rules::destination_key(to);
    Ok(rule_forwards(conn, account_id, rule_id)
        .await?
        .iter()
        .any(|record| {
            record.until.is_none() && crate::rules::destination_key(&record.to_address) == key
        }))
}

/// When a forward of a rule may have run at the provider (ADR 0031).
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct ProviderForward {
    pub id: i64,
    pub rule_id: String,
    pub to_address: String,
    pub trigger_type: String,
    pub trigger_config: String,
    pub remote_id: Option<String>,
    /// The create it was written for.
    pub attempt_id: Option<String>,
    pub since: String,
    /// `None` while it may still run there.
    pub until: Option<String>,
}

const FORWARD_COLUMNS: &str =
    "id, rule_id, to_address, trigger_type, trigger_config, remote_id, attempt_id, since, until";

/// Every record of a rule on an account.
pub async fn rule_forwards(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
    rule_id: &str,
) -> Result<Vec<ProviderForward>, sqlx::Error> {
    sqlx::query_as::<_, ProviderForward>(&format!(
        "SELECT {FORWARD_COLUMNS} FROM provider_rule_forwards
         WHERE account_id = ? AND rule_id = ? ORDER BY id"
    ))
    .bind(account_id)
    .bind(rule_id)
    .fetch_all(conn)
    .await
}

/// The records of an account that may still run.
pub async fn open_forwards(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<Vec<ProviderForward>, sqlx::Error> {
    sqlx::query_as::<_, ProviderForward>(&format!(
        "SELECT {FORWARD_COLUMNS} FROM provider_rule_forwards
         WHERE account_id = ? AND until IS NULL ORDER BY id"
    ))
    .bind(account_id)
    .fetch_all(pool)
    .await
}

/// Every record that may still run, of all accounts.
pub async fn all_open_forwards(
    pool: &SqlitePool,
) -> Result<Vec<(String, ProviderForward)>, sqlx::Error> {
    let rows = sqlx::query(&format!(
        "SELECT account_id, {FORWARD_COLUMNS} FROM provider_rule_forwards
         WHERE until IS NULL ORDER BY id"
    ))
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|row| {
            Ok((
                sqlx::Row::try_get(row, "account_id")?,
                ProviderForward::from_row(row)?,
            ))
        })
        .collect()
}

/// Accounts with a forward that may run at the provider: worth a closer look.
pub async fn accounts_with_open_forwards(pool: &SqlitePool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT f.account_id FROM provider_rule_forwards f
         JOIN accounts a ON a.id = f.account_id AND a.is_active = 1
         WHERE f.until IS NULL AND f.remote_id IS NOT NULL",
    )
    .fetch_all(pool)
    .await
}

/// A new record. Written before the request that makes the provider forward,
/// so a lost answer still counts as "it may run there".
pub async fn add_forward(
    conn: &mut sqlx::SqliteConnection,
    account_id: &str,
    rule_id: &str,
    to: &str,
    trigger_type: &str,
    trigger_config: &str,
    remote_id: Option<&str>,
    attempt_id: Option<&str>,
    since: &str,
) -> Result<i64, sqlx::Error> {
    Ok(sqlx::query(
        "INSERT INTO provider_rule_forwards
             (account_id, rule_id, to_address, trigger_type, trigger_config, remote_id,
              attempt_id, since)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(account_id)
    .bind(rule_id)
    .bind(to)
    .bind(trigger_type)
    .bind(trigger_config)
    .bind(remote_id)
    .bind(attempt_id)
    .bind(since)
    .execute(conn)
    .await?
    .last_insert_rowid())
}

/// Write the link that confirms a copy, and give the record of the create's
/// forward the id the provider chose, in one transaction. The record is found
/// by the attempt (`attempt_id`, read before the link let go of it): a create
/// that did not forward has none and claims none. `false` means a newer
/// decision replaced the link; nothing is written then.
pub async fn confirm_link(
    pool: &SqlitePool,
    link: &mut Link,
    attempt_id: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if !save_link_on(&mut tx, link).await? {
        return Ok(false);
    }
    if let (Some(attempt_id), Some(remote_id)) = (attempt_id, link.remote_id.as_deref()) {
        sqlx::query(
            "UPDATE provider_rule_forwards SET remote_id = ?
             WHERE attempt_id = ? AND account_id = ? AND remote_id IS NULL AND until IS NULL",
        )
        .bind(remote_id)
        .bind(attempt_id)
        .bind(&link.account_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The provider refused: it never ran. Messages Satchel held back because of
/// this record go out from here after all.
pub async fn drop_forward(pool: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let record: Option<(String, String)> =
        sqlx::query_as("SELECT rule_id, to_address FROM provider_rule_forwards WHERE id = ?")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if let Some((rule_id, to)) = record {
        let held: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT account_id, rule_token, message_id, message_key FROM rule_forwards
             WHERE provider_forward_id = ? AND outcome = 'skipped_server_live'",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        let queue = crate::sync::queue::SyncQueue::new();
        for (account_id, rule_token, message_id, message_key) in held {
            let payload = crate::rules::RuleForwardPayload {
                rule_token: rule_token.clone(),
                rule_id: rule_id.clone(),
                message_id,
                message_key: message_key.clone(),
                to: to.trim().to_string(),
            };
            let mut action = crate::sync::queue::QueuedAction::new(
                account_id.clone(),
                crate::sync::queue::ACTION_RULE_FORWARD,
                serde_json::to_value(&payload).unwrap_or_default(),
            );
            action.id = payload.queue_id();
            queue
                .enqueue_in_transaction(&mut tx, &action)
                .await
                .map_err(sqlx::Error::Protocol)?;
            sqlx::query(
                "UPDATE rule_forwards SET outcome = 'queued', provider_forward_id = NULL,
                     updated_at = ?
                 WHERE account_id = ? AND rule_token = ? AND message_key = ?",
            )
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(&account_id)
            .bind(&rule_token)
            .bind(&message_key)
            .execute(&mut *tx)
            .await?;
        }
    }
    sqlx::query("DELETE FROM provider_rule_forwards WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// It stopped running there, as of now.
pub async fn end_forward(pool: &SqlitePool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE provider_rule_forwards SET until = ? WHERE id = ? AND until IS NULL")
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

/// [`end_forward`] for a copy the provider confirmed gone.
pub async fn end_forwards_of(
    pool: &SqlitePool,
    account_id: &str,
    remote_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE provider_rule_forwards SET until = ?
         WHERE account_id = ? AND remote_id = ? AND until IS NULL",
    )
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(account_id)
    .bind(remote_id)
    .execute(pool)
    .await?;
    Ok(())
}
