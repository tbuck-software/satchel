//! Persistence of automation rules: the rule rows, the context a rule runs
//! against, and the forward ledger. Matching and action policy stay with the
//! caller; nothing here begins or ends a transaction.

use std::collections::HashMap;

use sqlx::{Executor, FromRow, Sqlite, SqliteConnection};

pub const RULE_COLUMNS: &str = "id, name, description, trigger_type, trigger_config, actions, \
    is_active, priority, account_id, forward_paused_at, run_on_server";

#[derive(Debug, FromRow)]
pub struct RuleRow {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub trigger_type: String,
    pub trigger_config: String,
    pub actions: String,
    pub is_active: i64,
    pub priority: i64,
    pub account_id: Option<String>,
    pub forward_paused_at: Option<String>,
    pub run_on_server: i64,
}

#[derive(Debug, Default, FromRow)]
pub struct ThreadRuleContext {
    /// The message the rule run is about: the new one, or the thread's
    /// newest when rules run on demand.
    pub message_id: Option<String>,
    pub account_id: String,
    pub message_id_header: Option<String>,
    pub received_at: Option<String>,
    /// Where the message is: no forward out of Spam or Trash.
    pub folder_type: Option<String>,
    pub subject: Option<String>,
    pub snippet: Option<String>,
    pub from_address: Option<String>,
    pub to_addresses: Option<String>,
    pub cc_addresses: Option<String>,
    pub body_text: Option<String>,
}

/// The editable columns of one rule, as stored.
pub struct RuleWrite<'a> {
    pub id: &'a str,
    pub name: &'a str,
    pub description: Option<&'a str>,
    pub is_active: bool,
    pub priority: i64,
    pub trigger_type: &'a str,
    pub trigger_config: &'a str,
    pub actions: &'a str,
    pub account_id: Option<&'a str>,
    pub run_on_server: bool,
    pub now: &'a str,
}

/// One row of the forward ledger (`rule_forwards`).
pub struct ForwardOutcome<'a> {
    pub account_id: &'a str,
    pub rule_token: &'a str,
    pub message_key: &'a str,
    pub message_id: &'a str,
    pub outcome: &'a str,
    pub stamp: &'a str,
}

/// Every rule, highest priority first.
pub async fn list_rules<'e, E>(executor: E) -> Result<Vec<RuleRow>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_as::<_, RuleRow>(&format!(
        "SELECT {RULE_COLUMNS} FROM rules ORDER BY priority DESC, created_at ASC"
    ))
    .fetch_all(executor)
    .await
}

/// The rules that run on arriving mail, highest priority first.
pub async fn active_rules(conn: &mut SqliteConnection) -> Result<Vec<RuleRow>, sqlx::Error> {
    sqlx::query_as::<_, RuleRow>(&format!(
        "SELECT {RULE_COLUMNS} FROM rules WHERE is_active = 1 ORDER BY priority DESC, created_at ASC"
    ))
    .fetch_all(conn)
    .await
}

/// Forwards left to the server, per rule token.
pub async fn server_forward_skip_counts<'e, E>(
    executor: E,
) -> Result<HashMap<String, i64>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query_as::<_, (String, i64)>(
        "SELECT rule_token, COUNT(*) FROM rule_forwards
         WHERE outcome = 'skipped_server_live' GROUP BY rule_token",
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .collect())
}

/// Whether the rule ran at the provider before this save (`None`: new rule).
pub async fn run_on_server_flag(
    conn: &mut SqliteConnection,
    rule_id: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT run_on_server FROM rules WHERE id = ?")
        .bind(rule_id)
        .fetch_optional(conn)
        .await
}

/// Insert the rule, or update every editable column of the existing one.
pub async fn upsert_rule(
    conn: &mut SqliteConnection,
    rule: &RuleWrite<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO rules (id, name, description, is_active, priority, trigger_type, trigger_config, actions, account_id, run_on_server, last_triggered, trigger_count, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, 0, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
             name = excluded.name,
             description = excluded.description,
             is_active = excluded.is_active,
             priority = excluded.priority,
             trigger_type = excluded.trigger_type,
             trigger_config = excluded.trigger_config,
             actions = excluded.actions,
             account_id = excluded.account_id,
             run_on_server = excluded.run_on_server,
             updated_at = excluded.updated_at",
    )
    .bind(rule.id)
    .bind(rule.name)
    .bind(rule.description)
    .bind(if rule.is_active { 1 } else { 0 })
    .bind(rule.priority)
    .bind(rule.trigger_type)
    .bind(rule.trigger_config)
    .bind(rule.actions)
    .bind(rule.account_id)
    .bind(i64::from(rule.run_on_server))
    .bind(rule.now)
    .bind(rule.now)
    .execute(conn)
    .await?;
    Ok(())
}

