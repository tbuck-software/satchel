//! Satchel rules as Gmail filters (`users.settings.filters`).
//!
//! Gmail applies every filter that matches, in no order, and takes no "stop",
//! and its criteria match words (a sender's name or address on its own terms),
//! `to` includes Bcc and a query searches the whole message. Only a sender
//! given as a full address can be said at all; it never matches exactly as
//! Satchel's substring does, so the person confirms that before choosing it
//! ([`super::matches_on_provider_terms`]). Every other condition keeps the
//! rule local (ADR 0026). A forward goes only to an address verified in
//! Gmail's settings, and Gmail always keeps the message (ADR 0031).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use super::{
    is_address, plain_value, read_actions, read_conditions, ApiTarget, Fact, FolderRef,
    ForeignRule, Mapped,
};
use crate::providers::traits::RemoteRule;
use crate::rules::{RuleAction, KIND_FORWARD, KIND_FORWARD_NO_COPY, KIND_MOVE};
use crate::server_rules::compiler::{LocalReason, RuleSpec};
use crate::sync::errors::SyncResult;

/// Labels a rule never moves mail into: they are places, states or views of
/// Gmail itself.
const NOT_A_TARGET: [&str; 7] = [
    "INBOX",
    "SENT",
    "DRAFT",
    "UNREAD",
    "STARRED",
    "CHAT",
    "IMPORTANT",
];

/// A search term for `field`, quoted when the value would be read as more
/// than one word or as an operator.
fn term(field: Option<&str>, value: &str) -> String {
    let quote = value.chars().any(char::is_whitespace)
        || value.starts_with('-')
        || matches!(value, "OR" | "AND" | "AROUND")
        || value.contains(['(', ')', '{', '}', ':']);
    let value = if quote {
        format!("\"{value}\"")
    } else {
        value.to_string()
    };
    match field {
        Some(field) => format!("{field}:{value}"),
        None => value,
    }
}

pub(super) fn map_rule(rule: &RuleSpec, target: &ApiTarget<'_>) -> Mapped {
    let conditions = match read_conditions(rule) {
        Ok(conditions) => conditions,
        Err(reason) => return Mapped::Local(reason),
    };
    let actions = match read_actions(rule) {
        Ok(actions) => actions,
        Err(reason) => return Mapped::Local(reason),
    };
    for value in [
        &conditions.from,
        &conditions.to,
        &conditions.subject,
        &conditions.body,
    ]
    .into_iter()
    .flatten()
    {
        if !plain_value(value) {
            return Mapped::Local(LocalReason::Condition("characters".into()));
        }
    }
    if conditions.to.is_some() {
        return Mapped::Local(LocalReason::Condition("recipient".into()));
    }
    if conditions.body.is_some() {
        return Mapped::Local(LocalReason::Condition("body".into()));
    }
    let Some(from) = conditions.from.as_deref().filter(|from| is_address(from)) else {
        return Mapped::Local(LocalReason::Condition("substring".into()));
    };
    if conditions.subject.is_some() {
        return Mapped::Local(LocalReason::Condition("substring".into()));
    }
    let mut add: BTreeSet<String> = BTreeSet::new();
    let mut remove: BTreeSet<String> = BTreeSet::new();
    let mut forward = None;
    for action in &actions {
        match action {
            RuleAction::MarkRead => {
                remove.insert("UNREAD".into());
            }
            RuleAction::Star => {
                add.insert("STARRED".into());
            }
            RuleAction::MoveToFolder(id) => {
                let Some(folder) = target.folders.get(id) else {
                    return Mapped::Local(LocalReason::Folder);
                };
                if NOT_A_TARGET.contains(&folder.remote_id.as_str())
                    || folder.remote_id.starts_with("CATEGORY_")
                    || folder.remote_id.is_empty()
                {
                    return Mapped::Local(LocalReason::Folder);
                }
                // Archive is "not in the Inbox", never a label Gmail accepts.
                if !folder.remote_id.eq_ignore_ascii_case("ARCHIVE") {
                    add.insert(folder.remote_id.clone());
                }
                remove.insert("INBOX".into());
            }
            RuleAction::Forward {
                to,
                keep_copy: true,
            } => {
                if crate::rules::same_mailbox(to, from) {
                    return Mapped::Local(LocalReason::Condition("forwardLoop".into()));
                }
                if !target.forwarding.contains(&to.to_lowercase()) {
                    return Mapped::Local(LocalReason::Condition("forwardUnverified".into()));
                }
                forward = Some(to.clone());
            }
            RuleAction::Forward {
                keep_copy: false, ..
            } => return Mapped::Local(LocalReason::Action(KIND_FORWARD_NO_COPY.into())),
            other => return Mapped::Local(LocalReason::Action(other.kind().to_string())),
        }
    }
    let mut action = Map::new();
    if !add.is_empty() {
        action.insert("addLabelIds".into(), json!(add));
    }
    if !remove.is_empty() {
        action.insert("removeLabelIds".into(), json!(remove));
    }
    if let Some(to) = forward {
        action.insert("forward".into(), json!(to));
    }
    Mapped::Remote(json!({ "criteria": { "from": term(None, from) }, "action": action }))
}

