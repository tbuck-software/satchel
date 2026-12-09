use std::sync::Mutex;

use futures::future::BoxFuture;
use serde_json::json;

use super::*;
use crate::server_rules::remote::store;

#[derive(Default)]
struct FakeApi {
    rules: Mutex<Vec<RemoteRule>>,
    calls: Mutex<Vec<String>>,
    bodies: Mutex<Vec<Value>>,
    next: Mutex<u32>,
    create_error: Mutex<Option<SyncError>>,
    delete_error: Mutex<Option<SyncError>>,
    list_error: Mutex<Option<SyncError>>,
    /// The next create takes effect but its answer is lost.
    lose_answer: Mutex<bool>,
    /// A rule somebody else makes right after the first listing of a sync.
    after_first_list: Mutex<Option<RemoteRule>>,
    /// Runs once, inside the next create, before it is answered.
    on_create: Mutex<Option<BoxFuture<'static, ()>>>,
    /// Runs once, right after the first listing of a sync (a decision the
    /// person makes while it runs).
    on_first_list: Mutex<Option<BoxFuture<'static, ()>>>,
    /// Rewrites a rule (id, new body) once the first delete has happened.
    edit_after_delete: Mutex<Option<(String, Value)>>,
    /// Gmail's verified forwarding addresses.
    forwarding: Mutex<Vec<String>>,
    /// Ids whose delete is refused because their tag changed.
    stale_tags: Mutex<Vec<String>>,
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
            etag: Some(format!("tag-{id}")),
        });
    }
    fn ids(&self) -> Vec<String> {
        self.rules
            .lock()
            .unwrap()
            .iter()
            .map(|rule| rule.id.clone())
            .collect()
    }
    fn body(&self, id: &str) -> Value {
        self.rules
            .lock()
            .unwrap()
            .iter()
            .find(|rule| rule.id == id)
            .unwrap()
            .body
            .clone()
    }
    fn edit(&self, id: &str, change: impl FnOnce(&mut Value)) {
        let mut rules = self.rules.lock().unwrap();
        change(&mut rules.iter_mut().find(|rule| rule.id == id).unwrap().body);
    }
}

#[async_trait]
impl ServerRuleApi for FakeApi {
    async fn forwarding_addresses(&self) -> SyncResult<Vec<String>> {
        self.calls.lock().unwrap().push("forwarding".into());
        Ok(self.forwarding.lock().unwrap().clone())
    }
    async fn list(&self) -> SyncResult<Vec<RemoteRule>> {
        self.calls.lock().unwrap().push("list".into());
        if let Some(error) = self.list_error.lock().unwrap().take() {
            return Err(error);
        }
        let seen = self.rules.lock().unwrap().clone();
        if let Some(rule) = self.after_first_list.lock().unwrap().take() {
            self.rules.lock().unwrap().push(rule);
        }
        let hook = self.on_first_list.lock().unwrap().take();
        if let Some(hook) = hook {
            hook.await;
        }
        Ok(seen)
    }
    async fn get(&self, remote_id: &str) -> SyncResult<Option<RemoteRule>> {
        self.calls.lock().unwrap().push(format!("get {remote_id}"));
        Ok(self
            .rules
            .lock()
            .unwrap()
            .iter()
            .find(|rule| rule.id == remote_id)
            .cloned())
    }
    async fn create(&self, body: &Value) -> Result<String, RuleCreateError> {
        self.calls.lock().unwrap().push("create".into());
        let hook = self.on_create.lock().unwrap().take();
        if let Some(hook) = hook {
            hook.await;
        }
        if let Some(error) = self.create_error.lock().unwrap().take() {
            // As the providers say it: a refusal or a block created nothing.
            return Err(RuleCreateError {
                maybe_created: !(error.is_permanent() || error.is_rate_limited()),
                error,
            });
        }
        let mut next = self.next.lock().unwrap();
        *next += 1;
        let id = format!("F{}", *next);
        self.bodies.lock().unwrap().push(body.clone());
        self.rules.lock().unwrap().push(RemoteRule {
            id: id.clone(),
            body: body.clone(),
            etag: Some(format!("tag-{id}")),
        });
        if std::mem::take(&mut *self.lose_answer.lock().unwrap()) {
            return Err(RuleCreateError::maybe_created(SyncError::Transient(
                "connection reset".into(),
            )));
        }
        Ok(id)
    }
    async fn delete(&self, remote_id: &str, if_match: Option<&str>) -> SyncResult<()> {
        self.calls.lock().unwrap().push(format!(
            "delete {remote_id} {}",
            if_match.unwrap_or("no-tag")
        ));
        if let Some(error) = self.delete_error.lock().unwrap().take() {
            return Err(error);
        }
        if self
            .stale_tags
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == remote_id)
        {
            return Err(SyncError::Permanent(REMOTE_CHANGED.into()));
        }
        self.rules
            .lock()
            .unwrap()
            .retain(|rule| rule.id != remote_id);
        if let Some((id, body)) = self.edit_after_delete.lock().unwrap().take() {
            self.edit(&id, |current| *current = body);
        }
        Ok(())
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
    for (id, name, remote) in [
        ("f-bills", "Bills", "Label_7"),
        ("f-shops", "Shops", "Label_8"),
    ] {
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
             VALUES (?, 'acc', ?, ?, 'custom', ?, '2026-01-01', '2026-01-01')",
        )
        .bind(id)
        .bind(name)
        .bind(name)
        .bind(remote)
        .execute(&pool)
        .await
        .unwrap();
    }
    pool
}

/// A rule the person chose to run on the server.
async fn add_rule(pool: &SqlitePool, id: &str, config: Value, actions: &[&str]) {
    add_rule_at(pool, id, 0, true, config, actions).await;
}

async fn add_rule_at(
    pool: &SqlitePool,
    id: &str,
    priority: i64,
    opted: bool,
    config: Value,
    actions: &[&str],
) {
    sqlx::query(
        "INSERT INTO rules (id, name, is_active, priority, trigger_type, trigger_config, actions, account_id, run_on_server, trigger_count, created_at, updated_at)
         VALUES (?, ?, 1, ?, 'on_receive', ?, ?, 'acc', ?, 0, '2026-01-01', '2026-01-01')",
    )
    .bind(id)
    .bind(id)
    .bind(priority)
    .bind(config.to_string())
    .bind(serde_json::to_string(actions).unwrap())
    .bind(i64::from(opted))
    .execute(pool)
    .await
    .unwrap();
}

async fn set_enabled(pool: &SqlitePool, enabled: bool) {
    sqlx::query(
        "INSERT INTO provider_rule_accounts (account_id, enabled, generation, gmail_matching_ack_at, updated_at)
         VALUES ('acc', ?1, 1, '2026-01-01', '2026-01-01')
         ON CONFLICT(account_id) DO UPDATE SET enabled = ?1, generation = generation + 1",
    )
    .bind(i64::from(enabled))
    .execute(pool)
    .await
    .unwrap();
}

