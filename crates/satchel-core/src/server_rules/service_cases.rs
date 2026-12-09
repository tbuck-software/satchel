//! The service against a fake server: who gets the password, and what a push
//! may change.

use sqlx::SqlitePool;

use super::*;
use crate::providers::managesieve_fake::{listen, shared, FakeState, Shared};

/// An IMAP account on `imap_host`, signing in as the fake server expects.
async fn account(imap_host: &str) -> SqlitePool {
    crate::utils::crypto::seed_master_key_for_tests();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    let config = serde_json::json!({"imap": {
        "host": imap_host, "port": 993, "username": "user", "password": "pass",
    }});
    let sealed = crate::accounts::encrypt_account_config("acc", &config.to_string()).unwrap();
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES ('acc', 'Me', 'me@example.com', 'imap', ?, '', '2026-01-01', '2026-01-01')",
    )
    .bind(sealed)
    .execute(&pool)
    .await
    .unwrap();
    pool
}

fn server(host: &str, state: FakeState) -> Shared {
    let state = shared(state);
    listen(host, state.clone());
    state
}

fn endpoint(host: &str) -> SieveEndpoint {
    SieveEndpoint {
        host: host.into(),
        port: DEFAULT_PORT,
        tls: SieveTls::Starttls,
    }
}

/// Server rules on, with `host` on record as the detected server.
async fn enabled_on(pool: &SqlitePool, host: &str) {
    let mut state = ServerRulesState::empty("acc");
    state.availability = "available".into();
    state.detected = Some(endpoint(host));
    state.enabled = true;
    ServerRulesRepository::new(pool).save(&state).await.unwrap();
}

async fn stored(pool: &SqlitePool) -> ServerRulesState {
    ServerRulesRepository::new(pool)
        .get_or_empty("acc")
        .await
        .unwrap()
}

fn signed_in(server: &Shared) -> bool {
    server
        .lock()
        .unwrap()
        .log
        .iter()
        .any(|verb| verb == "AUTHENTICATE")
}

#[tokio::test]
async fn a_sibling_host_gets_the_password_only_after_a_yes() {
    let imap = "imap.alice.shared-host.test";
    let other = "sieve.bob.shared-host.test";
    let sibling = server(other, FakeState::default());
    let pool = account(imap).await;

    let found = detect(&pool, "acc", &[endpoint(other)]).await.unwrap();
    assert!(!signed_in(&sibling));
    assert_eq!(found.suggested, Some(endpoint(other)));

    set_override(&pool, "acc", Some(other.into()), None, None)
        .await
        .unwrap();
    detect(&pool, "acc", &[]).await.unwrap();
    assert!(signed_in(&sibling));
}

#[tokio::test]
async fn an_earlier_detected_other_host_is_asked_about_before_any_sign_in() {
    let imap = "imap.legacy.test";
    let other = "sieve.legacy.test";
    let fake = server(other, FakeState::default());
    let pool = account(imap).await;
    enabled_on(&pool, other).await;

    let pushed = push_account(&pool, "acc", ActivationChoice::Ask, None).await;
    assert!(matches!(pushed, Err(ServiceError::HostUnconfirmed)));
    assert!(matches!(
        disable(&pool, "acc", false).await,
        Err(ServiceError::HostUnconfirmed)
    ));
    push_pending_accounts(&pool).await;
    assert!(!signed_in(&fake));
    let state = stored(&pool).await;
    assert!(state.enabled);
    assert_eq!(state.suggested, Some(endpoint(other)));
    assert!(!needs_retry(&state), "waits for the person");

    // Confirming the server on record works while server rules are on.
    let confirmed = set_override(
        &pool,
        "acc",
        Some(other.into()),
        Some(DEFAULT_PORT),
        Some(SieveTls::Starttls),
    )
    .await
    .unwrap();
    assert!(confirmed.enabled && confirmed.suggested.is_none());
    let state = push_account(&pool, "acc", ActivationChoice::Ask, None)
        .await
        .unwrap();
    assert!(state.server_active && signed_in(&fake));
}

