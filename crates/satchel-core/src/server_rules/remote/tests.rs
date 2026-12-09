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

fn on(kind: ApiKind, rule: &RuleSpec) -> Mapped {
    let folders = folders();
    map_rule(
        rule,
        &ApiTarget {
            kind,
            account_id: "acc",
            folders: &folders,
            forwarding: &BTreeSet::from(["me@home.test".to_string()]),
        },
    )
}

fn gmail(rule: &RuleSpec) -> Mapped {
    on(ApiKind::Gmail, rule)
}

fn graph(rule: &RuleSpec) -> Mapped {
    on(ApiKind::Graph, rule)
}

#[test]
fn gmail_maps_a_sender_address_and_the_supported_actions() {
    let spec = rule(
        json!({"from_contains": "billing@shop.test"}),
        &["mark_read", "star", "move_to_folder:f-bills"],
    );
    assert_eq!(
        gmail(&spec),
        Mapped::Remote(json!({
            "criteria": {"from": "billing@shop.test"},
            "action": {"addLabelIds": ["Label_7", "STARRED"], "removeLabelIds": ["INBOX", "UNREAD"]}
        }))
    );
}

#[test]
fn a_gmail_condition_that_matches_differently_keeps_the_rule_local() {
    let local = |config: Value, detail: &str| {
        assert_eq!(
            gmail(&rule(config, &["mark_read"])),
            Mapped::Local(LocalReason::Condition(detail.into()))
        );
    };
    // Gmail words, not parts of words.
    local(json!({"from_contains": "shop"}), "substring");
    local(
        json!({"from_contains": "a@x.test", "subject_contains": "invoice"}),
        "substring",
    );
    // `to` includes Bcc, Satchel looks at To and Cc.
    local(json!({"to_contains": "me@home.test"}), "recipient");
    // A query searches the whole message.
    local(json!({"body_contains": "IBAN"}), "body");
}

#[test]
fn gmail_forwards_only_to_a_verified_address_and_keeps_the_message() {
    let from = json!({"from_contains": "a@x.test"});
    let spec = rule(from.clone(), &["forward:Me@Home.test"]);
    assert_eq!(
        gmail(&spec),
        Mapped::Remote(json!({
            "criteria": {"from": "a@x.test"},
            "action": {"forward": "Me@Home.test"}
        }))
    );
    let local = |actions: &[&str], reason: LocalReason| {
        assert_eq!(gmail(&rule(from.clone(), actions)), Mapped::Local(reason));
    };
    local(
        &["forward:other@home.test"],
        LocalReason::Condition("forwardUnverified".into()),
    );
    local(
        &["forward_no_copy:me@home.test"],
        LocalReason::Action("forward_no_copy".into()),
    );
    local(
        &["forward:a+copy@x.test"],
        LocalReason::Condition("forwardLoop".into()),
    );
}

#[test]
fn outlook_forwards_with_a_loop_guard() {
    let from = json!({"from_contains": "a@x.test"});
    // `redirectTo` keeps the message too, so it cannot say "without a copy".
    assert_eq!(
        graph(&rule(from.clone(), &["forward_no_copy:me@home.test"])),
        Mapped::Local(LocalReason::Action("forward_no_copy".into()))
    );
    let (action, key) = ("forward:me@home.test", "forwardTo");
    let Mapped::Remote(body) = graph(&rule(from.clone(), &[action])) else {
        panic!("{action} stayed local");
    };
    assert_eq!(
        body["actions"],
        json!({ key: [{"emailAddress": {"address": "me@home.test"}}] })
    );
    let guard = &body["exceptions"];
    assert_eq!(guard["isAutomaticReply"], json!(true));
    assert_eq!(guard["isAutomaticForward"], json!(true));
    assert_eq!(guard["isNonDeliveryReport"], json!(true));
    assert_eq!(guard["senderContains"], json!(["me@home.test"]));
    // Outlook hands recipients back with a name and its own letter case.
    let mut answered = body.clone();
    answered["actions"][key] = json!([{"emailAddress": {"name": "Me", "address": "ME@home.test"}}]);
    answered["displayName"] = json!(graph::tagged_name(body["displayName"].as_str().unwrap()));
    assert_eq!(
        canonical(ApiKind::Graph, &answered),
        canonical(ApiKind::Graph, &body)
    );
    assert_eq!(
        graph(&rule(from, &["forward:a@x.test"])),
        Mapped::Local(LocalReason::Condition("forwardLoop".into()))
    );
}

