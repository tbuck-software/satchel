//! Bring an account's server-side rules to what Satchel's rules say.
//!
//! One sync lists the provider's rules, then deletes and creates so that every
//! Satchel rule the person chose to run on the server, and that maps, has one
//! copy. A copy is owned only if Satchel created it and saw it confirmed,
//! or found the rule carrying the tag of a create whose answer was lost; every
//! other rule the provider holds is only listed and never touched. A copy
//! changed on the provider is reported, not overwritten. A permanent refusal
//! is recorded (on the rule, or on the account for a missing permission) and
//! settles the sync; a failure that may pass is returned so the queue retries
//! it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::store::{self, AccountState, Link};
use super::store::{CONFLICT_DRIFTED, CONFLICT_RELEASED, CONFLICT_RESTORE, CONFLICT_UNRESOLVED};
use super::{
    canonical, describe, error_key, graph, map_rule, matches_on_provider_terms, plan, ApiKind,
    ApiTarget, FolderRef, Mapped, FORWARD_HELD, FORWARD_REFUSED, REMOTE_CHANGED, REMOTE_REJECTED,
    SCOPE_MISSING,
};
use crate::providers::traits::{MailProvider, RemoteRule, RuleCreateError};
use crate::rules::RuleAction;
use crate::server_rules::compiler::{LocalReason, RuleSpec};
use crate::server_rules::service::{ActionPlacement, RulePlacement};
use crate::sync::errors::{SyncError, SyncResult};
use crate::sync::queue::QueuedAction;

/// The requests a sync makes.
#[async_trait]
pub trait ServerRuleApi: Send + Sync {
    async fn list(&self) -> SyncResult<Vec<RemoteRule>>;
    async fn create(&self, body: &Value) -> Result<String, RuleCreateError>;
    /// One rule as it is now; `None` when it is gone.
    async fn get(&self, remote_id: &str) -> SyncResult<Option<RemoteRule>>;
    /// Delete; with `if_match` the provider refuses a rule changed since.
    async fn delete(&self, remote_id: &str, if_match: Option<&str>) -> SyncResult<()>;
    /// Gmail's verified forwarding addresses.
    async fn forwarding_addresses(&self) -> SyncResult<Vec<String>>;
}

/// [`ServerRuleApi`] over a mail provider.
pub struct ProviderApi(pub Arc<dyn MailProvider>);

#[async_trait]
impl ServerRuleApi for ProviderApi {
    async fn list(&self) -> SyncResult<Vec<RemoteRule>> {
        self.0.list_server_rules().await
    }
    async fn create(&self, body: &Value) -> Result<String, RuleCreateError> {
        self.0.create_server_rule(body).await
    }
    async fn get(&self, remote_id: &str) -> SyncResult<Option<RemoteRule>> {
        self.0.get_server_rule(remote_id).await
    }
    async fn delete(&self, remote_id: &str, if_match: Option<&str>) -> SyncResult<()> {
        self.0.delete_server_rule(remote_id, if_match).await
    }
    async fn forwarding_addresses(&self) -> SyncResult<Vec<String>> {
        self.0.list_forwarding_addresses().await
    }
}

fn db(error: sqlx::Error) -> SyncError {
    SyncError::Transient(format!("server rules database: {error}"))
}

/// Folder id -> folder of an account.
pub async fn load_folders(
    executor: impl sqlx::SqliteExecutor<'_>,
    account_id: &str,
) -> Result<BTreeMap<String, FolderRef>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, Option<String>, String, String)>(
        "SELECT id, remote_id, folder_type, name FROM folders WHERE account_id = ?",
    )
    .bind(account_id)
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(id, remote_id, folder_type, name)| {
            Some((
                id,
                FolderRef {
                    remote_id: remote_id.filter(|remote| !remote.is_empty())?,
                    folder_type,
                    name,
                },
            ))
        })
        .collect())
}

/// Hash of what a provider rule does, normalized so Satchel's request and the
/// provider's answer compare equal.
pub fn fingerprint(kind: ApiKind, body: &Value) -> String {
    let digest = Sha256::digest(canonical(kind, body).to_string().as_bytes());
    digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The active rules in local priority order, with their stored JSON columns.
pub async fn load_rules(
    executor: impl sqlx::SqliteExecutor<'_>,
) -> Result<Vec<RuleSpec>, sqlx::Error> {
    crate::server_rules::service::load_rules(executor).await
}

struct Desired {
    rule_id: String,
    body: Value,
    canonical: Value,
    fingerprint: String,
    /// Folder ids the rule moves mail into.
    destinations: Vec<String>,
    /// The local rule as mapped, with the address it forwards to.
    spec: RuleSpec,
    forward: Option<String>,
}

pub fn forward_target(rule: &RuleSpec) -> Option<String> {
    let action = store::forward_action(&rule.actions)?;
    match RuleAction::parse(&action)? {
        RuleAction::Forward { to, .. } => Some(to),
        _ => None,
    }
}

/// The one rule that proves a lost create landed: the only new one with the
/// name that request alone carried, and saying exactly what it sent. Gmail
/// filters have no field for such a mark, so nothing there proves it.
fn proven_copy<'a>(
    kind: ApiKind,
    link: &Link,
    remote: &'a [RemoteRule],
    owned: &BTreeSet<String>,
) -> Option<&'a RemoteRule> {
    let marker = link.attempt_marker.as_deref()?;
    let sent: Value = serde_json::from_str(link.attempt_canonical.as_deref()?).ok()?;
    let before = link.attempt_ids();
    let mut tagged = remote.iter().filter(|rule| {
        rule.body["displayName"].as_str() == Some(marker)
            && !before.contains(&rule.id)
            && !owned.contains(&rule.id)
            && super::safe_id(&rule.id)
    });
    match (tagged.next(), tagged.next()) {
        (Some(rule), None) => (canonical(kind, &rule.body) == sent).then_some(rule),
        _ => None,
    }
}

