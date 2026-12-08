//! Bring an account's server-side rules to what Satchel's rules say.
//!
//! One sync lists the provider's rules, then deletes, creates and adopts so
//! that every Satchel rule that maps has exactly one server copy. Rules the
//! provider holds that no Satchel rule owns are only listed. A permanent
//! refusal is recorded (on the rule, or on the account for a missing
//! permission) and settles the sync; a failure that may pass is returned so
//! the queue retries it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::store::{self, AccountState, Link};
use super::{
    canonical, describe, error_key, forward_of, map_rule, read_actions, ApiKind, ApiTarget,
    FolderRef, Mapped, REMOTE_REJECTED, SCOPE_MISSING,
};
use crate::providers::traits::{MailProvider, RemoteRule};
use crate::server_rules::compiler::{LocalReason, RuleSpec};
use crate::server_rules::service::{ActionPlacement, RulePlacement};
use crate::sync::errors::{SyncError, SyncResult};
use crate::sync::queue::QueuedAction;

/// The four requests a sync makes.
#[async_trait]
pub trait ServerRuleApi: Send + Sync {
    async fn list(&self) -> SyncResult<Vec<RemoteRule>>;
    async fn create(&self, body: &Value) -> SyncResult<String>;
    async fn delete(&self, remote_id: &str) -> SyncResult<()>;
    async fn forward_addresses(&self) -> SyncResult<Option<Vec<String>>>;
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
    async fn forward_addresses(&self) -> SyncResult<Option<Vec<String>>> {
        self.0.verified_forward_addresses().await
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

/// What identifies one version of a mapped rule: its provider JSON, normalized.
fn fingerprint(kind: ApiKind, body: &Value) -> String {
    let digest = Sha256::digest(canonical(kind, body).to_string().as_bytes());
    digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Addresses a provider rule forwards to, lower-cased.
fn forwards_of(kind: ApiKind, body: &Value) -> Vec<String> {
    let canon = canonical(kind, body);
    match kind {
        ApiKind::Gmail => canon["action"]["forward"]
            .as_str()
            .map(|to| vec![to.to_string()])
            .unwrap_or_default(),
        ApiKind::Graph => canon["actions"]["forwardTo"]
            .as_array()
            .map(|to| {
                to.iter()
                    .filter_map(|to| to.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The active rules in local priority order, with their stored JSON columns.
pub async fn load_rules(pool: &SqlitePool) -> Result<Vec<RuleSpec>, sqlx::Error> {
    crate::server_rules::service::load_rules(pool).await
}

struct Desired {
    rule: RuleSpec,
    body: Value,
    fingerprint: String,
}

/// Record a failure and decide whether it ends the sync quietly (the person
/// has to act) or goes back to the queue for a retry.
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
    let config = crate::utils::oauth::refresh_account_config(pool, &id, &provider, &config).await?;
    let provider =
        crate::providers::provider_for_stored_account(pool, &id, &provider, &config, &email, None)?;
    reconcile(pool, &id, kind, &ProviderApi(provider)).await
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
    let rules: Vec<RuleSpec> = if enabled {
        load_rules(pool)
            .await
            .map_err(db)?
            .into_iter()
            .filter(|rule| rule.applies_to(account_id))
            .collect()
    } else {
        Vec::new()
    };

    let remote = match api.list().await {
        Ok(remote) => remote,
        Err(error) => return settle(pool, &mut state, generation, error).await,
    };
    let forward_set: Option<BTreeSet<String>> = if enabled && kind == ApiKind::Gmail {
        match api.forward_addresses().await {
            Ok(addresses) => Some(addresses.unwrap_or_default().into_iter().collect()),
            // Forwarding is optional: without the list, rules that forward stay local.
            Err(error) if error.is_permanent() => Some(BTreeSet::new()),
            Err(error) => return settle(pool, &mut state, generation, error).await,
        }
    } else {
        None
    };
    state.forward_addresses = forward_set
        .as_ref()
        .map(|set| set.iter().cloned().collect())
        .unwrap_or_default();

    let target = ApiTarget {
        kind,
        account_id,
        folders: &folders,
        forward_addresses: forward_set.as_ref(),
    };
    let desired: Vec<Desired> = rules
        .into_iter()
        .filter_map(|rule| match map_rule(&rule, &target) {
            Mapped::Remote(body) => Some(Desired {
                fingerprint: fingerprint(kind, &body),
                rule,
                body,
            }),
            Mapped::Local(_) => None,
        })
        .collect();

    let remote_by_id: BTreeMap<&str, &RemoteRule> =
        remote.iter().map(|rule| (rule.id.as_str(), rule)).collect();
    let mut links: BTreeMap<String, Link> = store::links(pool, account_id)
        .await
        .map_err(db)?
        .into_iter()
        .map(|link| (link.rule_id.clone(), link))
        .collect();
    let mut deleted: BTreeSet<String> = BTreeSet::new();

    // A copy the provider no longer has is confirmed gone.
    for link in links.values_mut() {
        if link
            .remote_id
            .as_deref()
            .is_some_and(|id| !remote_by_id.contains_key(id))
        {
            link.remote_id = None;
            link.fingerprint.clear();
            link.clear_forward();
            store::save_link(pool, link).await.map_err(db)?;
        }
    }
    // A forward whose creation was never confirmed stays "possibly live"
    // until no unowned rule of the provider forwards there.
    let owned: BTreeSet<&str> = links
        .values()
        .filter_map(|link| link.remote_id.as_deref())
        .collect();
    let unowned_forwards: BTreeSet<String> = remote
        .iter()
        .filter(|rule| !owned.contains(rule.id.as_str()))
        .flat_map(|rule| forwards_of(kind, &rule.body))
        .collect();
    for link in links.values_mut() {
        let unconfirmed = link.remote_id.is_none()
            && link
                .forward_to
                .as_deref()
                .is_some_and(|to| !unowned_forwards.contains(&to.trim().to_ascii_lowercase()));
        if unconfirmed {
            link.clear_forward();
            store::save_link(pool, link).await.map_err(db)?;
        }
    }

    // Copies of rules that are gone, off, or can no longer be mapped.
    let wanted: BTreeSet<&str> = desired.iter().map(|d| d.rule.id.as_str()).collect();
    let stale: Vec<String> = links
        .keys()
        .filter(|id| !wanted.contains(id.as_str()))
        .cloned()
        .collect();
    for rule_id in stale {
        let Some(link) = links.get_mut(&rule_id) else {
            continue;
        };
        if let Some(remote_id) = link.remote_id.clone() {
            match api.delete(&remote_id).await {
                Ok(()) => {
                    deleted.insert(remote_id);
                }
                Err(error) if is_scope_missing(&error) => {
                    return settle(pool, &mut state, generation, error).await;
                }
                Err(error) if error.is_permanent() => {
                    link.last_error = Some(error_key(&error));
                    store::save_link(pool, link).await.map_err(db)?;
                    continue;
                }
                Err(error) => {
                    link.last_error = Some(error_key(&error));
                    store::save_link(pool, link).await.map_err(db)?;
                    return settle(pool, &mut state, generation, error).await;
                }
            }
        }
        store::delete_link(pool, account_id, &rule_id)
            .await
            .map_err(db)?;
        links.remove(&rule_id);
    }

    let mut next_sequence = super::graph::max_sequence(&remote) + 1;
    for item in &desired {
        let mut link = links
            .remove(&item.rule.id)
            .unwrap_or_else(|| Link::new(account_id, &item.rule.id));
        let current = link
            .remote_id
            .as_deref()
            .and_then(|id| remote_by_id.get(id).copied());
        let up_to_date = link.fingerprint == item.fingerprint
            && current
                .is_some_and(|rule| canonical(kind, &rule.body) == canonical(kind, &item.body));
        if up_to_date {
            if link.last_error.take().is_some() {
                store::save_link(pool, &link).await.map_err(db)?;
            }
            links.insert(item.rule.id.clone(), link);
            continue;
        }
        // A changed copy is replaced, not edited (Gmail cannot edit a filter).
        if let Some(remote_id) = link.remote_id.clone() {
            match api.delete(&remote_id).await {
                Ok(()) => {
                    deleted.insert(remote_id);
                    link.remote_id = None;
                    link.fingerprint.clear();
                    link.clear_forward();
                    store::save_link(pool, &link).await.map_err(db)?;
                }
                Err(error) if is_scope_missing(&error) => {
                    return settle(pool, &mut state, generation, error).await;
                }
                Err(error) => {
                    link.last_error = Some(error_key(&error));
                    store::save_link(pool, &link).await.map_err(db)?;
                    let permanent = error.is_permanent();
                    links.insert(item.rule.id.clone(), link);
                    if permanent {
                        continue;
                    }
                    return settle(pool, &mut state, generation, error).await;
                }
            }
        }
        // Adopt a copy an earlier, unfinished create left behind.
        let claimed: BTreeSet<&str> = links
            .values()
            .filter_map(|other| other.remote_id.as_deref())
            .collect();
        let wanted_form = canonical(kind, &item.body);
        let adoptable = remote.iter().find(|rule| {
            !claimed.contains(rule.id.as_str())
                && !deleted.contains(&rule.id)
                && canonical(kind, &rule.body) == wanted_form
        });
        let actions = read_actions(&item.rule).unwrap_or_default();
        let forward = forward_of(&actions).map(|(to, _)| to.trim().to_ascii_lowercase());
        let had_forward_record = link.forward_to.is_some();
        if let Some(forward) = &forward {
            let same = link.forward_to.as_deref() == Some(forward.as_str())
                && link.forward_trigger_type.as_deref() == Some(item.rule.trigger_type.as_str())
                && link.forward_trigger_config.as_deref()
                    == Some(item.rule.trigger_config.as_str());
            if !same {
                link.forward_to = Some(forward.clone());
                link.forward_trigger_type = Some(item.rule.trigger_type.clone());
                link.forward_trigger_config = Some(item.rule.trigger_config.clone());
                link.forward_since = Some(chrono::Utc::now().to_rfc3339());
            }
        }
        if let Some(found) = adoptable {
            link.remote_id = Some(found.id.clone());
            link.fingerprint = item.fingerprint.clone();
            link.last_error = None;
            store::save_link(pool, &link).await.map_err(db)?;
            links.insert(item.rule.id.clone(), link);
            continue;
        }
        let mut body = item.body.clone();
        if kind == ApiKind::Graph {
            body["sequence"] = Value::from(next_sequence);
            next_sequence += 1;
        }
        // Before the request: from here on the provider may run the forward.
        link.fingerprint.clear();
        link.last_error = None;
        store::save_link(pool, &link).await.map_err(db)?;
        match api.create(&body).await {
            Ok(remote_id) if super::safe_id(&remote_id) => {
                link.remote_id = Some(remote_id);
                link.fingerprint = item.fingerprint.clone();
                store::save_link(pool, &link).await.map_err(db)?;
            }
            Ok(_) => {
                link.last_error = Some(REMOTE_REJECTED.to_string());
                store::save_link(pool, &link).await.map_err(db)?;
            }
            Err(error) if is_scope_missing(&error) => {
                if !had_forward_record {
                    link.clear_forward();
                }
                link.last_error = Some(error_key(&error));
                store::save_link(pool, &link).await.map_err(db)?;
                return settle(pool, &mut state, generation, error).await;
            }
            Err(error) if is_rejected(&error) => {
                // Refused: nothing was created, so no forward runs.
                if !had_forward_record {
                    link.clear_forward();
                }
                link.last_error = Some(error_key(&error));
                store::save_link(pool, &link).await.map_err(db)?;
            }
            Err(error) => {
                link.last_error = Some(error_key(&error));
                store::save_link(pool, &link).await.map_err(db)?;
                return settle(pool, &mut state, generation, error).await;
            }
        }
        links.insert(item.rule.id.clone(), link);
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
    state.last_error = None;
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

/// Where each rule runs, for the badges: the same shape as the Sieve
/// placements, so the two merge ([`crate::server_rules::service::placements`]).
pub fn placements(rules: &[RuleSpec], accounts: &[AccountContext]) -> Vec<RulePlacement> {
    let enabled: Vec<&AccountContext> = accounts.iter().filter(|ctx| ctx.state.enabled).collect();
    rules
        .iter()
        .map(|rule| {
            let in_scope: Vec<&AccountContext> = enabled
                .iter()
                .copied()
                .filter(|ctx| rule.applies_to(&ctx.state.account_id))
                .collect();
            let map_on = |rule: &RuleSpec, ctx: &AccountContext| {
                let forwards: BTreeSet<String> =
                    ctx.state.forward_addresses.iter().cloned().collect();
                map_rule(
                    rule,
                    &ApiTarget {
                        kind: ctx.kind,
                        account_id: &ctx.state.account_id,
                        folders: &ctx.folders,
                        forward_addresses: (ctx.kind == ApiKind::Gmail).then_some(&forwards),
                    },
                )
            };
            let local_reason: Option<LocalReason> =
                in_scope.iter().find_map(|ctx| match map_on(rule, ctx) {
                    Mapped::Local(reason) => Some(reason),
                    Mapped::Remote(_) => None,
                });
            let server_account_ids: Vec<String> = in_scope
                .iter()
                .filter(|ctx| {
                    let Mapped::Remote(body) = map_on(rule, ctx) else {
                        return false;
                    };
                    ctx.links.iter().any(|link| {
                        link.rule_id == rule.id
                            && link.remote_id.is_some()
                            && link.fingerprint == fingerprint(ctx.kind, &body)
                    })
                })
                .map(|ctx| ctx.state.account_id.clone())
                .collect();
            let everywhere = !in_scope.is_empty() && server_account_ids.len() == in_scope.len();
            let pending = local_reason.is_none() && !in_scope.is_empty() && !everywhere;
            let actions = if in_scope.is_empty() {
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
                        let own = in_scope.iter().find_map(|ctx| match map_on(&alone, ctx) {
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
            RulePlacement {
                rule_id: rule.id.clone(),
                server_account_ids,
                local_reason,
                pending,
                actions,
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