async fn turn_on(pool: &SqlitePool) {
    set_enabled(pool, true).await;
}

async fn bump(pool: &SqlitePool) {
    sqlx::query("UPDATE provider_rule_accounts SET generation = generation + 1")
        .execute(pool)
        .await
        .unwrap();
}

async fn run_kind(pool: &SqlitePool, api: &FakeApi, kind: ApiKind) -> SyncResult<()> {
    reconcile(pool, "acc", kind, api).await
}

async fn run(pool: &SqlitePool, api: &FakeApi) -> SyncResult<()> {
    run_kind(pool, api, ApiKind::Gmail).await
}

async fn links(pool: &SqlitePool) -> Vec<Link> {
    store::links(pool, "acc").await.unwrap()
}

async fn account(pool: &SqlitePool) -> AccountState {
    store::get_account(pool, "acc").await.unwrap().unwrap()
}

const A: &str = "a@x.test";

fn from(address: &str) -> Value {
    json!({ "from_contains": address })
}

#[tokio::test]
async fn turning_the_account_on_uploads_nothing_until_a_rule_opts_in() {
    let pool = pool().await;
    add_rule_at(&pool, "r1", 0, false, from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 0);
    assert!(links(&pool).await.is_empty());

    sqlx::query("UPDATE rules SET run_on_server = 1")
        .execute(&pool)
        .await
        .unwrap();
    bump(&pool).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);

    // Opting out again removes the copy.
    sqlx::query("UPDATE rules SET run_on_server = 0")
        .execute(&pool)
        .await
        .unwrap();
    bump(&pool).await;
    run(&pool, &api).await.unwrap();
    assert!(api.ids().is_empty());
    assert!(links(&pool).await.is_empty());
}

#[tokio::test]
async fn a_sync_creates_one_copy_and_a_second_changes_nothing() {
    let pool = pool().await;
    add_rule(
        &pool,
        "r1",
        from("shop@x.test"),
        &["mark_read", "move_to_folder:f-bills"],
    )
    .await;
    add_rule(&pool, "local", from("x@x.test"), &["set_state:done"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();

    run(&pool, &api).await.unwrap();
    assert_eq!(
        api.count("create"),
        1,
        "the rule Gmail cannot run is not sent"
    );
    let state = account(&pool).await;
    assert!(state.last_error.is_none() && state.last_sync_at.is_some());
    assert_eq!(state.synced_generation, state.generation);
    let links = links(&pool).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].remote_id.as_deref(), Some("F1"));
    assert!(!links[0].has_attempt() && links[0].conflict.is_none());

    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn an_edited_rule_replaces_its_copy_and_a_deleted_one_removes_it() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();

    sqlx::query("UPDATE rules SET trigger_config = ? WHERE id = 'r1'")
        .bind(from("b@x.test").to_string())
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(
        api.calls()
            .iter()
            .filter(|c| c.starts_with("delete F1"))
            .count(),
        1
    );
    assert_eq!(api.ids(), ["F2"]);

    sqlx::query("DELETE FROM rules WHERE id = 'r1'")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert!(api.ids().is_empty());
    assert!(links(&pool).await.is_empty());
}

#[tokio::test]
async fn turning_off_removes_satchels_copies_and_nobody_elses() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    api.seed(
        "theirs",
        json!({"criteria": {"from": "boss@x.test", "hasAttachment": true}, "action": {"removeLabelIds": ["INBOX"]}}),
    );
    run(&pool, &api).await.unwrap();
    let state = account(&pool).await;
    assert_eq!(state.foreign_rules.len(), 1);
    assert_eq!(state.foreign_rules[0].remote_id, "theirs");
    assert!(!state.foreign_rules[0].fully_mappable());

    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.ids(), ["theirs"]);
    assert!(links(&pool).await.is_empty());
    assert!(account(&pool).await.foreign_rules.is_empty());
}

#[tokio::test]
async fn a_rule_that_was_there_before_is_never_adopted_or_deleted() {
    let pool = pool().await;
    let api = FakeApi::default();
    // Exactly what Satchel would send, made by hand before.
    api.seed(
        "theirs",
        json!({"criteria": {"from": A}, "action": {"removeLabelIds": ["UNREAD"]}}),
    );
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(
        api.count("create"),
        1,
        "its own copy is made, theirs is not taken"
    );
    assert_eq!(links(&pool).await[0].remote_id.as_deref(), Some("F1"));
    assert!(account(&pool)
        .await
        .foreign_rules
        .iter()
        .any(|r| r.remote_id == "theirs"));

    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.ids(), ["theirs"], "turning off leaves it alone");

    // And without a rule that opted in, an identical rule is just foreign.
    set_enabled(&pool, true).await;
    sqlx::query("UPDATE rules SET run_on_server = 0")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.ids(), ["theirs"]);
    assert!(links(&pool).await.is_empty());
}

#[tokio::test]
async fn a_create_whose_answer_was_lost_is_never_adopted_and_waits_for_the_person() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    api.seed(
        "old",
        json!({"criteria": {"from": "other@x.test"}, "action": {}}),
    );
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    let link = links(&pool).await.remove(0);
    assert!(link.remote_id.is_none() && link.has_attempt());
    assert_eq!(link.attempt_ids(), ["old"], "what was there before");

    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1, "not made again");
    let link = links(&pool).await.remove(0);
    assert!(link.remote_id.is_none(), "and not adopted");
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
    assert_eq!(api.count("delete"), 0);

    // Retry forgets the attempt and makes the copy anew; the lost one stays.
    let queue = crate::sync::queue::SyncQueue::new();
    assert!(
        store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Retry)
            .await
            .unwrap()
    );
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);
    assert_eq!(links(&pool).await[0].remote_id.as_deref(), Some("F2"));
    assert_eq!(api.ids(), ["old", "F1", "F2"]);
}

#[tokio::test]
async fn an_identical_foreign_rule_is_never_taken_for_a_lost_create() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    // The create fails before it lands; the same rule is made by hand meanwhile.
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("timeout".into()));
    assert!(run(&pool, &api).await.is_err());
    api.seed(
        "theirs",
        json!({"criteria": {"from": A}, "action": {"removeLabelIds": ["UNREAD"]}}),
    );

    run(&pool, &api).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert!(link.remote_id.is_none(), "never adopted by what it says");
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
    // Turning off and releasing never delete it.
    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    let queue = crate::sync::queue::SyncQueue::new();
    store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Release)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.ids(), ["theirs"]);
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn turning_off_after_a_lost_create_keeps_the_question_open_and_deletes_nothing() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    assert_eq!(api.ids(), ["F1"], "the provider holds it");

    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(
        api.ids(),
        ["F1"],
        "it may be its own, it may not: left alone"
    );
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
    assert!(link.holds_copy(), "never reported as cleaned up");
}

