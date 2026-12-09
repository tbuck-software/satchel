use satchel_lib::commands::sources::{
    create_source_inner, ingest_source_inner, publish_source_event, CreateSourceInput, IngestItem,
};
use satchel_lib::events::bus::{AppEvent, EventBus};
use sqlx::sqlite::SqlitePoolOptions;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Give this process a credential key, without touching the environment.
///
/// `create_source_inner` writes an account row, and credentials are refused
/// rather than stored in the clear (SEC-10). A test process has no keychain
/// entry, so the file fallback is seeded directly: setting
/// `SATCHEL_ALLOW_PLAINTEXT_KEY_FALLBACK` instead would be a `set_var` racing
/// every other test thread's `var` — which is exactly how this flaked.
fn init_credential_key() {
    use std::sync::OnceLock;
    static PROFILE: OnceLock<tempfile::TempDir> = OnceLock::new();
    let profile = PROFILE.get_or_init(|| {
        let dir = tempfile::tempdir().expect("temp profile");
        // Base64 of 32 bytes, the shape `load_existing_file_master_key` reads.
        std::fs::write(
            dir.path().join("pgp-master-key-v1"),
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [7_u8; 32]),
        )
        .expect("seed master key");
        dir
    });
    satchel_core::utils::crypto::init_master_key(profile.path()).expect("credential key");
}

