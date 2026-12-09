//! Server-side rules on API accounts: Gmail filters and Outlook inbox rules
//! (ADR 0026).
//!
//! Satchel's rules map onto the provider's own rule model where it says the
//! same thing; a rule with anything the provider cannot express stays local
//! whole and says why ([`LocalReason`]). What the provider holds besides
//! Satchel's copies is listed read-only ([`ForeignRule`]) and never touched.
//! Every change goes out through the sync queue ([`sync`]), never inline.
//! A rule runs on the server only when the person chose that for it, and its
//! forward only once they confirmed that too (ADR 0031). A foreign rule is
//! never taken over: no provider shape says exactly what a Satchel rule does.

pub mod gmail;
pub mod graph;
pub mod store;
pub mod sync;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::compiler::{LocalReason, RuleSpec};
use crate::rules::RuleAction;
use crate::sync::errors::SyncError;

/// Which provider's rule model a rule is mapped onto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKind {
    Gmail,
    Graph,
}

impl ApiKind {
    pub fn for_provider(provider: &str) -> Option<Self> {
        match provider.to_ascii_lowercase().as_str() {
            "gmail" => Some(Self::Gmail),
            "outlook" => Some(Self::Graph),
            _ => None,
        }
    }
}

/// A folder of the account: what a rule's move names, as the provider knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRef {
    pub remote_id: String,
    pub folder_type: String,
    pub name: String,
}

/// What the mapping needs to know about the account.
pub struct ApiTarget<'a> {
    pub kind: ApiKind,
    pub account_id: &'a str,
    /// Local folder id -> folder.
    pub folders: &'a BTreeMap<String, FolderRef>,
    /// Gmail's verified forwarding addresses, lower-cased.
    pub forwarding: &'a BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Mapped {
    /// The provider's JSON for the rule.
    Remote(Value),
    Local(LocalReason),
}

/// The match conditions of a rule, read once for both providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Conditions {
    pub from: Option<String>,
    pub to: Option<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub any: bool,
}

impl Conditions {
    pub fn count(&self) -> usize {
        [&self.from, &self.to, &self.subject, &self.body]
            .iter()
            .filter(|value| value.is_some())
            .count()
    }
}

pub(crate) fn read_conditions(rule: &RuleSpec) -> Result<Conditions, LocalReason> {
    if rule.trigger_type != "on_receive" {
        return Err(LocalReason::Trigger);
    }
    let config: Value =
        serde_json::from_str(&rule.trigger_config).map_err(|_| LocalReason::Invalid)?;
    let object = config.as_object().ok_or(LocalReason::Invalid)?;
    let mut conditions = Conditions {
        from: None,
        to: None,
        subject: None,
        body: None,
        any: false,
    };
    for (key, value) in object {
        let text = || {
            value
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_string)
        };
        match key.as_str() {
            "from_contains" => conditions.from = text(),
            "to_contains" => conditions.to = text(),
            "subject_contains" => conditions.subject = text(),
            "body_contains" => conditions.body = text(),
            "match" => conditions.any = value.as_str() == Some("any"),
            other => return Err(LocalReason::Condition(other.to_string())),
        }
    }
    if conditions.count() == 0 {
        return Err(LocalReason::Invalid);
    }
    Ok(conditions)
}

pub(crate) fn read_actions(rule: &RuleSpec) -> Result<Vec<RuleAction>, LocalReason> {
    let stored: Vec<String> =
        serde_json::from_str(&rule.actions).map_err(|_| LocalReason::Invalid)?;
    let mut actions = Vec::new();
    for action in stored
        .iter()
        .filter(|action| !crate::rules::is_removed_action(action))
    {
        actions.push(RuleAction::parse(action).ok_or(LocalReason::Invalid)?);
    }
    if actions.is_empty() {
        return Err(LocalReason::Invalid);
    }
    Ok(actions)
}

/// Whether a condition value can be handed over as it is. Quotes, backslashes
/// and control characters have no faithful form in either provider's syntax.
pub(crate) fn plain_value(value: &str) -> bool {
    !value
        .chars()
        .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
}

/// Map `rule` onto the provider named by `target`. A forward runs there only
/// for a rule of that one account: the confirmation names no account, and an
/// account added later must not start forwarding by itself.
pub fn map_rule(rule: &RuleSpec, target: &ApiTarget<'_>) -> Mapped {
    let mapped = match target.kind {
        ApiKind::Gmail => gmail::map_rule(rule, target),
        ApiKind::Graph => graph::map_rule(rule, target),
    };
    let forwards = || {
        read_actions(rule).is_ok_and(|actions| {
            actions
                .iter()
                .any(|action| matches!(action, RuleAction::Forward { .. }))
        })
    };
    if matches!(mapped, Mapped::Remote(_)) && rule.account_id.is_none() && forwards() {
        return Mapped::Local(LocalReason::Condition("forwardAllAccounts".into()));
    }
    mapped
}

