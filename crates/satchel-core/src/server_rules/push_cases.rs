use super::compiler::wrapper_script;
use super::compiler::{compile_script, RuleSpec, VacationSpec, SCRIPT_MARKER};
use super::*;
use crate::providers::managesieve_fake::{connected, shared, FakeState};

fn compiled() -> CompiledScript {
    let rule = RuleSpec {
        id: "rule-1".into(),
        name: "Read receipts".into(),
        trigger_type: "on_receive".into(),
        trigger_config: r#"{"from_contains":"noreply@"}"#.into(),
        actions: r#"["mark_read"]"#.into(),
        account_id: None,
    };
    let extensions = FakeState::default()
        .extensions
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>();
    compile_script(&[rule], &VacationSpec::default(), &extensions)
}

fn with_scripts(scripts: &[(&str, &str)], active: Option<&str>) -> FakeState {
    FakeState {
        scripts: scripts
            .iter()
            .map(|(name, content)| (name.to_string(), content.to_string()))
            .collect(),
        active: active.map(String::from),
        ..FakeState::default()
    }
}

#[tokio::test]
async fn activates_directly_when_nothing_is_active() {
    let state = shared(FakeState::default());
    let mut client = connected(state.clone()).await;
    let outcome = push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::Activated {
            mode: ActivationMode::Direct,
            previous_active: None,
            ..
        }
    ));
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some(OWN_SCRIPT));
    assert!(state.scripts[OWN_SCRIPT].contains("address :all :contains \"from\" \"noreply@\""));
    // Read back before and after; validated before stored.
    let log: Vec<&str> = state.log.iter().map(String::as_str).collect();
    assert_eq!(
        log,
        vec![
            "AUTHENTICATE",
            "LISTSCRIPTS",
            "HAVESPACE",
            "CHECKSCRIPT",
            // The destination is looked at again right before writing.
            "LISTSCRIPTS",
            "PUTSCRIPT",
            // Looked at again right before switching.
            "LISTSCRIPTS",
            "SETACTIVE",
            "LISTSCRIPTS"
        ]
    );
}

#[tokio::test]
async fn asks_before_touching_a_foreign_active_script() {
    let state = shared(with_scripts(&[("roundcube", "keep;")], Some("roundcube")));
    let mut client = connected(state.clone()).await;
    let outcome = push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap();
    match outcome {
        PushOutcome::NeedsConsent {
            active_script,
            include_available,
        } => {
            assert_eq!(active_script, "roundcube");
            assert!(include_available);
        }
        other => panic!("unexpected {other:?}"),
    }
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some("roundcube"));
    assert!(!state.scripts.contains_key(OWN_SCRIPT), "nothing written");
    assert!(!state
        .log
        .iter()
        .any(|verb| verb == "PUTSCRIPT" || verb == "SETACTIVE"));
}

#[tokio::test]
async fn the_wrapper_keeps_the_other_script_running() {
    let state = shared(with_scripts(&[("roundcube", "keep;")], Some("roundcube")));
    let mut client = connected(state.clone()).await;
    let outcome = push(
        &mut client,
        &compiled(),
        ActivationChoice::Wrapper,
        None,
        Some("roundcube"),
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::Activated { mode: ActivationMode::Wrapper, previous_active: Some(ref name), .. } if name == "roundcube"
    ));
    {
        let state = state.lock().unwrap();
        assert_eq!(state.active.as_deref(), Some(WRAPPER_SCRIPT));
        assert_eq!(state.scripts["roundcube"], "keep;", "untouched");
        let wrapper = &state.scripts[WRAPPER_SCRIPT];
        assert!(wrapper.contains("include :personal \"satchel\";"));
        assert!(wrapper.contains("include :personal \"roundcube\";"));
    }

    // A later background push keeps the wrapper without asking again.
    let mut client = connected(state.clone()).await;
    let outcome = push(
        &mut client,
        &compiled(),
        ActivationChoice::Ask,
        Some("roundcube".into()),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::Activated {
            mode: ActivationMode::Wrapper,
            ..
        }
    ));

    // Turning it off restores the original and removes only Satchel's scripts.
    let mut client = connected(state.clone()).await;
    remove(&mut client, Some("roundcube")).await.unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some("roundcube"));
    assert_eq!(state.scripts.keys().collect::<Vec<_>>(), vec!["roundcube"]);
}