#[tokio::test]
async fn an_ambiguous_failure_is_unresolved_even_when_nothing_new_shows() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    // A timeout: the request may still be on its way.
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("timeout".into()));
    assert!(run(&pool, &api).await.is_err());
    assert!(links(&pool).await[0].has_attempt());

    run(&pool, &api).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
    assert_eq!(api.count("create"), 1, "not resent by itself");

    // Turning off keeps the question open; Retry is the person's call.
    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    assert!(links(&pool).await[0].holds_copy());
    set_enabled(&pool, true).await;
    let queue = crate::sync::queue::SyncQueue::new();
    assert!(
        store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Retry)
            .await
            .unwrap()
    );
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);
}

#[tokio::test]
async fn a_definite_refusal_may_be_resent_normally() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() =
        Some(SyncError::Permanent("gmail filter create 400".into()));
    assert!(run(&pool, &api).await.is_err());
    assert!(!links(&pool).await[0].has_attempt());
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);
    assert_eq!(links(&pool).await[0].remote_id.as_deref(), Some("F1"));
}

#[tokio::test]
async fn two_new_matching_rules_are_unresolved_and_left_alone() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    // Somebody else made the same rule in the meantime.
    api.seed(
        "theirs",
        json!({"criteria": {"from": A}, "action": {"removeLabelIds": ["UNREAD"]}}),
    );

    run(&pool, &api).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
    assert!(link.remote_id.is_none() && link.has_attempt());
    assert_eq!(api.count("create"), 1);
    assert_eq!(api.count("delete"), 0);
    let state = account(&pool).await;
    assert_eq!(state.foreign_rules.len(), 2, "both are listed, read-only");

    // Turning off does not delete either of them, and keeps the question open.
    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("delete"), 0);
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_UNRESOLVED)
    );

    // Letting go ends it, and still deletes nothing.
    let queue = crate::sync::queue::SyncQueue::new();
    assert!(
        store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Release)
            .await
            .unwrap()
    );
    run(&pool, &api).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_RELEASED));
    assert!(link.remote_id.is_none() && !link.has_attempt());
    assert_eq!(api.ids().len(), 2);
}

#[tokio::test]
async fn a_copy_changed_at_the_provider_is_a_conflict_not_live_and_never_overwritten() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();

    api.edit("F1", |body| {
        body["action"]["addLabelIds"] = json!(["TRASH"])
    });
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);
    assert_eq!(api.count("delete"), 0, "nothing is overwritten");
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_DRIFTED));
    // A drifted copy is not live.
    let context = AccountContext {
        state: account(&pool).await,
        kind: ApiKind::Gmail,
        folders: load_folders(&pool, "acc").await.unwrap(),
        links: vec![link],
    };
    let rules = load_rules(&pool).await.unwrap();
    let opted: BTreeSet<String> = ["r1".to_string()].into();
    let placed = placements(&rules, &opted, &BTreeSet::new(), &[context]);
    assert!(placed[0].placement.server_account_ids.is_empty());

    // The person asks for Satchel's version back.
    let queue = crate::sync::queue::SyncQueue::new();
    assert!(
        store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Restore)
            .await
            .unwrap()
    );
    run(&pool, &api).await.unwrap();
    assert_eq!(api.ids(), ["F2"]);
    assert_eq!(
        api.body("F2")["action"],
        json!({"removeLabelIds": ["UNREAD"]})
    );
    assert!(links(&pool).await[0].conflict.is_none());
}

#[tokio::test]
async fn an_outlook_rule_switched_off_or_broken_is_a_conflict_and_stopping_leaves_it() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(api.count("create"), 1);

    api.edit("F1", |body| body["isEnabled"] = json!(false));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
    api.edit("F1", |body| {
        body["isEnabled"] = json!(true);
        body["hasError"] = json!(true);
    });
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
    // Put back by hand: it stays a conflict until the person decides, since
    // it may be the order that changed.
    api.edit("F1", |body| body["hasError"] = json!(false));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn turning_off_right_after_an_outlook_edit_keeps_the_edited_rule_and_reports_it() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();

    // Edited in Outlook, and the section is turned off before any sync saw it.
    api.edit("F1", |body| {
        body["exceptions"] = json!({"subjectContains": ["x"]})
    });
    set_enabled(&pool, false).await;
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(api.count("delete"), 0, "the edit is not deleted");
    assert_eq!(api.ids(), ["F1"]);
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_DRIFTED));
    assert!(link.holds_copy(), "cleanup is not complete");

    // Another sync does not drop it either; letting go ends it.
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(links(&pool).await.len(), 1);
    let queue = crate::sync::queue::SyncQueue::new();
    assert!(
        store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Release)
            .await
            .unwrap()
    );
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(api.ids(), ["F1"]);
    assert!(!links(&pool).await[0].holds_copy());
}

#[tokio::test]
async fn turning_off_right_after_a_gmail_edit_keeps_the_edited_filter() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    api.edit("F1", |body| {
        body["action"]["addLabelIds"] = json!(["TRASH"])
    });
    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("delete"), 0);
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
}

#[tokio::test]
async fn a_rule_made_by_somebody_else_during_the_sync_is_never_deleted() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    // Exactly what Satchel sends, made by hand after the sync read the list.
    *api.after_first_list.lock().unwrap() = Some(RemoteRule {
        id: "theirs".into(),
        body: json!({"criteria": {"from": A}, "action": {"removeLabelIds": ["UNREAD"]}}),
        etag: None,
    });
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    assert_eq!(links(&pool).await[0].attempt_ids(), ["theirs"]);

    run(&pool, &api).await.unwrap();
    assert!(links(&pool).await[0].remote_id.is_none());
    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.ids().len(), 2, "neither is removed");
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn an_unresolved_attempt_is_never_taken_up_again_by_a_later_sync() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    api.seed(
        "theirs",
        json!({"criteria": {"from": A}, "action": {"removeLabelIds": ["UNREAD"]}}),
    );
    run(&pool, &api).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_UNRESOLVED)
    );

    // One of the two goes away: exactly one match is left, and still nobody adopts it.
    api.rules.lock().unwrap().retain(|rule| rule.id != "theirs");
    run(&pool, &api).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
    assert!(link.remote_id.is_none() && link.has_attempt());
    assert_eq!(api.count("create"), 1);
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn a_new_rule_that_differs_from_the_lost_create_is_left_to_the_person() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    // Edited in the provider before the retry.
    api.edit("F1", |body| {
        body["action"]["addLabelIds"] = json!(["TRASH"])
    });

    run(&pool, &api).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
    assert!(link.has_attempt(), "the attempt is kept");
    assert_eq!(api.count("create"), 1, "no second copy");
    assert_eq!(api.count("delete"), 0);

    // Turning off does not call it clean.
    set_enabled(&pool, false).await;
    run(&pool, &api).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert!(link.holds_copy());
    assert_eq!(api.ids(), ["F1"]);
}