/// End the records of forwards whose rule the provider no longer holds, so
/// Satchel takes them over again. A rule that is there counts even while it is
/// off or says something else, since it can be switched back; a forward whose
/// rule Satchel never learned stays for good.
async fn settle_forwards(
    pool: &SqlitePool,
    account_id: &str,
    remote: &[RemoteRule],
) -> SyncResult<()> {
    for record in store::open_forwards(pool, account_id).await.map_err(db)? {
        let gone = record
            .remote_id
            .as_ref()
            .is_some_and(|id| !remote.iter().any(|rule| &rule.id == id));
        if gone {
            store::end_forward(pool, record.id).await.map_err(db)?;
        }
    }
    Ok(())
}

fn move_targets(rule: &RuleSpec) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(&rule.actions)
        .unwrap_or_default()
        .iter()
        .filter_map(|action| action.strip_prefix("move_to_folder:"))
        .map(str::to_string)
        .collect()
}

enum Attempt {
    /// Recorded; for a forwarding rule with the id of its record.
    Recorded(Option<i64>),
    /// A forward to this address may still run there.
    Held,
}

/// Record a create before it is sent. For a forwarding rule that happens with a
/// fresh look at the rule and its confirmation: what goes out is exactly what
/// the person confirmed.
async fn record_attempt(
    pool: &SqlitePool,
    kind: ApiKind,
    link: &mut Link,
    item: &Desired,
) -> SyncResult<Attempt> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
    // Still on: the person may have switched the account off since the list.
    let on: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM provider_rule_accounts a JOIN accounts ON accounts.id = a.account_id
         WHERE a.account_id = ?1 AND a.enabled = 1 AND accounts.is_active = 1
           AND (?2 = 0 OR a.gmail_matching_ack_at IS NOT NULL)",
    )
    .bind(&link.account_id)
    .bind(i64::from(kind == ApiKind::Gmail))
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    if on.is_none() {
        return Err(stale());
    }
    let Some(to) = &item.forward else {
        if !store::save_link_on(&mut tx, link).await.map_err(db)? {
            return Err(stale());
        }
        tx.commit().await.map_err(db)?;
        return Ok(Attempt::Recorded(None));
    };
    let current = sqlx::query_as::<_, (String, String, String, Option<String>, Option<String>)>(
        "SELECT actions, trigger_type, trigger_config, account_id, server_forward_ack
         FROM rules WHERE id = ? AND is_active = 1 AND run_on_server = 1",
    )
    .bind(&item.rule_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let spec = &item.spec;
    let as_mapped = current.is_some_and(|(actions, trigger_type, trigger_config, account, ack)| {
        actions == spec.actions
            && trigger_type == spec.trigger_type
            && trigger_config == spec.trigger_config
            && account == spec.account_id
            && store::forward_action(&actions)
                .is_some_and(|forward| store::is_confirmed(ack.as_deref(), &forward))
    });
    if !as_mapped {
        return Err(stale());
    }
    if store::forward_may_run(&mut tx, &link.account_id, &item.rule_id, to)
        .await
        .map_err(db)?
    {
        return Ok(Attempt::Held);
    }
    if !store::save_link_on(&mut tx, link).await.map_err(db)? {
        return Err(stale());
    }
    let record = store::add_forward(
        &mut tx,
        &link.account_id,
        &item.rule_id,
        to,
        &spec.trigger_type,
        &spec.trigger_config,
        None,
        link.attempt_id.as_deref(),
        &chrono::Utc::now().to_rfc3339(),
    )
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(Attempt::Recorded(Some(record)))
}

fn stale() -> SyncError {
    SyncError::Transient("server rules: a decision changed while the sync ran".into())
}

/// Write a link unless a newer decision replaced it; then the sync stops and
/// the queue runs it again from the new state.
async fn put(pool: &SqlitePool, link: &mut Link) -> SyncResult<()> {
    if store::save_link(pool, link).await.map_err(db)? {
        Ok(())
    } else {
        Err(stale())
    }
}

/// [`put`] for a link that confirms a copy, with the record of its forward.
async fn confirm(pool: &SqlitePool, link: &mut Link, attempt: Option<&str>) -> SyncResult<()> {
    if store::confirm_link(pool, link, attempt).await.map_err(db)? {
        Ok(())
    } else {
        Err(stale())
    }
}

async fn drop_link(pool: &SqlitePool, link: &Link) -> SyncResult<()> {
    if store::delete_link(pool, link).await.map_err(db)? {
        Ok(())
    } else {
        Err(stale())
    }
}

/// The copy differs from what Satchel confirmed: it is no longer Satchel's
/// to change, the person decides.
async fn mark_drifted(pool: &SqlitePool, link: &mut Link) -> SyncResult<()> {
    link.conflict = Some(CONFLICT_DRIFTED.into());
    link.last_error = None;
    put(pool, link).await
}

/// Record a failure on the account and decide whether it ends the sync
/// quietly (the person has to act) or goes back to the queue for a retry.
async fn settle(
    pool: &SqlitePool,
    state: &mut AccountState,
    generation: i64,
    error: SyncError,
) -> SyncResult<()> {
    state.last_error = Some(error_key(&error));
    let settled = matches!(&error, SyncError::Permanent(text) if text.starts_with("backend.errors.serverRules."));
    if settled {
        state.synced_generation = generation;
    }
    store::save_sync_result(pool, state).await.map_err(db)?;
    if settled {
        Ok(())
    } else {
        Err(error)
    }
}

