//! Queued draft deletes against fake Gmail and Graph APIs. The API bases are
//! process-wide, so each provider keeps to one test.

use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::remote_mutations::execute_remote_mutation;
use crate::providers::traits::{MailProvider, OutgoingMessage};

/// Records each request head; `route` sees the request line.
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
            let mut buffer = vec![0u8; 16 * 1024];
            let read = socket.read(&mut buffer).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            let (status, body) = route(request.lines().next().unwrap_or_default());
            recorded.lock().unwrap().push(request);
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
    let config = crate::accounts::encrypt_account_config(
        "a",
        r#"{"oauth":{"access_token":"test-token","expires_at":"2099-01-01T00:00:00Z"}}"#,
    )
    .unwrap();
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES ('a', 'A', 'a@example.test', ?, ?, '', '2026-01-01', '2026-01-01')",
    )
    .bind(provider)
    .bind(config)
    .execute(&pool)
    .await
    .unwrap();
    pool
}

/// The `DELETE`s one job sent.
async fn run(pool: &SqlitePool, requests: &Mutex<Vec<String>>, job: Value) -> Vec<String> {
    requests.lock().unwrap().clear();
    execute_remote_mutation(pool, "a", job)
        .await
        .expect("job settles");
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.starts_with("DELETE"))
        .cloned()
        .collect()
}

/// A job as builds before the guard wrote it.
fn legacy(draft_id: &str, message_id: Option<&str>) -> Value {
    json!({"kind": "delete_draft", "remote_draft_id": draft_id,
        "remote_message_id": message_id, "source_folder": "DRAFT"})
}

#[tokio::test]
async fn gmail_draft_deletes() {
    let (base, requests) = fake_api(|line| {
        if line.starts_with("GET /drafts/kept") {
            ("200 OK", json!({"message": {"id": "m1"}}))
        } else if line.starts_with("GET /drafts/edited") {
            ("200 OK", json!({"message": {"id": "m2"}}))
        } else if line.starts_with("DELETE /drafts/kept") {
            ("204 No Content", json!({}))
        } else if line.starts_with("POST /drafts ") {
            ("200 OK", json!({"id": "fresh"}))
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

    // A discard queued by this build is the user's decision, and a draft that
    // is already gone settles the job.
    let mut discard = legacy("vanished", None);
    discard["guard_decided"] = true.into();
    assert_eq!(run(&pool, &requests, discard).await.len(), 1);

    // A save whose stored draft id is gone creates the draft again.
    let provider = crate::providers::gmail::GmailProvider::from_account_config(
        &crate::accounts::AccountConfig::from_plaintext(
            r#"{"oauth":{"access_token":"test-token"}}"#,
        ),
    );
    let message = OutgoingMessage {
        to: vec!["b@example.test".into()],
        from_address: Some("a@example.test".into()),
        subject: "S".into(),
        ..Default::default()
    };
    let id = provider
        .upsert_draft(message, Some("vanished"), None)
        .await
        .unwrap();
    assert_eq!(id.as_deref(), Some("fresh"));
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
            "source_folder": "drafts", "expected_version": "v1", "guard_decided": true})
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
    std::env::remove_var("SATCHEL_GRAPH_API_BASE");
}
