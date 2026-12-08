use std::sync::Mutex;

use serde_json::json;

use super::*;
use crate::server_rules::remote::store;

#[derive(Default)]
struct FakeApi {
    rules: Mutex<Vec<RemoteRule>>,
    calls: Mutex<Vec<String>>,
    next: Mutex<u32>,
    create_error: Mutex<Option<SyncError>>,
    /// The next create takes effect but its answer is lost.
    lose_answer: Mutex<bool>,
    forwards: Vec<String>,
}

impl FakeApi {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn count(&self, prefix: &str) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.starts_with(prefix))
            .count()
    }
    fn seed(&self, id: &str, body: Value) {
        self.rules.lock().unwrap().push(RemoteRule {
            id: id.into(),
            body,
        });
    }
}

#[async_trait]
impl ServerRuleApi for FakeApi {
    async fn list(&self) -> SyncResult<Vec<RemoteRule>> {
        self.calls.lock().unwrap().push("list".into());
        Ok(self.rules.lock().unwrap().clone())
    }
    async fn create(&self, body: &Value) -> SyncResult<String> {
        self.calls.lock().unwrap().push("create".into());
        if let Some(error) = self.create_error.lock().unwrap().take() {
            return Err(error);
        }
        let mut next = self.next.lock().unwrap();
        *next += 1;
        let id = format!("F{}", *next);
        self.rules.lock().unwrap().push(RemoteRule {
            id: id.clone(),
            body: body.clone(),
        });
        if std::mem::take(&mut *self.lose_answer.lock().unwrap()) {
            return Err(SyncError::Transient("connection reset".into()));
        }
        Ok(id)
    }
    async fn delete(&self, remote_id: &str) -> SyncResult<()> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("delete {remote_id}"));
        self.rules
            .lock()
            .unwrap()
            .retain(|rule| rule.id != remote_id);
        Ok(())
    }
    async fn forward_addresses(&self) -> SyncResult<Option<Vec<String>>> {
        Ok(Some(self.forwards.clone()))
    }
}

