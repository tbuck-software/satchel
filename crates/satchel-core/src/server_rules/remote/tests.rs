use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use super::*;

fn rule(config: Value, actions: &[&str]) -> RuleSpec {
    RuleSpec {
        id: "r1".into(),
        name: "Invoices".into(),
        trigger_type: "on_receive".into(),
        trigger_config: config.to_string(),
        actions: serde_json::to_string(actions).unwrap(),
        account_id: Some("acc".into()),
    }
}

fn folders() -> BTreeMap<String, FolderRef> {
    let folder = |remote: &str, kind: &str, name: &str| FolderRef {
        remote_id: remote.into(),
        folder_type: kind.into(),
        name: name.into(),
    };
    BTreeMap::from([
        ("f-bills".into(), folder("Label_7", "custom", "Bills")),
        ("f-inbox".into(), folder("INBOX", "inbox", "Inbox")),
        ("f-starred".into(), folder("STARRED", "custom", "Starred")),
    ])
}

fn gmail(rule: &RuleSpec, forwards: &[&str]) -> Mapped {
    let folders = folders();
    let verified: BTreeSet<String> = forwards.iter().map(|a| a.to_string()).collect();
    map_rule(
        rule,
        &ApiTarget {
            kind: ApiKind::Gmail,
            account_id: "acc",
            folders: &folders,
            forward_addresses: Some(&verified),
        },
    )
}

fn graph(rule: &RuleSpec) -> Mapped {
    let folders = folders();
    map_rule(
        rule,
        &ApiTarget {
            kind: ApiKind::Graph,
            account_id: "acc",
            folders: &folders,
            forward_addresses: None,
        },
    )
}

#[test]
fn gmail_maps_conditions_and_the_supported_actions() {
    let spec = rule(
        json!({"from_contains": "billing@shop.test", "subject_contains": "invoice due", "body_contains": "IBAN"}),
        &["mark_read", "star", "move_to_folder:f-bills"],
    );
    assert_eq!(
        gmail(&spec, &[]),
        Mapped::Remote(json!({
            "criteria": {"from": "billing@shop.test", "subject": "\"invoice due\"", "query": "IBAN"},
            "action": {"addLabelIds": ["Label_7", "STARRED"], "removeLabelIds": ["INBOX", "UNREAD"]}
        }))
    );
}

#[test]
fn gmail_matches_any_condition_with_one_or_group() {
    let spec = rule(
        json!({"from_contains": "a@x.test", "to_contains": "me", "match": "any"}),
        &["mark_read"],
    );
    let Mapped::Remote(body) = gmail(&spec, &[]) else {
        panic!("maps")
    };
    assert_eq!(body["criteria"], json!({"query": "{from:a@x.test to:me}"}));
    // One condition is the same either way.
    let single = rule(
        json!({"from_contains": "a@x.test", "match": "any"}),
        &["mark_read"],
    );
    let Mapped::Remote(body) = gmail(&single, &[]) else {
        panic!("maps")
    };
    assert_eq!(body["criteria"], json!({"from": "a@x.test"}));
}

#[test]
fn gmail_forwards_only_to_a_verified_address() {
    let spec = rule(json!({"from_contains": "a"}), &["forward:Me@Home.test"]);
    assert_eq!(
        gmail(&spec, &[]),
        Mapped::Local(LocalReason::Action("forward_unverified".into()))
    );
    let Mapped::Remote(body) = gmail(&spec, &["me@home.test"]) else {
        panic!("maps")
    };
    assert_eq!(body["action"], json!({"forward": "Me@Home.test"}));
    // Without a copy kept there is no filter action for it.
    let no_copy = rule(
        json!({"from_contains": "a"}),
        &["forward_no_copy:me@home.test"],
    );
    assert_eq!(
        gmail(&no_copy, &["me@home.test"]),
        Mapped::Local(LocalReason::Action("forward_no_copy".into()))
    );
}

#[test]
fn what_neither_provider_can_say_keeps_the_rule_local() {
    for action in ["set_state:done", "set_priority:2", "set_category:updates"] {
        let spec = rule(json!({"from_contains": "a"}), &["mark_read", action]);
        let kind = action.split(':').next().unwrap().to_string();
        assert_eq!(
            gmail(&spec, &[]),
            Mapped::Local(LocalReason::Action(kind.clone()))
        );
        assert_eq!(graph(&spec), Mapped::Local(LocalReason::Action(kind)));
    }
    // A folder that is a place of the provider itself.
    let inbox = rule(json!({"from_contains": "a"}), &["move_to_folder:f-inbox"]);
    assert_eq!(gmail(&inbox, &[]), Mapped::Local(LocalReason::Folder));
    let starred = rule(json!({"from_contains": "a"}), &["move_to_folder:f-starred"]);
    assert_eq!(gmail(&starred, &[]), Mapped::Local(LocalReason::Folder));
    let gone = rule(json!({"from_contains": "a"}), &["move_to_folder:missing"]);
    assert_eq!(gmail(&gone, &[]), Mapped::Local(LocalReason::Folder));
    assert_eq!(graph(&gone), Mapped::Local(LocalReason::Folder));
    // Quotes have no faithful form.
    let quoted = rule(json!({"subject_contains": "say \"hi\""}), &["mark_read"]);
    assert_eq!(
        gmail(&quoted, &[]),
        Mapped::Local(LocalReason::Condition("characters".into()))
    );
    // Only receiving mail is a trigger.
    let mut timed = rule(json!({"from_contains": "a"}), &["mark_read"]);
    timed.trigger_type = "on_schedule".into();
    assert_eq!(graph(&timed), Mapped::Local(LocalReason::Trigger));
}

