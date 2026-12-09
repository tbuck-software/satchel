//! Satchel rules as Outlook inbox rules (`mailFolders/inbox/messageRules`).
//!
//! All conditions of one Outlook rule must hold, so a rule that matches on
//! *any* of several conditions stays local: splitting it into one rule each
//! would run its move once per matching condition. Sender and recipient
//! values must hold an `@`: Outlook also matches display names there, Satchel
//! the address only. Body text matching differs too. A forward is `forwardTo`,
//! with exceptions that stand in for Satchel's loop guard (ADR 0031).
//! `redirectTo` keeps the message in the mailbox as well, so forwarding
//! without a copy stays local.

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::{
    plain_value, read_actions, read_conditions, ApiTarget, Fact, FolderRef, ForeignRule, Mapped,
};
use crate::providers::traits::RemoteRule;
use crate::rules::{RuleAction, KIND_FORWARD, KIND_MOVE};
use crate::server_rules::compiler::{LocalReason, RuleSpec};
use crate::sync::errors::SyncResult;

/// Prefix of the display name of every rule Satchel creates.
pub const NAME_PREFIX: &str = "Satchel: ";
const NAME_MAX_CHARS: usize = 100;
const TAG_CHARS: usize = 8;
/// Recipient lists: Outlook adds display names, only the address counts.
const RECIPIENT_ACTIONS: [&str; 3] = ["forwardTo", "redirectTo", "forwardAsAttachmentTo"];

/// A display name with a tag no other create carries, so a rule that turns up
/// after a lost answer proves which request made it.
pub fn tagged_name(name: &str) -> String {
    let tag: String = uuid::Uuid::new_v4()
        .simple()
        .to_string()
        .chars()
        .take(TAG_CHARS)
        .collect();
    format!("{name} [{tag}]")
}

/// The display name without the attempt tag of [`tagged_name`].
pub fn untagged_name(name: &str) -> &str {
    if !name.starts_with(NAME_PREFIX) {
        return name;
    }
    name.strip_suffix(']')
        .and_then(|rest| rest.rsplit_once(" ["))
        .filter(|(_, tag)| tag.len() == TAG_CHARS && tag.chars().all(|ch| ch.is_ascii_hexdigit()))
        .map_or(name, |(name, _)| name)
}

/// What keeps a forwarding rule from feeding a loop: the closest Outlook can
/// say to `forward_loop_guard`.
pub(super) fn forward_guard(to: &str) -> Value {
    json!({
        "isAutomaticReply": true,
        "isAutomaticForward": true,
        "isNonDeliveryReport": true,
        "headerContains": ["List-Id:", "List-Unsubscribe:", "Precedence: bulk", "Auto-Submitted: auto-"],
        "senderContains": [to],
    })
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
    if conditions.any && conditions.count() > 1 {
        return Mapped::Local(LocalReason::Condition("any".into()));
    }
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
    if conditions.body.is_some() {
        return Mapped::Local(LocalReason::Condition("body".into()));
    }
    if [&conditions.from, &conditions.to]
        .into_iter()
        .flatten()
        .any(|value| !value.contains('@'))
    {
        return Mapped::Local(LocalReason::Condition("substring".into()));
    }
    let mut condition = Map::new();
    for (key, value) in [
        ("senderContains", &conditions.from),
        ("recipientContains", &conditions.to),
        ("subjectContains", &conditions.subject),
    ] {
        if let Some(value) = value {
            condition.insert(key.into(), json!([value]));
        }
    }
    let mut action = Map::new();
    let mut exceptions = None;
    for item in &actions {
        match item {
            RuleAction::MarkRead => {
                action.insert("markAsRead".into(), Value::Bool(true));
            }
            RuleAction::MoveToFolder(id) => {
                let Some(folder) = target.folders.get(id).filter(|f| {
                    !f.remote_id.is_empty()
                        && !matches!(f.folder_type.as_str(), "inbox" | "sent" | "drafts")
                }) else {
                    return Mapped::Local(LocalReason::Folder);
                };
                action.insert(
                    "moveToFolder".into(),
                    Value::String(folder.remote_id.clone()),
                );
            }
            RuleAction::Forward {
                to,
                keep_copy: true,
            } => {
                if conditions
                    .from
                    .as_deref()
                    .is_some_and(|from| crate::rules::same_mailbox(to, from))
                {
                    return Mapped::Local(LocalReason::Condition("forwardLoop".into()));
                }
                action.insert(
                    "forwardTo".into(),
                    json!([{ "emailAddress": { "address": to } }]),
                );
                exceptions = Some(forward_guard(to));
            }
            other => return Mapped::Local(LocalReason::Action(other.kind().to_string())),
        }
    }
    let name: String = rule.name.chars().take(NAME_MAX_CHARS).collect();
    let mut body = json!({
        "displayName": format!("{NAME_PREFIX}{name}"),
        "isEnabled": true,
        "conditions": condition,
        "actions": action,
    });
    if let Some(exceptions) = exceptions {
        body["exceptions"] = exceptions;
    }
    Mapped::Remote(body)
}

