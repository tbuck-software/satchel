//! A Gmail history pass must keep the ground it gained.
//!
//! It used to page through the whole `history.list` before moving its cursor,
//! so a mailbox with more changes than fit in one run never finished and every
//! run started over from the same historyId.

use std::sync::{Arc, Mutex, OnceLock};

use satchel_core::providers::gmail::GmailProvider;
use satchel_core::providers::traits::{MailProvider, SyncBatch, SyncCheckpoint};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOTAL_PAGES: usize = 5;

/// The API base is process-wide, so the tests that set it take turns.
async fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// Page `n` holds one record, id `n * 10`, that touches `msg-<n>` — and, on
/// every page, `shared`, which must be fetched only once per run.
fn history_page(page: usize) -> String {
    let record = format!(
        r#"{{"id":"{id}","labelsAdded":[{{"message":{{"id":"msg-{page}"}}}},{{"message":{{"id":"shared"}}}}]}}"#,
        id = page * 10
    );
    if page < TOTAL_PAGES {
        format!(
            r#"{{"history":[{record}],"nextPageToken":"page-{next}","historyId":"900"}}"#,
            next = page + 1
        )
    } else {
        format!(r#"{{"history":[{record}],"historyId":"900"}}"#)
    }
}

fn history_page_of(request_line: &str, start_history_id: &str) -> Option<usize> {
    if !request_line.contains(&format!("startHistoryId={start_history_id}")) {
        return None;
    }
    Some(
        request_line
            .split("pageToken=page-")
            .nth(1)
            .and_then(|rest| rest.split(['&', ' ']).next())
            .and_then(|value| value.parse().ok())
            .unwrap_or(1),
    )
}

fn route(request_line: &str, fail_page: Option<usize>) -> (&'static str, String) {
    if request_line.contains("/history") {
        let page = history_page_of(request_line, "5");
        return match page {
            Some(page) if fail_page == Some(page) && page > 1 => (
                "500 Internal Server Error",
                r#"{"error":"boom"}"#.to_string(),
            ),
            Some(page) => ("200 OK", history_page(page)),
            None => ("404 Not Found", "{}".to_string()),
        };
    }
    if let Some(id) = request_line
        .split("/messages/")
        .nth(1)
        .and_then(|rest| rest.split(['?', ' ']).next())
    {
        return (
            "200 OK",
            format!(
                r#"{{"id":"{id}","threadId":"t-{id}","historyId":"50","labelIds":["INBOX"],
                    "internalDate":"1785000000000",
                    "payload":{{"mimeType":"text/plain",
                      "headers":[{{"name":"Subject","value":"{id}"}},
                                 {{"name":"From","value":"a@example.test"}}],
                      "body":{{"size":0}}}}}}"#
            ),
        );
    }
    ("404 Not Found", "{}".to_string())
}

async fn spawn_fake_gmail(fail_page: Option<usize>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let recorded = recorded.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 8192];
                let Ok(read) = socket.read(&mut buffer).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let request_line = request.lines().next().unwrap_or_default().to_string();
                let (status, body) = route(&request_line, fail_page);
                recorded.lock().unwrap().push(request_line);
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
            });
        }
    });
    (format!("http://{address}"), requests)
}

fn checkpoint(history_id: &str) -> SyncCheckpoint {
    SyncCheckpoint {
        cursor: Some(
            serde_json::json!({
                "latest_ts": 1_785_000_000u64,
                "history_id": history_id,
                "format_version": 3,
            })
            .to_string(),
        ),
    }
}

fn history_id(batch: &SyncBatch) -> String {
    let cursor: serde_json::Value =
        serde_json::from_str(batch.next.cursor.as_deref().expect("cursor persisted")).unwrap();
    cursor["history_id"].as_str().unwrap().to_string()
}

fn message_ids(batch: &SyncBatch) -> Vec<String> {
    let mut ids: Vec<_> = batch
        .messages
        .iter()
        .map(|message| message.remote_id.clone())
        .collect();
    ids.sort();
    ids
}

fn provider() -> GmailProvider {
    GmailProvider::from_account_config(&satchel_core::accounts::AccountConfig::from_plaintext(
        r#"{"oauth":{"access_token":"test-token"}}"#,
    ))
}

#[tokio::test]
async fn a_bounded_history_pass_commits_its_progress() {
    let _guard = env_lock().await;
    let (base, requests) = spawn_fake_gmail(None).await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);
    std::env::set_var("SATCHEL_GMAIL_HISTORY_PAGES", "2");

    let first = provider()
        .sync_messages("INBOX", checkpoint("5"))
        .await
        .expect("first run succeeds");
    assert!(first.interruption.is_none());
    // Two pages read, cursor at the last record of page 2.
    assert_eq!(message_ids(&first), vec!["msg-1", "msg-2", "shared"]);
    assert_eq!(history_id(&first), "20");
    let shared_fetches = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("/messages/shared"))
        .count();
    assert_eq!(shared_fetches, 1, "a message touched twice is fetched once");

    std::env::remove_var("SATCHEL_GMAIL_HISTORY_PAGES");
    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn a_failing_later_page_keeps_the_pages_before_it() {
    let _guard = env_lock().await;
    let (base, _requests) = spawn_fake_gmail(Some(3)).await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);

    let batch = provider()
        .sync_messages("INBOX", checkpoint("5"))
        .await
        .expect("progress is returned, not discarded");
    assert!(batch.interruption.is_some());
    assert_eq!(message_ids(&batch), vec!["msg-1", "msg-2", "shared"]);
    assert_eq!(history_id(&batch), "20");

    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}