fn is_scope_missing(error: &SyncError) -> bool {
    matches!(error, SyncError::Permanent(text) if text == SCOPE_MISSING)
}

fn is_rejected(error: &SyncError) -> bool {
    matches!(error, SyncError::Permanent(text) if text == REMOTE_REJECTED)
}

/// Keep what a failure that happened before the provider was reached says:
/// the account shows it even though no sync ran.
async fn record_account_error(pool: &SqlitePool, account_id: &str, error: &SyncError) {
    let _ = sqlx::query(
        "UPDATE provider_rule_accounts SET last_error = ?, updated_at = ? WHERE account_id = ?",
    )
    .bind(error_key(error))
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(account_id)
    .execute(pool)
    .await;
}

/// The queue's entry point: one row of [`ACTION_SERVER_RULES_SYNC`].
///
/// [`ACTION_SERVER_RULES_SYNC`]: crate::sync::queue::ACTION_SERVER_RULES_SYNC
pub async fn execute(pool: &SqlitePool, action: &QueuedAction) -> SyncResult<()> {
    let generation = action.payload["generation"].as_i64().unwrap_or(0);
    let account = sqlx::query_as::<_, (String, String, String, String)>(
        "SELECT id, provider, email, config FROM accounts WHERE id = ? AND is_active = 1 LIMIT 1",
    )
    .bind(&action.account_id)
    .fetch_optional(pool)
    .await
    .map_err(db)?;
    let Some((id, provider, email, config)) = account else {
        return Ok(());
    };
    let Some(kind) = ApiKind::for_provider(&provider) else {
        return Ok(());
    };
    let Some(state) = store::get_account(pool, &id).await.map_err(db)? else {
        return Ok(());
    };
    // A later row already ran from a newer state of the rules.
    if generation > 0 && state.synced_generation >= generation {
        return Ok(());
    }
    let api = match connect(pool, &id, &provider, &config, &email).await {
        Ok(api) => api,
        Err(error) => {
            record_account_error(pool, &id, &error).await;
            return Err(error);
        }
    };
    reconcile(pool, &id, kind, &api).await
}

/// The rule requests of one stored account, signed in.
pub async fn connect(
    pool: &SqlitePool,
    account_id: &str,
    provider: &str,
    config: &str,
    email: &str,
) -> SyncResult<ProviderApi> {
    let config =
        crate::utils::oauth::refresh_account_config(pool, account_id, provider, config).await?;
    Ok(ProviderApi(crate::providers::provider_for_stored_account(
        pool, account_id, provider, &config, email, None,
    )?))
}

enum Removal {
    Gone,
    /// The copy is not what Satchel confirmed any more: it stays.
    Changed,
    /// The provider refused for good: noted on the rule, the copy stays.
    Kept,
    /// A missing permission or a failure that may pass: the sync stops.
    Abort(SyncError),
}

/// Delete a copy only if it is still what Satchel wrote: the rule is read by
/// id right before, and a changed one is left alone. `expected` is the
/// fingerprint to hold it to (`None` when the person asked for it to go).
async fn remove_copy(
    pool: &SqlitePool,
    api: &dyn ServerRuleApi,
    kind: ApiKind,
    link: &mut Link,
    remote_id: &str,
    expected: Option<&str>,
) -> SyncResult<Removal> {
    let outcome: SyncResult<Removal> = async {
        let Some(current) = api.get(remote_id).await? else {
            return Ok(Removal::Gone);
        };
        if expected.is_some_and(|fp| fingerprint(kind, &current.body) != fp) {
            return Ok(Removal::Changed);
        }
        api.delete(remote_id, current.etag.as_deref()).await?;
        Ok(Removal::Gone)
    }
    .await;
    match outcome {
        Ok(Removal::Gone) => {
            store::end_forwards_of(pool, &link.account_id, remote_id)
                .await
                .map_err(db)?;
            Ok(Removal::Gone)
        }
        Ok(removal) => Ok(removal),
        Err(error) if is_scope_missing(&error) => Ok(Removal::Abort(error)),
        Err(SyncError::Permanent(text)) if text == REMOTE_CHANGED => Ok(Removal::Changed),
        Err(error) => {
            link.last_error = Some(error_key(&error));
            put(pool, link).await?;
            if error.is_permanent() {
                Ok(Removal::Kept)
            } else {
                Ok(Removal::Abort(error))
            }
        }
    }
}

fn sequence_of(rule: &RemoteRule) -> i64 {
    rule.body["sequence"].as_i64().unwrap_or(0)
}

fn enabled_or_owned(owned: &BTreeSet<&str>) -> bool {
    !owned.is_empty()
}

fn stops_processing(rule: &RemoteRule) -> bool {
    rule.body["actions"]["stopProcessingRules"].as_bool() == Some(true)
}

/// The rules whose order decides which of them sees mail first: Satchel's
/// copies, and any other rule that stops processing and runs before one of
/// them, from first to last.
fn order_that_matters(
    sequences: &BTreeMap<String, i64>,
    managed: &BTreeSet<String>,
    stoppers: &BTreeSet<String>,
) -> Vec<String> {
    let last = managed
        .iter()
        .filter_map(|id| sequences.get(id))
        .max()
        .copied();
    let mut order: Vec<(i64, String)> = sequences
        .iter()
        .filter(|(id, seq)| {
            managed.contains(*id)
                || (stoppers.contains(*id) && last.is_some_and(|last| **seq < last))
        })
        .map(|(id, seq)| (*seq, id.clone()))
        .collect();
    order.sort();
    order.into_iter().map(|(_, id)| id).collect()
}