/// Whether the provider would run `rule` on its own matching terms: Gmail's
/// `from` matches a sender's name or address by words, never the way Satchel's
/// substring match does, so other mail can match there. Shown to the person
/// before they choose it, and on the rule afterwards.
pub fn matches_on_provider_terms(rule: &RuleSpec, target: &ApiTarget<'_>) -> bool {
    target.kind == ApiKind::Gmail && matches!(map_rule(rule, target), Mapped::Remote(_))
}

/// A condition or action of a server rule, as shown in the list of rules
/// Satchel did not create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact {
    /// A stable name the UI translates (`from`, `subject`, `archive`, …).
    pub kind: String,
    pub value: Option<String>,
    /// Whether a Satchel rule can say the same.
    pub mappable: bool,
}

impl Fact {
    pub fn new(kind: &str, value: Option<String>, mappable: bool) -> Self {
        Self {
            kind: kind.to_string(),
            value,
            mappable,
        }
    }
}

/// A rule the server holds that Satchel did not create.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForeignRule {
    pub remote_id: String,
    pub name: Option<String>,
    pub enabled: bool,
    pub conditions: Vec<Fact>,
    pub actions: Vec<Fact>,
}

impl ForeignRule {
    /// Whether every part of it could be a Satchel rule.
    pub fn fully_mappable(&self) -> bool {
        self.conditions
            .iter()
            .chain(&self.actions)
            .all(|fact| fact.mappable)
    }
}

/// Describe a provider rule's JSON for the list of foreign rules.
pub fn describe(
    kind: ApiKind,
    id: &str,
    body: &Value,
    folders: &BTreeMap<String, FolderRef>,
) -> ForeignRule {
    match kind {
        ApiKind::Gmail => gmail::describe(id, body, folders),
        ApiKind::Graph => graph::describe(id, body, folders),
    }
}

/// The part of a provider rule that says what it does, normalized so Satchel's
/// request and the provider's answer compare equal.
pub fn canonical(kind: ApiKind, body: &Value) -> Value {
    match kind {
        ApiKind::Gmail => gmail::canonical(body),
        ApiKind::Graph => graph::canonical(body),
    }
}

/// Message key for a failed rule request. The sync records it; nothing here
/// writes a sentence.
pub const SCOPE_MISSING: &str = "backend.errors.serverRules.scopeMissing";
pub const REMOTE_REJECTED: &str = "backend.errors.serverRules.remoteRejected";
/// A rule changed on the provider between looking at it and deleting it.
pub const REMOTE_CHANGED: &str = "backend.errors.serverRules.changed";
/// Gmail would not take a filter that forwards.
pub const FORWARD_REFUSED: &str = "backend.errors.serverRules.forwardRefused";
/// A forward to the same address may still run at the provider.
pub const FORWARD_HELD: &str = "backend.errors.serverRules.forwardHeld";

/// Classify a rule API answer: a missing permission and a rejected rule are
/// settled by the person, so they are permanent and carry their key; the rest
/// follows the usual retry rules.
pub fn failure(provider: &str, action: &str, status: u16, body: &str) -> SyncError {
    let limited = status == 429
        || body.contains("rateLimitExceeded")
        || body.contains("userRateLimitExceeded");
    if status == 403 && !limited {
        let lower = body.to_ascii_lowercase();
        let scope = lower.contains("insufficient")
            || lower.contains("accessdenied")
            || lower.contains("access_denied")
            || lower.contains("scope");
        return SyncError::Permanent(
            if scope {
                SCOPE_MISSING
            } else {
                REMOTE_REJECTED
            }
            .into(),
        );
    }
    if matches!(status, 400 | 409 | 422) {
        return SyncError::Permanent(REMOTE_REJECTED.into());
    }
    crate::sync::errors::http_failure(provider, action, status, body)
}

/// A client for creating rules: it follows no redirect. A redirected POST can
/// land elsewhere and create the rule there, so what the final answer says
/// would not describe what the first request did.
pub fn create_client() -> reqwest::Client {
    crate::utils::http::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("HTTP client initialization failed")
}

/// Whether the rule may exist after the provider answered its create with
/// `status`. A redirect or anything unrecognised says nothing about it; a 409
/// or a 429 is a direct answer that nothing was created, and the create comes
/// back after a backoff (the provider's `Retry-After` for a 429).
pub fn create_answer(
    provider: &str,
    action: &str,
    status: u16,
    retry_after: Option<&str>,
    body: &str,
) -> crate::providers::traits::RuleCreateError {
    use crate::providers::traits::RuleCreateError;
    match status {
        300..=399 => RuleCreateError::maybe_created(SyncError::Transient(format!(
            "{provider} {action} was redirected (status {status})"
        ))),
        409 => RuleCreateError::not_created(SyncError::Transient(format!(
            "{provider} {action} conflicted (status 409), trying again later"
        ))),
        429 => RuleCreateError::not_created(SyncError::rate_limited(
            format!("{provider} {action} failed with status 429: {body}"),
            retry_after
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(std::time::Duration::from_secs),
        )),
        _ => RuleCreateError::answered(status, failure(provider, action, status, body)),
    }
}