#[test]
fn only_verified_forwarding_addresses_count() {
    let parsed = gmail::parse_forwarding_addresses(
        r#"{"forwardingAddresses": [
            {"forwardingEmail": "Me@Home.test", "verificationStatus": "accepted"},
            {"forwardingEmail": "new@home.test", "verificationStatus": "pending"}]}"#,
    )
    .unwrap();
    assert_eq!(parsed, ["me@home.test"]);
    assert!(gmail::parse_forwarding_addresses("{}").unwrap().is_empty());
    assert!(gmail::parse_forwarding_addresses("[]").is_err());
}

#[test]
fn what_neither_provider_can_say_keeps_the_rule_local() {
    for action in ["set_state:done", "set_priority:2", "set_category:updates"] {
        let spec = rule(json!({"from_contains": "a@x.test"}), &["mark_read", action]);
        let kind = action.split(':').next().unwrap().to_string();
        assert_eq!(
            gmail(&spec),
            Mapped::Local(LocalReason::Action(kind.clone()))
        );
        assert_eq!(graph(&spec), Mapped::Local(LocalReason::Action(kind)));
    }
    let from = json!({"from_contains": "a@x.test"});
    // A folder that is a place of the provider itself.
    let inbox = rule(from.clone(), &["move_to_folder:f-inbox"]);
    assert_eq!(gmail(&inbox), Mapped::Local(LocalReason::Folder));
    let starred = rule(from.clone(), &["move_to_folder:f-starred"]);
    assert_eq!(gmail(&starred), Mapped::Local(LocalReason::Folder));
    let gone = rule(from.clone(), &["move_to_folder:missing"]);
    assert_eq!(gmail(&gone), Mapped::Local(LocalReason::Folder));
    assert_eq!(graph(&gone), Mapped::Local(LocalReason::Folder));
    // Quotes have no faithful form.
    let quoted = rule(
        json!({"from_contains": "a@x.test", "subject_contains": "say \"hi\""}),
        &["mark_read"],
    );
    assert_eq!(
        gmail(&quoted),
        Mapped::Local(LocalReason::Condition("characters".into()))
    );
    assert_eq!(
        graph(&quoted),
        Mapped::Local(LocalReason::Condition("characters".into()))
    );
    // Only receiving mail is a trigger.
    let mut timed = rule(from, &["mark_read"]);
    timed.trigger_type = "on_schedule".into();
    assert_eq!(graph(&timed), Mapped::Local(LocalReason::Trigger));
}

#[test]
fn graph_maps_one_rule_and_refuses_star_any_body_and_loose_senders() {
    let spec = rule(
        json!({"from_contains": "billing@shop.test", "subject_contains": "invoice"}),
        &["mark_read", "move_to_folder:f-bills"],
    );
    assert_eq!(
        graph(&spec),
        Mapped::Remote(json!({
            "displayName": "Satchel: Invoices",
            "isEnabled": true,
            "conditions": {"senderContains": ["billing@shop.test"], "subjectContains": ["invoice"]},
            "actions": {"markAsRead": true, "moveToFolder": "Label_7"}
        }))
    );
    let star = rule(json!({"from_contains": "a@x.test"}), &["star"]);
    assert_eq!(
        graph(&star),
        Mapped::Local(LocalReason::Action("star".into()))
    );
    let any = rule(
        json!({"from_contains": "a@x.test", "to_contains": "b@x.test", "match": "any"}),
        &["mark_read"],
    );
    assert_eq!(
        graph(&any),
        Mapped::Local(LocalReason::Condition("any".into()))
    );
    let body = rule(json!({"body_contains": "IBAN"}), &["mark_read"]);
    assert_eq!(
        graph(&body),
        Mapped::Local(LocalReason::Condition("body".into()))
    );
    // Display names are matched there, the address only here.
    let loose = rule(json!({"from_contains": "shop"}), &["mark_read"]);
    assert_eq!(
        graph(&loose),
        Mapped::Local(LocalReason::Condition("substring".into()))
    );
}

