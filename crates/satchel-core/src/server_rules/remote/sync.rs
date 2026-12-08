//! Bring an account's server-side rules to what Satchel's rules say.
//!
//! One sync lists the provider's rules, then deletes and creates so that every
//! Satchel rule the person chose to run on the server, and that maps, has one
//! copy. A copy is owned only if Satchel created it and saw it confirmed, or
//! found exactly one new rule matching a create whose answer was lost; every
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
    canonical, describe, error_key, map_rule, matches_on_provider_terms, plan, ApiKind, ApiTarget,
    FolderRef, Mapped, REMOTE_REJECTED, SCOPE_MISSING,
};
use crate::providers::traits::{MailProvider, RemoteRule};
use crate::server_rules::compiler::{LocalReason, RuleSpec};
use crate::server_rules::service::{ActionPlacement, RulePlacement};
use crate::sync::errors::{SyncError, SyncResult};
use crate::sync::queue::QueuedAction;

/// The three requests a sync makes.
#[async_trait]
pub trait ServerRuleApi: Send + Sync {
    async fn list(&self) -> SyncResult<Vec<RemoteRule>>;
    async fn create(&self, body: &Value) -> SyncResult<String>;
    async fn delete(&self, remote_id: &str) -> SyncResult<()>;
}

/// [`ServerRuleApi`] over a mail provider.
pub struct ProviderApi(pub Arc<dyn MailProvider>);

#[async_trait]
impl ServerRuleApi for ProviderApi {
    async fn list(&self) -> SyncResult<Vec<RemoteRule>> {
        self.0.list_server_rules().await
    }
    async fn create(&self, body: &Value) -> SyncResult<String> {
        self.0.create_server_rule(body).await
    }
    async fn delete(&self, remote_id: &str) -> SyncResult<()> {
        self.0.delete_server_rule(remote_id).await
    }
}

fn db(error: sqlx::Error) -> SyncError {
    SyncError::Transient(format!("server rules database: {error}"))
}