#[tokio::test]
async fn the_wrapper_needs_include() {
    let mut fake = with_scripts(&[("main", "keep;")], Some("main"));
    fake.extensions.retain(|ext| *ext != "include");
    let state = shared(fake);
    let mut client = connected(state.clone()).await;
    match push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap()
    {
        PushOutcome::NeedsConsent {
            include_available, ..
        } => assert!(!include_available),
        other => panic!("unexpected {other:?}"),
    }
    let error = push(
        &mut client,
        &compiled(),
        ActivationChoice::Wrapper,
        None,
        Some("main"),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, PushError::IncludeUnavailable));
}

#[tokio::test]
async fn replacing_records_what_to_restore() {
    let state = shared(with_scripts(&[("main", "keep;")], Some("main")));
    let mut client = connected(state.clone()).await;
    let outcome = push(
        &mut client,
        &compiled(),
        ActivationChoice::Replace,
        None,
        Some("main"),
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::Activated { mode: ActivationMode::Direct, previous_active: Some(ref name), .. } if name == "main"
    ));
    assert_eq!(state.lock().unwrap().active.as_deref(), Some(OWN_SCRIPT));

    // Re-pushing keeps knowing what to restore.
    let mut client = connected(state.clone()).await;
    let outcome = push(
        &mut client,
        &compiled(),
        ActivationChoice::Ask,
        Some("main".into()),
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::Activated { previous_active: Some(ref name), .. } if name == "main"
    ));

    let mut client = connected(state.clone()).await;
    remove(&mut client, Some("main")).await.unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some("main"));
    assert!(!state.scripts.contains_key(OWN_SCRIPT));
}

#[tokio::test]
async fn a_foreign_script_named_satchel_is_never_overwritten() {
    let state = shared(with_scripts(&[(OWN_SCRIPT, "# mine\r\nkeep;")], None));
    let mut client = connected(state.clone()).await;
    let error = push(
        &mut client,
        &compiled(),
        ActivationChoice::Replace,
        None,
        Some("main"),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, PushError::NameTaken(ref name) if name == OWN_SCRIPT));
    assert_eq!(error.message_key(), "backend.errors.serverRules.nameTaken");
    assert_eq!(state.lock().unwrap().scripts[OWN_SCRIPT], "# mine\r\nkeep;");

    // Removal leaves it alone too, even while it is active.
    let active = shared(with_scripts(&[(OWN_SCRIPT, "# mine")], Some(OWN_SCRIPT)));
    let mut client = connected(active.clone()).await;
    remove(&mut client, None).await.unwrap();
    let active = active.lock().unwrap();
    assert_eq!(active.active.as_deref(), Some(OWN_SCRIPT));
    assert_eq!(active.scripts[OWN_SCRIPT], "# mine");
}

#[tokio::test]
async fn a_script_the_server_rejects_is_not_stored() {
    let state = shared(FakeState::default());
    let mut client = connected(state.clone()).await;
    let mut bad = compiled();
    bad.content = format!("{SCRIPT_MARKER}\r\nSYNTAX-ERROR;\r\n");
    let error = push(&mut client, &bad, ActivationChoice::Ask, None, None)
        .await
        .unwrap_err();
    assert_eq!(error.message_key(), "backend.errors.serverRules.refused");
    let state = state.lock().unwrap();
    assert!(state.scripts.is_empty());
    assert!(state.active.is_none());
}

#[tokio::test]
async fn quota_is_checked_before_writing() {
    let state = shared(FakeState {
        quota: 10,
        ..FakeState::default()
    });
    let mut client = connected(state.clone()).await;
    let error = push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap_err();
    assert_eq!(error.message_key(), "backend.errors.serverRules.quota");
    assert!(state.lock().unwrap().scripts.is_empty());
}

#[tokio::test]
async fn servers_without_version_skip_checkscript() {
    let state = shared(FakeState {
        version: false,
        ..FakeState::default()
    });
    let mut client = connected(state.clone()).await;
    push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap();
    assert!(!state
        .lock()
        .unwrap()
        .log
        .iter()
        .any(|verb| verb == "CHECKSCRIPT"));
}