#[test]
fn canonical_forms_ignore_what_the_provider_adds_and_nothing_else() {
    let ours = json!({"criteria": {"from": "a@x.test"}, "action": {"addLabelIds": ["B", "A"]}});
    let theirs = json!({
        "id": "ANe1", "criteria": {"from": "a@x.test", "hasAttachment": false, "size": 0, "sizeComparison": "unspecified"},
        "action": {"addLabelIds": ["A", "B"]}
    });
    assert_eq!(
        canonical(ApiKind::Gmail, &ours),
        canonical(ApiKind::Gmail, &theirs)
    );
    // A filter edited at Gmail differs, in any field.
    for edited in [
        json!({"criteria": {"from": "a@x.test", "hasAttachment": true}, "action": {"addLabelIds": ["A", "B"]}}),
        json!({"criteria": {"from": "a@x.test", "negatedQuery": "x"}, "action": {"addLabelIds": ["A", "B"]}}),
        json!({"criteria": {"from": "a@x.test"}, "action": {"addLabelIds": ["A", "B"], "forward": "x@y.test"}}),
        json!({"criteria": {"from": "a@x.test"}, "action": {"addLabelIds": ["A", "B"], "removeLabelIds": ["INBOX"]}}),
    ] {
        assert_ne!(
            canonical(ApiKind::Gmail, &ours),
            canonical(ApiKind::Gmail, &edited)
        );
    }

    let ours = json!({"displayName": "Satchel: x", "isEnabled": true,
        "conditions": {"senderContains": ["A@x.test"]}, "actions": {"markAsRead": true}});
    let theirs = json!({"id": "AQ=", "sequence": 3, "isReadOnly": false, "hasError": false,
        "displayName": "Satchel: x", "isEnabled": true,
        "conditions": {"senderContains": ["a@x.test"], "hasAttachments": false},
        "actions": {"markAsRead": true, "stopProcessingRules": false}});
    assert_eq!(
        canonical(ApiKind::Graph, &ours),
        canonical(ApiKind::Graph, &theirs)
    );
    // Switched off, broken, narrowed by an exception, an action added: all drift.
    for edited in [
        json!({"displayName": "Satchel: x", "isEnabled": false, "conditions": {"senderContains": ["a@x.test"]}, "actions": {"markAsRead": true}}),
        json!({"displayName": "Satchel: x", "isEnabled": true, "hasError": true, "conditions": {"senderContains": ["a@x.test"]}, "actions": {"markAsRead": true}}),
        json!({"displayName": "Satchel: x", "isEnabled": true, "conditions": {"senderContains": ["a@x.test"]}, "exceptions": {"subjectContains": ["no"]}, "actions": {"markAsRead": true}}),
        json!({"displayName": "Satchel: x", "isEnabled": true, "conditions": {"senderContains": ["a@x.test"]}, "actions": {"markAsRead": true, "delete": true}}),
        json!({"displayName": "Satchel: x", "isEnabled": true, "conditions": {"senderContains": ["a@x.test"]}, "actions": {"markAsRead": true, "stopProcessingRules": true}}),
        json!({"displayName": "Satchel: x", "isEnabled": true, "conditions": {"senderContains": ["a@x.test"], "importance": "high"}, "actions": {"markAsRead": true}}),
    ] {
        assert_ne!(
            canonical(ApiKind::Graph, &ours),
            canonical(ApiKind::Graph, &edited)
        );
    }
}

#[test]
fn foreign_rules_name_what_satchel_cannot_say() {
    let filter = json!({"criteria": {"from": "a@x.test", "hasAttachment": true, "size": 5000000},
        "action": {"addLabelIds": ["Label_7", "STARRED"], "removeLabelIds": ["INBOX"], "forward": "me@home.test"}});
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
        .map(|f| (f.kind.as_str(), f.value.as_deref(), f.mappable))
        .collect();
    assert_eq!(
        actions,
        [
            ("move_to_folder", Some("Bills"), true),
            ("star", None, true),
            ("forward", Some("me@home.test"), true)
        ]
    );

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
    assert!(matches!(failure("gmail", "x", 400, "Invalid filter"),
        SyncError::Permanent(key) if key == REMOTE_REJECTED));
    assert!(failure("gmail", "x", 429, "slow").is_rate_limited());
    assert!(!failure("outlook", "x", 503, "down").is_permanent());
    assert_eq!(
        error_key(&failure("gmail", "x", 503, "down")),
        "backend.errors.serverRules.syncFailed"
    );
    assert!(safe_id("ANe1Bm-x_9=") && !safe_id("a/b") && !safe_id(""));
}