#[tokio::test]
async fn stopping_to_manage_a_copy_does_not_upload_the_rule_again_until_it_is_chosen_anew() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    api.edit("F1", |body| {
        body["action"]["addLabelIds"] = json!(["TRASH"])
    });
    run(&pool, &api).await.unwrap();
    let queue = crate::sync::queue::SyncQueue::new();
    assert!(
        store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Release)
            .await
            .unwrap()
    );
    run(&pool, &api).await.unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1, "not made again");
    assert_eq!(api.ids(), ["F1"], "and the copy is left as it is");
    let link = links(&pool).await.remove(0);
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_RELEASED));
    // It is not reported as running there.
    let context = AccountContext {
        state: account(&pool).await,
        kind: ApiKind::Gmail,
        folders: load_folders(&pool, "acc").await.unwrap(),
        links: vec![link],
    };
    let rules = load_rules(&pool).await.unwrap();
    let opted: BTreeSet<String> = ["r1".to_string()].into();
    let placed = placements(&rules, &opted, &BTreeSet::new(), &[context]);
    assert!(placed[0].placement.server_account_ids.is_empty());

    // Turning the rule off and on again, or moving it out of this account's
    // scope, does not lift the decision: only choosing it anew does (the
    // command clears the marker), and deleting the rule ends it.
    sqlx::query("UPDATE rules SET run_on_server = 0")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    sqlx::query("UPDATE rules SET run_on_server = 1, account_id = 'elsewhere'")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    sqlx::query("UPDATE rules SET account_id = 'acc'")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1, "still not uploaded");
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_RELEASED)
    );
    sqlx::query("DELETE FROM provider_rule_links WHERE rule_id = 'r1'")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2, "chosen anew");
}

#[tokio::test]
async fn an_outlook_reorder_that_changes_which_rule_sees_mail_first_is_a_conflict() {
    let pool = pool().await;
    add_rule_at(&pool, "r1", 20, true, from(A), &["move_to_folder:f-bills"]).await;
    add_rule_at(
        &pool,
        "r2",
        10,
        true,
        from("b@x.test"),
        &["move_to_folder:f-shops"],
    )
    .await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert!(links(&pool)
        .await
        .iter()
        .all(|link| link.conflict.is_none()));
    assert_eq!(api.count("create"), 2);

    // Swapped in Outlook.
    let (one, two) = (
        api.body("F1")["sequence"].clone(),
        api.body("F2")["sequence"].clone(),
    );
    api.edit("F1", |body| body["sequence"] = two.clone());
    api.edit("F2", |body| body["sequence"] = one.clone());
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let links = links(&pool).await;
    assert!(
        links
            .iter()
            .all(|link| link.conflict.as_deref() == Some(store::CONFLICT_DRIFTED)),
        "{links:?}"
    );
    assert_eq!(api.count("create"), 2, "nothing is made again");
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn a_stopping_rule_moved_ahead_of_ours_is_a_conflict() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    api.seed(
        "stopper",
        json!({"displayName": "Theirs", "sequence": 1, "conditions": {"subjectContains": ["x"]}, "actions": {"stopProcessingRules": true}}),
    );
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert!(api.body("F1")["sequence"].as_i64().unwrap() > 1);
    assert_eq!(account(&pool).await.confirmed_order, ["stopper", "F1"]);

    // Moved behind ours: now ours sees the mail first.
    api.edit("stopper", |body| body["sequence"] = json!(99));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
}

#[tokio::test]
async fn resequencing_by_satchel_itself_is_not_a_conflict() {
    let pool = pool().await;
    add_rule_at(&pool, "r1", 20, true, from(A), &["move_to_folder:f-bills"]).await;
    add_rule_at(&pool, "r2", 10, true, from(A), &["move_to_folder:f-shops"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    sqlx::query("UPDATE rules SET priority = CASE id WHEN 'r1' THEN 10 ELSE 20 END")
        .execute(&pool)
        .await
        .unwrap();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert!(links(&pool)
        .await
        .iter()
        .all(|link| link.conflict.is_none()));
    let created = api.count("create");
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(api.count("create"), created, "settled");
}

#[tokio::test]
async fn a_copy_deleted_at_the_provider_comes_back() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    api.rules.lock().unwrap().clear();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);
    assert_eq!(links(&pool).await[0].remote_id.as_deref(), Some("F2"));
}

#[tokio::test]
async fn a_refused_rule_is_recorded_on_the_rule_and_the_sync_still_settles() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    add_rule(&pool, "r2", from("b@x.test"), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(REMOTE_REJECTED.into()));
    run(&pool, &api).await.unwrap();
    let links = links(&pool).await;
    let failed: Vec<_> = links.iter().filter(|l| l.last_error.is_some()).collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].last_error.as_deref(), Some(REMOTE_REJECTED));
    assert!(!failed[0].has_attempt(), "refused: nothing was created");
    assert_eq!(
        links.iter().filter(|l| l.remote_id.is_some()).count(),
        1,
        "the other rule went out"
    );
    let state = account(&pool).await;
    assert_eq!(state.synced_generation, state.generation);
    assert_eq!(
        state.last_error.as_deref(),
        Some(REMOTE_REJECTED),
        "the account does not read as Active with nothing uploaded"
    );
}

#[tokio::test]
async fn a_missing_permission_settles_with_a_key_and_a_transient_failure_retries() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(SCOPE_MISSING.into()));
    run(&pool, &api).await.unwrap();
    assert_eq!(
        account(&pool).await.last_error.as_deref(),
        Some(SCOPE_MISSING)
    );

    bump(&pool).await;
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("503".into()));
    assert!(run(&pool, &api).await.is_err());
    let state = account(&pool).await;
    assert_eq!(
        state.last_error.as_deref(),
        Some("backend.errors.serverRules.syncFailed")
    );
    assert!(
        state.synced_generation < state.generation,
        "the queue row stays due"
    );

    run(&pool, &api).await.unwrap();
    assert!(account(&pool).await.last_error.is_none());
}

#[tokio::test]
async fn a_failed_removal_stays_visible_on_the_account_until_the_provider_confirms() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();

    set_enabled(&pool, false).await;
    *api.delete_error.lock().unwrap() = Some(SyncError::Permanent(REMOTE_REJECTED.into()));
    run(&pool, &api).await.unwrap();
    assert_eq!(
        account(&pool).await.last_error.as_deref(),
        Some(REMOTE_REJECTED)
    );
    assert_eq!(links(&pool).await.len(), 1, "cleanup is not done");
    assert!(links(&pool).await[0].holds_copy());

    // A missing permission stops the sync and is shown at account level too.
    *api.delete_error.lock().unwrap() = Some(SyncError::Permanent(SCOPE_MISSING.into()));
    bump(&pool).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(
        account(&pool).await.last_error.as_deref(),
        Some(SCOPE_MISSING)
    );
    assert_eq!(links(&pool).await.len(), 1);

    // Signing in again resumes the cleanup, whatever the requested state.
    bump(&pool).await;
    run(&pool, &api).await.unwrap();
    assert!(api.ids().is_empty());
    assert!(links(&pool).await.is_empty());
    assert!(account(&pool).await.last_error.is_none());
}