/// Copies whose place among the confirmed order changed on the provider: a
/// reorder that changes which rule sees mail first.
fn reordered(
    confirmed: &[String],
    remote: &[RemoteRule],
    links: &BTreeMap<String, Link>,
) -> BTreeSet<String> {
    let sequences: BTreeMap<&str, i64> = remote
        .iter()
        .map(|rule| (rule.id.as_str(), sequence_of(rule)))
        .collect();
    let kept: Vec<&str> = confirmed
        .iter()
        .map(String::as_str)
        .filter(|id| sequences.contains_key(id))
        .collect();
    let mut now = kept.clone();
    now.sort_by_key(|id| sequences[id]);
    if now == kept {
        return BTreeSet::new();
    }
    let managed: BTreeSet<&str> = links
        .values()
        .filter_map(|link| link.remote_id.as_deref())
        .collect();
    kept.iter()
        .enumerate()
        .filter(|(_, id)| managed.contains(**id))
        .filter(|(place, id)| {
            let before: BTreeSet<&str> = kept[..*place].iter().copied().collect();
            let at = now.iter().position(|other| other == *id).unwrap_or(0);
            let now_before: BTreeSet<&str> = now[..at].iter().copied().collect();
            before != now_before
        })
        .map(|(_, id)| (*id).to_string())
        .collect()
}

/// Copies that have a stopping rule of somebody else ahead of them now which
/// was not there when the order was confirmed: it can swallow mail before it
/// reaches the copy.
fn new_stopping_predecessors(
    confirmed: &[String],
    remote: &[RemoteRule],
    links: &BTreeMap<String, Link>,
) -> BTreeSet<String> {
    if confirmed.is_empty() {
        return BTreeSet::new();
    }
    let managed: BTreeSet<&str> = links
        .values()
        .filter_map(|link| link.remote_id.as_deref())
        .collect();
    let stoppers: Vec<(&str, i64)> = remote
        .iter()
        .filter(|rule| stops_processing(rule) && !managed.contains(rule.id.as_str()))
        .map(|rule| (rule.id.as_str(), sequence_of(rule)))
        .collect();
    remote
        .iter()
        .filter(|rule| managed.contains(rule.id.as_str()))
        .filter_map(|rule| {
            let place = confirmed.iter().position(|id| id == &rule.id)?;
            let known: BTreeSet<&str> = confirmed[..place].iter().map(String::as_str).collect();
            let sequence = sequence_of(rule);
            stoppers
                .iter()
                .any(|(id, seq)| *seq < sequence && !known.contains(id))
                .then(|| rule.id.clone())
        })
        .collect()
}