// The same cases run against the mock backend (src/services/backend/mock.api-rules.test.ts):
// what it calls server-capable must be what this code maps.
const CASES: &str = include_str!("../../../tests/fixtures/server_rule_cases.json");

fn case_folders(cases: &Value) -> BTreeMap<String, FolderRef> {
    cases["folders"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(token, parts)| {
            (
                token.clone(),
                FolderRef {
                    remote_id: parts[0].as_str().unwrap().into(),
                    folder_type: parts[1].as_str().unwrap().into(),
                    name: parts[2].as_str().unwrap().into(),
                },
            )
        })
        .collect()
}

fn case_rule(id: &str, trigger: &str, config: &Value, actions: &Value) -> RuleSpec {
    RuleSpec {
        id: id.into(),
        name: id.into(),
        trigger_type: trigger.into(),
        trigger_config: config.to_string(),
        actions: actions.to_string(),
        account_id: Some("acc".into()),
    }
}

fn kind_of(provider: &Value) -> ApiKind {
    match provider.as_str().unwrap() {
        "gmail" => ApiKind::Gmail,
        _ => ApiKind::Graph,
    }
}

fn reason_json(reason: &LocalReason) -> Value {
    serde_json::to_value(reason).unwrap()
}

fn expected_reason(expect: &Value) -> Value {
    let reason = &expect["reason"];
    match reason["detail"].as_str() {
        Some(detail) => json!({"kind": reason["kind"], "detail": detail}),
        None => json!({"kind": reason["kind"]}),
    }
}

#[test]
fn the_shared_mapping_cases_hold() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let folders = case_folders(&cases);
    for case in cases["mapping"].as_array().unwrap() {
        let trigger = case["trigger_type"].as_str().unwrap_or("on_receive");
        let spec = case_rule("r1", trigger, &case["config"], &case["actions"]);
        let forwarding: BTreeSet<String> = case["forwarding"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|address| address.as_str().map(str::to_string))
            .collect();
        let target = ApiTarget {
            kind: kind_of(&case["provider"]),
            account_id: "acc",
            folders: &folders,
            forwarding: &forwarding,
        };
        let name = case["name"].as_str().unwrap();
        match (map_rule(&spec, &target), case["expect"]["kind"].as_str()) {
            (Mapped::Remote(_), Some("server")) => {
                let inexact = case["expect"]["inexact"].as_bool().unwrap_or(false);
                assert_eq!(matches_on_provider_terms(&spec, &target), inexact, "{name}");
            }
            (Mapped::Local(reason), Some("local")) => {
                assert_eq!(
                    reason_json(&reason),
                    expected_reason(&case["expect"]),
                    "{name}"
                )
            }
            (other, _) => panic!("{name}: {other:?}"),
        }
    }
}

#[test]
fn the_shared_plan_cases_hold() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let folders = case_folders(&cases);
    for case in cases["plans"].as_array().unwrap() {
        let specs: Vec<(RuleSpec, bool)> = case["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    case_rule(
                        r["id"].as_str().unwrap(),
                        "on_receive",
                        &r["config"],
                        &r["actions"],
                    ),
                    r["opted"].as_bool().unwrap(),
                )
            })
            .collect();
        let pairs: Vec<(&RuleSpec, bool)> = specs.iter().map(|(r, o)| (r, *o)).collect();
        let target = ApiTarget {
            kind: kind_of(&case["provider"]),
            account_id: "acc",
            folders: &folders,
            forwarding: &BTreeSet::new(),
        };
        let planned = plan(&pairs, &target);
        let name = case["name"].as_str().unwrap();
        let expect = case["expect"].as_object().unwrap();
        assert_eq!(planned.len(), expect.len(), "{name}");
        for (id, mapped) in planned {
            let want = &expect[&id];
            match (&mapped, want.as_str()) {
                (Mapped::Remote(body), Some("server")) => {
                    assert!(
                        body["actions"]["stopProcessingRules"].is_null(),
                        "{name}: {id}"
                    )
                }
                (Mapped::Remote(body), Some("server+stop")) => assert_eq!(
                    body["actions"]["stopProcessingRules"],
                    json!(true),
                    "{name}: {id}"
                ),
                (Mapped::Local(reason), None) => {
                    assert_eq!(&reason_json(reason), want, "{name}: {id}")
                }
                (other, _) => panic!("{name}: {id}: {other:?}"),
            }
        }
    }
}