#[tokio::test]
async fn nothing_changes_when_the_list_cannot_be_read() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    *api.list_error.lock().unwrap() = Some(SyncError::Permanent(
        "outlook rules list exceeded the page limit".into(),
    ));
    set_enabled(&pool, false).await;
    assert!(run(&pool, &api).await.is_err());
    assert_eq!(api.count("delete"), 0);
    assert_eq!(links(&pool).await.len(), 1);
}

#[tokio::test]
async fn outlook_rules_follow_local_priority_and_are_reordered_when_it_changes() {
    let pool = pool().await;
    // Local priority is descending: r1 first, then r2.
    add_rule_at(&pool, "r1", 20, true, from(A), &["move_to_folder:f-bills"]).await;
    add_rule_at(&pool, "r2", 10, true, from(A), &["move_to_folder:f-shops"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    api.seed("foreign", json!({"displayName": "Mine", "sequence": 7, "conditions": {"subjectContains": ["x"]}, "actions": {"delete": true}}));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();

    let sequence = |id: &str| api.body(id)["sequence"].as_i64().unwrap();
    let first = links(&pool).await;
    let id_of = |rule: &str| {
        first
            .iter()
            .find(|link| link.rule_id == rule)
            .and_then(|link| link.remote_id.clone())
            .unwrap()
    };
    assert!(sequence(&id_of("r1")) < sequence(&id_of("r2")));
    assert_eq!(
        api.body(&id_of("r1"))["actions"]["stopProcessingRules"],
        json!(true)
    );
    assert!(api.body(&id_of("r2"))["actions"]["stopProcessingRules"].is_null());

    // Same, other way round: the priorities swap.
    sqlx::query("UPDATE rules SET priority = CASE id WHEN 'r1' THEN 10 ELSE 20 END")
        .execute(&pool)
        .await
        .unwrap();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let after = links(&pool).await;
    let id_after = |rule: &str| {
        after
            .iter()
            .find(|link| link.rule_id == rule)
            .and_then(|link| link.remote_id.clone())
            .unwrap()
    };
    assert!(sequence(&id_after("r2")) < sequence(&id_after("r1")));
    assert_eq!(
        api.body(&id_after("r2"))["actions"]["stopProcessingRules"],
        json!(true)
    );
    assert!(api.body(&id_after("r1"))["actions"]["stopProcessingRules"].is_null());
    // Satchel made no change to the stranger's rule.
    assert_eq!(api.body("foreign")["sequence"], json!(7));
    assert!(api.ids().contains(&"foreign".to_string()));
}

#[tokio::test]
async fn gmail_keeps_the_lower_of_two_overlapping_moves_local_in_both_orders() {
    for (high, low) in [("r1", "r2"), ("r2", "r1")] {
        let pool = pool().await;
        add_rule_at(&pool, high, 20, true, from(A), &["move_to_folder:f-bills"]).await;
        add_rule_at(&pool, low, 10, true, from(A), &["move_to_folder:f-shops"]).await;
        turn_on(&pool).await;
        let api = FakeApi::default();
        run(&pool, &api).await.unwrap();
        assert_eq!(api.count("create"), 1, "{high} first");
        assert_eq!(links(&pool).await[0].rule_id, high);

        // The priorities swap: the other one is the filter now.
        sqlx::query("UPDATE rules SET priority = CASE id WHEN ?1 THEN 5 ELSE 20 END")
            .bind(high)
            .execute(&pool)
            .await
            .unwrap();
        run(&pool, &api).await.unwrap();
        assert_eq!(api.ids().len(), 1);
        assert_eq!(links(&pool).await.len(), 1);
        assert_eq!(links(&pool).await[0].rule_id, low);
    }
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
    assert!(account(&pool).await.enabled);
}

#[tokio::test]
async fn a_rule_change_and_its_sync_request_are_one_transaction() {
    let pool = pool().await;
    turn_on(&pool).await;
    let queue = crate::sync::queue::SyncQueue::new();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    store::request_sync_for_changed_rules_in_transaction(&mut tx, &queue)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sync_queue WHERE action_type = 'server_rules_sync'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 0, "rolled back with the change");
    assert_eq!(account(&pool).await.generation, 1);
}

#[tokio::test]
async fn placements_say_where_each_rule_runs_for_the_rules_that_opted_in() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    add_rule(
        &pool,
        "r2",
        from("b@x.test"),
        &["mark_read", "set_priority:2"],
    )
    .await;
    add_rule_at(&pool, "r3", 0, false, from("c@x.test"), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    let context = AccountContext {
        state: account(&pool).await,
        kind: ApiKind::Gmail,
        folders: load_folders(&pool, "acc").await.unwrap(),
        links: links(&pool).await,
    };
    let rules = load_rules(&pool).await.unwrap();
    let opted = store::opted_in_rule_ids(&pool).await.unwrap();
    let placed = placements(&rules, &opted, &BTreeSet::new(), &[context]);
    let find = |id: &str| placed.iter().find(|p| p.placement.rule_id == id).unwrap();
    assert_eq!(find("r1").placement.server_account_ids, ["acc"]);
    assert!(find("r1").placement.local_reason.is_none() && !find("r1").placement.pending);
    let r2 = find("r2");
    assert!(r2.placement.server_account_ids.is_empty());
    assert_eq!(
        r2.placement.local_reason,
        Some(LocalReason::Action("set_priority".into()))
    );
    assert!(matches!(r2.placement.actions[0], ActionPlacement::Local(_)));
    // Not chosen: no placement, but it says it could run there.
    let r3 = find("r3");
    assert!(r3.eligible && r3.unsupported.is_none());
    assert!(r3.placement.actions.is_empty() && r3.placement.server_account_ids.is_empty());
    assert_eq!(find("r2").unsupported, r2.placement.local_reason);
}

#[tokio::test]
async fn a_release_made_while_a_sync_runs_is_not_overwritten() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    api.edit("F1", |body| {
        body["action"]["addLabelIds"] = json!(["TRASH"])
    });
    run(&pool, &api).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );

    // The person lets go of the copy after the sync read its state.
    let hook_pool = pool.clone();
    *api.on_first_list.lock().unwrap() = Some(Box::pin(async move {
        let queue = crate::sync::queue::SyncQueue::new();
        store::resolve_conflict(&hook_pool, &queue, "acc", "r1", store::Resolution::Release)
            .await
            .unwrap();
    }));
    assert!(run(&pool, &api).await.is_err(), "the sync starts over");
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_RELEASED),
        "the newer decision stands"
    );
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn a_stored_release_ends_only_with_the_rule() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    api.edit("F1", |body| {
        body["action"]["addLabelIds"] = json!(["TRASH"])
    });
    run(&pool, &api).await.unwrap();
    let queue = crate::sync::queue::SyncQueue::new();
    store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Release)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    sqlx::query("UPDATE rules SET is_active = 0")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(links(&pool).await.len(), 1, "an inactive rule keeps it");
    sqlx::query("DELETE FROM rules WHERE id = 'r1'")
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert!(links(&pool).await.is_empty());
}

