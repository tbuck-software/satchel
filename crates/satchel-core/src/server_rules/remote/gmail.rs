//! Satchel rules as Gmail filters (`users.settings.filters`).
//!
//! Gmail applies every filter that matches, in no order, and takes no "stop":
//! a message that matches two rules that each move it gets both labels, where
//! Satchel files it once. Its `from`/`to`/`subject` criteria match words, not
//! parts of words. Both are shown to the person (ADR 0025).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use super::{
    plain_value, read_actions, read_conditions, ApiTarget, Conditions, Fact, FolderRef,
    ForeignRule, Mapped,
};
use crate::providers::traits::RemoteRule;
use crate::rules::{RuleAction, KIND_MOVE};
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

fn criteria(conditions: &Conditions) -> Value {
    let mut criteria = Map::new();
    let fields = [
        ("from", &conditions.from),
        ("to", &conditions.to),
        ("subject", &conditions.subject),
    ];
    if conditions.any && conditions.count() > 1 {
        // One OR group in the query: the criteria fields themselves are ANDed.
        let mut terms: Vec<String> = fields
            .iter()
            .filter_map(|(field, value)| value.as_deref().map(|value| term(Some(field), value)))
            .collect();
        if let Some(body) = &conditions.body {
            terms.push(term(None, body));
        }
        criteria.insert(
            "query".into(),
            Value::String(format!("{{{}}}", terms.join(" "))),
        );
        return Value::Object(criteria);
    }
    for (field, value) in fields {
        if let Some(value) = value {
            criteria.insert(field.into(), Value::String(term(None, value)));
        }
    }
    if let Some(body) = &conditions.body {
        criteria.insert("query".into(), Value::String(term(None, body)));
    }
    Value::Object(criteria)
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
    let mut add: BTreeSet<String> = BTreeSet::new();
    let mut remove: BTreeSet<String> = BTreeSet::new();
    let mut forward: Option<String> = None;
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
                add.insert(folder.remote_id.clone());
                remove.insert("INBOX".into());
            }
            RuleAction::Forward {
                to,
                keep_copy: true,
            } => {
                let known = target
                    .forward_addresses
                    .is_some_and(|known| known.contains(&to.trim().to_ascii_lowercase()));
                if !known {
                    return Mapped::Local(LocalReason::Action("forward_unverified".into()));
                }
                forward = Some(to.trim().to_string());
            }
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
        action.insert("forward".into(), Value::String(to));
    }
    Mapped::Remote(json!({ "criteria": criteria(&conditions), "action": action }))
}

/// Criteria and action with their label lists sorted: what a filter does.
pub(super) fn canonical(body: &Value) -> Value {
    let sorted = |value: &Value| -> Value {
        let mut items: Vec<String> = value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        items.sort();
        items.dedup();
        json!(items)
    };
    let mut action = Map::new();
    for key in ["addLabelIds", "removeLabelIds"] {
        let labels = sorted(&body["action"][key]);
        if labels.as_array().is_some_and(|labels| !labels.is_empty()) {
            action.insert(key.into(), labels);
        }
    }
    if let Some(to) = body["action"]["forward"].as_str() {
        action.insert("forward".into(), Value::String(to.to_ascii_lowercase()));
    }
    let mut criteria = Map::new();
    if let Some(object) = body["criteria"].as_object() {
        for (key, value) in object {
            // Gmail fills in `false` and `0` for what was not asked.
            let empty = value.is_null()
                || value == &Value::Bool(false)
                || value.as_i64() == Some(0)
                || value.as_str().is_some_and(str::is_empty)
                || key == "sizeComparison" && body["criteria"]["size"].as_i64().unwrap_or(0) == 0;
            if !empty {
                criteria.insert(key.clone(), value.clone());
            }
        }
    }
    json!({ "criteria": criteria, "action": action })
}

pub fn parse_filters(body: &str) -> SyncResult<Vec<RemoteRule>> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| format!("gmail filters parse failed: {err}"))?;
    Ok(value["filter"]
        .as_array()
        .map(|filters| {
            filters
                .iter()
                .filter_map(|filter| {
                    Some(RemoteRule {
                        id: filter["id"].as_str()?.to_string(),
                        body: filter.clone(),
                    })
                })
                .collect()
        })
        .unwrap_or_default())
}

pub fn parse_forwarding_addresses(body: &str) -> Vec<String> {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value["forwardingAddresses"].as_array().map(|addresses| {
                addresses
                    .iter()
                    .filter(|address| address["verificationStatus"].as_str() == Some("accepted"))
                    .filter_map(|address| address["forwardingEmail"].as_str())
                    .map(|address| address.trim().to_ascii_lowercase())
                    .collect()
            })
        })
        .unwrap_or_default()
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
            "INBOX" => Fact::new("archive", None, false),
            "SPAM" => Fact::new("neverSpam", None, false),
            "IMPORTANT" => Fact::new("notImportant", None, false),
            _ => Fact::new("removeLabel", Some(label), false),
        });
    }
    if let Some(to) = body["action"]["forward"].as_str() {
        actions.push(Fact::new("forward", Some(to.to_string()), true));
    }
    ForeignRule {
        remote_id: id.to_string(),
        name: None,
        enabled: true,
        conditions,
        actions,
    }
}