/// Everything a rule does, normalized: every condition, exception and action
/// it holds, whether it is on, and whether Outlook flags it as broken, so a
/// rule edited, switched off or broken on the provider differs. Arrays are
/// sorted; empty and `false` values Outlook fills in are left out. The
/// sequence is not part of it: [`super::sync`] checks the order.
pub(super) fn canonical(body: &Value) -> Value {
    fn clean(value: &Value) -> Value {
        let mut out = Map::new();
        for (key, value) in value.as_object().into_iter().flatten() {
            let empty = value.is_null()
                || value == &Value::Bool(false)
                || value.as_array().is_some_and(Vec::is_empty)
                || value.as_object().is_some_and(Map::is_empty);
            if empty {
                continue;
            }
            let value = match value {
                Value::Array(items) if RECIPIENT_ACTIONS.contains(&key.as_str()) => {
                    let mut items: Vec<Value> = items
                        .iter()
                        .map(|item| {
                            let address = item["emailAddress"]["address"].as_str();
                            Value::String(address.unwrap_or_default().to_lowercase())
                        })
                        .collect();
                    items.sort_by_key(Value::to_string);
                    Value::Array(items)
                }
                Value::Array(items) => {
                    let mut items: Vec<Value> = items
                        .iter()
                        .map(|item| match item {
                            Value::String(text) => Value::String(text.to_lowercase()),
                            other => lower_addresses(other),
                        })
                        .collect();
                    items.sort_by_key(Value::to_string);
                    Value::Array(items)
                }
                Value::Object(_) => clean(value),
                other => other.clone(),
            };
            out.insert(key.clone(), value);
        }
        Value::Object(out)
    }
    fn lower_addresses(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, value)| (key.clone(), lower_addresses(value)))
                    .collect(),
            ),
            Value::String(text) => Value::String(text.to_lowercase()),
            other => other.clone(),
        }
    }
    json!({
        "displayName": untagged_name(body["displayName"].as_str().unwrap_or_default()),
        "isEnabled": body["isEnabled"].as_bool().unwrap_or(true),
        "hasError": body["hasError"].as_bool().unwrap_or(false),
        "conditions": clean(&body["conditions"]),
        "exceptions": clean(&body["exceptions"]),
        "actions": clean(&body["actions"]),
    })
}

/// Read one page of rules into `rules`; returns the next page's URL. A page
/// without a `value` list, or with a rule without an id, is refused: an
/// empty reading would pass for "no rules there".
pub fn parse_rules(body: &str, rules: &mut Vec<RemoteRule>) -> SyncResult<Option<String>> {
    let value: Value =
        serde_json::from_str(body).map_err(|err| format!("outlook rules parse failed: {err}"))?;
    let Some(page) = value["value"].as_array() else {
        return Err("outlook rules parse failed: the page has no value list"
            .to_string()
            .into());
    };
    for rule in page {
        let Some(id) = rule["id"].as_str().filter(|id| !id.is_empty()) else {
            return Err("outlook rules parse failed: a rule has no id"
                .to_string()
                .into());
        };
        rules.push(RemoteRule {
            id: id.to_string(),
            body: rule.clone(),
            etag: rule["@odata.etag"].as_str().map(str::to_string),
        });
    }
    match &value["@odata.nextLink"] {
        Value::Null => Ok(None),
        Value::String(link) => Ok(Some(link.clone())),
        _ => Err("outlook rules parse failed: nextLink is not a string"
            .to_string()
            .into()),
    }
}