#[test]
fn graph_maps_one_rule_and_refuses_star_and_any() {
    let spec = rule(
        json!({"from_contains": "shop.test", "subject_contains": "invoice"}),
        &[
            "mark_read",
            "move_to_folder:f-bills",
            "forward:me@home.test",
        ],
    );
    assert_eq!(
        graph(&spec),
        Mapped::Remote(json!({
            "displayName": "Satchel: Invoices",
            "isEnabled": true,
            "conditions": {"senderContains": ["shop.test"], "subjectContains": ["invoice"]},
            "actions": {
                "markAsRead": true,
                "moveToFolder": "Label_7",
                "forwardTo": [{"emailAddress": {"address": "me@home.test"}}]
            }
        }))
    );
    let star = rule(json!({"from_contains": "a"}), &["star"]);
    assert_eq!(
        graph(&star),
        Mapped::Local(LocalReason::Action("star".into()))
    );
    let any = rule(
        json!({"from_contains": "a", "to_contains": "b", "match": "any"}),
        &["mark_read"],
    );
    assert_eq!(
        graph(&any),
        Mapped::Local(LocalReason::Condition("any".into()))
    );
}

#[test]
fn canonical_forms_ignore_what_the_provider_adds() {
    let ours = json!({"criteria": {"from": "a"}, "action": {"addLabelIds": ["B", "A"]}});
    let theirs = json!({
        "id": "ANe1", "criteria": {"from": "a", "hasAttachment": false, "size": 0, "sizeComparison": "unspecified"},
        "action": {"addLabelIds": ["A", "B"]}
    });
    assert_eq!(
        canonical(ApiKind::Gmail, &ours),
        canonical(ApiKind::Gmail, &theirs)
    );
    let ours = json!({"displayName": "Satchel: x", "conditions": {"senderContains": ["a"]},
        "actions": {"forwardTo": [{"emailAddress": {"address": "Me@Home.test"}}]}});
    let theirs = json!({"id": "AQ=", "sequence": 3, "isReadOnly": false, "hasError": false,
        "displayName": "Satchel: x", "conditions": {"senderContains": ["a"], "hasAttachments": false},
        "actions": {"forwardTo": [{"emailAddress": {"name": "Me", "address": "me@home.test"}}], "stopProcessingRules": false}});
    assert_eq!(
        canonical(ApiKind::Graph, &ours),
        canonical(ApiKind::Graph, &theirs)
    );
}

#[test]
fn foreign_rules_name_what_satchel_cannot_say() {
    let filter = json!({"criteria": {"from": "a@x.test", "hasAttachment": true, "size": 5000000},
        "action": {"addLabelIds": ["Label_7", "STARRED"], "removeLabelIds": ["INBOX"]}});
    let described = describe(ApiKind::Gmail, "f1", &filter, &folders());
    assert!(!described.fully_mappable());
    let kinds: Vec<_> = described
        .conditions
        .iter()
        .map(|f| (f.kind.as_str(), f.mappable))
        .collect();
    assert_eq!(
        kinds,
        [("from", true), ("hasAttachment", false), ("size", false)]
    );
    let actions: Vec<_> = described
        .actions
        .iter()
        .map(|f| (f.kind.as_str(), f.value.as_deref()))
        .collect();
    assert_eq!(actions, [("move_to_folder", Some("Bills")), ("star", None)]);

    let rule = json!({"displayName": "Newsletters", "isEnabled": false,
        "conditions": {"senderContains": ["news"], "importance": "high"},
        "actions": {"moveToFolder": "Label_7", "stopProcessingRules": true, "markAsRead": true}});
    let described = describe(ApiKind::Graph, "r1", &rule, &folders());
    assert_eq!(described.name.as_deref(), Some("Newsletters"));
    assert!(!described.enabled && !described.fully_mappable());
    assert!(described
        .conditions
        .iter()
        .any(|f| f.kind == "importance" && !f.mappable));
    assert!(described
        .actions
        .iter()
        .any(|f| f.kind == "stopProcessingRules" && !f.mappable));
}

#[test]
fn provider_answers_become_message_keys() {
    assert!(
        matches!(failure("gmail", "x", 403, "Insufficient Permission"),
        SyncError::Permanent(key) if key == SCOPE_MISSING)
    );
    assert!(matches!(failure("gmail", "x", 400, "Invalid forwarding"),
        SyncError::Permanent(key) if key == REMOTE_REJECTED));
    assert!(failure("gmail", "x", 429, "slow").is_rate_limited());
    assert!(!failure("outlook", "x", 503, "down").is_permanent());
    assert_eq!(
        error_key(&failure("gmail", "x", 503, "down")),
        "backend.errors.serverRules.syncFailed"
    );
    assert!(safe_id("ANe1Bm-x_9=") && !safe_id("a/b") && !safe_id(""));
}