#[tokio::test]
async fn removal_without_a_previous_script_deactivates() {
    let state = shared(FakeState::default());
    let mut client = connected(state.clone()).await;
    push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap();
    let mut client = connected(state.clone()).await;
    remove(&mut client, None).await.unwrap();
    let state = state.lock().unwrap();
    assert!(state.active.is_none());
    assert!(state.scripts.is_empty());
}

#[tokio::test]
async fn consent_is_bound_to_the_script_the_person_saw() {
    let state = shared(with_scripts(
        &[("old", "keep;"), ("new", "keep;")],
        Some("new"),
    ));
    let mut client = connected(state.clone()).await;
    // They answered for "old"; "new" became active in the meantime.
    let outcome = push(
        &mut client,
        &compiled(),
        ActivationChoice::Replace,
        None,
        Some("old"),
    )
    .await
    .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::NeedsConsent { ref active_script, .. } if active_script == "new"
    ));
    assert_eq!(state.lock().unwrap().active.as_deref(), Some("new"));
    assert!(!state.lock().unwrap().scripts.contains_key(OWN_SCRIPT));
}

#[tokio::test]
async fn a_stale_own_wrapper_is_replaced_not_refused() {
    let wrapper = wrapper_script(OWN_SCRIPT, "deleted-meanwhile");
    let state = shared(with_scripts(
        &[(WRAPPER_SCRIPT, &wrapper)],
        Some(WRAPPER_SCRIPT),
    ));
    let mut client = connected(state.clone()).await;
    let outcome = push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::Activated {
            mode: ActivationMode::Direct,
            previous_active: None,
            ..
        }
    ));
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some(OWN_SCRIPT));
    assert!(!state.scripts.contains_key(WRAPPER_SCRIPT));
}

#[tokio::test]
async fn a_foreign_active_wrapper_name_cannot_be_replaced() {
    let state = shared(with_scripts(
        &[(WRAPPER_SCRIPT, "keep;")],
        Some(WRAPPER_SCRIPT),
    ));
    let mut client = connected(state.clone()).await;
    let error = push(
        &mut client,
        &compiled(),
        ActivationChoice::Replace,
        None,
        Some(WRAPPER_SCRIPT),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, PushError::NameTaken(ref name) if name == WRAPPER_SCRIPT));
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some(WRAPPER_SCRIPT));
    assert!(!state.scripts.contains_key(OWN_SCRIPT));
}

#[tokio::test]
async fn removal_recovers_the_wrapped_script_without_a_record() {
    let state = shared(with_scripts(&[("roundcube", "keep;")], Some("roundcube")));
    let mut client = connected(state.clone()).await;
    push(
        &mut client,
        &compiled(),
        ActivationChoice::Wrapper,
        None,
        Some("roundcube"),
    )
    .await
    .unwrap();
    let mut client = connected(state.clone()).await;
    remove(&mut client, None).await.unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some("roundcube"));
    assert_eq!(state.scripts.keys().collect::<Vec<_>>(), vec!["roundcube"]);
}

#[tokio::test]
async fn a_push_broken_off_after_setactive_can_still_be_undone() {
    // The read-back after SETACTIVE never answers.
    let mut fake = with_scripts(&[("main", "keep;")], Some("main"));
    fake.drop_on = Some(("LISTSCRIPTS", 4));
    let state = shared(fake);
    let mut client = connected(state.clone()).await;
    let Planned::Ready(planned) = plan(&mut client, ActivationChoice::Replace, None, Some("main"))
        .await
        .unwrap()
    else {
        panic!("expected a plan");
    };
    // What the service records before writing anything.
    assert_eq!(planned.mode(), ActivationMode::Direct);
    assert_eq!(planned.previous_active().as_deref(), Some("main"));
    assert!(apply(&mut client, &planned, &compiled()).await.is_err());
    assert_eq!(state.lock().unwrap().active.as_deref(), Some(OWN_SCRIPT));

    state.lock().unwrap().drop_on = None;
    let mut client = connected(state.clone()).await;
    remove(&mut client, planned.previous_active().as_deref())
        .await
        .unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some("main"));
    assert!(!state.scripts.contains_key(OWN_SCRIPT));
}