#[tokio::test]
async fn a_copy_edited_while_the_one_before_it_is_deleted_is_kept() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    add_rule(&pool, "r2", from("b@x.test"), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.ids(), ["F1", "F2"]);

    set_enabled(&pool, false).await;
    // The list this sync read says F2 is untouched; it is edited as F1 goes.
    *api.edit_after_delete.lock().unwrap() = Some((
        "F2".into(),
        json!({"criteria": {"from": "b@x.test"}, "action": {"addLabelIds": ["TRASH"]}}),
    ));
    run(&pool, &api).await.unwrap();
    assert_eq!(
        api.ids(),
        ["F2"],
        "the edited filter is not Satchel's to delete"
    );
    let links = links(&pool).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].rule_id, "r2");
    assert_eq!(links[0].conflict.as_deref(), Some(store::CONFLICT_DRIFTED));
}

#[tokio::test]
async fn a_delete_carries_the_providers_tag_and_a_changed_tag_keeps_the_rule() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    set_enabled(&pool, false).await;
    api.stale_tags.lock().unwrap().push("F1".into());
    run(&pool, &api).await.unwrap();
    assert!(api.calls().contains(&"delete F1 tag-F1".to_string()));
    assert_eq!(api.ids(), ["F1"], "refused: changed since it was read");
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
}

#[tokio::test]
async fn nothing_goes_to_gmail_before_the_person_confirmed_its_matching() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    sqlx::query(
        "INSERT INTO provider_rule_accounts (account_id, enabled, generation, updated_at)
         VALUES ('acc', 1, 1, '2026-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 0);
    assert!(links(&pool).await.is_empty());
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        store::accounts_to_sync(&mut conn).await.unwrap().is_empty(),
        "and nothing is queued for it"
    );
    drop(conn);

    store::acknowledge_gmail_matching(&pool, "acc")
        .await
        .unwrap();
    bump(&pool).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(store::accounts_to_sync(&mut conn).await.unwrap(), ["acc"]);
}

#[tokio::test]
async fn outlook_needs_no_gmail_confirmation() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    sqlx::query(
        "INSERT INTO provider_rule_accounts (account_id, enabled, generation, updated_at)
         VALUES ('acc', 1, 1, '2026-01-01')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(api.count("create"), 1);
}

fn stopper(sequence: i64) -> Value {
    json!({"displayName": "Theirs", "sequence": sequence, "conditions": {"subjectContains": ["x"]}, "actions": {"stopProcessingRules": true}})
}

#[tokio::test]
async fn a_new_stopping_rule_ahead_of_ours_is_a_conflict_and_the_baseline_stays() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(account(&pool).await.confirmed_order, ["F1"]);

    api.seed("late", stopper(0));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
    assert_eq!(
        account(&pool).await.confirmed_order,
        ["F1"],
        "not confirmed until the person decides"
    );
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(account(&pool).await.confirmed_order, ["F1"]);
    assert_eq!(api.count("create"), 1);
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn a_stopping_rule_moved_in_front_of_ours_is_a_conflict() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    api.seed("stopper", stopper(99));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert!(
        links(&pool).await[0].conflict.is_none(),
        "behind ours: fine"
    );

    api.edit("stopper", |body| body["sequence"] = json!(0));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(
        links(&pool).await[0].conflict.as_deref(),
        Some(store::CONFLICT_DRIFTED)
    );
}

#[tokio::test]
async fn mail_is_filed_by_the_destination_of_the_confirmed_copy() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["move_to_folder:f-bills"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    let files = |folder: &'static str| {
        let pool = pool.clone();
        async move {
            let mut conn = pool.acquire().await.unwrap();
            store::rule_files_into(&mut conn, "acc", folder)
                .await
                .unwrap()
        }
    };
    assert!(files("f-bills").await);

    // The rule now says Shops; the provider still holds the Bills copy.
    sqlx::query("UPDATE rules SET actions = '[\"move_to_folder:f-shops\"]'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(files("f-bills").await);
    assert!(!files("f-shops").await, "not confirmed yet");

    // The replacement is made but its answer is lost: it may file mail.
    *api.lose_answer.lock().unwrap() = true;
    assert!(run(&pool, &api).await.is_err());
    assert!(!files("f-bills").await);
    assert!(files("f-shops").await);
}

const HOME: &str = "me@home.test";
const FORWARD: &str = "forward:me@home.test";

/// The person confirmed the forward of every rule that has one.
async fn confirm_forwards(pool: &SqlitePool) {
    let mut conn = pool.acquire().await.unwrap();
    let rules: Vec<(String, String)> = sqlx::query_as("SELECT id, actions FROM rules")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    for (id, actions) in rules {
        if let Some(forward) = store::forward_action(&actions) {
            assert!(store::confirm_server_forward(&mut conn, &id, &forward)
                .await
                .unwrap());
        }
    }
}

async fn forwards(pool: &SqlitePool) -> Vec<store::ProviderForward> {
    let mut conn = pool.acquire().await.unwrap();
    store::rule_forwards(&mut conn, "acc", "r1").await.unwrap()
}

#[tokio::test]
async fn a_forward_goes_to_gmail_only_confirmed_and_to_a_verified_address() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 0, "not confirmed");
    confirm_forwards(&pool).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 0, "not verified at Gmail");
    assert!(forwards(&pool).await.is_empty());

    *api.forwarding.lock().unwrap() = vec![HOME.into()];
    run(&pool, &api).await.unwrap();
    assert_eq!(api.body("F1")["action"], json!({"forward": HOME}));
    assert_eq!(account(&pool).await.forwarding_addresses, [HOME]);
    let record = forwards(&pool).await.remove(0);
    assert_eq!(record.remote_id.as_deref(), Some("F1"));
    assert_eq!((record.to_address.as_str(), record.until), (HOME, None));

    // The address is removed in Gmail, and the filter with it.
    api.forwarding.lock().unwrap().clear();
    api.rules.lock().unwrap().clear();
    run(&pool, &api).await.unwrap();
    assert!(forwards(&pool).await[0].until.is_some());
    assert_eq!(api.count("create"), 1);
}

