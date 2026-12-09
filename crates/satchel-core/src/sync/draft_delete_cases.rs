//! Draft uploads and deletes against fake Gmail and Graph APIs. The API bases
//! are process-wide, so each provider keeps to one test.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::queue::{QueuedAction, SyncQueue, ACTION_SYNC_DRAFT};
use super::remote_mutations::execute_remote_mutation;
use crate::drafts::{self, DraftInput};
use crate::providers::traits::{MailProvider, OutgoingAttachment, OutgoingMessage};

/// Records each request; `route` sees the request line. An empty status drops
/// the connection, losing the response to a request the server carried out.
async fn fake_api(
    route: impl Fn(&str) -> (&'static str, Value) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut buffer = Vec::new();
            let mut chunk = [0u8; 4096];
            let request = loop {
                let read = socket.read(&mut chunk).await.unwrap_or(0);
                buffer.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&buffer).to_string();
                let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                    let length = head
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
                        .unwrap_or(0usize);
                    body.len() >= length
                });
                if complete || read == 0 {
                    break text;
                }
            };
            let (status, body) = route(request.lines().next().unwrap_or_default());
            recorded.lock().unwrap().push(request);
            if status.is_empty() {
                continue;
            }
            let body = body.to_string();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (base, requests)
}

fn token_config() -> crate::accounts::AccountConfig {
    crate::accounts::AccountConfig::from_plaintext(r#"{"oauth":{"access_token":"test-token"}}"#)
}

async fn add_account(pool: &SqlitePool, id: &str, provider: &str) {
    let config = crate::accounts::encrypt_account_config(
        id,
        r#"{"oauth":{"access_token":"test-token","expires_at":"2099-01-01T00:00:00Z"}}"#,
    )
    .unwrap();
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES (?, 'A', ? || '@example.test', ?, ?, '', '2026-01-01', '2026-01-01')",
    )
    .bind(id)
    .bind(id)
    .bind(provider)
    .bind(config)
    .execute(pool)
    .await
    .unwrap();
}

async fn pool(provider: &str) -> SqlitePool {
    crate::utils::crypto::seed_master_key_for_tests();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    add_account(&pool, "a", provider).await;
    pool
}

fn sent(requests: &Mutex<Vec<String>>, method: &str) -> Vec<String> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.starts_with(method))
        .cloned()
        .collect()
}

/// The `DELETE`s one job sent.
async fn run(pool: &SqlitePool, requests: &Mutex<Vec<String>>, job: Value) -> Vec<String> {
    requests.lock().unwrap().clear();
    execute_remote_mutation(pool, "a", job)
        .await
        .expect("job settles");
    sent(requests, "DELETE")
}

/// Run every queued remote mutation; returns how many there were.
async fn run_queued(pool: &SqlitePool) -> usize {
    let jobs: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT id, account_id, payload FROM sync_queue WHERE action_type = 'remote_mutation'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    for (id, account_id, payload) in &jobs {
        execute_remote_mutation(pool, account_id, serde_json::from_str(payload).unwrap())
            .await
            .expect("job settles");
        sqlx::query("DELETE FROM sync_queue WHERE id = ?")
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
    }
    jobs.len()
}

/// A job as builds before the guard wrote it.
fn legacy(draft_id: &str, message_id: Option<&str>) -> Value {
    json!({"kind": "delete_draft", "remote_draft_id": draft_id,
        "remote_message_id": message_id, "source_folder": "DRAFT"})
}

fn input(id: &str, account_id: &str, body: &str) -> DraftInput {
    serde_json::from_value(json!({"id": id, "account_id": account_id,
        "to": ["b@example.test"], "subject": "S", "body": body}))
    .unwrap()
}

/// A local draft that an earlier sync tied to a server draft.
async fn synced_draft(pool: &SqlitePool, id: &str, remote: &str, version: Option<&str>) {
    drafts::save(pool, &SyncQueue::new(), &input(id, "a", "first"))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE messages SET remote_draft_id = ?, remote_id = ?, remote_draft_version = ?
         WHERE id = ?",
    )
    .bind(remote)
    .bind(version.unwrap_or(remote))
    .bind(version)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM sync_queue")
        .execute(pool)
        .await
        .unwrap();
}