/// The verified addresses in an answer of `settings/forwardingAddresses`,
/// lower-cased: the only ones a filter may forward to.
pub fn parse_forwarding_addresses(body: &str) -> SyncResult<Vec<String>> {
    let value: Value = serde_json::from_str(body)
        .map_err(|err| format!("gmail forwarding addresses parse failed: {err}"))?;
    // Gmail leaves the list out when there are none.
    let addresses = match &value["forwardingAddresses"] {
        Value::Null if value.is_object() => return Ok(Vec::new()),
        Value::Array(addresses) => addresses,
        _ => {
            return Err("gmail forwarding addresses parse failed: no list"
                .to_string()
                .into())
        }
    };
    Ok(addresses
        .iter()
        .filter(|entry| entry["verificationStatus"].as_str() == Some("accepted"))
        .filter_map(|entry| entry["forwardingEmail"].as_str())
        .map(str::to_lowercase)
        .collect())
}

/// Everything a filter does, normalized: every criterion and action it
/// holds (so a filter edited on the provider differs), label lists sorted, and
/// the `false`/`0`/empty values Gmail fills in for what was not asked left out.
pub(super) fn canonical(body: &Value) -> Value {
    let clean = |value: &Value| -> Value {
        let mut out = Map::new();
        for (key, value) in value.as_object().into_iter().flatten() {
            let empty = value.is_null()
                || value == &Value::Bool(false)
                || value.as_i64() == Some(0)
                || value.as_str().is_some_and(str::is_empty)
                || value.as_array().is_some_and(Vec::is_empty);
            if empty || (key == "sizeComparison" && value.as_str() == Some("unspecified")) {
                continue;
            }
            let value = match value {
                Value::Array(items) => {
                    let mut items: Vec<Value> = items.clone();
                    items.sort_by_key(Value::to_string);
                    items.dedup();
                    Value::Array(items)
                }
                Value::String(to) if key == "forward" => Value::String(to.to_lowercase()),
                other => other.clone(),
            };
            out.insert(key.clone(), value);
        }
        Value::Object(out)
    };
    json!({ "criteria": clean(&body["criteria"]), "action": clean(&body["action"]) })
}