/// Forget the provider's confirmation of the rule's forward.
pub async fn clear_server_forward_ack(
    conn: &mut SqliteConnection,
    rule_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE rules SET server_forward_ack = NULL WHERE id = ?")
        .bind(rule_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Lift a "stop managing" the person gave for the rule at the provider.
pub async fn clear_released_provider_links(
    conn: &mut SqliteConnection,
    rule_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM provider_rule_links WHERE rule_id = ? AND conflict = 'released'")
        .bind(rule_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Delete a rule; the number of rows removed.
pub async fn delete_rule(conn: &mut SqliteConnection, rule_id: &str) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query("DELETE FROM rules WHERE id = ?")
        .bind(rule_id)
        .execute(conn)
        .await?
        .rows_affected())
}

/// Whether arriving mail still owes a rules run (`Some(1)`).
pub async fn pending_ingest_rules(
    conn: &mut SqliteConnection,
    message_id: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT run_rules FROM ingest_effects WHERE message_id = ?")
        .bind(message_id)
        .fetch_optional(conn)
        .await
}

pub async fn clear_ingest_effects(
    conn: &mut SqliteConnection,
    message_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM ingest_effects WHERE message_id = ?")
        .bind(message_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// The context of one message of the thread.
pub async fn message_context(
    conn: &mut SqliteConnection,
    message_id: &str,
    thread_id: &str,
) -> Result<ThreadRuleContext, sqlx::Error> {
    sqlx::query_as::<_, ThreadRuleContext>(
        "SELECT id AS message_id, account_id, message_id_header, received_at,
                    (SELECT folder_type FROM folders WHERE folders.id = messages.folder_id) AS folder_type,
                    subject, snippet, from_address, to_addresses, cc_addresses, body_text
             FROM messages WHERE id = ? AND thread_id = ?"
    ).bind(message_id).bind(thread_id).fetch_one(conn).await
}

/// The context of the thread's newest non-draft message (`None`: no thread).
pub async fn thread_context(
    conn: &mut SqliteConnection,
    thread_id: &str,
) -> Result<Option<ThreadRuleContext>, sqlx::Error> {
    sqlx::query_as::<_, ThreadRuleContext>(
        "WITH newest AS (
           SELECT * FROM messages WHERE thread_id = ? AND COALESCE(is_draft, 0) = 0
           ORDER BY date DESC, id DESC LIMIT 1
         )
         SELECT
           (SELECT id FROM newest) AS message_id,
           threads.account_id,
           (SELECT message_id_header FROM newest) AS message_id_header,
           (SELECT received_at FROM newest) AS received_at,
           (SELECT folder_type FROM folders WHERE folders.id = (SELECT folder_id FROM newest)) AS folder_type,
           threads.subject,
           threads.snippet,
           (SELECT from_address FROM newest) AS from_address,
           (SELECT to_addresses FROM newest) AS to_addresses,
           (SELECT cc_addresses FROM newest) AS cc_addresses,
           (SELECT body_text FROM newest) AS body_text
         FROM threads WHERE id = ? LIMIT 1",
    )
    .bind(thread_id)
    .bind(thread_id)
    .fetch_optional(conn)
    .await
}

/// Count one more run of the rule.
pub async fn record_triggered(
    conn: &mut SqliteConnection,
    rule_id: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE rules SET last_triggered = ?, trigger_count = trigger_count + 1, updated_at = ? WHERE id = ?",
    )
    .bind(now)
    .bind(now)
    .bind(rule_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// The type of the account's folder (`None`: no such folder on that account).
pub async fn account_folder_type(
    conn: &mut SqliteConnection,
    folder_id: &str,
    account_id: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar("SELECT folder_type FROM folders WHERE id = ? AND account_id = ?")
        .bind(folder_id)
        .bind(account_id)
        .fetch_optional(conn)
        .await
}

pub async fn account_exists(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<bool, sqlx::Error> {
    let exists: Option<i64> = sqlx::query_scalar("SELECT 1 FROM accounts WHERE id = ?")
        .bind(account_id)
        .fetch_optional(conn)
        .await?;
    Ok(exists.is_some())
}

/// Every address Satchel owns: accounts and aliases.
pub async fn own_addresses<'e, E>(executor: E) -> Result<Vec<String>, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT email FROM accounts UNION ALL SELECT email FROM account_aliases")
        .fetch_all(executor)
        .await
}

/// A ManageSieve account's pushed forwards and possibly-live rules, as JSON.
pub async fn managesieve_forward_state(
    conn: &mut SqliteConnection,
    account_id: &str,
) -> Result<Option<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT pushed_forwards, possibly_live_rules FROM managesieve_accounts WHERE account_id = ?",
    )
    .bind(account_id)
    .fetch_optional(conn)
    .await
}

/// The provider rule the account holds for the rule: remote id and conflict.
pub async fn provider_rule_link(
    conn: &mut SqliteConnection,
    account_id: &str,
    rule_id: &str,
) -> Result<Option<(Option<String>, Option<String>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT remote_id, conflict FROM provider_rule_links WHERE account_id = ? AND rule_id = ?",
    )
    .bind(account_id)
    .bind(rule_id)
    .fetch_optional(conn)
    .await
}

/// Forwards of the rule handed to the outbox within the last hour, counted
/// from the person's last resume at the earliest.
pub async fn forwards_since<'e, E>(
    executor: E,
    rule_token: &str,
    since: &str,
    rule_id: &str,
) -> Result<i64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM rule_forwards
         WHERE rule_token = ?1 AND outcome = 'outbox' AND created_at > ?2
           AND created_at > COALESCE((SELECT forward_resumed_at FROM rules WHERE id = ?3), '')",
    )
    .bind(rule_token)
    .bind(since)
    .bind(rule_id)
    .fetch_one(executor)
    .await
}