/// The highest `sequence` among the rules, so new ones run after them.
pub fn max_sequence(rules: &[RemoteRule]) -> i64 {
    rules
        .iter()
        .filter_map(|rule| rule.body["sequence"].as_i64())
        .max()
        .unwrap_or(0)
}

fn folder_name(id: &str, folders: &BTreeMap<String, FolderRef>) -> String {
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
    let mut actions = Vec::new();
    for (key, value) in body["conditions"].as_object().into_iter().flatten() {
        let first = || {
            value
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|text| !text.is_empty())
        };
        let known = match key.as_str() {
            "senderContains" => Some("from"),
            "recipientContains" => Some("to"),
            "subjectContains" => Some("subject"),
            "bodyContains" => Some("body"),
            _ => None,
        };
        match (known, value) {
            (_, Value::Null) => {}
            (_, Value::Array(items)) if items.is_empty() => {}
            (_, Value::Bool(false)) => {}
            (Some(kind), _) => conditions.push(Fact::new(kind, first(), true)),
            (None, _) => conditions.push(Fact::new(key, first(), false)),
        }
    }
    for (key, value) in body["actions"].as_object().into_iter().flatten() {
        match (key.as_str(), value) {
            (_, Value::Null) | (_, Value::Bool(false)) => {}
            ("markAsRead", Value::Bool(true)) => actions.push(Fact::new("markRead", None, true)),
            ("moveToFolder", Value::String(folder)) => {
                actions.push(Fact::new(
                    KIND_MOVE,
                    Some(folder_name(folder, folders)),
                    true,
                ));
            }
            ("forwardTo" | "redirectTo", value) => {
                let to = recipients(value);
                // Satchel forwards to one address.
                let kind = if key == "forwardTo" {
                    KIND_FORWARD
                } else {
                    "redirect"
                };
                actions.push(Fact::new(kind, Some(to.join(", ")), to.len() == 1));
            }
            ("delete", Value::Bool(true)) => actions.push(Fact::new("delete", None, false)),
            (other, value) => {
                actions.push(Fact::new(other, value.as_str().map(str::to_string), false))
            }
        }
    }
    // Conditions that only narrow a rule down change what it means. The loop
    // guard of a Satchel forward is not one of them.
    if has_exceptions(body) && !guards_its_forward(body) {
        conditions.push(Fact::new("exceptions", None, false));
    }
    ForeignRule {
        remote_id: id.to_string(),
        name: body["displayName"]
            .as_str()
            .map(|name| untagged_name(name).to_string()),
        enabled: body["isEnabled"].as_bool().unwrap_or(true),
        conditions,
        actions,
    }
}

/// The addresses of a recipient list, lower-cased.
pub(super) fn recipients(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["emailAddress"]["address"].as_str())
        .map(str::to_lowercase)
        .collect()
}

/// Whether the rule has an exception that is switched on.
pub(super) fn has_exceptions(body: &Value) -> bool {
    canonical(body)["exceptions"]
        .as_object()
        .is_some_and(|exceptions| !exceptions.is_empty())
}

/// Whether the exceptions are exactly the guard Satchel puts on a forward.
pub(super) fn guards_its_forward(body: &Value) -> bool {
    recipients(&body["actions"]["forwardTo"])
        .first()
        .is_some_and(|to| {
            let guard = canonical(&json!({ "exceptions": forward_guard(to) }));
            canonical(body)["exceptions"] == guard["exceptions"]
        })
}