#[tokio::test]
async fn source_ingest_is_idempotent_and_uses_unified_threads() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../crates/satchel-core/src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    init_credential_key();
    let source = create_source_inner(
        &pool,
        None,
        CreateSourceInput {
            name: "CI".into(),
            kind: "webhook".into(),
            identity: "ci".into(),
            color: None,
            config: serde_json::json!({}),
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    let item = IngestItem {
        external_id: Some("build-1".into()),
        thread_key: Some("main".into()),
        title: "Build failed".into(),
        author: None,
        body: Some("tests".into()),
        body_html: None,
        timestamp: None,
        level: Some("error".into()),
        url: None,
        data: None,
    };
    let first = ingest_source_inner(&pool, &source.id, item.clone())
        .await
        .unwrap();
    let second = ingest_source_inner(&pool, &source.id, item).await.unwrap();
    assert!(first.created);
    assert!(!second.created);
    assert_eq!(first.thread_id, second.thread_id);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE account_id=?")
        .bind(&source.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let priority: i64 = sqlx::query_scalar("SELECT priority FROM threads WHERE id=?")
        .bind(first.thread_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(priority, 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_source_ingest_returns_one_create_and_one_dedup() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("concurrent.sqlite");
    let pool = SqlitePoolOptions::new()
        .max_connections(2)
        .connect(&format!("sqlite://{}?mode=rwc", database.display()))
        .await
        .unwrap();
    sqlx::migrate!("../crates/satchel-core/src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    init_credential_key();
    let source = create_source_inner(
        &pool,
        None,
        CreateSourceInput {
            name: "Concurrent CI".into(),
            kind: "webhook".into(),
            identity: "concurrent-ci".into(),
            color: None,
            config: serde_json::json!({}),
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    let item = IngestItem {
        external_id: Some("same-delivery".into()),
        thread_key: Some("main".into()),
        title: "Build status".into(),
        author: None,
        body: None,
        body_html: None,
        timestamp: None,
        level: Some("info".into()),
        url: None,
        data: None,
    };
    let first_pool = pool.clone();
    let first_source = source.id.clone();
    let first_item = item.clone();
    let first =
        tokio::spawn(
            async move { ingest_source_inner(&first_pool, &first_source, first_item).await },
        );
    let second_pool = pool.clone();
    let second_source = source.id.clone();
    let second =
        tokio::spawn(async move { ingest_source_inner(&second_pool, &second_source, item).await });
    let first = first.await.unwrap().unwrap();
    let second = second.await.unwrap().unwrap();
    assert_ne!(first.created, second.created);
    assert_eq!(first.thread_id, second.thread_id);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE account_id=?")
        .bind(&source.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn source_payload_limit_is_enforced() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../crates/satchel-core/src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    init_credential_key();
    let source = create_source_inner(
        &pool,
        None,
        CreateSourceInput {
            name: "Script".into(),
            kind: "script".into(),
            identity: "job".into(),
            color: None,
            config: serde_json::json!({}),
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    let item = IngestItem {
        external_id: None,
        thread_key: None,
        title: "Large".into(),
        author: None,
        body: Some("x".repeat(300_000)),
        body_html: None,
        timestamp: None,
        level: None,
        url: None,
        data: None,
    };
    assert!(ingest_source_inner(&pool, &source.id, item).await.is_err());
}

#[tokio::test]
async fn successful_webhook_ingest_publishes_the_existing_incoming_event() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../crates/satchel-core/src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    init_credential_key();
    let source = create_source_inner(
        &pool,
        None,
        CreateSourceInput {
            name: "Monitoring".into(),
            kind: "webhook".into(),
            identity: "monitoring".into(),
            color: None,
            config: serde_json::json!({"notify":true}),
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    let item = IngestItem {
        external_id: Some("alert-1".into()),
        thread_key: None,
        title: "Backup failed".into(),
        author: Some("Backup".into()),
        body: Some("Disk unavailable".into()),
        body_html: None,
        timestamp: None,
        level: Some("error".into()),
        url: None,
        data: None,
    };
    let result = ingest_source_inner(&pool, &source.id, item.clone())
        .await
        .unwrap();
    let events = EventBus::new(4);
    let mut receiver = events.subscribe();
    publish_source_event(&pool, &events, &source.id, &item, &result).await;

    // The list refresh comes first, then the alert.
    assert!(matches!(
        receiver.recv().await.unwrap(),
        AppEvent::ThreadsUpdated(_)
    ));
    match receiver.recv().await.unwrap() {
        AppEvent::NewMail {
            thread_id, subject, ..
        } => {
            assert_eq!(thread_id, result.thread_id);
            assert_eq!(subject, "Backup failed");
        }
        event => panic!("unexpected event: {event:?}"),
    }
}

#[tokio::test]
async fn rss_initial_watermark_subsequent_item_and_conditional_get_work_end_to_end() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        for attempt in 0..3 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let read = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..read]);
            let (status, etag, body) = match attempt {
                0 => (
                    "200 OK",
                    "v1",
                    "<rss><channel><item><title>Old</title><guid>old</guid><pubDate>Wed, 15 Jul 2026 10:00:00 +0000</pubDate></item><item><title>Current</title><guid>current</guid><pubDate>Thu, 16 Jul 2026 10:00:00 +0000</pubDate></item></channel></rss>",
                ),
                1 => {
                    assert!(request.contains("if-none-match: v1") || request.contains("If-None-Match: v1"));
                    (
                        "200 OK",
                        "v2",
                        "<rss><channel><item><title>Next</title><guid>next</guid><pubDate>Fri, 17 Jul 2026 10:00:00 +0000</pubDate></item><item><title>Current</title><guid>current</guid><pubDate>Thu, 16 Jul 2026 10:00:00 +0000</pubDate></item></channel></rss>",
                    )
                }
                _ => {
                    assert!(request.contains("if-none-match: v2") || request.contains("If-None-Match: v2"));
                    ("304 Not Modified", "v2", "")
                }
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nETag: {etag}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../crates/satchel-core/src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    init_credential_key();
    let source = create_source_inner(
        &pool,
        None,
        CreateSourceInput {
            name: "Feed".into(),
            kind: "rss".into(),
            identity: format!("http://feed.test:{}/feed", address.port()),
            color: None,
            config: serde_json::json!({"poll_minutes":30,"notify":false}),
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    // The guard refuses loopback by design; the seam maps the name to the server.
    let client_for = |_target: reqwest::Url| async move {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .resolve("feed.test", address)
            .build()
            .map_err(|error| error.to_string())
    };
    satchel_lib::commands::sources::poll_rss_with_client(&pool, &source.id, true, &client_for)
        .await
        .unwrap();
    let initial_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE account_id=?")
        .bind(&source.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(initial_count, 1);
    assert_eq!(
        satchel_lib::commands::sources::poll_rss_with_client(&pool, &source.id, false, &client_for)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        satchel_lib::commands::sources::poll_rss_with_client(&pool, &source.id, false, &client_for)
            .await
            .unwrap(),
        0
    );
    let final_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE account_id=?")
        .bind(&source.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(final_count, 2);
    server.await.unwrap();
}

async fn memory_pool() -> sqlx::SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("../crates/satchel-core/src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    init_credential_key();
    pool
}

async fn feed(
    pool: &sqlx::SqlitePool,
    config: serde_json::Value,
) -> satchel_lib::commands::sources::SourceDto {
    create_source_inner(
        pool,
        None,
        CreateSourceInput {
            name: "Blog".into(),
            kind: "rss".into(),
            identity: "https://feed.test/rss".into(),
            color: None,
            config,
            local_network_origin: None,
        },
    )
    .await
    .unwrap()
}

async fn listed_ids(pool: &sqlx::SqlitePool, section: &str) -> Vec<String> {
    use satchel_core::db::threads::{ThreadListRequest, ThreadRepository};
    ThreadRepository::new(pool)
        .list(ThreadListRequest {
            mailbox_kind: Some("section".into()),
            mailbox_value: Some(section.into()),
            ..Default::default()
        })
        .await
        .unwrap()
        .threads
        .into_iter()
        .map(|thread| thread.id)
        .collect()
}

fn item(id: &str) -> IngestItem {
    IngestItem {
        external_id: Some(id.into()),
        thread_key: None,
        title: format!("Article {id}"),
        author: None,
        body: Some("text".into()),
        body_html: None,
        timestamp: None,
        level: None,
        url: Some("https://example.test/a".into()),
        data: None,
    }
}

/// The owner's default: a new feed fills the Feeds list, not the Inbox, until
/// the feed is switched to "also deliver to the Inbox".
#[tokio::test]
async fn a_new_feed_stays_out_of_the_inbox_until_asked() {
    use satchel_lib::commands::sources::{update_source_inner, UpdateSourceInput};
    let pool = memory_pool().await;
    let source = feed(&pool, serde_json::json!({})).await;
    assert!(!source.deliver_to_inbox);
    let thread = ingest_source_inner(&pool, &source.id, item("one"))
        .await
        .unwrap()
        .thread_id;

    assert_eq!(
        listed_ids(&pool, "feeds").await,
        std::slice::from_ref(&thread)
    );
    assert!(listed_ids(&pool, "inbox").await.is_empty());

    let update = |deliver| UpdateSourceInput {
        id: source.id.clone(),
        name: None,
        color: None,
        poll_minutes: None,
        notify: None,
        deliver_to_inbox: Some(deliver),
        paused: None,
        allow_local_network: None,
        local_network_origin: None,
    };
    let smart_total = |pool: sqlx::SqlitePool| async move {
        satchel_core::db::threads::ThreadRepository::new(&pool)
            .smart_inbox_summary(None)
            .await
            .unwrap()
            .total_count
    };
    assert_eq!(smart_total(pool.clone()).await, 0);
    update_source_inner(&pool, update(true)).await.unwrap();
    // The Smart Inbox counts what the Inbox list shows.
    assert_eq!(smart_total(pool.clone()).await, 1);
    let folder_type: String = sqlx::query_scalar("SELECT folder_type FROM folders WHERE id = ?")
        .bind(format!("fld-{}", source.id))
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(folder_type, "inbox");
    assert_eq!(
        listed_ids(&pool, "inbox").await,
        std::slice::from_ref(&thread)
    );
    update_source_inner(&pool, update(false)).await.unwrap();
    assert!(listed_ids(&pool, "inbox").await.is_empty());
    assert_eq!(smart_total(pool.clone()).await, 0);

    // Done leaves the Feeds list too.
    sqlx::query("UPDATE threads SET workflow_state = 'done' WHERE id = ?")
        .bind(&thread)
        .execute(&pool)
        .await
        .unwrap();
    assert!(listed_ids(&pool, "feeds").await.is_empty());
}

/// `accounts.config` is ciphertext. The list used to hand it to the webview,
/// which read an empty object and showed every feed at 30 minutes.
#[tokio::test]
async fn the_list_reports_the_decrypted_settings_and_updates_keep_the_rest() {
    use satchel_lib::commands::sources::{
        list_sources_inner, update_source_inner, UpdateSourceInput,
    };
    let pool = memory_pool().await;
    let source = feed(
        &pool,
        serde_json::json!({"poll_minutes": 15, "notify": true}),
    )
    .await;
    let listed = &list_sources_inner(&pool).await.unwrap()[0];
    assert_eq!(
        (listed.poll_minutes, listed.notify, listed.paused),
        (15, true, false)
    );
    // Which key depends on whether the sandbox resolves the fixture host.
    assert!(listed
        .last_sync_error
        .as_deref()
        .is_some_and(|key| key.starts_with("backend.errors.feed")));

    let updated = update_source_inner(
        &pool,
        UpdateSourceInput {
            id: source.id.clone(),
            name: Some("  Renamed ".into()),
            color: None,
            poll_minutes: Some(1),
            notify: None,
            deliver_to_inbox: None,
            paused: Some(true),
            allow_local_network: None,
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.display_name, "Renamed");
    // Clamped to the floor; notify survives an update that does not name it.
    assert_eq!(
        (updated.poll_minutes, updated.notify, updated.paused),
        (5, true, true)
    );
}

/// An entry the validator refuses used to abort the poll before `seen` was
/// stored, so the same entry blocked every later one on every poll.
#[tokio::test]
async fn a_malformed_item_does_not_block_the_others() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            let body = "<rss><channel>\
                <item><title>Good</title><guid>good</guid><link>https://example.test/g</link><pubDate>Fri, 17 Jul 2026 10:00:00 +0000</pubDate></item>\
                <item><title>Bad</title><guid>bad</guid><link>javascript:alert(1)</link><pubDate>Thu, 16 Jul 2026 10:00:00 +0000</pubDate></item>\
                <item><title>Split\nacross lines</title><guid>lines</guid><pubDate>Wed, 15 Jul 2026 10:00:00 +0000</pubDate>\
                <description>&lt;p&gt;Escaped &lt;b&gt;markup&lt;/b&gt;&lt;/p&gt;</description></item></channel></rss>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let pool = memory_pool().await;
    let source = create_source_inner(
        &pool,
        None,
        CreateSourceInput {
            name: "Feed".into(),
            kind: "rss".into(),
            identity: format!("http://feed.test:{}/feed", address.port()),
            color: None,
            config: serde_json::json!({}),
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    let client_for = |_target: reqwest::Url| async move {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .resolve("feed.test", address)
            .build()
            .map_err(|error| error.to_string())
    };
    // The first poll takes only the newest item; the second takes the rest.
    satchel_lib::commands::sources::poll_rss_with_client(&pool, &source.id, true, &client_for)
        .await
        .unwrap();
    sqlx::query("UPDATE accounts SET sync_state = json_remove(sync_state, '$.rss_seen', '$.rss_watermark') WHERE id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    satchel_lib::commands::sources::poll_rss_with_client(&pool, &source.id, false, &client_for)
        .await
        .unwrap();

    let subjects: Vec<String> =
        sqlx::query_scalar("SELECT subject FROM messages WHERE account_id = ? ORDER BY subject")
            .bind(&source.id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(subjects, ["Good", "Split across lines"]);
    let html: String =
        sqlx::query_scalar("SELECT body_html FROM messages WHERE subject = 'Split across lines'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(html, "<p>Escaped <b>markup</b></p>");
}

async fn folder_row(pool: &sqlx::SqlitePool, id: &str) -> (String, String) {
    sqlx::query_as("SELECT name, folder_type FROM folders WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The delivery switch used to rewrite every folder of the account, so a
/// trashed article's folder turned into "Feed" or "Inbox".
#[tokio::test]
async fn the_delivery_switch_leaves_trash_and_archive_alone() {
    use satchel_lib::commands::sources::{update_source_inner, UpdateSourceInput};
    let pool = memory_pool().await;
    let source = feed(&pool, serde_json::json!({})).await;
    for (id, name, kind) in [
        ("trash-x", "Trash", "trash"),
        ("arch-x", "Archive", "archive"),
    ] {
        sqlx::query("INSERT INTO folders (id,account_id,name,full_path,folder_type,remote_id,message_count,unread_count,sync_enabled,sort_order,created_at,updated_at) VALUES (?,?,?,?,?,?,0,0,1,0,'','')")
            .bind(id).bind(&source.id).bind(name).bind(name).bind(kind).bind(name)
            .execute(&pool).await.unwrap();
    }
    let trashed = ingest_source_inner(&pool, &source.id, item("gone"))
        .await
        .unwrap();
    sqlx::query("UPDATE messages SET folder_id = 'trash-x' WHERE id = ?")
        .bind(&trashed.message_id)
        .execute(&pool)
        .await
        .unwrap();
    for deliver in [true, false, true] {
        update_source_inner(
            &pool,
            UpdateSourceInput {
                id: source.id.clone(),
                name: None,
                color: None,
                poll_minutes: None,
                notify: None,
                deliver_to_inbox: Some(deliver),
                paused: None,
                allow_local_network: None,
                local_network_origin: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(
            folder_row(&pool, "trash-x").await,
            ("Trash".into(), "trash".into())
        );
        assert_eq!(
            folder_row(&pool, "arch-x").await,
            ("Archive".into(), "archive".into())
        );
        assert_eq!(
            folder_row(&pool, &format!("fld-{}", source.id)).await,
            ("Feed".into(), if deliver { "inbox" } else { "feed" }.into())
        );
    }
    // New articles land in the feed's own folder, not in whichever row came first.
    let fresh = ingest_source_inner(&pool, &source.id, item("fresh"))
        .await
        .unwrap();
    let folder: String = sqlx::query_scalar("SELECT folder_id FROM messages WHERE id = ?")
        .bind(&fresh.message_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(folder, format!("fld-{}", source.id));
}

#[tokio::test]
async fn concurrent_edits_of_different_fields_both_survive() {
    use satchel_lib::commands::sources::{
        list_sources_inner, update_source_inner, UpdateSourceInput,
    };
    let pool = memory_pool().await;
    let source = feed(&pool, serde_json::json!({})).await;
    let edit = |notify, paused| UpdateSourceInput {
        id: source.id.clone(),
        name: None,
        color: None,
        poll_minutes: None,
        notify,
        deliver_to_inbox: None,
        paused,
        allow_local_network: None,
        local_network_origin: None,
    };
    let (a, b) = tokio::join!(
        update_source_inner(&pool, edit(Some(true), None)),
        update_source_inner(&pool, edit(None, Some(true)))
    );
    a.unwrap();
    b.unwrap();
    let listed = &list_sources_inner(&pool).await.unwrap()[0];
    assert!(listed.notify && listed.paused);
}

#[tokio::test]
async fn article_events_do_not_depend_on_the_notification_setting_and_previews_are_bounded() {
    use satchel_lib::commands::sources::IngestResult;
    let pool = memory_pool().await;
    let quiet = feed(&pool, serde_json::json!({"notify": false})).await;
    let loud = feed(&pool, serde_json::json!({"notify": true})).await;
    let mut article = item("long");
    article.body = Some(format!("{} end", "word ".repeat(400)));
    let events = EventBus::new(16);
    let mut rx = events.subscribe();
    for source in [&quiet, &loud] {
        let result: IngestResult = ingest_source_inner(&pool, &source.id, article.clone())
            .await
            .unwrap();
        publish_source_event(&pool, &events, &source.id, &article, &result).await;
    }
    let mut refreshed = 0;
    let mut notified = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            AppEvent::ThreadsUpdated(ids) => refreshed += ids.len(),
            AppEvent::NewMail {
                preview, declined, ..
            } => notified.push((preview, declined.is_none())),
            _ => {}
        }
    }
    assert_eq!(refreshed, 2, "both feeds refresh the list");
    // Webhooks hear both articles; the feed's toggle only allows a banner.
    assert_eq!(notified.len(), 2, "every article produces one event");
    assert_eq!(notified.iter().filter(|(_, banner)| *banner).count(), 1);
    assert!(notified
        .iter()
        .all(|(preview, _)| preview.chars().count() <= 201));
    let snippets: Vec<String> = sqlx::query_scalar("SELECT snippet FROM threads")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(snippets
        .iter()
        .all(|snippet| snippet.chars().count() <= 201));
}

#[tokio::test]
async fn a_manual_poll_failure_is_recorded_on_the_feed() {
    use satchel_lib::commands::sources::{list_sources_inner, poll_source_inner};
    let pool = memory_pool().await;
    let source = feed(&pool, serde_json::json!({})).await;
    sqlx::query("UPDATE accounts SET last_sync_error = NULL, last_sync_error_at = NULL, sync_status = 'idle' WHERE id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(poll_source_inner(&pool, &source.id, None).await.is_err());
    let listed = &list_sources_inner(&pool).await.unwrap()[0];
    assert!(listed
        .last_sync_error
        .as_deref()
        .is_some_and(|key| key.starts_with("backend.errors.feed")));
    assert!(listed.last_sync_error_at.is_some());
}

/// A storage failure used to be skipped and the item marked seen for good.
#[tokio::test]
async fn a_storage_failure_keeps_the_checkpoint_so_the_next_poll_retries() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let _ = socket.read(&mut request).await.unwrap();
            let body = "<rss><channel><item><title>Keep me</title><guid>keep</guid>\
                <pubDate>Fri, 17 Jul 2026 10:00:00 +0000</pubDate></item></channel></rss>";
            let response = format!(
                "HTTP/1.1 200 OK\r\nETag: \"v1\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let pool = memory_pool().await;
    let source = create_source_inner(
        &pool,
        None,
        CreateSourceInput {
            name: "Feed".into(),
            kind: "rss".into(),
            identity: format!("http://feed.test:{}/feed", address.port()),
            color: None,
            config: serde_json::json!({}),
            local_network_origin: None,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE accounts SET sync_state = '{}' WHERE id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM messages WHERE account_id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    let client_for = |_target: reqwest::Url| async move {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .resolve("feed.test", address)
            .build()
            .map_err(|error| error.to_string())
    };
    sqlx::query("CREATE TRIGGER no_messages BEFORE INSERT ON messages BEGIN SELECT RAISE(ABORT, 'disk full'); END")
        .execute(&pool)
        .await
        .unwrap();
    let failed =
        satchel_lib::commands::sources::poll_rss_with_client(&pool, &source.id, true, &client_for)
            .await;
    assert_eq!(failed.unwrap_err(), "backend.errors.feedStorageFailed");
    let state: String = sqlx::query_scalar("SELECT sync_state FROM accounts WHERE id = ?")
        .bind(&source.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(
        !state.contains("keep") && !state.contains("rss_etag"),
        "{state}"
    );

    sqlx::query("DROP TRIGGER no_messages")
        .execute(&pool)
        .await
        .unwrap();
    let created =
        satchel_lib::commands::sources::poll_rss_with_client(&pool, &source.id, true, &client_for)
            .await
            .unwrap();
    assert_eq!(created, 1);
}

/// The first article reached webhooks only once a later poll ran: the
/// create and OPML paths published nothing.
#[tokio::test]
async fn the_first_poll_announces_the_article_it_committed() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = vec![0u8; 4096];
        let _ = socket.read(&mut request).await.unwrap();
        let body =
            "<rss><channel><item><title>First</title><guid>one</guid></item></channel></rss>";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
    });
    let pool = memory_pool().await;
    let source = feed(&pool, serde_json::json!({"notify": false})).await;
    sqlx::query("UPDATE accounts SET email = ?, sync_state = '{}' WHERE id = ?")
        .bind(format!("http://feed.test:{}/feed", address.port()))
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM messages WHERE account_id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    let client_for = |_target: reqwest::Url| async move {
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .resolve("feed.test", address)
            .build()
            .map_err(|error| error.to_string())
    };
    let events = EventBus::new(8);
    let mut rx = events.subscribe();
    satchel_lib::commands::sources::poll_rss_with_client_and_events(
        &pool,
        &source.id,
        true,
        &events,
        &client_for,
    )
    .await
    .unwrap();
    assert!(matches!(rx.try_recv(), Ok(AppEvent::ThreadsUpdated(ids)) if ids.len() == 1));
}

/// A failing config lookup must not hide a committed article from webhooks.
#[tokio::test]
async fn an_unreadable_config_still_announces_the_committed_article() {
    use satchel_lib::commands::sources::IngestResult;
    let pool = memory_pool().await;
    let source = feed(&pool, serde_json::json!({"notify": true})).await;
    let article = item("kept");
    let result: IngestResult = ingest_source_inner(&pool, &source.id, article.clone())
        .await
        .unwrap();
    sqlx::query("UPDATE accounts SET config = 'enc:v1:garbage' WHERE id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    let events = EventBus::new(4);
    let mut rx = events.subscribe();
    publish_source_event(&pool, &events, &source.id, &article, &result).await;
    assert!(matches!(rx.try_recv(), Ok(AppEvent::ThreadsUpdated(_))));
}

/// Serves `replies` in order on loopback, one connection each.
async fn local_server(replies: Vec<String>) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        for reply in replies {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = [0u8; 2048];
            let _ = socket.read(&mut buffer).await;
            let _ = socket.write_all(reply.as_bytes()).await;
        }
    });
    port
}

fn ok_feed() -> String {
    let body = "<rss><channel><item><title>Local</title><guid>1</guid></item></channel></rss>";
    format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect(location: &str) -> String {
    format!("HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
}

/// `scheme://host:port` of a test URL with an explicit, non-default port.
fn origin_of(url: &str) -> String {
    url.trim_end_matches("/feed").to_string()
}

async fn local_feed(
    pool: &sqlx::SqlitePool,
    identity: String,
    allow_local_network: bool,
) -> Result<satchel_lib::commands::sources::SourceDto, String> {
    let local_network_origin = allow_local_network.then(|| origin_of(&identity));
    create_source_inner(
        pool,
        None,
        CreateSourceInput {
            name: "NAS".into(),
            kind: "rss".into(),
            identity,
            color: None,
            config: serde_json::json!({}),
            local_network_origin,
        },
    )
    .await
}

#[tokio::test]
async fn a_loopback_feed_needs_the_opt_in_and_then_works_over_plain_http() {
    let pool = memory_pool().await;
    for host in ["127.0.0.1", "localhost"] {
        let port = local_server(vec![ok_feed()]).await;
        let url = format!("http://{host}:{port}/feed");
        assert_eq!(
            local_feed(&pool, url.clone(), false).await.unwrap_err(),
            "backend.errors.feedLocalNetworkRequired"
        );
        let source = local_feed(&pool, url, true).await.unwrap();
        assert!(source.allow_local_network);
        assert_eq!(source.last_sync_error, None, "{host}");
        assert_eq!(source.item_count, 1, "{host}");
    }
}

#[tokio::test]
async fn an_allowed_local_feed_does_not_redirect_elsewhere() {
    use satchel_lib::commands::sources::poll_source_inner;
    let pool = memory_pool().await;
    for (target, expected) in [
        ("http://localhost:9/", "backend.errors.feedTargetRejected"),
        (
            "http://192.168.1.1/admin",
            "backend.errors.feedTargetRejected",
        ),
        (
            "http://169.254.169.254/latest/meta-data/",
            "backend.errors.feedTargetRejected",
        ),
        ("file:///etc/passwd", "backend.errors.feedRedirectRejected"),
    ] {
        let port = local_server(vec![redirect(target), redirect(target)]).await;
        let source = local_feed(&pool, format!("http://127.0.0.1:{port}/feed"), true)
            .await
            .unwrap();
        assert_eq!(
            source.last_sync_error.as_deref(),
            Some(expected),
            "{target}"
        );
        assert_eq!(
            poll_source_inner(&pool, &source.id, None)
                .await
                .unwrap_err(),
            expected
        );
    }
}

#[tokio::test]
async fn the_opt_in_can_be_taken_back_and_given_again() {
    use satchel_lib::commands::sources::{
        poll_source_inner, update_source_inner, UpdateSourceInput,
    };
    let pool = memory_pool().await;
    let port = local_server(vec![ok_feed(), ok_feed()]).await;
    let source = local_feed(&pool, format!("http://127.0.0.1:{port}/feed"), true)
        .await
        .unwrap();
    let origin = format!("http://127.0.0.1:{port}");
    let allow = |allow: bool| UpdateSourceInput {
        id: source.id.clone(),
        name: None,
        color: None,
        poll_minutes: None,
        notify: None,
        deliver_to_inbox: None,
        paused: None,
        allow_local_network: Some(allow),
        local_network_origin: allow.then(|| origin.clone()),
    };
    let revoked = update_source_inner(&pool, allow(false)).await.unwrap();
    assert!(!revoked.allow_local_network);
    assert_eq!(
        poll_source_inner(&pool, &source.id, None)
            .await
            .unwrap_err(),
        "backend.errors.feedLocalNetworkRequired"
    );
    let granted = update_source_inner(&pool, allow(true)).await.unwrap();
    assert!(granted.allow_local_network);
    poll_source_inner(&pool, &source.id, None).await.unwrap();
}

#[tokio::test]
async fn a_permission_does_not_follow_a_changed_address() {
    use satchel_lib::commands::sources::{list_sources_inner, poll_source_inner};
    let pool = memory_pool().await;
    let port = local_server(vec![ok_feed()]).await;
    let source = local_feed(&pool, format!("http://127.0.0.1:{port}/feed"), true)
        .await
        .unwrap();
    // As an import over this feed would: same row, another local host.
    sqlx::query("UPDATE accounts SET email = 'http://192.168.1.1/feed' WHERE id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(!list_sources_inner(&pool).await.unwrap()[0].allow_local_network);
    assert_eq!(
        poll_source_inner(&pool, &source.id, None)
            .await
            .unwrap_err(),
        "backend.errors.feedLocalNetworkRequired"
    );
}

#[tokio::test]
async fn a_confirmation_for_another_address_is_not_a_permission() {
    use satchel_lib::commands::sources::{
        list_sources_inner, update_source_inner, UpdateSourceInput,
    };
    let pool = memory_pool().await;
    let port = local_server(vec![ok_feed()]).await;
    let source = local_feed(&pool, format!("http://127.0.0.1:{port}/feed"), true)
        .await
        .unwrap();
    // The address moves after the dialog was shown.
    sqlx::query("UPDATE accounts SET email = 'http://192.168.1.1/feed', feed_local_origin = NULL WHERE id = ?")
        .bind(&source.id)
        .execute(&pool)
        .await
        .unwrap();
    for confirmed in [Some(format!("http://127.0.0.1:{port}")), None] {
        let stale = UpdateSourceInput {
            id: source.id.clone(),
            name: Some("Renamed".into()),
            color: None,
            poll_minutes: None,
            notify: None,
            deliver_to_inbox: None,
            paused: None,
            allow_local_network: Some(true),
            local_network_origin: confirmed,
        };
        assert_eq!(
            update_source_inner(&pool, stale).await.unwrap_err(),
            "backend.errors.feedLocalNetworkRequired"
        );
    }
    let kept = &list_sources_inner(&pool).await.unwrap()[0];
    assert!(!kept.allow_local_network);
    assert_eq!(kept.display_name, "NAS");
}

#[tokio::test]
async fn an_allowed_local_feed_keeps_to_its_port_and_scheme() {
    use satchel_lib::commands::sources::poll_source_inner;
    let pool = memory_pool().await;
    // Same origin: the redirect is followed.
    let port = local_server(vec![redirect("/moved"), ok_feed()]).await;
    let source = local_feed(&pool, format!("http://127.0.0.1:{port}/feed"), true)
        .await
        .unwrap();
    assert_eq!(source.last_sync_error, None);
    assert_eq!(source.item_count, 1);

    // Another service on the same host, or another scheme, is not covered.
    let other = local_server(vec![ok_feed()]).await;
    for target in [
        format!("http://127.0.0.1:{other}/feed"),
        "https://127.0.0.1/feed".to_string(),
    ] {
        let port = local_server(vec![redirect(&target), redirect(&target)]).await;
        let source = local_feed(&pool, format!("http://127.0.0.1:{port}/feed"), true)
            .await
            .unwrap();
        assert_eq!(
            poll_source_inner(&pool, &source.id, None)
                .await
                .unwrap_err(),
            "backend.errors.feedTargetRejected",
            "{target}"
        );
    }
}