#[tokio::test]
async fn a_push_queued_behind_turn_off_leaves_it_off() {
    let host = "imap.queued.test";
    let fake = server(host, FakeState::default());
    let pool = account(host).await;
    enabled_on(&pool, host).await;
    push_account(&pool, "acc", ActivationChoice::Ask, None)
        .await
        .unwrap();

    // Both wait for the lock: first "Turn off", then the background worker,
    // which picked the account while it was still on.
    let guard = LOCK.lock().await;
    let turn_off = tokio::spawn({
        let pool = pool.clone();
        async move { disable(&pool, "acc", false).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let worker = tokio::spawn({
        let pool = pool.clone();
        async move { push_enabled_accounts(&pool).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(guard);
    turn_off.await.unwrap().unwrap();
    worker.await.unwrap();

    assert!(!stored(&pool).await.enabled);
    let fake = fake.lock().unwrap();
    assert_eq!(fake.active, None);
    assert!(fake.scripts.is_empty(), "{:?}", fake.scripts);
}

#[tokio::test]
async fn a_script_activated_during_a_push_waits_for_consent() {
    let host = "imap.switch.test";
    let fake = server(
        host,
        FakeState {
            webmail_activates: Some(("PUTSCRIPT", "newer")),
            scripts: [("newer".to_string(), "keep;".to_string())].into(),
            ..FakeState::default()
        },
    );
    let pool = account(host).await;
    enabled_on(&pool, host).await;

    let state = push_account(&pool, "acc", ActivationChoice::Ask, None)
        .await
        .unwrap();
    assert_eq!(state.consent_script.as_deref(), Some("newer"));
    assert!(!state.server_active);
    assert!(state.pushed_rules.is_empty() && state.possibly_live.is_empty());
    assert_eq!(fake.lock().unwrap().active.as_deref(), Some("newer"));
}

#[tokio::test]
async fn a_failing_list_write_does_not_fail_a_verified_push() {
    let host = "imap.listing.test";
    server(
        host,
        FakeState {
            scripts: [("old".to_string(), "keep;".to_string())].into(),
            ..FakeState::default()
        },
    );
    let pool = account(host).await;
    enabled_on(&pool, host).await;
    sqlx::query(
        "CREATE TRIGGER no_listing BEFORE UPDATE OF foreign_scripts ON managesieve_accounts
         WHEN NEW.foreign_scripts != OLD.foreign_scripts
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    )
    .execute(&pool)
    .await
    .unwrap();

    let state = push_account(&pool, "acc", ActivationChoice::Ask, None)
        .await
        .unwrap();
    assert!(state.server_active);
    let saved = stored(&pool).await;
    assert!(saved.server_active && saved.last_error.is_none());
    assert!(saved.foreign_scripts.is_empty());
}

#[tokio::test]
async fn a_failing_list_write_does_not_keep_a_removed_script_on() {
    let host = "imap.turnoff-listing.test";
    let fake = server(
        host,
        FakeState {
            scripts: [("old".to_string(), "keep;".to_string())].into(),
            active: Some("old".into()),
            ..FakeState::default()
        },
    );
    let pool = account(host).await;
    enabled_on(&pool, host).await;
    push_account(&pool, "acc", ActivationChoice::Wrapper, Some("old"))
        .await
        .unwrap();
    assert_eq!(fake.lock().unwrap().active.as_deref(), Some("satchel-main"));
    sqlx::query(
        "CREATE TRIGGER no_listing BEFORE UPDATE OF foreign_scripts ON managesieve_accounts
         WHEN NEW.foreign_scripts != OLD.foreign_scripts
         BEGIN SELECT RAISE(ABORT, 'disk full'); END",
    )
    .execute(&pool)
    .await
    .unwrap();

    assert!(!disable(&pool, "acc", false).await.unwrap().enabled);
    let saved = stored(&pool).await;
    assert!(!saved.enabled && saved.activation_mode.is_none());
    push_enabled_accounts(&pool).await;
    let fake = fake.lock().unwrap();
    assert_eq!(fake.active.as_deref(), Some("old"));
    assert_eq!(fake.scripts.keys().collect::<Vec<_>>(), vec!["old"]);
}