#[tokio::test]
async fn removal_reports_a_broken_connection_instead_of_success() {
    let mut fake = with_scripts(&[(OWN_SCRIPT, &compiled().content)], Some(OWN_SCRIPT));
    fake.drop_on = Some(("GETSCRIPT", 1));
    let state = shared(fake);
    let mut client = connected(state.clone()).await;
    assert!(remove(&mut client, None).await.is_err());
    assert_eq!(state.lock().unwrap().active.as_deref(), Some(OWN_SCRIPT));
}

#[tokio::test]
async fn lists_the_foreign_scripts_the_active_one_first() {
    let own = format!("{SCRIPT_MARKER}\r\nkeep;\r\n");
    let wrapper = wrapper_script(OWN_SCRIPT, "roundcube");
    let state = shared(with_scripts(
        &[
            ("archive", "keep;\r\n"),
            ("roundcube", "require [\"fileinto\"];\r\n"),
            (OWN_SCRIPT, own.as_str()),
            (WRAPPER_SCRIPT, wrapper.as_str()),
        ],
        Some("roundcube"),
    ));
    let mut client = connected(state.clone()).await;
    let (scripts, usable) = foreign_scripts(&mut client).await.unwrap();
    assert!(usable);
    let listed: Vec<(&str, bool)> = scripts
        .iter()
        .map(|script| (script.name.as_str(), script.active))
        .collect();
    assert_eq!(listed, vec![("roundcube", true), ("archive", false)]);
    assert_eq!(
        scripts[0].content.as_deref(),
        Some("require [\"fileinto\"];\r\n")
    );
    // Reading only.
    let log = state.lock().unwrap().log.clone();
    assert!(log
        .iter()
        .all(|verb| ["AUTHENTICATE", "LISTSCRIPTS", "GETSCRIPT"].contains(&verb.as_str())));
}

#[tokio::test]
async fn a_foreign_script_by_our_name_is_listed() {
    let state = shared(with_scripts(&[(OWN_SCRIPT, "discard;\r\n")], None));
    let mut client = connected(state).await;
    let (scripts, _) = foreign_scripts(&mut client).await.unwrap();
    assert_eq!(scripts[0].name, OWN_SCRIPT);
    assert_eq!(scripts[0].content.as_deref(), Some("discard;\r\n"));
}

#[tokio::test]
async fn a_long_script_is_cut_at_a_character_boundary() {
    // Two bytes per character after one: the cap falls inside a character.
    let long = format!("#{}", "ü".repeat(MAX_SCRIPT_BYTES));
    let state = shared(with_scripts(&[("long", long.as_str())], None));
    let mut client = connected(state).await;
    let (scripts, _) = foreign_scripts(&mut client).await.unwrap();
    assert!(scripts[0].truncated);
    let content = scripts[0].content.as_deref().unwrap();
    assert_eq!(content.len(), MAX_SCRIPT_BYTES - 1);
    assert!(long.starts_with(content));
}

#[tokio::test]
async fn a_dropped_connection_still_names_every_script() {
    let state = shared(FakeState {
        drop_on: Some(("GETSCRIPT", 2)),
        ..with_scripts(&[("a", "keep;"), ("b", "keep;"), ("c", "keep;")], None)
    });
    let mut client = connected(state).await;
    let (scripts, usable) = foreign_scripts(&mut client).await.unwrap();
    assert!(!usable);
    let listed: Vec<(&str, bool)> = scripts
        .iter()
        .map(|script| (script.name.as_str(), script.content.is_some()))
        .collect();
    assert_eq!(listed, vec![("a", true), ("b", false), ("c", false)]);
}

#[tokio::test]
async fn a_script_activated_during_the_upload_is_not_displaced() {
    for (choice, expected) in [
        (ActivationChoice::Replace, Some("roundcube")),
        (ActivationChoice::Wrapper, Some("roundcube")),
        (ActivationChoice::Ask, None),
    ] {
        let state = shared(FakeState {
            webmail_activates: Some(("PUTSCRIPT", "newer")),
            ..with_scripts(&[("roundcube", "keep;"), ("newer", "keep;")], expected)
        });
        let mut client = connected(state.clone()).await;
        let outcome = push(&mut client, &compiled(), choice, None, expected)
            .await
            .unwrap();
        assert!(
            matches!(&outcome, PushOutcome::NeedsConsent { active_script, .. } if active_script == "newer"),
            "{choice:?}: {outcome:?}"
        );
        let state = state.lock().unwrap();
        assert_eq!(state.active.as_deref(), Some("newer"), "{choice:?}");
        assert!(!state.log.iter().any(|verb| verb == "SETACTIVE"));
    }
}