#[tokio::test]
async fn a_changed_forward_needs_a_new_confirmation() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(api.ids(), ["F1"]);

    sqlx::query("UPDATE rules SET actions = '[\"forward:else@home.test\"]'")
        .execute(&pool)
        .await
        .unwrap();
    bump(&pool).await;
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert!(api.ids().is_empty(), "the old copy goes, none replaces it");
    assert!(forwards(&pool).await[0].until.is_some());
    let mut conn = pool.acquire().await.unwrap();
    assert!(!store::confirm_server_forward(&mut conn, "r1", FORWARD)
        .await
        .unwrap());
}

#[tokio::test]
async fn gmail_refusing_a_forwarding_filter_is_the_rules_problem_not_the_sign_in() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.forwarding.lock().unwrap() = vec![HOME.into()];
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(SCOPE_MISSING.into()));
    run(&pool, &api).await.unwrap();
    assert_eq!(
        account(&pool).await.last_error.as_deref(),
        Some(FORWARD_REFUSED)
    );
    assert_eq!(
        links(&pool).await[0].last_error.as_deref(),
        Some(FORWARD_REFUSED)
    );
    assert!(forwards(&pool).await.is_empty(), "it never ran");

    // Refused for this version of the rule: not sent again on its own.
    bump(&pool).await;
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);
    assert_eq!(
        account(&pool).await.last_error.as_deref(),
        Some(FORWARD_REFUSED)
    );

    // The person asks again.
    let mut conn = pool.acquire().await.unwrap();
    store::clear_forward_refusals(&mut conn, Some("acc"), None)
        .await
        .unwrap();
    drop(conn);
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);
    assert_eq!(forwards(&pool).await[0].remote_id.as_deref(), Some("F1"));
}

#[tokio::test]
async fn a_refused_forward_is_sent_again_once_the_rule_changes() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.forwarding.lock().unwrap() = vec![HOME.into()];
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(REMOTE_REJECTED.into()));
    run(&pool, &api).await.unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 1);

    sqlx::query("UPDATE rules SET trigger_config = ?")
        .bind(from("b@x.test").to_string())
        .execute(&pool)
        .await
        .unwrap();
    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);
}

#[tokio::test]
async fn a_forward_with_a_lost_answer_is_never_sent_twice() {
    for kind in [ApiKind::Graph, ApiKind::Gmail] {
        let pool = pool().await;
        add_rule(&pool, "r1", from(A), &[FORWARD]).await;
        confirm_forwards(&pool).await;
        turn_on(&pool).await;
        let api = FakeApi::default();
        *api.forwarding.lock().unwrap() = vec![HOME.into()];
        *api.create_error.lock().unwrap() = Some(SyncError::Transient("timeout".into()));
        assert!(run_kind(&pool, &api, kind).await.is_err());
        run_kind(&pool, &api, kind).await.unwrap();
        assert_eq!(forwards(&pool).await[0].until, None, "it may still land");

        let queue = crate::sync::queue::SyncQueue::new();
        let resolve = |resolution| store::resolve_conflict(&pool, &queue, "acc", "r1", resolution);
        assert!(!resolve(store::Resolution::Retry).await.unwrap());
        assert!(resolve(store::Resolution::Release).await.unwrap());
        run_kind(&pool, &api, kind).await.unwrap();
        assert_eq!(forwards(&pool).await[0].until, None, "still unaccounted");

        // Chosen anew, as saving the rule does: still no second forward.
        sqlx::query("DELETE FROM provider_rule_links WHERE conflict = 'released'")
            .execute(&pool)
            .await
            .unwrap();
        run_kind(&pool, &api, kind).await.unwrap();
        assert_eq!(api.count("create"), 1);
        assert_eq!(forwards(&pool).await.len(), 1);
        assert_eq!(
            account(&pool).await.last_error.as_deref(),
            Some(FORWARD_HELD)
        );
        assert_eq!(
            links(&pool).await[0].last_error.as_deref(),
            Some(FORWARD_HELD)
        );
    }
}

#[tokio::test]
async fn a_forwarding_create_that_never_left_holds_nothing_back() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.forwarding.lock().unwrap() = vec![HOME.into()];
    *api.create_error.lock().unwrap() = Some(SyncError::rate_limited("blocked", None));
    assert!(run(&pool, &api).await.is_err(), "the queue backs off");
    assert!(forwards(&pool).await.is_empty());
    assert!(!links(&pool).await[0].has_attempt());

    run(&pool, &api).await.unwrap();
    assert_eq!(api.count("create"), 2);
    assert_eq!(forwards(&pool).await[0].remote_id.as_deref(), Some("F1"));
}

#[tokio::test]
async fn a_provider_rule_switched_off_still_counts_as_forwarding() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();

    for enabled in [false, true] {
        api.edit("F1", |body| body["isEnabled"] = json!(enabled));
        run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
        assert_eq!(forwards(&pool).await[0].until, None, "enabled: {enabled}");
    }

    api.rules.lock().unwrap().clear();
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let records = forwards(&pool).await;
    assert!(records[0].until.is_some());
    // The copy comes back as a record of its own.
    assert_eq!(records[1].remote_id.as_deref(), Some("F2"));
}

#[tokio::test]
async fn a_forward_edited_while_the_sync_runs_is_not_sent() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    let other = pool.clone();
    *api.on_first_list.lock().unwrap() = Some(Box::pin(async move {
        sqlx::query("UPDATE rules SET actions = '[\"forward:else@home.test\"]'")
            .execute(&other)
            .await
            .unwrap();
    }));
    assert!(run_kind(&pool, &api, ApiKind::Graph).await.is_err());
    assert_eq!(api.count("create"), 0);
    assert!(forwards(&pool).await.is_empty());
}

#[tokio::test]
async fn a_confirmation_covers_the_kind_and_the_address_however_typed() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["forward:Me@Home.test"]).await;
    let mut conn = pool.acquire().await.unwrap();
    for (forward, confirmed) in [
        ("forward:me+x@home.test", false),
        ("forward_no_copy:me@home.test", false),
        (FORWARD, true),
    ] {
        assert_eq!(
            store::confirm_server_forward(&mut conn, "r1", forward)
                .await
                .unwrap(),
            confirmed,
            "{forward}"
        );
    }
    assert!(store::unconfirmed_forward_rule_ids(&mut *conn)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn two_rules_with_the_attempts_tag_prove_nothing() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("timeout".into()));
    assert!(run_kind(&pool, &api, ApiKind::Graph).await.is_err());
    let marker = links(&pool).await[0].attempt_marker.clone().unwrap();
    for (id, actions) in [
        ("same", json!({"markAsRead": true})),
        ("other", json!({"delete": true})),
    ] {
        api.seed(
            id,
            json!({"displayName": marker, "isEnabled": true, "sequence": 3,
                "conditions": {"senderContains": [A]}, "actions": actions}),
        );
    }
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert!(link.remote_id.is_none());
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));
}

