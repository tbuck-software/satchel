use satchel_core::db::webhooks::{
    WebhookError, WebhookFilter, WebhookRepository, WebhookUpsertRequest,
};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;

async fn pool() -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("memory db");
    sqlx::query("PRAGMA foreign_keys = ON")
        .execute(&pool)
        .await
        .expect("foreign keys");
    sqlx::migrate!("./src/db/migrations")
        .run(&pool)
        .await
        .expect("migrations");
    pool
}

async fn insert_webhook(
    pool: &SqlitePool,
    id: &str,
    url: &str,
    events_json: &str,
    enabled: i64,
    secret: Option<&str>,
    created_at: &str,
) {
    sqlx::query(
        "INSERT INTO local_webhooks
            (id, url, events_json, enabled, secret, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(url)
    .bind(events_json)
    .bind(enabled)
    .bind(secret)
    .bind(created_at)
    .bind(created_at)
    .execute(pool)
    .await
    .expect("webhook");
}

async fn insert_delivery(
    pool: &SqlitePool,
    id: &str,
    webhook_id: &str,
    attempt_count: i64,
    status: &str,
    next_attempt_at: &str,
    created_at: &str,
) {
    sqlx::query(
        "INSERT INTO webhook_deliveries
            (id, webhook_id, event_name, idempotency_key, payload_json,
             status, attempt_count, next_attempt_at, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(webhook_id)
    .bind("message.created")
    .bind(format!("key-{id}"))
    .bind("{\"id\":1}")
    .bind(status)
    .bind(attempt_count)
    .bind(next_attempt_at)
    .bind(created_at)
    .bind(created_at)
    .execute(pool)
    .await
    .expect("delivery");
}

fn request(
    id: Option<&str>,
    url: &str,
    events: Vec<&str>,
    enabled: bool,
    secret: Option<&str>,
) -> WebhookUpsertRequest {
    WebhookUpsertRequest {
        id: id.map(str::to_owned),
        name: None,
        url: url.to_owned(),
        events: events.into_iter().map(str::to_owned).collect(),
        enabled,
        secret: secret.map(str::to_owned),
        clear_secret: false,
        filter: None,
        include_preview: None,
    }
}

#[tokio::test]
async fn list_and_upsert_preserve_sorting_id_and_timestamp_semantics() {
    let pool = pool().await;
    insert_webhook(
        &pool,
        "wh-old",
        "https://old.example.test",
        "[]",
        1,
        None,
        "2026-01-01T00:00:00Z",
    )
    .await;
    insert_webhook(
        &pool,
        "wh-new",
        "https://new.example.test",
        "[]",
        0,
        None,
        "2026-02-01T00:00:00Z",
    )
    .await;
    let repository = WebhookRepository::new(&pool);

    let listed = repository.list().await.expect("webhook list");
    assert_eq!(
        listed
            .iter()
            .map(|webhook| webhook.id.as_str())
            .collect::<Vec<_>>(),
        ["wh-new", "wh-old"]
    );

    let created = repository
        .upsert(request(
            Some(""),
            "https://generated.example.test",
            vec!["message.created"],
            true,
            Some(""),
        ))
        .await
        .expect("generated webhook");
    assert!(created.id.starts_with("wh-"));
    assert_eq!(created.events_json, "[\"message.created\"]");
    assert_eq!(created.enabled, 1);
    let stored_secret: Option<String> =
        sqlx::query_scalar("SELECT secret FROM local_webhooks WHERE id = ?")
            .bind(&created.id)
            .fetch_one(&pool)
            .await
            .expect("secret");
    assert_eq!(
        stored_secret, None,
        "an explicitly empty secret is SQL NULL"
    );

    sqlx::query("UPDATE local_webhooks SET created_at = 'old-created-at' WHERE id = ?")
        .bind(&created.id)
        .execute(&pool)
        .await
        .expect("created timestamp");
    let updated = repository
        .upsert(request(
            Some(&created.id),
            "https://updated.example.test",
            vec!["message.updated"],
            false,
            Some("secret-value"),
        ))
        .await
        .expect("updated webhook");
    assert_eq!(updated.id, created.id);
    assert_eq!(updated.url, "https://updated.example.test");
    assert_eq!(updated.enabled, 0);
    assert_eq!(updated.created_at, "old-created-at");
    assert_ne!(updated.updated_at, "old-created-at");
}

#[tokio::test]
async fn enqueue_filters_enabled_subscriptions_and_skips_invalid_event_json() {
    let pool = pool().await;
    insert_webhook(
        &pool,
        "wh-match",
        "https://match.example.test",
        "[\"message.created\"]",
        1,
        None,
        "2026-01-01",
    )
    .await;
    insert_webhook(
        &pool,
        "wh-other-event",
        "https://other.example.test",
        "[\"message.deleted\"]",
        1,
        None,
        "2026-01-02",
    )
    .await;
    insert_webhook(
        &pool,
        "wh-disabled",
        "https://disabled.example.test",
        "[\"message.created\"]",
        0,
        None,
        "2026-01-03",
    )
    .await;
    insert_webhook(
        &pool,
        "wh-invalid-json",
        "https://invalid.example.test",
        "not-json",
        1,
        None,
        "2026-01-04",
    )
    .await;

    WebhookRepository::new(&pool)
        .enqueue_deliveries(
            "message.created",
            "event-1",
            &serde_json::json!({ "thread_id": "thread-1" }),
        )
        .await
        .expect("fan-out");

    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT webhook_id, event_name, idempotency_key, attempt_count
         FROM webhook_deliveries",
    )
    .fetch_all(&pool)
    .await
    .expect("deliveries");
    assert_eq!(
        rows,
        vec![(
            "wh-match".into(),
            "message.created".into(),
            "event-1".into(),
            0
        )]
    );
}

#[tokio::test]
async fn enqueue_fanout_is_atomic_when_one_delivery_insert_fails() {
    let pool = pool().await;
    insert_webhook(
        &pool,
        "wh-first",
        "https://first.example.test",
        "[\"message.created\"]",
        1,
        None,
        "2026-01-01",
    )
    .await;
    insert_webhook(
        &pool,
        "wh-fails",
        "https://fails.example.test",
        "[\"message.created\"]",
        1,
        None,
        "2026-01-02",
    )
    .await;
    sqlx::query(
        "CREATE TRIGGER fail_webhook_delivery_insert
         BEFORE INSERT ON webhook_deliveries
         WHEN NEW.webhook_id = 'wh-fails'
         BEGIN SELECT RAISE(ABORT, 'intentional fan-out failure'); END",
    )
    .execute(&pool)
    .await
    .expect("trigger");

    let error = WebhookRepository::new(&pool)
        .enqueue_deliveries("message.created", "event-atomic", &serde_json::json!({}))
        .await
        .expect_err("fan-out failure");
    assert!(matches!(error, WebhookError::Persistence(_)));
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM webhook_deliveries")
        .fetch_one(&pool)
        .await
        .expect("delivery count");
    assert_eq!(count, 0, "the transaction rolls back prior fan-out inserts");
}

#[tokio::test]
async fn delete_cascades_deliveries_with_foreign_keys_enabled() {
    let pool = pool().await;
    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .expect("foreign keys pragma");
    assert_eq!(foreign_keys, 1);
    insert_webhook(
        &pool,
        "wh-cascade",
        "https://cascade.example.test",
        "[]",
        1,
        None,
        "2026-01-01",
    )
    .await;
    insert_delivery(
        &pool,
        "delivery-cascade",
        "wh-cascade",
        0,
        "pending",
        "2020-01-01",
        "2020-01-01",
    )
    .await;

    WebhookRepository::new(&pool)
        .delete("wh-cascade")
        .await
        .expect("delete webhook");
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM webhook_deliveries WHERE webhook_id = 'wh-cascade'",
    )
    .fetch_one(&pool)
    .await
    .expect("cascade count");
    assert_eq!(count, 0);
}

#[tokio::test]
async fn load_due_filters_enabled_state_orders_and_limits_to_25() {
    let pool = pool().await;
    insert_webhook(
        &pool,
        "wh-due",
        "https://due.example.test/hook",
        "[]",
        1,
        Some("delivery-secret"),
        "2026-01-01",
    )
    .await;
    insert_webhook(
        &pool,
        "wh-disabled-due",
        "https://disabled.example.test/hook",
        "[]",
        0,
        Some("disabled-secret"),
        "2026-01-01",
    )
    .await;

    for index in 0..26 {
        let id = format!("delivery-{index:02}");
        let created_at = format!("2020-01-01T00:00:{index:02}Z");
        insert_delivery(
            &pool,
            &id,
            "wh-due",
            0,
            "pending",
            "2020-01-01",
            &created_at,
        )
        .await;
    }
    insert_delivery(
        &pool,
        "delivery-disabled",
        "wh-disabled-due",
        0,
        "pending",
        "2020-01-01",
        "2020-01-01",
    )
    .await;
    insert_delivery(
        &pool,
        "delivery-delivered",
        "wh-due",
        0,
        "delivered",
        "2020-01-01",
        "2020-01-01",
    )
    .await;
    insert_delivery(
        &pool,
        "delivery-future",
        "wh-due",
        0,
        "pending",
        "2999-01-01",
        "2020-01-01",
    )
    .await;

    let due = WebhookRepository::new(&pool)
        .load_due()
        .await
        .expect("due deliveries");
    assert_eq!(due.len(), 25);
    assert_eq!(
        due.first().map(|delivery| delivery.id.as_str()),
        Some("delivery-00")
    );
    assert_eq!(
        due.last().map(|delivery| delivery.id.as_str()),
        Some("delivery-24")
    );
    assert!(due.iter().all(|delivery| {
        delivery.url == "https://due.example.test/hook"
            && delivery.secret.as_deref() == Some("delivery-secret")
    }));
}

#[tokio::test]
async fn delivered_and_retry_updates_preserve_attempt_and_backoff_semantics() {
    let pool = pool().await;
    insert_webhook(
        &pool,
        "wh-state",
        "https://state.example.test",
        "[]",
        1,
        None,
        "2026-01-01",
    )
    .await;
    insert_delivery(
        &pool,
        "delivery-success",
        "wh-state",
        2,
        "sending",
        "2020-01-01",
        "2020-01-01",
    )
    .await;
    insert_delivery(
        &pool,
        "delivery-retry",
        "wh-state",
        1,
        "sending",
        "2020-01-01",
        "2020-01-01",
    )
    .await;
    insert_delivery(
        &pool,
        "delivery-failed",
        "wh-state",
        4,
        "sending",
        "2020-01-01",
        "2020-01-01",
    )
    .await;
    let repository = WebhookRepository::new(&pool);

    repository
        .mark_delivered("delivery-success")
        .await
        .expect("mark delivered");
    let success: (String, i64) = sqlx::query_as(
        "SELECT status, attempt_count FROM webhook_deliveries WHERE id = 'delivery-success'",
    )
    .fetch_one(&pool)
    .await
    .expect("success state");
    assert_eq!(success, ("delivered".into(), 3));

    repository
        .schedule_retry("delivery-retry", 1, "HTTP 503")
        .await
        .expect("schedule retry");
    let retry: (String, i64, String, String, String) = sqlx::query_as(
        "SELECT status, attempt_count, next_attempt_at, last_error, updated_at
         FROM webhook_deliveries WHERE id = 'delivery-retry'",
    )
    .fetch_one(&pool)
    .await
    .expect("retry state");
    assert_eq!(retry.0, "pending");
    assert_eq!(retry.1, 2);
    assert_eq!(retry.3, "HTTP 503");
    let retry_at = chrono::DateTime::parse_from_rfc3339(&retry.2).expect("retry timestamp");
    let updated_at = chrono::DateTime::parse_from_rfc3339(&retry.4).expect("updated timestamp");
    assert_eq!(retry_at - updated_at, chrono::Duration::seconds(120));

    repository
        .schedule_retry("delivery-failed", 4, "connection refused")
        .await
        .expect("schedule final retry");
    let failed: (String, i64, String, String) = sqlx::query_as(
        "SELECT status, attempt_count, next_attempt_at, updated_at
         FROM webhook_deliveries WHERE id = 'delivery-failed'",
    )
    .fetch_one(&pool)
    .await
    .expect("failed state");
    assert_eq!(failed.0, "failed");
    assert_eq!(failed.1, 5);
    let failed_next_at = chrono::DateTime::parse_from_rfc3339(&failed.2).expect("failed timestamp");
    let failed_updated_at =
        chrono::DateTime::parse_from_rfc3339(&failed.3).expect("failed updated timestamp");
    assert_eq!(
        failed_next_at - failed_updated_at,
        chrono::Duration::seconds(960)
    );
}

#[tokio::test]
async fn missing_schema_is_reported_as_a_typed_persistence_error() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("memory db");

    let error = WebhookRepository::new(&pool)
        .list()
        .await
        .expect_err("missing webhook table");
    assert!(matches!(error, WebhookError::Persistence(_)));
}

#[tokio::test]
async fn an_upsert_without_a_secret_keeps_the_stored_one() {
    let pool = pool().await;
    insert_webhook(
        &pool,
        "wh",
        "https://h.example/in",
        "[]",
        0,
        Some("signing"),
        "t",
    )
    .await;
    WebhookRepository::new(&pool)
        .upsert(WebhookUpsertRequest {
            id: Some("wh".into()),
            name: None,
            url: "https://h.example/in".into(),
            events: vec![],
            enabled: true,
            secret: None,
            clear_secret: false,
            filter: None,
            include_preview: None,
        })
        .await
        .unwrap();
    let (enabled, secret): (i64, Option<String>) =
        sqlx::query_as("SELECT enabled, secret FROM local_webhooks WHERE id = 'wh'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((enabled, secret.as_deref()), (1, Some("signing")));
}

async fn seed_thread(pool: &SqlitePool, account: &str, id: &str, state: Option<&str>) {
    sqlx::query(
        "INSERT OR IGNORE INTO accounts
            (id, display_name, email, provider, config, credentials_ref,
             sync_state, color, is_active, created_at, updated_at)
         VALUES (?, ?, ?, 'imap', '{}', 'x', '{}', 'c', 1, 't', 't')",
    )
    .bind(account)
    .bind(account)
    .bind(format!("{account}@example.test"))
    .execute(pool)
    .await
    .expect("account");
    sqlx::query(
        "INSERT INTO threads (id, account_id, last_message_date, workflow_state, created_at, updated_at)
         VALUES (?, ?, '', ?, 't', 't')",
    )
    .bind(id)
    .bind(account)
    .bind(state)
    .execute(pool)
    .await
    .expect("thread");
}

async fn set_filter(pool: &SqlitePool, id: &str, filter_json: &str) {
    sqlx::query("UPDATE local_webhooks SET filter_json = ? WHERE id = ?")
        .bind(filter_json)
        .bind(id)
        .execute(pool)
        .await
        .expect("filter");
}

async fn payloads(pool: &SqlitePool, webhook: &str) -> Vec<(String, serde_json::Value)> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT idempotency_key, payload_json FROM webhook_deliveries WHERE webhook_id = ?",
    )
    .bind(webhook)
    .fetch_all(pool)
    .await
    .expect("rows");
    rows.into_iter()
        .map(|(key, body)| (key, serde_json::from_str(&body).expect("json")))
        .collect()
}

