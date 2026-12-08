//! Server-side rules on API accounts: Gmail filters and Outlook inbox rules
//! (ADR 0025).
//!
//! Satchel's rules map onto the provider's own rule model where it says the
//! same thing; a rule with anything the provider cannot express stays local
//! whole and says why ([`LocalReason`]). What the provider holds besides
//! Satchel's copies is listed read-only ([`ForeignRule`]) and never touched.
//! Every change goes out through the sync queue ([`sync`]), never inline.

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
    /// Lower-cased verified forwarding addresses; `None` when the provider
    /// does not limit forwarding (Outlook).
    pub forward_addresses: Option<&'a BTreeSet<String>>,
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

/// Map `rule` onto the provider named by `target`.
pub fn map_rule(rule: &RuleSpec, target: &ApiTarget<'_>) -> Mapped {
    match target.kind {
        ApiKind::Gmail => gmail::map_rule(rule, target),
        ApiKind::Graph => graph::map_rule(rule, target),
    }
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

/// The one forward of a rule, if it has one.
pub(crate) fn forward_of(actions: &[RuleAction]) -> Option<(&str, bool)> {
    actions.iter().find_map(|action| match action {
        RuleAction::Forward { to, keep_copy } => Some((to.as_str(), *keep_copy)),
        _ => None,
    })
}

#[cfg(test)]
mod tests;