pub async fn reconcile(
    pool: &SqlitePool,
    account_id: &str,
    kind: ApiKind,
    api: &dyn ServerRuleApi,
) -> SyncResult<()> {
    let Some(mut state) = store::get_account(pool, account_id).await.map_err(db)? else {
        return Ok(());
    };
    // Read before the rules: a change after this has a newer generation and
    // its own queue row.
    let generation = state.generation;
    let enabled = state.enabled;
    // Links before rules: a rule seen without its link then fails to record an
    // attempt instead of getting a second copy, while a link seen without its
    // rule would be removed.
    let mut links: BTreeMap<String, Link> = store::links(pool, account_id)
        .await
        .map_err(db)?
        .into_iter()
        .map(|link| (link.rule_id.clone(), link))
        .collect();
    // One snapshot: what a rule says, whether it was chosen and whether its
    // forward was confirmed belong together.
    let mut snapshot = pool.begin().await.map_err(db)?;
    let folders = load_folders(&mut *snapshot, account_id).await.map_err(db)?;
    let account_rules: Vec<RuleSpec> = load_rules(&mut *snapshot)
        .await
        .map_err(db)?
        .into_iter()
        .filter(|rule| rule.applies_to(account_id))
        .collect();
    let opted = store::opted_in_rule_ids(&mut *snapshot).await.map_err(db)?;
    let unconfirmed = store::unconfirmed_forward_rule_ids(&mut *snapshot)
        .await
        .map_err(db)?;
    // A rule the person stopped managing here is not uploaded again until it
    // is chosen anew; the decision ends only when the rule is deleted.
    let existing = store::existing_rule_ids(&mut *snapshot).await.map_err(db)?;
    snapshot.commit().await.map_err(db)?;
    for rule_id in links
        .iter()
        .filter(|(id, link)| {
            link.conflict.as_deref() == Some(CONFLICT_RELEASED) && !existing.contains(id.as_str())
        })
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>()
    {
        if let Some(link) = links.remove(&rule_id) {
            drop_link(pool, &link).await?;
        }
    }
    let released: BTreeSet<String> = links
        .iter()
        .filter(|(_, link)| link.conflict.as_deref() == Some(CONFLICT_RELEASED))
        .map(|(id, _)| id.clone())
        .collect();

    // Listed in full before anything changes: a partial list would make
    // copies look gone and strangers look new.
    let remote = match api.list().await {
        Ok(remote) => remote,
        Err(error) => return settle(pool, &mut state, generation, error).await,
    };

    // Which addresses Gmail may forward to, read when a rule asks for it.
    let wants_forwarding = account_rules
        .iter()
        .any(|rule| forward_target(rule).is_some())
        || remote
            .iter()
            .any(|rule| rule.body["action"]["forward"].is_string());
    if kind == ApiKind::Gmail && enabled && wants_forwarding {
        match api.forwarding_addresses().await {
            Ok(addresses) => state.forwarding_addresses = addresses,
            Err(error) => return settle(pool, &mut state, generation, error).await,
        }
    }
    let forwarding: BTreeSet<String> = state.forwarding_addresses.iter().cloned().collect();

    let target = ApiTarget {
        kind,
        account_id,
        folders: &folders,
        forwarding: &forwarding,
    };
    // Gmail matches a sender on its own terms: nothing goes there before the
    // person confirmed that for this account.
    let consented = kind != ApiKind::Gmail || state.gmail_matching_ack_at.is_some();
    let desired: Vec<Desired> = if enabled && consented {
        let pairs: Vec<(&RuleSpec, bool)> = account_rules
            .iter()
            .map(|rule| {
                (
                    rule,
                    opted.contains(&rule.id)
                        && !released.contains(&rule.id)
                        && !unconfirmed.contains(&rule.id),
                )
            })
            .collect();
        plan(&pairs, &target)
            .into_iter()
            .filter_map(|(rule_id, mapped)| match mapped {
                Mapped::Remote(body) => {
                    let spec = account_rules.iter().find(|rule| rule.id == rule_id)?;
                    Some(Desired {
                        canonical: canonical(kind, &body),
                        fingerprint: fingerprint(kind, &body),
                        destinations: move_targets(spec),
                        forward: forward_target(spec),
                        spec: spec.clone(),
                        rule_id,
                        body,
                    })
                }
                Mapped::Local(_) => None,
            })
            .collect()
    } else {
        Vec::new()
    };

    let remote_by_id: BTreeMap<&str, &RemoteRule> =
        remote.iter().map(|rule| (rule.id.as_str(), rule)).collect();
    let order_drifted = if kind == ApiKind::Graph {
        let mut drifted = reordered(&state.confirmed_order, &remote, &links);
        drifted.extend(new_stopping_predecessors(
            &state.confirmed_order,
            &remote,
            &links,
        ));
        drifted
    } else {
        BTreeSet::new()
    };
    let mut deleted: BTreeSet<String> = BTreeSet::new();
    // The first refusal that does not stop the sync: the account shows it.
    let mut partial_error: Option<String> = None;

    // A copy the provider no longer has is confirmed gone; one the person
    // asked to restore is removed now and made again below.
    for rule_id in links.keys().cloned().collect::<Vec<_>>() {
        let Some(link) = links.get_mut(&rule_id) else {
            continue;
        };
        let Some(remote_id) = link.remote_id.clone() else {
            continue;
        };
        if !remote_by_id.contains_key(remote_id.as_str()) {
            link.forget_copy();
            put(pool, link).await?;
        } else if link.conflict.as_deref() == Some(CONFLICT_RESTORE) {
            match remove_copy(pool, api, kind, link, &remote_id, None).await? {
                Removal::Gone => {
                    deleted.insert(remote_id);
                    link.forget_copy();
                    put(pool, link).await?;
                }
                Removal::Changed => mark_drifted(pool, link).await?,
                Removal::Kept => {
                    partial_error.get_or_insert(link.last_error.clone().unwrap_or_default());
                }
                Removal::Abort(error) => return settle(pool, &mut state, generation, error).await,
            }
        }
    }

    // An attempt that is still open is ambiguous (timeout, 5xx, lost answer,
    // an id we cannot use): the request may still land later. It is never
    // resent, and adopted only on proof that this request made the rule; else
    // the person releases it or retries, knowing a duplicate is possible.
    let mut owned_before: BTreeSet<String> = links
        .values()
        .filter_map(|link| link.remote_id.clone())
        .collect();
    for rule_id in links.keys().cloned().collect::<Vec<_>>() {
        let Some(link) = links.get_mut(&rule_id) else {
            continue;
        };
        if link.remote_id.is_some() || !link.has_attempt() {
            continue;
        }
        if let Some(found) = proven_copy(kind, link, &remote, &owned_before) {
            let destinations: Vec<String> = link
                .attempt_destinations
                .as_deref()
                .and_then(|json| serde_json::from_str(json).ok())
                .unwrap_or_default();
            let attempt = link.attempt_id.clone();
            link.confirm_copy(
                found.id.clone(),
                fingerprint(kind, &found.body),
                &destinations,
            );
            link.last_error = None;
            // Link and record together: the record this attempt wrote.
            confirm(pool, link, attempt.as_deref()).await?;
            owned_before.insert(found.id.clone());
        } else if link.conflict.as_deref() != Some(CONFLICT_UNRESOLVED) {
            link.conflict = Some(CONFLICT_UNRESOLVED.into());
            put(pool, link).await?;
        }
    }
    settle_forwards(pool, account_id, &remote).await?;

    // Copies of rules that are gone, off, local now, or on an account that
    // is off. A copy changed on the provider is let go, not deleted: it is no
    // longer what Satchel made.
    let wanted: BTreeSet<&str> = desired.iter().map(|d| d.rule_id.as_str()).collect();
    for rule_id in links
        .keys()
        .filter(|id| !wanted.contains(id.as_str()))
        .cloned()
        .collect::<Vec<_>>()
    {
        let Some(link) = links.get_mut(&rule_id) else {
            continue;
        };
        if matches!(
            link.conflict.as_deref(),
            Some(CONFLICT_UNRESOLVED | CONFLICT_DRIFTED | CONFLICT_RELEASED)
        ) {
            // The person decides about these; nothing is removed meanwhile.
            continue;
        }
        if let Some(remote_id) = link.remote_id.clone() {
            // Read again right before the delete: a copy edited since the
            // list is no longer Satchel's to remove.
            let confirmed = link.fingerprint.clone();
            match remove_copy(pool, api, kind, link, &remote_id, Some(&confirmed)).await? {
                Removal::Gone => {
                    deleted.insert(remote_id);
                }
                Removal::Changed => {
                    mark_drifted(pool, link).await?;
                    continue;
                }
                Removal::Kept => {
                    partial_error.get_or_insert(link.last_error.clone().unwrap_or_default());
                    continue;
                }
                Removal::Abort(error) => return settle(pool, &mut state, generation, error).await,
            }
        }
        if let Some(link) = links.remove(&rule_id) {
            drop_link(pool, &link).await?;
        }
    }

    // Outlook runs rules in `sequence` order: ours follow local priority, so
    // a copy out of order is made again after the ones before it.
    let mut last_sequence = 0_i64;
    // Where each rule stands once this sync is done, for the confirmed order.
    let mut final_sequence: BTreeMap<String, i64> = remote
        .iter()
        .map(|rule| (rule.id.clone(), sequence_of(rule)))
        .collect();
    for id in &deleted {
        final_sequence.remove(id);
    }
    for item in &desired {
        let mut link = links
            .remove(&item.rule_id)
            .unwrap_or_else(|| Link::new(account_id, &item.rule_id));
        if link.conflict.as_deref() == Some(CONFLICT_UNRESOLVED) {
            links.insert(item.rule_id.clone(), link);
            continue;
        }
        if let Some(remote_id) = link.remote_id.clone() {
            let current = remote_by_id.get(remote_id.as_str()).copied();
            let actual = current.map(|rule| fingerprint(kind, &rule.body));
            let unchanged = actual.as_deref() == Some(link.fingerprint.as_str());
            if !unchanged {
                if actual.as_deref() == Some(item.fingerprint.as_str()) {
                    // Changed back, or changed to what Satchel wants anyway.
                    link.fingerprint = item.fingerprint.clone();
                    link.conflict = None;
                } else {
                    mark_drifted(pool, &mut link).await?;
                    links.insert(item.rule_id.clone(), link);
                    continue;
                }
            } else if link.conflict.as_deref() == Some(CONFLICT_DRIFTED) {
                // Stays until the person decides, even if it reads the same
                // again: it may be the order that changed.
                links.insert(item.rule_id.clone(), link);
                continue;
            } else if order_drifted.contains(&remote_id) {
                // Another rule now sees mail before this one, or the other way
                // round: not the order Satchel confirmed.
                mark_drifted(pool, &mut link).await?;
                links.insert(item.rule_id.clone(), link);
                continue;
            } else if link.conflict.is_some() {
                link.conflict = None;
            }
            let sequence = current.map(sequence_of).unwrap_or(0);
            let in_order = kind != ApiKind::Graph || sequence > last_sequence;
            if link.fingerprint == item.fingerprint && in_order {
                link.last_error = None;
                put(pool, &mut link).await?;
                last_sequence = last_sequence.max(sequence);
                links.insert(item.rule_id.clone(), link);
                continue;
            }
            // A changed copy is replaced, not edited (Gmail cannot edit a
            // filter).
            let confirmed = link.fingerprint.clone();
            match remove_copy(pool, api, kind, &mut link, &remote_id, Some(&confirmed)).await? {
                Removal::Gone => {
                    deleted.insert(remote_id);
                    link.forget_copy();
                    put(pool, &mut link).await?;
                }
                Removal::Changed => {
                    mark_drifted(pool, &mut link).await?;
                    links.insert(item.rule_id.clone(), link);
                    continue;
                }
                Removal::Kept => {
                    partial_error.get_or_insert(link.last_error.clone().unwrap_or_default());
                    links.insert(item.rule_id.clone(), link);
                    continue;
                }
                Removal::Abort(error) => return settle(pool, &mut state, generation, error).await,
            }
        }

        if link.forward_refused.as_deref() == Some(item.fingerprint.as_str()) {
            link.last_error = Some(FORWARD_REFUSED.to_string());
            put(pool, &mut link).await?;
            partial_error.get_or_insert(FORWARD_REFUSED.to_string());
            links.insert(item.rule_id.clone(), link);
            continue;
        }

        // The ids that are there right now: a rule made by somebody else after
        // the sync began must not look like the one made here.
        let fresh = match api.list().await {
            Ok(fresh) => fresh,
            Err(error) => {
                links.insert(item.rule_id.clone(), link);
                return settle(pool, &mut state, generation, error).await;
            }
        };
        let mut body = item.body.clone();
        let mut sequence = 0;
        let mut marker = None;
        if kind == ApiKind::Graph {
            sequence = graph::max_sequence(&fresh).max(last_sequence) + 1;
            body["sequence"] = Value::from(sequence);
            let name = graph::tagged_name(body["displayName"].as_str().unwrap_or_default());
            body["displayName"] = Value::from(name.clone());
            marker = Some(name);
        }
        // Recorded before the request: if the answer is lost, the next sync
        // can tell a rule that is new since from one that was already there.
        let known: Vec<String> = fresh.iter().map(|rule| rule.id.clone()).collect();
        let before = link.clone();
        link.begin_attempt(&known, &item.canonical, &item.destinations);
        link.attempt_marker = marker;
        link.fingerprint.clear();
        link.last_error = None;
        let forwarded = match record_attempt(pool, kind, &mut link, item).await? {
            Attempt::Recorded(record) => record,
            Attempt::Held => {
                link = before;
                link.last_error = Some(FORWARD_HELD.to_string());
                put(pool, &mut link).await?;
                partial_error.get_or_insert(FORWARD_HELD.to_string());
                links.insert(item.rule_id.clone(), link);
                continue;
            }
        };
        // Refused: the forward never ran there.
        let refused = || async {
            match forwarded {
                Some(record) => store::drop_forward(pool, record).await.map_err(db),
                None => Ok(()),
            }
        };
        match api.create(&body).await {
            Ok(remote_id) if super::safe_id(&remote_id) => {
                let attempt = link.attempt_id.clone();
                link.confirm_copy(
                    remote_id.clone(),
                    item.fingerprint.clone(),
                    &item.destinations,
                );
                confirm(pool, &mut link, attempt.as_deref()).await?;
                final_sequence.insert(remote_id, sequence);
                last_sequence = last_sequence.max(sequence);
            }
            Ok(_) => {
                // An id that cannot be used to delete: the attempt stays, and
                // the next sync leaves the new rule to the person.
                link.last_error = Some(REMOTE_REJECTED.to_string());
                put(pool, &mut link).await?;
            }
            Err(RuleCreateError {
                error,
                maybe_created,
            }) => {
                if maybe_created {
                    // It may still land: the attempt stays.
                    link.last_error = Some(error_key(&error));
                    put(pool, &mut link).await?;
                    links.insert(item.rule_id.clone(), link);
                    return settle(pool, &mut state, generation, error).await;
                }
                refused().await?;
                link.end_attempt();
                // The list was just read, so Gmail's 403 is about forwarding.
                let gmail_forward = kind == ApiKind::Gmail && item.forward.is_some();
                let key = if gmail_forward && is_scope_missing(&error) {
                    FORWARD_REFUSED.to_string()
                } else {
                    error_key(&error)
                };
                if gmail_forward && (is_scope_missing(&error) || is_rejected(&error)) {
                    link.forward_refused = Some(item.fingerprint.clone());
                }
                link.last_error = Some(key.clone());
                put(pool, &mut link).await?;
                if key == FORWARD_REFUSED || is_rejected(&error) {
                    // Refused for good; the account shows it.
                    partial_error.get_or_insert(key);
                } else {
                    links.insert(item.rule_id.clone(), link);
                    return settle(pool, &mut state, generation, error).await;
                }
            }
        }
        links.insert(item.rule_id.clone(), link);
    }

    let owned: BTreeSet<&str> = links
        .values()
        .filter_map(|link| link.remote_id.as_deref())
        .collect();
    state.foreign_rules = if enabled {
        remote
            .iter()
            .filter(|rule| !owned.contains(rule.id.as_str()) && !deleted.contains(&rule.id))
            .map(|rule| describe(kind, &rule.id, &rule.body, &folders))
            .collect()
    } else {
        Vec::new()
    };
    final_sequence.retain(|id, _| !deleted.contains(id));
    // The baseline stays while a copy is drifted: the new order is not
    // confirmed until the person decides.
    let frozen = links
        .values()
        .any(|link| link.remote_id.is_some() && link.conflict.as_deref() == Some(CONFLICT_DRIFTED));
    state.confirmed_order = if frozen {
        state.confirmed_order.clone()
    } else if kind == ApiKind::Graph && enabled_or_owned(&owned) {
        let stoppers: BTreeSet<String> = remote
            .iter()
            .filter(|rule| stops_processing(rule) && !owned.contains(rule.id.as_str()))
            .map(|rule| rule.id.clone())
            .collect();
        let managed: BTreeSet<String> = owned.iter().map(|id| id.to_string()).collect();
        order_that_matters(&final_sequence, &managed, &stoppers)
    } else {
        Vec::new()
    };
    state.last_error = partial_error.filter(|key| !key.is_empty());
    state.last_sync_at = Some(chrono::Utc::now().to_rfc3339());
    state.synced_generation = generation;
    store::save_sync_result(pool, &state).await.map_err(db)?;
    Ok(())
}