/// Folder id -> folder of an account.
pub async fn load_folders(
    pool: &SqlitePool,
    account_id: &str,
) -> Result<BTreeMap<String, FolderRef>, sqlx::Error> {
    let rows = sqlx::query_as::<_, (String, Option<String>, String, String)>(
        "SELECT id, remote_id, folder_type, name FROM folders WHERE account_id = ?",
    )
    .bind(account_id)
    .fetch_all(pool)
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
pub async fn load_rules(pool: &SqlitePool) -> Result<Vec<RuleSpec>, sqlx::Error> {
    crate::server_rules::service::load_rules(pool).await
}

struct Desired {
    rule_id: String,
    body: Value,
    canonical: Value,
    fingerprint: String,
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
    let built = async {
        let config =
            crate::utils::oauth::refresh_account_config(pool, &id, &provider, &config).await?;
        let provider = crate::providers::provider_for_stored_account(
            pool, &id, &provider, &config, &email, None,
        )?;
        Ok::<_, SyncError>(provider)
    }
    .await;
    let provider = match built {
        Ok(provider) => provider,
        Err(error) => {
            record_account_error(pool, &id, &error).await;
            return Err(error);
        }
    };
    reconcile(pool, &id, kind, &ProviderApi(provider)).await
}

enum Removal {
    Gone,
    /// The provider refused for good: noted on the rule, the copy stays.
    Kept,
    /// A missing permission or a failure that may pass: the sync stops.
    Abort(SyncError),
}

async fn remove_copy(
    pool: &SqlitePool,
    api: &dyn ServerRuleApi,
    link: &mut Link,
    remote_id: &str,
) -> SyncResult<Removal> {
    match api.delete(remote_id).await {
        Ok(()) => Ok(Removal::Gone),
        Err(error) if is_scope_missing(&error) => Ok(Removal::Abort(error)),
        Err(error) => {
            link.last_error = Some(error_key(&error));
            store::save_link(pool, link).await.map_err(db)?;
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

/// What an attempt sent, in canonical form.
fn attempt_sent(link: &Link) -> Value {
    link.attempt_canonical
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok())
        .unwrap_or(Value::Null)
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
    let folders = load_folders(pool, account_id).await.map_err(db)?;
    let account_rules: Vec<RuleSpec> = load_rules(pool)
        .await
        .map_err(db)?
        .into_iter()
        .filter(|rule| rule.applies_to(account_id))
        .collect();
    let opted = store::opted_in_rule_ids(pool).await.map_err(db)?;
    let mut links: BTreeMap<String, Link> = store::links(pool, account_id)
        .await
        .map_err(db)?
        .into_iter()
        .map(|link| (link.rule_id.clone(), link))
        .collect();
    // A rule the person stopped managing here is not uploaded again until it
    // is chosen anew; the marker goes once the rule is off or gone.
    let active: BTreeSet<&str> = account_rules.iter().map(|rule| rule.id.as_str()).collect();
    for rule_id in links
        .iter()
        .filter(|(id, link)| {
            link.conflict.as_deref() == Some(CONFLICT_RELEASED)
                && !(opted.contains(id.as_str()) && active.contains(id.as_str()))
        })
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>()
    {
        store::delete_link(pool, account_id, &rule_id)
            .await
            .map_err(db)?;
        links.remove(&rule_id);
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

    let target = ApiTarget {
        kind,
        account_id,
        folders: &folders,
    };
    let desired: Vec<Desired> = if enabled {
        let pairs: Vec<(&RuleSpec, bool)> = account_rules
            .iter()
            .map(|rule| {
                (
                    rule,
                    opted.contains(&rule.id) && !released.contains(&rule.id),
                )
            })
            .collect();
        plan(&pairs, &target)
            .into_iter()
            .filter_map(|(rule_id, mapped)| match mapped {
                Mapped::Remote(body) => Some(Desired {
                    canonical: canonical(kind, &body),
                    fingerprint: fingerprint(kind, &body),
                    rule_id,
                    body,
                }),
                Mapped::Local(_) => None,
            })
            .collect()
    } else {
        Vec::new()
    };

    let remote_by_id: BTreeMap<&str, &RemoteRule> =
        remote.iter().map(|rule| (rule.id.as_str(), rule)).collect();
    let order_drifted = if kind == ApiKind::Graph {
        reordered(&state.confirmed_order, &remote, &links)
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
            link.remote_id = None;
            link.fingerprint.clear();
            link.conflict = None;
            store::save_link(pool, link).await.map_err(db)?;
        } else if link.conflict.as_deref() == Some(CONFLICT_RESTORE) {
            match remove_copy(pool, api, link, &remote_id).await? {
                Removal::Gone => {
                    deleted.insert(remote_id);
                    link.remote_id = None;
                    link.fingerprint.clear();
                    link.conflict = None;
                    store::save_link(pool, link).await.map_err(db)?;
                }
                Removal::Kept => {
                    partial_error.get_or_insert(link.last_error.clone().unwrap_or_default());
                }
                Removal::Abort(error) => return settle(pool, &mut state, generation, error).await,
            }
        }
    }

    // A create whose answer was lost: only a rule that is new since the
    // attempt and says exactly what was sent can be it, and only if it is the
    // single one. Any other new rule leaves the question to the person, and
    // an attempt that was left to them is never taken up again by itself.
    let sent_by_attempt: Vec<(String, Value)> = links
        .values()
        .filter(|link| link.remote_id.is_none() && link.has_attempt())
        .map(|link| (link.rule_id.clone(), attempt_sent(link)))
        .collect();
    for rule_id in links.keys().cloned().collect::<Vec<_>>() {
        let Some(link) = links.get(&rule_id) else {
            continue;
        };
        if link.remote_id.is_some()
            || !link.has_attempt()
            || link.conflict.as_deref() == Some(CONFLICT_UNRESOLVED)
        {
            continue;
        }
        let before: BTreeSet<String> = link.attempt_ids().into_iter().collect();
        let sent = attempt_sent(link);
        let claimed: BTreeSet<&str> = links
            .values()
            .filter_map(|other| other.remote_id.as_deref())
            .collect();
        // New since the attempt, not somebody else's copy, and not what
        // another pending attempt of ours sent.
        let new: Vec<&RemoteRule> = remote
            .iter()
            .filter(|rule| {
                let body = canonical(kind, &rule.body);
                !before.contains(&rule.id)
                    && !claimed.contains(rule.id.as_str())
                    && !deleted.contains(&rule.id)
                    && (body == sent
                        || !sent_by_attempt
                            .iter()
                            .any(|(other, other_sent)| other != &rule_id && other_sent == &body))
            })
            .collect();
        let matching: Vec<&&RemoteRule> = new
            .iter()
            .filter(|rule| canonical(kind, &rule.body) == sent)
            .collect();
        let found = match matching.as_slice() {
            [one] => Some((one.id.clone(), fingerprint(kind, &one.body))),
            _ => None,
        };
        let undecided = found.is_none() && !new.is_empty();
        let Some(link) = links.get_mut(&rule_id) else {
            continue;
        };
        match found {
            Some((id, fp)) => {
                link.remote_id = Some(id);
                link.fingerprint = fp;
                link.end_attempt();
                link.conflict = None;
            }
            None if undecided => link.conflict = Some(CONFLICT_UNRESOLVED.into()),
            None => {
                link.end_attempt();
                link.conflict = None;
            }
        }
        store::save_link(pool, link).await.map_err(db)?;
    }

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
            // The body fetched for this sync, not what was written long ago:
            // a copy edited since is no longer Satchel's to delete.
            let actual = remote_by_id
                .get(remote_id.as_str())
                .map(|rule| fingerprint(kind, &rule.body));
            if actual.as_deref().is_some_and(|fp| fp != link.fingerprint) {
                link.conflict = Some(CONFLICT_DRIFTED.into());
                link.last_error = None;
                store::save_link(pool, link).await.map_err(db)?;
                continue;
            }
            match remove_copy(pool, api, link, &remote_id).await? {
                Removal::Gone => {
                    deleted.insert(remote_id);
                }
                Removal::Kept => {
                    partial_error.get_or_insert(link.last_error.clone().unwrap_or_default());
                    continue;
                }
                Removal::Abort(error) => return settle(pool, &mut state, generation, error).await,
            }
        }
        store::delete_link(pool, account_id, &rule_id)
            .await
            .map_err(db)?;
        links.remove(&rule_id);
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
                    link.conflict = Some(CONFLICT_DRIFTED.into());
                    link.last_error = None;
                    store::save_link(pool, &link).await.map_err(db)?;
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
                link.conflict = Some(CONFLICT_DRIFTED.into());
                link.last_error = None;
                store::save_link(pool, &link).await.map_err(db)?;
                links.insert(item.rule_id.clone(), link);
                continue;
            } else if link.conflict.is_some() {
                link.conflict = None;
            }
            let sequence = current.map(sequence_of).unwrap_or(0);
            let in_order = kind != ApiKind::Graph || sequence > last_sequence;
            if link.fingerprint == item.fingerprint && in_order {
                link.last_error = None;
                store::save_link(pool, &link).await.map_err(db)?;
                last_sequence = last_sequence.max(sequence);
                links.insert(item.rule_id.clone(), link);
                continue;
            }
            // A changed copy is replaced, not edited (Gmail cannot edit a
            // filter).
            match remove_copy(pool, api, &mut link, &remote_id).await? {
                Removal::Gone => {
                    deleted.insert(remote_id);
                    link.remote_id = None;
                    link.fingerprint.clear();
                    link.conflict = None;
                    store::save_link(pool, &link).await.map_err(db)?;
                }
                Removal::Kept => {
                    partial_error.get_or_insert(link.last_error.clone().unwrap_or_default());
                    links.insert(item.rule_id.clone(), link);
                    continue;
                }
                Removal::Abort(error) => return settle(pool, &mut state, generation, error).await,
            }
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
        if kind == ApiKind::Graph {
            sequence = super::graph::max_sequence(&fresh).max(last_sequence) + 1;
            body["sequence"] = Value::from(sequence);
        }
        // Recorded before the request: if the answer is lost, the next sync
        // can tell a rule that is new since from one that was already there.
        let known: Vec<String> = fresh.iter().map(|rule| rule.id.clone()).collect();
        link.begin_attempt(&known, &item.canonical);
        link.fingerprint.clear();
        link.last_error = None;
        store::save_link(pool, &link).await.map_err(db)?;
        match api.create(&body).await {
            Ok(remote_id) if super::safe_id(&remote_id) => {
                link.remote_id = Some(remote_id);
                link.fingerprint = item.fingerprint.clone();
                link.end_attempt();
                link.conflict = None;
                store::save_link(pool, &link).await.map_err(db)?;
                final_sequence.insert(link.remote_id.clone().unwrap_or_default(), sequence);
                last_sequence = last_sequence.max(sequence);
            }
            Ok(_) => {
                // An id that cannot be used to delete: the next sync adopts
                // the new rule by what it says.
                link.last_error = Some(REMOTE_REJECTED.to_string());
                store::save_link(pool, &link).await.map_err(db)?;
            }
            Err(error) if is_scope_missing(&error) => {
                link.end_attempt();
                link.last_error = Some(error_key(&error));
                store::save_link(pool, &link).await.map_err(db)?;
                return settle(pool, &mut state, generation, error).await;
            }
            Err(error) if is_rejected(&error) => {
                // Refused: nothing was created. The account shows it.
                link.end_attempt();
                link.last_error = Some(error_key(&error));
                store::save_link(pool, &link).await.map_err(db)?;
                partial_error.get_or_insert(error_key(&error));
            }
            Err(error) => {
                link.last_error = Some(error_key(&error));
                store::save_link(pool, &link).await.map_err(db)?;
                links.insert(item.rule_id.clone(), link);
                return settle(pool, &mut state, generation, error).await;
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
    state.confirmed_order = if kind == ApiKind::Graph && enabled_or_owned(&owned) {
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
    accounts: &[AccountContext],
) -> Vec<ApiRulePlacement> {
    let enabled: Vec<&AccountContext> = accounts.iter().filter(|ctx| ctx.state.enabled).collect();
    fn released_on(ctx: &AccountContext, rule_id: &str) -> bool {
        ctx.links.iter().any(|link| {
            link.rule_id == rule_id && link.conflict.as_deref() == Some(CONFLICT_RELEASED)
        })
    }
    fn target(ctx: &AccountContext) -> ApiTarget<'_> {
        ApiTarget {
            kind: ctx.kind,
            account_id: &ctx.state.account_id,
            folders: &ctx.folders,
        }
    }
    // The plan of each enabled account: rule id -> what it maps to there.
    let plans: Vec<BTreeMap<String, Mapped>> = enabled
        .iter()
        .map(|ctx| {
            let pairs: Vec<(&RuleSpec, bool)> = rules
                .iter()
                .filter(|rule| rule.applies_to(&ctx.state.account_id))
                .map(|rule| {
                    (
                        rule,
                        opted.contains(&rule.id) && !released_on(ctx, &rule.id),
                    )
                })
                .collect();
            plan(&pairs, &target(ctx)).into_iter().collect()
        })
        .collect();
    rules
        .iter()
        .map(|rule| {
            let in_scope: Vec<usize> = (0..enabled.len())
                .filter(|&i| rule.applies_to(&enabled[i].state.account_id))
                .collect();
            let unsupported =
                in_scope
                    .iter()
                    .find_map(|&i| match map_rule(rule, &target(enabled[i])) {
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
            let local_reason: Option<LocalReason> = scope
                .iter()
                .find_map(|&i| match plans[i].get(&rule.id) {
                    Some(Mapped::Local(reason)) => Some(reason.clone()),
                    _ => None,
                })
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
                        let own = scope.iter().find_map(|&i| {
                            match map_rule(&alone, &target(enabled[i])) {
                                Mapped::Local(reason) => Some(reason),
                                Mapped::Remote(_) => None,
                            }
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
                .any(|&i| matches_on_provider_terms(rule, &target(enabled[i])));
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