#[tokio::test]
async fn sender_filters_match_exactly_and_a_malformed_filter_fails_closed() {
    let pool = pool().await;
    for (id, filter) in [
        ("wh-domain", r#"{"senders":["@example.org"]}"#),
        ("wh-address", r#"{"senders":["Boss@Example.org"]}"#),
        ("wh-broken", "{not json"),
        ("wh-junk", r#"{"senders":["example"]}"#),
    ] {
        insert_webhook(
            &pool,
            id,
            "https://h.example/in",
            r#"["message.received"]"#,
            1,
            None,
            "t",
        )
        .await;
        set_filter(&pool, id, filter).await;
    }
    let repo = WebhookRepository::new(&pool);
    for (from, key) in [
        ("someone@example.org", "k1"),
        ("someone@example.org.uk", "k2"),
        ("boss@example.org", "k3"),
    ] {
        repo.enqueue_deliveries(
            "message.received",
            key,
            &serde_json::json!({ "account_id": "a", "from_address": from }),
        )
        .await
        .unwrap();
    }
    let keys = |rows: Vec<(String, serde_json::Value)>| {
        let mut keys: Vec<String> = rows.into_iter().map(|(key, _)| key).collect();
        keys.sort();
        keys
    };
    assert_eq!(keys(payloads(&pool, "wh-domain").await), ["k1", "k3"]);
    assert_eq!(keys(payloads(&pool, "wh-address").await), ["k3"]);
    assert!(payloads(&pool, "wh-broken").await.is_empty());
    assert!(payloads(&pool, "wh-junk").await.is_empty());
}

#[tokio::test]
async fn thread_updates_carry_only_the_permitted_threads_and_their_state() {
    let pool = pool().await;
    seed_thread(&pool, "acc-a", "t-a", Some("done")).await;
    seed_thread(&pool, "acc-b", "t-b", None).await;
    for (id, filter) in [
        ("wh-a", r#"{"account_ids":["acc-a"]}"#),
        ("wh-all", "{}"),
        ("wh-sender", r#"{"senders":["@example.org"]}"#),
        ("wh-none", r#"{"account_ids":["acc-c"]}"#),
    ] {
        insert_webhook(
            &pool,
            id,
            "https://h.example/in",
            r#"["thread.updated"]"#,
            1,
            None,
            "t",
        )
        .await;
        set_filter(&pool, id, filter).await;
    }
    WebhookRepository::new(&pool)
        .enqueue_deliveries(
            "thread.updated",
            "ignored",
            &serde_json::json!({ "thread_ids": ["t-a", "t-b"] }),
        )
        .await
        .unwrap();

    let only_a = payloads(&pool, "wh-a").await;
    assert_eq!(only_a.len(), 1);
    assert_eq!(only_a[0].1["thread_ids"], serde_json::json!(["t-a"]));
    assert_eq!(only_a[0].1["threads"][0]["workflow_state"], "done");
    assert!(only_a[0].0.contains("t-a") && !only_a[0].0.contains("t-b"));
    let all = payloads(&pool, "wh-all").await;
    assert_eq!(all[0].1["thread_ids"], serde_json::json!(["t-a", "t-b"]));
    assert!(payloads(&pool, "wh-sender").await.is_empty());
    assert!(payloads(&pool, "wh-none").await.is_empty());
}

#[tokio::test]
async fn pending_deliveries_are_dropped_when_the_target_or_content_changes() {
    let pool = pool().await;
    let repo = WebhookRepository::new(&pool);
    let saved = repo
        .upsert(request(
            None,
            "https://old.example/in",
            vec!["message.received"],
            true,
            Some("s1"),
        ))
        .await
        .unwrap();
    let id = saved.id.clone();
    let queue = || async {
        repo.enqueue_deliveries(
            "message.received",
            &format!("k-{}", uuid::Uuid::new_v4()),
            &serde_json::json!({ "account_id": "a" }),
        )
        .await
        .unwrap();
    };
    let pending = || async {
        let (n,): (i64,) = sqlx::query_as(
            "SELECT COUNT(*) FROM webhook_deliveries WHERE webhook_id = ? AND status = 'pending'",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
        n
    };
    let edit = |mutate: fn(&mut WebhookUpsertRequest)| {
        let mut req = request(
            Some(&id),
            "https://old.example/in",
            vec!["message.received"],
            true,
            None,
        );
        mutate(&mut req);
        req
    };

    queue().await;
    repo.upsert(edit(|r| r.enabled = false)).await.unwrap();
    assert_eq!(pending().await, 1, "a toggle keeps the queue");
    repo.upsert(edit(|r| r.enabled = true)).await.unwrap();

    repo.upsert(edit(|r| r.url = "https://new.example/in".into()))
        .await
        .unwrap();
    assert_eq!(pending().await, 0, "new endpoint");

    for change in [
        (|r: &mut WebhookUpsertRequest| r.secret = Some("s2".into()))
            as fn(&mut WebhookUpsertRequest),
        |r| r.include_preview = Some(true),
        |r| {
            r.filter = Some(WebhookFilter {
                account_ids: vec!["a".into()],
                senders: vec![],
                folders: vec![],
            })
        },
    ] {
        queue().await;
        assert_eq!(pending().await, 1);
        let mut req = edit(|r| r.url = "https://new.example/in".into());
        change(&mut req);
        repo.upsert(req).await.unwrap();
        assert_eq!(pending().await, 0);
    }
}

async fn put_in_folder(pool: &SqlitePool, thread: &str, folder: &str) {
    let account: String = sqlx::query_scalar("SELECT account_id FROM threads WHERE id = ?")
        .bind(thread)
        .fetch_one(pool)
        .await
        .expect("thread account");
    sqlx::query(
        "INSERT OR IGNORE INTO folders (id, account_id, name, full_path, folder_type, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'custom', 't', 't')",
    )
    .bind(folder)
    .bind(&account)
    .bind(folder)
    .bind(folder)
    .execute(pool)
    .await
    .expect("folder");
    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, created_at, updated_at)
         VALUES (?, ?, ?, ?, 'a@b.test', '[]', 't', 't', 't')",
    )
    .bind(format!("m-{thread}-{folder}"))
    .bind(&account)
    .bind(folder)
    .bind(thread)
    .execute(pool)
    .await
    .expect("message");
}

#[tokio::test]
async fn a_filter_with_an_unknown_field_is_unreadable_and_admits_nothing() {
    assert!(WebhookFilter::parse("{}").is_some());
    assert!(WebhookFilter::parse(r#"{"folders":["f"]}"#).is_some());
    assert!(WebhookFilter::parse(r#"{"accountIds":["a"]}"#).is_none());
    assert!(WebhookFilter::parse(r#"{"account_ids":[""]}"#).is_none());
    assert!(WebhookFilter::parse("{not json").is_none());

    let pool = pool().await;
    insert_webhook(
        &pool,
        "wh",
        "https://h.example/in",
        r#"["message.received"]"#,
        1,
        None,
        "t",
    )
    .await;
    set_filter(&pool, "wh", r#"{"accountIds":["a"]}"#).await;
    WebhookRepository::new(&pool)
        .enqueue_deliveries(
            "message.received",
            "k",
            &serde_json::json!({ "account_id": "other", "from_address": "x@y.test" }),
        )
        .await
        .unwrap();
    assert!(payloads(&pool, "wh").await.is_empty());
}

#[tokio::test]
async fn folder_filters_admit_only_threads_in_those_folders() {
    let pool = pool().await;
    seed_thread(&pool, "acc", "t-in", None).await;
    seed_thread(&pool, "acc", "t-out", None).await;
    put_in_folder(&pool, "t-in", "f-1").await;
    put_in_folder(&pool, "t-out", "f-2").await;
    insert_webhook(
        &pool,
        "wh",
        "https://h.example/in",
        r#"["thread.updated","message.received"]"#,
        1,
        None,
        "t",
    )
    .await;
    set_filter(&pool, "wh", r#"{"folders":["f-1","f-unknown"]}"#).await;
    let repo = WebhookRepository::new(&pool);
    repo.enqueue_deliveries(
        "thread.updated",
        "k1",
        &serde_json::json!({ "thread_ids": ["t-in", "t-out"] }),
    )
    .await
    .unwrap();
    repo.enqueue_deliveries(
        "message.received",
        "k2",
        &serde_json::json!({ "event_id": "m-t-out-f-2", "account_id": "acc", "thread_id": "t-out", "from_address": "a@b.test" }),
    )
    .await
    .unwrap();
    let rows = payloads(&pool, "wh").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1["thread_ids"], serde_json::json!(["t-in"]));
}

#[tokio::test]
async fn thread_updates_report_the_state_the_event_carries() {
    let pool = pool().await;
    // The row has already moved back (an Undo) by the time the event is dispatched.
    seed_thread(&pool, "acc", "t", Some("inbox")).await;
    insert_webhook(
        &pool,
        "wh",
        "https://h.example/in",
        r#"["thread.updated"]"#,
        1,
        None,
        "t",
    )
    .await;
    WebhookRepository::new(&pool)
        .enqueue_deliveries(
            "thread.updated",
            "k",
            &serde_json::json!({
                "thread_ids": ["t"],
                "threads": [{ "id": "t", "workflow_state": "done", "snooze_until": null }],
            }),
        )
        .await
        .unwrap();
    let rows = payloads(&pool, "wh").await;
    assert_eq!(rows[0].1["threads"][0]["workflow_state"], "done");
}

#[tokio::test]
async fn a_batch_never_sends_a_delivery_that_was_dropped_after_it_was_loaded() {
    let pool = pool().await;
    let repo = WebhookRepository::new(&pool);
    let saved = repo
        .upsert(request(
            None,
            "https://old.example/in",
            vec!["message.received"],
            true,
            Some("s"),
        ))
        .await
        .unwrap();
    for key in ["k1", "k2"] {
        repo.enqueue_deliveries(
            "message.received",
            key,
            &serde_json::json!({ "account_id": "a", "preview": "old preview" }),
        )
        .await
        .unwrap();
    }
    // The worker loaded both, then the user turned previews off.
    let batch = repo.load_due().await.unwrap();
    assert_eq!(batch.len(), 2);
    let first = repo.claim(&batch[0].id).await.unwrap();
    assert!(first.is_some());
    assert!(
        repo.claim(&batch[0].id).await.unwrap().is_none(),
        "claimed once"
    );
    let mut edit = request(
        Some(&saved.id),
        "https://old.example/in",
        vec!["message.received"],
        true,
        None,
    );
    edit.include_preview = Some(true);
    repo.upsert(edit).await.unwrap();
    assert!(
        repo.claim(&batch[1].id).await.unwrap().is_none(),
        "dropped by the edit"
    );
    let (left,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM webhook_deliveries WHERE status = 'pending'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
    // The claimed one stays visible in the history.
    let history = repo.deliveries(&saved.id, 10).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].status, "sending");
}

#[tokio::test]
async fn a_claim_left_by_a_crash_is_retried() {
    let pool = pool().await;
    insert_webhook(&pool, "wh", "https://h.example/in", "[]", 1, None, "t").await;
    insert_delivery(&pool, "d", "wh", 0, "sending", "2020-01-01", "2020-01-01").await;
    let repo = WebhookRepository::new(&pool);
    // updated_at 2020 is far past the stale limit.
    let batch = repo.load_due().await.unwrap();
    assert_eq!(batch.len(), 1);
    assert!(repo.claim("d").await.unwrap().is_some());
}

#[tokio::test]
async fn a_folder_filter_checks_the_message_not_the_rest_of_its_thread() {
    let pool = pool().await;
    seed_thread(&pool, "acc", "t", None).await;
    // An old message in Projects, the new one in the Inbox.
    put_in_folder(&pool, "t", "projects").await;
    put_in_folder(&pool, "t", "inbox").await;
    insert_webhook(
        &pool,
        "wh",
        "https://h.example/in",
        r#"["message.received"]"#,
        1,
        None,
        "t",
    )
    .await;
    set_filter(&pool, "wh", r#"{"folders":["projects"]}"#).await;
    let repo = WebhookRepository::new(&pool);
    let event = |id: &str| serde_json::json!({ "event_id": id, "account_id": "acc", "thread_id": "t", "from_address": "a@b.test" });
    repo.enqueue_deliveries("message.received", "new", &event("m-t-inbox"))
        .await
        .unwrap();
    // No id, or one that resolves to nothing, fails closed.
    repo.enqueue_deliveries(
        "message.received",
        "anon",
        &serde_json::json!({ "account_id": "acc", "thread_id": "t" }),
    )
    .await
    .unwrap();
    repo.enqueue_deliveries("message.received", "gone", &event("m-missing"))
        .await
        .unwrap();
    assert!(payloads(&pool, "wh").await.is_empty());
    repo.enqueue_deliveries("message.received", "old", &event("m-t-projects"))
        .await
        .unwrap();
    assert_eq!(payloads(&pool, "wh").await.len(), 1);
}

#[tokio::test]
async fn a_delivery_in_flight_when_the_url_changes_is_superseded_not_retried() {
    let pool = pool().await;
    let repo = WebhookRepository::new(&pool);
    let saved = repo
        .upsert(request(
            None,
            "https://old.example/in",
            vec!["message.received"],
            true,
            Some("s"),
        ))
        .await
        .unwrap();
    repo.enqueue_deliveries(
        "message.received",
        "k",
        &serde_json::json!({ "account_id": "a" }),
    )
    .await
    .unwrap();
    let due = repo.load_due().await.unwrap();
    let claimed = repo.claim(&due[0].id).await.unwrap().expect("claimed");
    assert_eq!(claimed.url, "https://old.example/in");
    // The request is out; the user moves the webhook meanwhile.
    repo.upsert(request(
        Some(&saved.id),
        "https://new.example/in",
        vec!["message.received"],
        true,
        None,
    ))
    .await
    .unwrap();
    repo.schedule_retry(&claimed.id, claimed.attempt_count, "timeout")
        .await
        .unwrap();
    let history = repo.deliveries(&saved.id, 10).await.unwrap();
    assert_eq!(history[0].status, "superseded");
    assert!(repo.load_due().await.unwrap().is_empty());
    // A setting that does not shape deliveries leaves the revision alone.
    let before: i64 = sqlx::query_scalar("SELECT config_revision FROM local_webhooks")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut same = request(
        Some(&saved.id),
        "https://new.example/in",
        vec!["message.received"],
        false,
        None,
    );
    same.name = Some("renamed".into());
    repo.upsert(same).await.unwrap();
    let after: i64 = sqlx::query_scalar("SELECT config_revision FROM local_webhooks")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn a_pending_delivery_of_an_older_revision_is_superseded_at_the_claim() {
    let pool = pool().await;
    insert_webhook(&pool, "wh", "https://h.example/in", "[]", 1, None, "t").await;
    insert_delivery(&pool, "d", "wh", 0, "pending", "2020-01-01", "2020-01-01").await;
    sqlx::query("UPDATE local_webhooks SET config_revision = 3")
        .execute(&pool)
        .await
        .unwrap();
    let repo = WebhookRepository::new(&pool);
    assert!(repo.load_due().await.unwrap().is_empty());
    assert!(repo.claim("d").await.unwrap().is_none());
    let status: String = sqlx::query_scalar("SELECT status FROM webhook_deliveries WHERE id = 'd'")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "superseded");
}

#[tokio::test]
async fn a_sender_rule_with_stray_delimiters_stays_unreadable_through_a_rename() {
    let pool = pool().await;
    let repo = WebhookRepository::new(&pool);
    let saved = repo
        .upsert(request(
            None,
            "https://h.example/in",
            vec!["message.received"],
            true,
            None,
        ))
        .await
        .unwrap();
    assert!(WebhookFilter::parse(r#"{"senders":["@example.org,"]}"#).is_none());
    assert!(WebhookFilter::parse(r#"{"senders":["a@example.org;"]}"#).is_none());
    assert!(WebhookFilter::parse(r#"{"senders":["@example.org"]}"#).is_some());
    set_filter(&pool, &saved.id, r#"{"senders":["@example.org,"]}"#).await;
    let listed = repo.list().await.unwrap();
    assert!(listed[0].filter.is_none(), "reported as unreadable");

    // A rename sends no filter; it must not turn the stored one into "everything".
    let mut rename = request(
        Some(&saved.id),
        "https://h.example/in",
        vec!["message.received"],
        true,
        None,
    );
    rename.name = Some("renamed".into());
    repo.upsert(rename).await.unwrap();
    let listed = repo.list().await.unwrap();
    assert_eq!(listed[0].name, "renamed");
    assert!(listed[0].filter.is_none());
    assert_eq!(listed[0].filter_json, r#"{"senders":["@example.org,"]}"#);
    repo.enqueue_deliveries(
        "message.received",
        "k",
        &serde_json::json!({ "account_id": "a", "from_address": "x@y.test" }),
    )
    .await
    .unwrap();
    assert!(payloads(&pool, &saved.id).await.is_empty());
}

#[tokio::test]
async fn crash_recovery_supersedes_a_claim_whose_settings_changed_and_prunes_it() {
    let pool = pool().await;
    insert_webhook(&pool, "wh", "https://h.example/in", "[]", 1, None, "t").await;
    insert_delivery(
        &pool,
        "same",
        "wh",
        0,
        "sending",
        "2020-01-01",
        "2020-01-01",
    )
    .await;
    insert_delivery(
        &pool,
        "moved",
        "wh",
        0,
        "sending",
        "2020-01-01",
        "2020-01-01",
    )
    .await;
    sqlx::query("UPDATE webhook_deliveries SET config_revision = 4 WHERE id = 'moved'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE local_webhooks SET config_revision = 4")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE webhook_deliveries SET config_revision = 3 WHERE id = 'same'")
        .execute(&pool)
        .await
        .unwrap();
    let repo = WebhookRepository::new(&pool);
    // `same` was built for revision 3, `moved` for the current 4: the older
    // one is the stale one.
    let due = repo.load_due().await.unwrap();
    assert_eq!(
        due.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        ["moved"]
    );
    let status = |id: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT status FROM webhook_deliveries WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(status("same").await, "superseded");
    assert_eq!(status("moved").await, "pending");
    // Nothing is left behind as pending for a revision that is gone, and the
    // superseded row ages out with the delivered ones.
    sqlx::query("UPDATE webhook_deliveries SET updated_at = '2020-01-01' WHERE id = 'same'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(repo.prune().await.unwrap(), 1);
}