#[tokio::test]
async fn an_outlook_create_with_a_lost_answer_is_adopted_by_its_tag() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.lose_answer.lock().unwrap() = true;
    assert!(run_kind(&pool, &api, ApiKind::Graph).await.is_err());
    let marker = links(&pool).await[0].attempt_marker.clone().unwrap();
    assert_eq!(api.body("F1")["displayName"], json!(marker));

    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert_eq!(link.remote_id.as_deref(), Some("F1"));
    assert!(link.conflict.is_none() && !link.has_attempt());
    assert_eq!((api.count("create"), api.count("delete")), (1, 0));
    assert_eq!(forwards(&pool).await[0].remote_id.as_deref(), Some("F1"));
}

#[tokio::test]
async fn a_rule_without_the_attempts_tag_proves_nothing() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("timeout".into()));
    assert!(run_kind(&pool, &api, ApiKind::Graph).await.is_err());
    // The same rule, made by another Satchel: same prefix, another tag.
    api.seed(
        "theirs",
        json!({"displayName": "Satchel: r1 [0123abcd]", "isEnabled": true, "sequence": 3,
            "conditions": {"senderContains": [A]}, "actions": {"markAsRead": true}}),
    );
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert!(link.remote_id.is_none());
    assert_eq!(link.conflict.as_deref(), Some(store::CONFLICT_UNRESOLVED));

    // The right tag on a rule that says something else proves nothing either.
    let marker = link.attempt_marker.unwrap();
    api.seed(
        "edited",
        json!({"displayName": marker, "isEnabled": true, "sequence": 4,
            "conditions": {"senderContains": [A]}, "actions": {"delete": true}}),
    );
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert!(links(&pool).await[0].remote_id.is_none());

    // The request lands late: now it is proven, also after being unresolved.
    api.edit("edited", |body| {
        body["actions"] = json!({"markAsRead": true})
    });
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(links(&pool).await[0].remote_id.as_deref(), Some("edited"));
    assert_eq!(api.count("delete"), 0);
}

#[tokio::test]
async fn rules_the_provider_holds_are_only_listed_whatever_they_say() {
    let pool = pool().await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    let sender = json!({"senderContains": [A]});
    api.seed(
        "plain",
        json!({"displayName": "Boss", "sequence": 1, "isEnabled": true,
            "conditions": sender, "actions": {"markAsRead": true}}),
    );
    api.seed(
        "forwards",
        json!({"displayName": "Books", "sequence": 2, "isEnabled": true,
            "conditions": sender, "actions": {"forwardTo": [{"emailAddress": {"address": HOME}}]}}),
    );
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let listed = account(&pool).await.foreign_rules;
    assert_eq!(listed.len(), 2);
    assert!(links(&pool).await.is_empty(), "nothing is taken over");
    assert_eq!((api.count("create"), api.count("delete")), (0, 0));
    let mut conn = pool.acquire().await.unwrap();
    assert!(store::rule_forwards(&mut conn, "acc", "r1")
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_proof_never_gives_a_forwarding_record_to_a_create_that_did_not_forward() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    // A forwarding create whose answer is lost: unclear, so the person lets go.
    *api.forwarding.lock().unwrap() = vec![HOME.into()];
    *api.create_error.lock().unwrap() = Some(SyncError::Transient("timeout".into()));
    assert!(run(&pool, &api).await.is_err());
    run(&pool, &api).await.unwrap();
    let queue = crate::sync::queue::SyncQueue::new();
    assert!(
        store::resolve_conflict(&pool, &queue, "acc", "r1", store::Resolution::Release)
            .await
            .unwrap()
    );
    // The rule is chosen anew, and now only marks mail read.
    sqlx::query("DELETE FROM provider_rule_links WHERE conflict = 'released'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE rules SET actions = '[\"mark_read\"]'")
        .execute(&pool)
        .await
        .unwrap();
    *api.lose_answer.lock().unwrap() = true;
    assert!(run_kind(&pool, &api, ApiKind::Graph).await.is_err());
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    let link = links(&pool).await.remove(0);
    assert_eq!(
        link.remote_id.as_deref(),
        Some("F1"),
        "the proof adopted the mark-read rule"
    );
    let records = forwards(&pool).await;
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0].remote_id, None,
        "the forwarding rule is still unaccounted for"
    );
    assert_eq!(records[0].until, None);
}

#[tokio::test]
async fn the_proof_of_a_forwarding_create_gives_its_own_record_the_id() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.lose_answer.lock().unwrap() = true;
    assert!(run_kind(&pool, &api, ApiKind::Graph).await.is_err());
    let attempt = links(&pool).await[0].attempt_id.clone().unwrap();
    assert_eq!(
        forwards(&pool).await[0].attempt_id.as_deref(),
        Some(attempt.as_str())
    );
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert_eq!(forwards(&pool).await[0].remote_id.as_deref(), Some("F1"));
}

#[tokio::test]
async fn a_create_is_not_sent_once_the_account_was_turned_off_meanwhile() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &["mark_read"]).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    let other = pool.clone();
    *api.on_first_list.lock().unwrap() = Some(Box::pin(async move {
        set_enabled(&other, false).await;
    }));
    assert!(run(&pool, &api).await.is_err());
    assert_eq!(api.count("create"), 0);
    assert!(links(&pool).await.iter().all(|link| !link.has_attempt()));
}

#[tokio::test]
async fn a_message_held_back_for_a_forward_the_provider_then_refused_goes_out_from_here() {
    let pool = pool().await;
    add_rule(&pool, "r1", from(A), &[FORWARD]).await;
    confirm_forwards(&pool).await;
    turn_on(&pool).await;
    let api = FakeApi::default();
    *api.create_error.lock().unwrap() = Some(SyncError::Permanent(REMOTE_REJECTED.into()));
    // While the create is in flight a matching message arrives; the record
    // may forward it, so it is held back provisionally.
    let other = pool.clone();
    *api.on_create.lock().unwrap() = Some(Box::pin(async move {
        sqlx::query(
            "INSERT INTO rule_forwards (account_id, rule_token, message_key, message_id, outcome,
                 provider_forward_id, created_at, updated_at)
             VALUES ('acc', ?, '<m1@x.test>', 'msg-1', 'skipped_server_live',
                 (SELECT id FROM provider_rule_forwards WHERE rule_id = 'r1'),
                 '2026-02-01', '2026-02-01')",
        )
        .bind(crate::rules::rule_token("r1"))
        .execute(&other)
        .await
        .unwrap();
    }));
    run_kind(&pool, &api, ApiKind::Graph).await.unwrap();
    assert!(forwards(&pool).await.is_empty(), "it never ran");
    let queued: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue WHERE action_type = 'rule_forward'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(queued, 1, "forwarded here, exactly once");
    let outcome: String = sqlx::query_scalar("SELECT outcome FROM rule_forwards")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(outcome, "queued");
    let payload: String =
        sqlx::query_scalar("SELECT payload FROM sync_queue WHERE action_type = 'rule_forward'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        payload.contains("<m1@x.test>") && payload.contains(HOME),
        "{payload}"
    );
}