/// Everything [`placements`] needs about one account.
pub struct AccountContext {
    pub state: AccountState,
    pub kind: ApiKind,
    pub folders: BTreeMap<String, FolderRef>,
    pub links: Vec<Link>,
}

/// Where one rule runs on API accounts, and whether it could.
pub struct ApiRulePlacement {
    pub placement: RulePlacement,
    /// Some enabled API account is in the rule's scope.
    pub eligible: bool,
    /// The provider matches this rule on its own terms (Gmail's sender), so
    /// other mail can match than in Satchel.
    pub inexact: bool,
    /// Why the rule cannot run on the server, when it cannot on one of them
    /// (the rule on its own, whether or not the person chose it).
    pub unsupported: Option<LocalReason>,
}

/// Where each rule runs, for the badges: the same shape as the Sieve
/// placements, so the two merge ([`merge_placements`]). Only rules the person
/// chose to run on the server get a placement.
pub fn placements(
    rules: &[RuleSpec],
    opted: &BTreeSet<String>,
    unconfirmed: &BTreeSet<String>,
    accounts: &[AccountContext],
) -> Vec<ApiRulePlacement> {
    let enabled: Vec<&AccountContext> = accounts.iter().filter(|ctx| ctx.state.enabled).collect();
    fn released_on(ctx: &AccountContext, rule_id: &str) -> bool {
        ctx.links.iter().any(|link| {
            link.rule_id == rule_id && link.conflict.as_deref() == Some(CONFLICT_RELEASED)
        })
    }
    let forwarding: Vec<BTreeSet<String>> = enabled
        .iter()
        .map(|ctx| ctx.state.forwarding_addresses.iter().cloned().collect())
        .collect();
    let target = |i: usize| ApiTarget {
        kind: enabled[i].kind,
        account_id: &enabled[i].state.account_id,
        folders: &enabled[i].folders,
        forwarding: &forwarding[i],
    };
    // The plan of each enabled account: rule id -> what it maps to there.
    let plans: Vec<BTreeMap<String, Mapped>> = enabled
        .iter()
        .enumerate()
        .map(|(i, ctx)| {
            let pairs: Vec<(&RuleSpec, bool)> = rules
                .iter()
                .filter(|rule| rule.applies_to(&ctx.state.account_id))
                .map(|rule| {
                    (
                        rule,
                        opted.contains(&rule.id)
                            && !released_on(ctx, &rule.id)
                            && !unconfirmed.contains(&rule.id),
                    )
                })
                .collect();
            plan(&pairs, &target(i)).into_iter().collect()
        })
        .collect();
    rules
        .iter()
        .map(|rule| {
            let in_scope: Vec<usize> = (0..enabled.len())
                .filter(|&i| rule.applies_to(&enabled[i].state.account_id))
                .collect();
            let unsupported = in_scope
                .iter()
                .find_map(|&i| match map_rule(rule, &target(i)) {
                    Mapped::Local(reason) => Some(reason),
                    Mapped::Remote(_) => None,
                });
            let chosen = opted.contains(&rule.id);
            // Not on an account where the person stopped managing it.
            let scope: Vec<usize> = if chosen {
                in_scope
                    .iter()
                    .copied()
                    .filter(|&i| !released_on(enabled[i], &rule.id))
                    .collect()
            } else {
                Vec::new()
            };
            let released_somewhere = chosen && scope.len() < in_scope.len();
            // Its forward waits for the person's confirmation.
            let waiting = (!scope.is_empty() && unconfirmed.contains(&rule.id)).then(|| {
                unsupported
                    .clone()
                    .unwrap_or_else(|| LocalReason::Condition("forwardUnconfirmed".into()))
            });
            let local_reason: Option<LocalReason> = scope
                .iter()
                .find_map(|&i| match plans[i].get(&rule.id) {
                    Some(Mapped::Local(reason)) => Some(reason.clone()),
                    _ => None,
                })
                .or(waiting)
                .or_else(|| {
                    (released_somewhere && scope.is_empty())
                        .then(|| LocalReason::Condition("released".into()))
                });
            let server_account_ids: Vec<String> = scope
                .iter()
                .filter(|&&i| {
                    let Some(Mapped::Remote(body)) = plans[i].get(&rule.id) else {
                        return false;
                    };
                    enabled[i].links.iter().any(|link| {
                        link.rule_id == rule.id
                            && link.remote_id.is_some()
                            && link.conflict.is_none()
                            && link.fingerprint == fingerprint(enabled[i].kind, body)
                    })
                })
                .map(|&i| enabled[i].state.account_id.clone())
                .collect();
            let everywhere = !scope.is_empty() && server_account_ids.len() == scope.len();
            let pending = local_reason.is_none() && !scope.is_empty() && !everywhere;
            let actions = if scope.is_empty() {
                Vec::new()
            } else {
                serde_json::from_str::<Vec<String>>(&rule.actions)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|action| !crate::rules::is_removed_action(action))
                    .map(|action| {
                        let alone = RuleSpec {
                            actions: serde_json::json!([action]).to_string(),
                            ..rule.clone()
                        };
                        let own = scope
                            .iter()
                            .find_map(|&i| match map_rule(&alone, &target(i)) {
                                Mapped::Local(reason) => Some(reason),
                                Mapped::Remote(_) => None,
                            });
                        match (own, &local_reason) {
                            (Some(reason), _) => ActionPlacement::Local(reason),
                            (None, Some(reason)) => ActionPlacement::Local(reason.clone()),
                            (None, None) if everywhere => ActionPlacement::Server,
                            (None, None) => ActionPlacement::Pending,
                        }
                    })
                    .collect()
            };
            let inexact = in_scope
                .iter()
                .any(|&i| matches_on_provider_terms(rule, &target(i)));
            ApiRulePlacement {
                inexact,
                placement: RulePlacement {
                    rule_id: rule.id.clone(),
                    server_account_ids,
                    local_reason,
                    pending,
                    actions,
                },
                eligible: !in_scope.is_empty(),
                unsupported,
            }
        })
        .collect()
}

fn weight(placement: &ActionPlacement) -> u8 {
    match placement {
        ActionPlacement::Server => 0,
        ActionPlacement::Pending => 1,
        ActionPlacement::Local(_) => 2,
    }
}

/// Combine the placements of the same rules on two kinds of server (Sieve
/// accounts and API accounts, both in the order of `rules`): an action is as
/// local as its most local placement.
pub fn merge_placements(
    first: Vec<RulePlacement>,
    second: Vec<RulePlacement>,
) -> Vec<RulePlacement> {
    first
        .into_iter()
        .zip(second)
        .map(|(mut one, other)| {
            one.server_account_ids.extend(other.server_account_ids);
            one.pending |= other.pending;
            if one.local_reason.is_none() {
                one.local_reason = other.local_reason;
            }
            if one.actions.is_empty() {
                one.actions = other.actions;
            } else if !other.actions.is_empty() {
                one.actions = one
                    .actions
                    .into_iter()
                    .zip(other.actions)
                    .map(|(a, b)| if weight(&b) > weight(&a) { b } else { a })
                    .collect();
            }
            one
        })
        .collect()
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod tests;