pub fn parse_filters(body: &str) -> SyncResult<Vec<RemoteRule>> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| format!("gmail filters parse failed: {err}"))?;
    // Gmail leaves `filter` out when there are none; any other shape is not a list.
    let filters = match &value["filter"] {
        Value::Null if value.is_object() => return Ok(Vec::new()),
        Value::Array(filters) => filters,
        _ => {
            return Err("gmail filters parse failed: no filter list"
                .to_string()
                .into())
        }
    };
    let mut rules = Vec::new();
    for filter in filters {
        let Some(id) = filter["id"].as_str().filter(|id| !id.is_empty()) else {
            return Err("gmail filters parse failed: a filter has no id"
                .to_string()
                .into());
        };
        rules.push(RemoteRule {
            id: id.to_string(),
            body: filter.clone(),
            etag: None,
        });
    }
    Ok(rules)
}

fn label_fact(id: &str, folders: &BTreeMap<String, FolderRef>) -> String {
    folders
        .values()
        .find(|folder| folder.remote_id == id)
        .map(|folder| folder.name.clone())
        .unwrap_or_else(|| id.to_string())
}

pub(super) fn describe(
    id: &str,
    body: &Value,
    folders: &BTreeMap<String, FolderRef>,
) -> ForeignRule {
    let mut conditions = Vec::new();
    let criteria = &body["criteria"];
    for (key, kind) in [("from", "from"), ("to", "to"), ("subject", "subject")] {
        if let Some(value) = criteria[key].as_str().filter(|value| !value.is_empty()) {
            conditions.push(Fact::new(kind, Some(value.to_string()), true));
        }
    }
    for (key, kind) in [("query", "query"), ("negatedQuery", "negatedQuery")] {
        if let Some(value) = criteria[key].as_str().filter(|value| !value.is_empty()) {
            conditions.push(Fact::new(kind, Some(value.to_string()), false));
        }
    }
    if criteria["hasAttachment"].as_bool() == Some(true) {
        conditions.push(Fact::new("hasAttachment", None, false));
    }
    if criteria["excludeChats"].as_bool() == Some(true) {
        conditions.push(Fact::new("excludeChats", None, false));
    }
    if criteria["size"].as_i64().unwrap_or(0) > 0 {
        conditions.push(Fact::new("size", Some(criteria["size"].to_string()), false));
    }
    let mut actions = Vec::new();
    let labels = |key: &str| -> Vec<String> {
        body["action"][key]
            .as_array()
            .map(|labels| {
                labels
                    .iter()
                    .filter_map(|label| label.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let leaves_inbox = labels("removeLabelIds")
        .iter()
        .any(|label| label == "INBOX");
    let mut moved = false;
    for label in labels("addLabelIds") {
        actions.push(match label.as_str() {
            "STARRED" => Fact::new("star", None, true),
            "TRASH" => Fact::new("delete", None, false),
            "SPAM" => Fact::new("spam", None, false),
            "IMPORTANT" => Fact::new("important", None, false),
            _ if label.starts_with("CATEGORY_") => Fact::new("category", Some(label), false),
            _ => {
                // Satchel files mail out of the Inbox: a label alone is not that.
                moved = leaves_inbox;
                let kind = if leaves_inbox { KIND_MOVE } else { "label" };
                Fact::new(kind, Some(label_fact(&label, folders)), leaves_inbox)
            }
        });
    }
    for label in labels("removeLabelIds") {
        actions.push(match label.as_str() {
            "UNREAD" => Fact::new("markRead", None, true),
            "INBOX" if moved => continue,
            // "Archive" is a folder of the account: a move there says the same.
            "INBOX" => Fact::new(
                "archive",
                None,
                folders
                    .values()
                    .any(|folder| folder.remote_id.eq_ignore_ascii_case("ARCHIVE")),
            ),
            "SPAM" => Fact::new("neverSpam", None, false),
            "IMPORTANT" => Fact::new("notImportant", None, false),
            _ => Fact::new("removeLabel", Some(label), false),
        });
    }
    if let Some(to) = body["action"]["forward"].as_str() {
        actions.push(Fact::new(KIND_FORWARD, Some(to.to_string()), true));
    }
    ForeignRule {
        remote_id: id.to_string(),
        name: None,
        enabled: true,
        conditions,
        actions,
    }
}