/// The Gmail request helper turns a 403 into an error before the caller sees
/// the answer; read it again as a missing permission.
pub fn reclassify(error: SyncError) -> SyncError {
    match &error {
        SyncError::Permanent(text) if text.contains("failed with status 403:") => {
            failure("gmail", "rules", 403, text)
        }
        _ => error,
    }
}

/// The key a stored provider failure gets in the UI.
pub fn error_key(error: &SyncError) -> String {
    let text = error.to_string();
    if text.starts_with("backend.errors.") {
        text
    } else if error.is_rate_limited() {
        "backend.errors.queueRateLimited".to_string()
    } else {
        "backend.errors.serverRules.syncFailed".to_string()
    }
}

/// Ids the providers hand out are used in URLs; anything else is not one.
pub(crate) fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '=' | '.' | '~'))
}

/// A full address: the one shape of a sender value both providers match the
/// way Satchel does (the stored address), rather than as words or display
/// names.
pub(crate) fn is_address(value: &str) -> bool {
    let mut parts = value.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(local), Some(domain), None) => {
            !local.is_empty()
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
                && !value.chars().any(char::is_whitespace)
        }
        _ => false,
    }
}

/// Whether one message can match both rules. Only two sender values that no
/// single address can contain together are known to be disjoint: a substring
/// match in a subject, body or recipient list can always hit both.
pub(crate) fn may_overlap(a: &RuleSpec, b: &RuleSpec) -> bool {
    let (Ok(a), Ok(b)) = (read_conditions(a), read_conditions(b)) else {
        return true;
    };
    if (a.any && a.count() > 1) || (b.any && b.count() > 1) {
        return true;
    }
    let (Some(x), Some(y)) = (&a.from, &b.from) else {
        return true;
    };
    let (x, y) = (x.to_lowercase(), y.to_lowercase());
    let (Some((lx, dx)), Some((ly, dy))) = (x.split_once('@'), y.split_once('@')) else {
        return true;
    };
    if dx.contains('@') || dy.contains('@') {
        return true;
    }
    let local = lx.ends_with(ly) || ly.ends_with(lx);
    let domain = dx.starts_with(dy) || dy.starts_with(dx);
    local && domain
}

fn moves(rule: &RuleSpec) -> bool {
    serde_json::from_str::<Vec<String>>(&rule.actions)
        .unwrap_or_default()
        .iter()
        .any(|action| matches!(RuleAction::parse(action), Some(RuleAction::MoveToFolder(_))))
}

fn only_moves(rule: &RuleSpec) -> bool {
    read_actions(rule)
        .is_ok_and(|actions| matches!(actions.as_slice(), [RuleAction::MoveToFolder(_)]))
}

/// The rules of one account in local priority order, with whether the person
/// chose to run each on the server. Returns the mapping of the chosen ones,
/// in order, after the provider-wide effects of Satchel's first-match move:
/// a lower rule that moves while a higher one may too stays local unless the
/// provider can express the order (Outlook: `stopProcessingRules`, for rules
/// that do nothing but move). Gmail has no order, so such a rule stays local.
pub fn plan(rules: &[(&RuleSpec, bool)], target: &ApiTarget<'_>) -> Vec<(String, Mapped)> {
    let count = rules.len();
    let mut mapped: Vec<Mapped> = rules
        .iter()
        .map(|(rule, _)| map_rule(rule, target))
        .collect();
    let moving: Vec<bool> = rules.iter().map(|(rule, _)| moves(rule)).collect();
    let mut run = vec![false; count];
    let mut stop = vec![false; count];
    for j in 0..count {
        if !rules[j].1 || matches!(mapped[j], Mapped::Local(_)) {
            continue;
        }
        if moving[j] {
            let higher: Vec<usize> = (0..j)
                .filter(|&i| moving[i] && may_overlap(rules[i].0, rules[j].0))
                .collect();
            if !higher.is_empty() {
                let expressible = target.kind == ApiKind::Graph
                    && only_moves(rules[j].0)
                    && higher.iter().all(|&i| run[i]);
                if !expressible {
                    mapped[j] = Mapped::Local(LocalReason::Condition("overlap".into()));
                    continue;
                }
                for &i in &higher {
                    stop[i] = true;
                }
            }
        }
        run[j] = true;
    }
    if target.kind == ApiKind::Graph {
        for j in 0..count {
            if run[j]
                && !moving[j]
                && (0..j).any(|i| stop[i] && run[i] && may_overlap(rules[i].0, rules[j].0))
            {
                mapped[j] = Mapped::Local(LocalReason::Condition("overlap".into()));
                run[j] = false;
            }
        }
        for i in 0..count {
            if run[i] && stop[i] {
                if let Mapped::Remote(body) = &mut mapped[i] {
                    body["actions"]["stopProcessingRules"] = Value::Bool(true);
                }
            }
        }
    }
    rules
        .iter()
        .zip(mapped)
        .filter(|((_, chosen), _)| *chosen)
        .map(|((rule, _), mapped)| (rule.id.clone(), mapped))
        .collect()
}

#[cfg(test)]
mod tests;