async fn pool() -> SqlitePool {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES ('acc', 'Me', 'me@example.com', 'gmail', '{}', '', '2026-01-01', '2026-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
         VALUES ('f-bills', 'acc', 'Bills', 'Bills', 'custom', 'Label_7', '2026-01-01', '2026-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

async fn add_rule(pool: &SqlitePool, id: &str, config: Value, actions: &[&str]) {
    sqlx::query(
        "INSERT INTO rules (id, name, is_active, priority, trigger_type, trigger_config, actions, account_id, trigger_count, created_at, updated_at)
         VALUES (?, ?, 1, 0, 'on_receive', ?, ?, 'acc', 0, '2026-01-01', '2026-01-01')",
    )
    .bind(id)
    .bind(id)
    .bind(config.to_string())
    .bind(serde_json::to_string(actions).unwrap())
    .execute(pool)
    .await
    .unwrap();
}

async fn turn_on(pool: &SqlitePool) {
    sqlx::query(
        "INSERT INTO provider_rule_accounts (account_id, enabled, generation, updated_at)
         VALUES ('acc', 1, 1, '2026-01-01')
         ON CONFLICT(account_id) DO UPDATE SET enabled = 1, generation = generation + 1",
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn run(pool: &SqlitePool, api: &FakeApi) -> SyncResult<()> {
    reconcile(pool, "acc", ApiKind::Gmail, api).await
}

#[tokio::test]
async fn a_sync_creates_one_copy_and_a_second_changes_nothing() {
    let pool = pool().await;
    add_rule(
        &pool,
        "r1",
        json!({"from_contains": "shop.test"}),
        &["mark_read", "move_to_folder:f-bills"],
    )
    .await;
    add_rule(
        &pool,
        "local",
        json!({"from_contains": "x"}),
        &["set_state:done"],
    )
    .await;
    turn_on(&pool).await;
    let api = FakeApi::default();

    run(&pool, &api).await.unwrap();
    assert_eq!(
        api.count("create"),
        1,
        "the rule Gmail cannot run is not sent"
    );
    let state = store::get_account(&pool, "acc").await.unwrap().unwrap();
    assert!(state.last_error.is_none() && state.last_sync_at.is_some());
    assert_eq!(state.synced_generation, state.generation);
    let links = store::links(&pool, "acc").await.unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].remote_id.as_deref(), Some("F1"));

    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn an_edited_rule_replaces_its_copy_and_a_deleted_one_removes_it() {
    let pool = pool().await;
    add_rule(&pool, "r1", json!({"from_contains": "a"}), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();

    sqlx::query("UPDATE rules SET trigger_config = ? WHERE id = 'r1'")
        .bind(json!({"from_contains": "b"}).to_string())
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.calls().iter().filter(|c| *c == "delete F1").count(), 1);
    assert_eq!(api.rules.lock().unwrap().len(), 1);
    assert_eq!(api.rules.lock().unwrap()[0].id, "F2");

    sqlx::query("DELETE FROM rules WHERE id = 'r1'")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert!(api.rules.lock().unwrap().is_empty());
    assert!(store::links(&pool, "acc").await.unwrap().is_empty());
}

#[tokio::test]
async fn turning_off_removes_satchels_copies_and_nobody_elses() {
    let pool = pool().await;
    add_rule(&pool, "r1", json!({"from_contains": "a"}), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    api.seed("theirs", json!({"criteria": {"from": "boss@x.test", "hasAttachment": true}, "action": {"removeLabelIds": ["INBOX"]}}));
    run(&pool, &api).await.unwrap();
    let state = store::get_account(&pool, "acc").await.unwrap().unwrap();
    assert_eq!(state.foreign_rules.len(), 1);
    assert_eq!(state.foreign_rules[0].remote_id, "theirs");
    assert!(!state.foreign_rules[0].fully_mappable());

    sqlx::query("UPDATE provider_rule_accounts SET enabled = 0, generation = generation + 1")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    let remaining: Vec<String> = api
        .rules
        .lock()
        .unwrap()
        .iter()
        .map(|r| r.id.clone())
        .collect();
    assert_eq!(remaining, ["theirs"]);
    assert!(store::links(&pool, "acc").await.unwrap().is_empty());
    assert!(store::get_account(&pool, "acc")
        .await
        .unwrap()
        .unwrap()
        .foreign_rules
        .is_empty());
}

#[tokio::test]
async fn a_copy_deleted_on_the_server_comes_back_and_a_lost_create_is_adopted() {
    let pool = pool().await;
    add_rule(&pool, "r1", json!({"from_contains": "a"}), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    api.rules.lock().unwrap().clear();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);

    // The create went through but its answer was lost: no id was stored.
    sqlx::query("UPDATE provider_rule_links SET remote_id = NULL, fingerprint = ''")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2, "adopted, not duplicated");
    let links = store::links(&pool, "acc").await.unwrap();
    assert_eq!(links[0].remote_id.as_deref(), Some("F2"));
}

#[tokio::test]
async fn a_refused_rule_is_recorded_on_the_rule_and_the_sync_still_settles() {
    let pool = pool().await;
    add_rule(&pool, "r1", json!({"from_contains": "a"}), &["mark_read"]).await;
    add_rule(&pool, "r2", json!({"from_contains": "b"}), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(REMOTE_REJECTED.into()));
    run(&pool, &api).await.unwrap();
    let links = store::links(&pool, "acc").await.unwrap();
    let failed: Vec<_> = links.iter().filter(|l| l.last_error.is_some()).collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].last_error.as_deref(), Some(REMOTE_REJECTED));
    assert_eq!(
        links.iter().filter(|l| l.remote_id.is_some()).count(),
        1,
        "the other rule went out"
    );
    let state = store::get_account(&pool, "acc").await.unwrap().unwrap();
    assert_eq!(state.synced_generation, state.generation);
}

#[tokio::test]
async fn a_missing_permission_settles_with_a_key_and_a_transient_failure_retries() {
    let pool = pool().await;
    add_rule(&pool, "r1", json!({"from_contains": "a"}), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(SCOPE_MISSING.into()));
    run(&pool, &api).await.unwrap();
    let state = store::get_account(&pool, "acc").await.unwrap().unwrap();
    assert_eq!(state.last_error.as_deref(), Some(SCOPE_MISSING));

    // The person granted the permission and asked again.
    sqlx::query("UPDATE provider_rule_accounts SET generation = generation + 1")
        .execute(&pool)
        .await
        .unwrap();
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("503".into()));
    assert!(run(&pool, &api).await.is_err());
    let state = store::get_account(&pool, "acc").await.unwrap().unwrap();
    assert_eq!(
        state.last_error.as_deref(),
        Some("backend.errors.serverRules.syncFailed")
    );
    assert!(
        state.synced_generation < state.generation,
        "the queue row stays due"
    );

    run(&pool, &api).await.unwrap();
    assert!(store::get_account(&pool, "acc")
        .await
        .unwrap()
        .unwrap()
        .last_error
        .is_none());
}

#[tokio::test]
async fn a_forward_is_recorded_before_the_request_and_kept_when_its_outcome_is_unknown() {
    let pool = pool().await;
    add_rule(
        &pool,
        "r1",
        json!({"from_contains": "a"}),
        &["forward:me@home.test"],
    )
    .await;
    turn_on(&pool).await;
    let api = FakeApi {
        forwards: vec!["me@home.test".into()],
        ..FakeApi::default()
    };
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    let live = store::live_forward(&pool, "acc", "r1")
        .await
        .unwrap()
        .expect("possibly live");
    assert_eq!(live.to, "me@home.test");

    // The retry finds the copy, adopts it, and the earliest start stays.
    let first_since = live.since.clone();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);
    let live = store::live_forward(&pool, "acc", "r1")
        .await
        .unwrap()
        .expect("live");
    assert_eq!(live.since, first_since);

    // Removing the rule confirms the end of the forward.
    sqlx::query("DELETE FROM rules")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert!(store::live_forward(&pool, "acc", "r1")
        .await
        .unwrap()
        .is_none());

    // A create that failed before reaching the server leaves nothing live.
    add_rule(
        &pool,
        "r1",
        json!({"from_contains": "a"}),
        &["forward:me@home.test"],
    )
    .await;
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("timeout".into()));
    assert!(run(&pool, &api).await.is_err());
    assert!(store::live_forward(&pool, "acc", "r1")
        .await
        .unwrap()
        .is_some());
    run(&pool, &api).await.unwrap();
    assert!(store::live_forward(&pool, "acc", "r1")
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn a_refused_forward_is_not_left_as_live() {
    let pool = pool().await;
    add_rule(
        &pool,
        "r1",
        json!({"from_contains": "a"}),
        &["forward:me@home.test"],
    )
    .await;
    turn_on(&pool).await;
    let api = FakeApi {
        forwards: vec!["me@home.test".into()],
        ..FakeApi::default()
    };
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(REMOTE_REJECTED.into()));
    run(&pool, &api).await.unwrap();
    assert!(store::live_forward(&pool, "acc", "r1")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn rules_that_forward_stay_local_until_the_address_is_verified() {
    let pool = pool().await;
    add_rule(
        &pool,
        "r1",
        json!({"from_contains": "a"}),
        &["forward:me@home.test"],
    )
    .await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 0);
}

#[tokio::test]
async fn a_change_requested_while_a_sync_runs_gets_its_own_queue_row() {
    let pool = pool().await;
    let queue = crate::sync::queue::SyncQueue::new();
    store::request_sync(&pool, &queue, "acc", Some(true))
        .await
        .unwrap();
    store::request_sync(&pool, &queue, "acc", None)
        .await
        .unwrap();
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM sync_queue WHERE action_type = 'server_rules_sync' ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(ids, ["server-rules-acc-1", "server-rules-acc-2"]);
    assert!(
        store::get_account(&pool, "acc")
            .await
            .unwrap()
            .unwrap()
            .enabled
    );
}

#[tokio::test]
async fn placements_say_where_each_rule_runs() {
    let pool = pool().await;
    add_rule(&pool, "r1", json!({"from_contains": "a"}), &["mark_read"]).await;
    add_rule(
        &pool,
        "r2",
        json!({"from_contains": "b"}),
        &["mark_read", "set_priority:2"],
    )
    .await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    let context = AccountContext {
        state: store::get_account(&pool, "acc").await.unwrap().unwrap(),
        kind: ApiKind::Gmail,
        folders: load_folders(&pool, "acc").await.unwrap(),
        links: store::links(&pool, "acc").await.unwrap(),
    };
    let rules = load_rules(&pool).await.unwrap();
    let placed = placements(&rules, &[context]);
    let r1 = placed.iter().find(|p| p.rule_id == "r1").unwrap();
    assert_eq!(r1.server_account_ids, ["acc"]);
    assert!(r1.local_reason.is_none() && !r1.pending);
    let r2 = placed.iter().find(|p| p.rule_id == "r2").unwrap();
    assert!(r2.server_account_ids.is_empty());
    assert_eq!(
        r2.local_reason,
        Some(LocalReason::Action("set_priority".into()))
    );
    assert!(
        matches!(r2.actions[0], ActionPlacement::Local(_)),
        "a whole rule stays local"
    );
}