#[tokio::test]
async fn a_script_activated_during_a_push_over_our_own_is_asked_about() {
    let own = format!("{SCRIPT_MARKER}\r\nkeep;\r\n");
    let state = shared(FakeState {
        webmail_activates: Some(("PUTSCRIPT", "newer")),
        ..with_scripts(
            &[(OWN_SCRIPT, own.as_str()), ("newer", "keep;")],
            Some(OWN_SCRIPT),
        )
    });
    let mut client = connected(state.clone()).await;
    let outcome = push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
        .await
        .unwrap();
    assert!(
        matches!(outcome, PushOutcome::NeedsConsent { .. }),
        "{outcome:?}"
    );
    assert_eq!(state.lock().unwrap().active.as_deref(), Some("newer"));
}

#[tokio::test]
async fn turning_off_leaves_a_script_activated_meanwhile() {
    let own = format!("{SCRIPT_MARKER}\r\nkeep;\r\n");
    let state = shared(FakeState {
        webmail_activates: Some(("GETSCRIPT", "newer")),
        ..with_scripts(
            &[
                (OWN_SCRIPT, own.as_str()),
                ("roundcube", "keep;"),
                ("newer", "keep;"),
            ],
            Some(OWN_SCRIPT),
        )
    });
    let mut client = connected(state.clone()).await;
    remove(&mut client, Some("roundcube")).await.unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some("newer"));
    assert!(!state.scripts.contains_key(OWN_SCRIPT));
}

#[tokio::test]
async fn names_every_script_past_the_read_limit() {
    let names: Vec<String> = (0..MAX_READ_SCRIPTS + 5)
        .map(|index| format!("s{index:02}"))
        .collect();
    let scripts: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "keep;")).collect();
    let state = shared(with_scripts(&scripts, None));
    let mut client = connected(state.clone()).await;
    let (listed, usable) = foreign_scripts(&mut client).await.unwrap();
    assert!(usable);
    assert_eq!(listed.len(), names.len());
    let read = listed
        .iter()
        .filter(|script| script.content.is_some())
        .count();
    assert_eq!(read, MAX_READ_SCRIPTS);
    let fetched = state
        .lock()
        .unwrap()
        .log
        .iter()
        .filter(|verb| *verb == "GETSCRIPT")
        .count();
    assert_eq!(fetched, MAX_READ_SCRIPTS);
}

#[tokio::test]
async fn only_an_active_wrapper_marks_the_script_it_runs() {
    let wrapper = wrapper_script(OWN_SCRIPT, "roundcube");
    let scripts = [
        (WRAPPER_SCRIPT, wrapper.as_str()),
        ("roundcube", "keep;"),
        ("other", "keep;"),
    ];
    for (active, expected) in [(Some(WRAPPER_SCRIPT), true), (None, false)] {
        let mut client = connected(shared(with_scripts(&scripts, active))).await;
        let (listed, _) = foreign_scripts(&mut client).await.unwrap();
        let marked: Vec<&str> = listed
            .iter()
            .filter(|script| script.after_satchel)
            .map(|script| script.name.as_str())
            .collect();
        assert_eq!(marked, if expected { vec!["roundcube"] } else { vec![] });
    }
}

/// A server where Satchel's wrapper runs Satchel's script and then `other`.
fn wrapped(other: &str, extra: &[(&str, &str)]) -> FakeState {
    let own = compiled().content;
    let wrapper = wrapper_script(OWN_SCRIPT, other);
    let mut scripts = vec![
        (OWN_SCRIPT, own.as_str()),
        (WRAPPER_SCRIPT, wrapper.as_str()),
    ];
    scripts.extend_from_slice(extra);
    with_scripts(&scripts, Some(WRAPPER_SCRIPT))
}

#[tokio::test]
async fn turning_off_restores_what_the_wrapper_runs_now() {
    // This device recorded "a"; another one has since switched the wrapper to "b".
    let state = shared(wrapped("b", &[("a", "keep;"), ("b", "keep;")]));
    let mut client = connected(state.clone()).await;
    remove(&mut client, Some("a")).await.unwrap();
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some("b"));
    assert_eq!(state.scripts.keys().collect::<Vec<_>>(), vec!["a", "b"]);
}