fn message(message_id: &str) -> OutgoingMessage {
    OutgoingMessage {
        to: vec!["b@example.test".into()],
        from_address: Some("a@example.test".into()),
        subject: "S".into(),
        message_id_header: Some(message_id.into()),
        ..Default::default()
    }
}

#[tokio::test]
async fn gmail_draft_uploads_and_deletes() {
    // The server's drafts as (draft id, message id).
    let listed = Arc::new(Mutex::new(Vec::<(&str, &str)>::new()));
    let server = listed.clone();
    let raced_reads = AtomicUsize::new(0);
    let (base, requests) = fake_api(move |line| {
        let draft =
            |id: &str, message: &str| ("200 OK", json!({"id": id, "message": {"id": message}}));
        if line.starts_with("GET /drafts?") {
            let drafts: Vec<_> = server
                .lock()
                .unwrap()
                .iter()
                .map(|(id, message)| json!({"id": id, "message": {"id": message}}))
                .collect();
            ("200 OK", json!({"drafts": drafts}))
        } else if let Some(rest) = line.strip_prefix("GET /messages/") {
            let id = rest.split('?').next().unwrap_or_default();
            if id == "unreadable" {
                return ("404 Not Found", json!({}));
            }
            let header = if id == "m9" {
                "<lost@satchel.draft>"
            } else {
                "<twice@satchel.draft>"
            };
            (
                "200 OK",
                json!({"id": id, "threadId": "t", "labelIds": ["DRAFT"], "historyId": "1",
                    "internalDate": "1700000000000",
                    "payload": {"mimeType": "text/plain", "body": {"size": 0},
                        "headers": [{"name": "Message-ID", "value": header}]}}),
            )
        } else if line.starts_with("GET /labels") {
            ("200 OK", json!({"labels": []}))
        } else if line.starts_with("GET /drafts/raced") {
            // Replaced in webmail right after the first version check.
            match raced_reads.fetch_add(1, Ordering::SeqCst) {
                0 => draft("raced", "m1"),
                _ => draft("raced", "m2"),
            }
        } else if line.starts_with("DELETE /drafts/raced") {
            ("429 Too Many Requests\r\nRetry-After: 1", json!({}))
        } else if line.starts_with("GET /drafts/kept") {
            draft("kept", "m1")
        } else if line.starts_with("GET /drafts/edited") {
            draft("edited", "m2")
        } else if line.starts_with("PUT /drafts/d1") || line.starts_with("GET /drafts/d1") {
            draft("d1", "m2")
        } else if line.starts_with("PUT /drafts/r1") {
            draft("r1", "m10")
        } else if line.starts_with("DELETE /drafts/kept") || line.starts_with("DELETE /drafts/d1") {
            ("204 No Content", json!({}))
        } else if line.starts_with("POST /drafts ") {
            server.lock().unwrap().push(("r1", "m9"));
            ("", json!({}))
        } else {
            ("404 Not Found", json!({}))
        }
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);
    let pool = pool("gmail").await;

    assert_eq!(
        run(&pool, &requests, legacy("kept", Some("m1")))
            .await
            .len(),
        1
    );
    // Edited in webmail since Satchel saw it.
    assert!(run(&pool, &requests, legacy("edited", Some("m1")))
        .await
        .is_empty());
    // Nothing recorded to compare against.
    assert!(run(&pool, &requests, legacy("kept", None)).await.is_empty());
    // A discard is the user's decision, and a draft that is already gone
    // settles the job. Cleanup without a version deletes nothing.
    let mut job = legacy("vanished", None);
    job["intent"] = "discard".into();
    assert_eq!(run(&pool, &requests, job).await.len(), 1);
    let mut job = legacy("kept", Some("m1"));
    job["intent"] = "cleanup".into();
    assert!(run(&pool, &requests, job).await.is_empty());

    // Account switch and an upload that finishes after its draft left: neither
    // knows a version. The user's discard of such a draft still deletes it.
    add_account(&pool, "b", "gmail").await;
    synced_draft(&pool, "moved", "kept", None).await;
    drafts::save(&pool, &SyncQueue::new(), &input("moved", "b", "first"))
        .await
        .unwrap();
    drafts::record_remote_draft_id(
        &pool,
        &SyncQueue::new(),
        "left",
        "a",
        "late".into(),
        None,
        None,
    )
    .await
    .unwrap();
    requests.lock().unwrap().clear();
    assert_eq!(run_queued(&pool).await, 2);
    assert!(sent(&requests, "DELETE").is_empty());
    synced_draft(&pool, "binned", "kept", None).await;
    drafts::discard(&pool, &SyncQueue::new(), "binned")
        .await
        .unwrap();
    assert_eq!(run_queued(&pool).await, 1);
    assert_eq!(sent(&requests, "DELETE /drafts/kept").len(), 1);

    // Sync, edit, upload, send, with no ingest in between: the upload's own
    // message id lets the cleanup remove Satchel's replacement.
    let queue = SyncQueue::new();
    synced_draft(&pool, "local", "d1", Some("m1")).await;
    drafts::save(&pool, &queue, &input("local", "a", "edited"))
        .await
        .unwrap();
    let payload: String =
        sqlx::query_scalar("SELECT payload FROM sync_queue WHERE action_type = ?")
            .bind(ACTION_SYNC_DRAFT)
            .fetch_one(&pool)
            .await
            .unwrap();
    let upload = QueuedAction::new(
        "a".to_string(),
        ACTION_SYNC_DRAFT,
        serde_json::from_str(&payload).unwrap(),
    );
    drafts::execute_queued_draft_sync(&pool, &queue, &upload)
        .await
        .unwrap();
    sqlx::query("DELETE FROM sync_queue")
        .execute(&pool)
        .await
        .unwrap();
    let revision: i64 = sqlx::query_scalar(
        "SELECT draft_revision + provider_draft_revision FROM messages WHERE id = 'local'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    requests.lock().unwrap().clear();
    drafts::cleanup_sent_draft(&pool, &queue, "a", "local", None, Some(revision), None)
        .await
        .unwrap();
    assert_eq!(run_queued(&pool).await, 1);
    assert_eq!(sent(&requests, "DELETE /drafts/d1").len(), 1);

    // The replacement for a vanished draft is created but its response lost.
    let provider = crate::providers::gmail::GmailProvider::from_account_config(&token_config());
    let save = |id: &str| provider.upsert_draft(message(id), Some("vanished"), None);
    requests.lock().unwrap().clear();
    save("<lost@satchel.draft>").await.unwrap_err();
    let replayed = save("<lost@satchel.draft>").await.unwrap().unwrap();
    assert_eq!(
        (replayed.id.as_str(), replayed.version.as_deref()),
        ("r1", Some("m10"))
    );
    assert_eq!(sent(&requests, "POST").len(), 1);

    // Two candidates: hold rather than add a third.
    *listed.lock().unwrap() = vec![("r2", "m11"), ("r3", "m12")];
    requests.lock().unwrap().clear();
    let held = save("<twice@satchel.draft>").await.unwrap_err();
    assert!(!held.is_permanent());
    assert!(sent(&requests, "POST").is_empty());
    let first_upload = |id: &str| provider.upsert_draft(message(id), None, None);
    first_upload("<twice@satchel.draft>").await.unwrap_err();

    // A listed draft cannot be read: it may be the one, so nothing is written.
    *listed.lock().unwrap() = vec![("r1", "m9"), ("r4", "unreadable")];
    requests.lock().unwrap().clear();
    first_upload("<lost@satchel.draft>").await.unwrap_err();
    save("<lost@satchel.draft>").await.unwrap_err();
    assert!(sent(&requests, "POST").is_empty());
    assert!(sent(&requests, "PUT /drafts/r1").is_empty());

    // A rate-limited delete is not sent again without a fresh version check.
    let job = json!({"kind": "delete_draft", "intent": "cleanup", "remote_draft_id": "raced",
        "remote_message_id": "m1", "source_folder": "DRAFT", "expected_version": "m1"});
    requests.lock().unwrap().clear();
    execute_remote_mutation(&pool, "a", job.clone())
        .await
        .unwrap_err();
    // Replayed as another account, which has no rate-limit block to sit out.
    execute_remote_mutation(&pool, "b", job).await.unwrap();
    assert_eq!(sent(&requests, "DELETE").len(), 1);
    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn outlook_draft_deletes_only_the_version_satchel_saw() {
    let (base, requests) = fake_api(|line| {
        let draft = |etag: &str, is_draft: bool| {
            (
                "200 OK",
                json!({"id": "x", "isDraft": is_draft, "@odata.etag": etag}),
            )
        };
        if line.starts_with("DELETE /me/messages/raced") {
            ("412 Precondition Failed", json!({}))
        } else if line.starts_with("DELETE") {
            ("204 No Content", json!({}))
        } else if line.starts_with("GET /me/messages/up/attachments") {
            ("200 OK", json!({"value": []}))
        } else if line.starts_with("POST /me/messages/up/attachments") {
            ("201 Created", json!({"id": "att"}))
        } else if line.starts_with("PATCH /me/messages/up") {
            draft("v7", true)
        } else if line.starts_with("GET /me/messages/edited") {
            draft("v2", true)
        } else if line.starts_with("GET /me/messages/sent") {
            draft("v1", false)
        } else {
            draft("v1", true)
        }
    })
    .await;
    std::env::set_var("SATCHEL_GRAPH_API_BASE", &base);
    let pool = pool("outlook").await;
    let job = |id: &str| {
        json!({"kind": "delete_draft", "remote_draft_id": id, "remote_message_id": id,
            "source_folder": "drafts", "expected_version": "v1", "intent": "cleanup"})
    };

    let deleted = run(&pool, &requests, job("kept")).await;
    assert_eq!(deleted.len(), 1);
    assert!(deleted[0].to_ascii_lowercase().contains("if-match: v1"));
    // Edited between the lookup and the delete: Graph refuses, the job ends.
    assert_eq!(run(&pool, &requests, job("raced")).await.len(), 1);
    assert!(run(&pool, &requests, job("edited")).await.is_empty());
    // Sent elsewhere: the id now names the delivered mail.
    assert!(run(&pool, &requests, job("sent")).await.is_empty());
    assert!(run(&pool, &requests, legacy("kept", Some("kept")))
        .await
        .is_empty());

    // Discard and account switch of a draft with no stored version.
    add_account(&pool, "b", "outlook").await;
    synced_draft(&pool, "gone", "old-1", None).await;
    requests.lock().unwrap().clear();
    drafts::discard(&pool, &SyncQueue::new(), "gone")
        .await
        .unwrap();
    assert_eq!(run_queued(&pool).await, 1);
    synced_draft(&pool, "moved", "old-2", None).await;
    drafts::save(&pool, &SyncQueue::new(), &input("moved", "b", "first"))
        .await
        .unwrap();
    assert_eq!(run_queued(&pool).await, 1);
    assert!(sent(&requests, "DELETE").is_empty());

    // The version is the one the write answered with, never read afterwards,
    // and unknown once attachment writes have moved the draft on.
    let provider = crate::providers::outlook::OutlookProvider::from_account_config(&token_config());
    requests.lock().unwrap().clear();
    let plain = provider
        .upsert_draft(message("<up@satchel.draft>"), Some("up"), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(plain.version.as_deref(), Some("v7"));
    assert!(sent(&requests, "GET /me/messages/up?").is_empty());
    let mut attached = message("<up@satchel.draft>");
    attached.attachments = vec![OutgoingAttachment {
        filename: "a.txt".into(),
        mime_type: "text/plain".into(),
        content_base64: "aGk=".into(),
        content_id: None,
        inline: false,
    }];
    let moved_on = provider
        .upsert_draft(attached, Some("up"), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(moved_on.version, None);
    std::env::remove_var("SATCHEL_GRAPH_API_BASE");
}