pub async fn pause_forward<'e, E>(executor: E, rule_id: &str, now: &str) -> Result<(), sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "UPDATE rules SET forward_paused_at = ? WHERE id = ? AND forward_paused_at IS NULL",
    )
    .bind(now)
    .bind(rule_id)
    .execute(executor)
    .await?;
    Ok(())
}

/// Resume a paused forward; the number of rules changed.
pub async fn resume_forward<'e, E>(
    executor: E,
    rule_id: &str,
    now: &str,
) -> Result<u64, sqlx::Error>
where
    E: Executor<'e, Database = Sqlite>,
{
    Ok(sqlx::query(
        "UPDATE rules SET forward_paused_at = NULL, forward_resumed_at = ? WHERE id = ?",
    )
    .bind(now)
    .bind(rule_id)
    .execute(executor)
    .await?
    .rows_affected())
}

/// Whether the ledger already holds a decision for the message.
pub async fn forward_recorded(
    conn: &mut SqliteConnection,
    rule_token: &str,
    message_key: &str,
) -> Result<bool, sqlx::Error> {
    let recorded: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM rule_forwards WHERE rule_token = ? AND message_key = ?")
            .bind(rule_token)
            .bind(message_key)
            .fetch_optional(conn)
            .await?;
    Ok(recorded.is_some())
}

/// Record a forward decision; rows inserted (0 when one was already there).
pub async fn record_forward_outcome(
    conn: &mut SqliteConnection,
    entry: &ForwardOutcome<'_>,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "INSERT OR IGNORE INTO rule_forwards (account_id, rule_token, message_key, message_id, outcome, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(entry.account_id)
    .bind(entry.rule_token)
    .bind(entry.message_key)
    .bind(entry.message_id)
    .bind(entry.outcome)
    .bind(entry.stamp)
    .bind(entry.stamp)
    .execute(conn)
    .await?
    .rows_affected())
}

/// Whether the account's server marked the message as filed by a rule.
pub async fn server_marked(
    conn: &mut SqliteConnection,
    account_id: &str,
    message_key: &str,
) -> Result<bool, sqlx::Error> {
    let marked: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM rule_server_marks WHERE account_id = ? AND message_key = ?",
    )
    .bind(account_id)
    .bind(message_key)
    .fetch_optional(conn)
    .await?;
    Ok(marked.is_some())
}

/// Tie a held-back forward to the provider forward that may send it.
pub async fn set_provider_forward_id(
    conn: &mut SqliteConnection,
    provider_forward_id: i64,
    account_id: &str,
    rule_token: &str,
    message_key: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE rule_forwards SET provider_forward_id = ?
                     WHERE account_id = ? AND rule_token = ? AND message_key = ?",
    )
    .bind(provider_forward_id)
    .bind(account_id)
    .bind(rule_token)
    .bind(message_key)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn thread_workflow_state(
    conn: &mut SqliteConnection,
    thread_id: &str,
) -> Result<String, sqlx::Error> {
    sqlx::query_scalar::<_, String>("SELECT workflow_state FROM threads WHERE id = ?")
        .bind(thread_id)
        .fetch_one(conn)
        .await
}

/// Move the thread to a workflow state and write the audit event.
pub async fn set_thread_workflow_state(
    conn: &mut SqliteConnection,
    thread_id: &str,
    from_state: &str,
    to_state: &str,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE threads SET workflow_state = ?, board_column = ?, workflow_changed_at = ?, updated_at = ? WHERE id = ?",
    )
    .bind(to_state)
    .bind(to_state)
    .bind(now)
    .bind(now)
    .bind(thread_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "INSERT INTO workflow_events (id, thread_id, from_state, to_state, reason, created_at) VALUES (?, ?, ?, ?, 'rule', ?)",
    )
    .bind(format!("wf-{}", uuid::Uuid::new_v4()))
    .bind(thread_id)
    .bind(from_state)
    .bind(to_state)
    .bind(now)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_thread_priority(
    conn: &mut SqliteConnection,
    thread_id: &str,
    priority: i64,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE threads
             SET priority = ?, priority_source = 'manual_thread', updated_at = ?
             WHERE id = ?",
    )
    .bind(priority)
    .bind(now)
    .bind(thread_id)
    .execute(conn)
    .await?;
    Ok(())
}

pub async fn set_thread_category(
    conn: &mut SqliteConnection,
    thread_id: &str,
    category: Option<&str>,
    now: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE threads
             SET category = ?, category_source = 'manual_thread', updated_at = ?
             WHERE id = ?",
    )
    .bind(category)
    .bind(now)
    .bind(thread_id)
    .execute(conn)
    .await?;
    Ok(())
}