#[test]
fn sender_values_are_disjoint_only_when_no_address_can_hold_both() {
    let a = rule(json!({"from_contains": "a@x.test"}), &["mark_read"]);
    let b = rule(json!({"from_contains": "b@x.test"}), &["mark_read"]);
    let tail = rule(json!({"from_contains": "ba@x.test"}), &["mark_read"]);
    let subject = rule(json!({"subject_contains": "x"}), &["mark_read"]);
    assert!(!may_overlap(&a, &b));
    assert!(may_overlap(&a, &a));
    // Satchel matches parts of the address: "ba@x.test" contains "a@x.test".
    assert!(may_overlap(&a, &tail));
    assert!(may_overlap(&a, &subject));
}

#[test]
fn a_gmail_archive_move_only_leaves_the_inbox() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let folders = case_folders(&cases);
    let spec = case_rule(
        "r1",
        "on_receive",
        &json!({"from_contains": "a@x.test"}),
        &json!(["move_to_folder:@archive"]),
    );
    let target = ApiTarget {
        kind: ApiKind::Gmail,
        account_id: "acc",
        folders: &folders,
        forwarding: &BTreeSet::new(),
    };
    let Mapped::Remote(body) = map_rule(&spec, &target) else {
        panic!("not mapped");
    };
    assert_eq!(body["action"], json!({"removeLabelIds": ["INBOX"]}));
}

#[test]
fn a_page_that_is_not_a_list_is_refused_rather_than_read_as_no_rules() {
    let mut rules = Vec::new();
    assert!(graph::parse_rules("{}", &mut rules).is_err());
    assert!(graph::parse_rules(r#"{"value": [{"displayName": "x"}]}"#, &mut rules).is_err());
    assert!(graph::parse_rules(r#"{"value": "no"}"#, &mut rules).is_err());
    assert!(graph::parse_rules(r#"{"value": []}"#, &mut Vec::new()).is_ok());
    assert!(gmail::parse_filters("[]").is_err());
    assert!(gmail::parse_filters(r#"{"filter": [{"criteria": {}}]}"#).is_err());
    assert!(gmail::parse_filters(r#"{"filter": "x"}"#).is_err());
    assert!(gmail::parse_filters("{}").unwrap().is_empty());
    assert_eq!(
        gmail::parse_filters(r#"{"filter": [{"id": "a"}]}"#)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_next_link_that_is_not_a_string_is_an_error() {
    let mut rules = Vec::new();
    assert!(graph::parse_rules(r#"{"value": [], "@odata.nextLink": 5}"#, &mut rules).is_err());
    assert!(graph::parse_rules(r#"{"value": [], "@odata.nextLink": {}}"#, &mut rules).is_err());
    assert_eq!(
        graph::parse_rules(r#"{"value": [], "@odata.nextLink": null}"#, &mut rules).unwrap(),
        None
    );
    assert_eq!(
        graph::parse_rules(r#"{"value": []}"#, &mut rules).unwrap(),
        None
    );
}

#[test]
fn a_forward_for_all_accounts_stays_local() {
    let from = json!({"from_contains": "a@x.test"});
    let mut spec = rule(from.clone(), &["forward:me@home.test"]);
    spec.account_id = None;
    assert_eq!(
        graph(&spec),
        Mapped::Local(LocalReason::Condition("forwardAllAccounts".into()))
    );
    let mut spec = rule(from, &["mark_read"]);
    spec.account_id = None;
    assert!(matches!(graph(&spec), Mapped::Remote(_)));
}

#[test]
fn a_listed_rule_shows_its_name_without_the_attempt_tag() {
    let body = json!({"displayName": graph::tagged_name("Satchel: Books")});
    let described = describe(ApiKind::Graph, "r1", &body, &folders());
    assert_eq!(described.name.as_deref(), Some("Satchel: Books"));
}