#[tokio::test]
async fn a_wrapper_around_a_deleted_script_does_not_bring_back_an_older_one() {
    let state = shared(wrapped("gone", &[("a", "keep;")]));
    let mut client = connected(state.clone()).await;
    remove(&mut client, Some("a")).await.unwrap();
    assert_eq!(state.lock().unwrap().active, None);
}

#[tokio::test]
async fn an_edited_wrapper_that_runs_our_script_is_left_alone() {
    let edited = format!("{}discard;\r\n", wrapper_script(OWN_SCRIPT, "a"));
    let own = compiled().content;
    let state = shared(with_scripts(
        &[
            (OWN_SCRIPT, own.as_str()),
            (WRAPPER_SCRIPT, edited.as_str()),
            ("a", "keep;"),
        ],
        Some(WRAPPER_SCRIPT),
    ));
    let before = state.lock().unwrap().scripts.clone();
    let mut client = connected(state.clone()).await;
    for result in [
        remove(&mut client, Some("a")).await,
        push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
            .await
            .map(drop),
    ] {
        assert!(matches!(result, Err(PushError::NameTaken(ref name)) if name == WRAPPER_SCRIPT));
    }
    let (listed, _) = foreign_scripts(&mut client).await.unwrap();
    assert!(listed.iter().any(|script| script.name == WRAPPER_SCRIPT));
    assert!(listed.iter().all(|script| !script.after_satchel));
    let state = state.lock().unwrap();
    assert_eq!(state.active.as_deref(), Some(WRAPPER_SCRIPT));
    assert_eq!(state.scripts, before);
}

#[tokio::test]
async fn a_script_rewritten_during_a_push_is_not_overwritten() {
    let ours = compiled().content;
    let newer = format!("{SCRIPT_MARKER}\r\n# another device\r\n");
    // (what is there at first, what appears after CHECKSCRIPT, own marker)
    for (first, then, marked) in [
        (Some(ours.as_str()), newer.as_str(), true),
        (Some(ours.as_str()), "discard;", false),
        (None, "discard;", false),
    ] {
        let scripts: Vec<(&str, &str)> = first.map(|c| (OWN_SCRIPT, c)).into_iter().collect();
        let state = shared(FakeState {
            webmail_writes: Some(("CHECKSCRIPT", OWN_SCRIPT, then.to_string())),
            ..with_scripts(&scripts, None)
        });
        let mut client = connected(state.clone()).await;
        let error = push(&mut client, &compiled(), ActivationChoice::Ask, None, None)
            .await
            .unwrap_err();
        match error {
            PushError::Changed(_) => assert!(marked),
            PushError::NameTaken(_) => assert!(!marked),
            other => panic!("unexpected {other:?}"),
        }
        let state = state.lock().unwrap();
        assert_eq!(state.scripts[OWN_SCRIPT], then);
        assert!(!state.log.iter().any(|verb| verb == "PUTSCRIPT"));
    }
}

#[tokio::test]
async fn a_script_rewritten_during_turn_off_is_not_deleted() {
    for name in [OWN_SCRIPT, WRAPPER_SCRIPT] {
        let state = shared(FakeState {
            // After the switch away from the wrapper.
            webmail_writes: Some(("SETACTIVE", name, "discard;".to_string())),
            ..wrapped("a", &[("a", "keep;")])
        });
        let mut client = connected(state.clone()).await;
        let error = remove(&mut client, None).await.unwrap_err();
        assert!(matches!(error, PushError::NameTaken(ref taken) if taken == name));
        assert_eq!(state.lock().unwrap().scripts[name], "discard;");
    }
}

#[tokio::test]
async fn an_unreadable_script_under_our_name_is_listed() {
    for name in [OWN_SCRIPT, WRAPPER_SCRIPT] {
        let state = shared(FakeState {
            unreadable: Some(name),
            ..with_scripts(&[(name, "keep;")], Some(name))
        });
        let mut client = connected(state).await;
        let (listed, usable) = foreign_scripts(&mut client).await.unwrap();
        assert!(usable);
        assert_eq!(listed.len(), 1);
        assert_eq!((listed[0].name.as_str(), listed[0].active), (name, true));
        assert_eq!(listed[0].content, None);
    }
}
