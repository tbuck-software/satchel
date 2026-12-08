//! A Gmail history pass must keep the ground it gained.
//!
//! It used to page through the whole `history.list` before moving its cursor,
//! fetching every touched message in full, so a mailbox with more changes than
//! fit in one run never finished and every run started over.

use std::sync::{Arc, Mutex, OnceLock};

use satchel_core::providers::gmail::GmailProvider;
use satchel_core::providers::traits::{MailProvider, SyncBatch, SyncCheckpoint};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The API base and the limits are process-wide, so the tests take turns.
async fn env_lock() -> tokio::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

type Requests = Arc<Mutex<Vec<String>>>;

async fn spawn_fake_gmail(
    route: impl Fn(&str) -> (&'static str, String) + Send + Sync + 'static,
) -> (String, Requests) {
    let route = Arc::new(route);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests: Requests = Arc::new(Mutex::new(Vec::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let recorded = recorded.clone();
            let route = route.clone();
            tokio::spawn(async move {
                let mut buffer = vec![0u8; 8192];
                let Ok(read) = socket.read(&mut buffer).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buffer[..read]).to_string();
                let line = request.lines().next().unwrap_or_default().to_string();
                recorded.lock().unwrap().push(line.clone());
                let (status, body) = route(&line);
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

/// A message as `format=full` or `format=minimal` returns it.
fn message(line: &str, labels: &[&str]) -> (&'static str, String) {
    let id = line
        .split("/messages/")
        .nth(1)
        .and_then(|rest| rest.split(['?', ' ']).next())
        .unwrap();
    let body = if line.contains("format=minimal") {
        serde_json::json!({"id": id, "threadId": format!("t-{id}"), "labelIds": labels})
    } else {
        serde_json::json!({
            "id": id, "threadId": format!("t-{id}"), "historyId": "50", "labelIds": labels,
            "internalDate": "1785000000000",
            "payload": {"mimeType": "text/plain",
                "headers": [{"name": "Subject", "value": id}, {"name": "From", "value": "a@example.test"}],
                "body": {"size": 0}}
        })
    };
    ("200 OK", body.to_string())
}

fn checkpoint(cursor: serde_json::Value) -> SyncCheckpoint {
    let mut cursor = cursor;
    cursor["latest_ts"] = 1_785_000_000u64.into();
    cursor["format_version"] = 3.into();
    SyncCheckpoint {
        cursor: Some(cursor.to_string()),
    }
}

fn cursor(batch: &SyncBatch) -> serde_json::Value {
    serde_json::from_str(batch.next.cursor.as_deref().expect("cursor persisted")).unwrap()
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

fn count(requests: &Requests, needle: &str) -> usize {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains(needle))
        .count()
}

fn added(id: &str) -> serde_json::Value {
    serde_json::json!({"message": {"id": id}})
}

fn label_change(id: &str, labels: &[&str]) -> serde_json::Value {
    serde_json::json!({"message": {"id": id}, "labelIds": labels})
}

/// Five one-message pages; record `n * 10` adds `msg-n` and, on every page,
/// touches `shared`.
fn paged_history(line: &str) -> (&'static str, String) {
    if !line.contains("/history") {
        return message(line, &["INBOX"]);
    }
    let page: usize = line
        .split("pageToken=page-")
        .nth(1)
        .and_then(|rest| rest.split(['&', ' ']).next())
        .and_then(|value| value.parse().ok())
        .unwrap_or(1);
    let record = serde_json::json!({
        "id": (page * 10).to_string(),
        "messagesAdded": [added(&format!("msg-{page}")), added("shared")],
    });
    let mut body = serde_json::json!({"history": [record], "historyId": "900"});
    if page < 5 {
        body["nextPageToken"] = format!("page-{}", page + 1).into();
    }
    ("200 OK", body.to_string())
}

#[tokio::test]
async fn a_run_stops_at_the_fetch_budget_on_a_record_boundary() {
    let _guard = env_lock().await;
    let (base, requests) = spawn_fake_gmail(paged_history).await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);
    std::env::set_var("SATCHEL_GMAIL_HISTORY_FETCHES", "3");

    let first = provider()
        .sync_messages("INBOX", checkpoint(serde_json::json!({"history_id": "5"})))
        .await
        .expect("first run succeeds");
    assert!(first.interruption.is_none());
    // Records 10 and 20 hold msg-1, msg-2 and `shared`; record 30 would be a
    // fourth message. `shared` is fetched once although both records name it.
    assert_eq!(message_ids(&first), vec!["msg-1", "msg-2", "shared"]);
    assert_eq!(cursor(&first)["history_id"], "20");
    assert_eq!(count(&requests, "/messages/shared"), 1);

    std::env::remove_var("SATCHEL_GMAIL_HISTORY_FETCHES");
    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn a_record_larger_than_the_budget_is_resumed_without_being_skipped() {
    let _guard = env_lock().await;
    let ids = ["a", "b", "c", "d", "e"];
    let reads = Arc::new(Mutex::new(0usize));
    let (base, _requests) = spawn_fake_gmail(move |line| {
        if !line.contains("/history") {
            return message(line, &["INBOX"]);
        }
        // Gmail does not order the messages of a record: every read of it
        // lists them differently.
        let read = {
            let mut reads = reads.lock().unwrap();
            *reads += 1;
            *reads
        };
        let mut listed = ids.to_vec();
        listed.rotate_left(read % ids.len());
        if read % 2 == 0 {
            listed.reverse();
        }
        let record = serde_json::json!({
            "id": "10",
            "messagesAdded": listed.iter().map(|id| added(id)).collect::<Vec<_>>(),
        });
        (
            "200 OK",
            serde_json::json!({"history": [record], "historyId": "10"}).to_string(),
        )
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);
    std::env::set_var("SATCHEL_GMAIL_HISTORY_FETCHES", "2");

    let first = provider()
        .sync_messages("INBOX", checkpoint(serde_json::json!({"history_id": "5"})))
        .await
        .expect("first run");
    assert_eq!(message_ids(&first), vec!["a", "b"]);
    // The cursor stays in front of the record, which remembers how far it got.
    assert_eq!(cursor(&first)["history_id"], "5");
    assert_eq!(cursor(&first)["history_partial"]["done"], 2);

    let second = provider().sync_messages("INBOX", first.next).await.unwrap();
    assert_eq!(message_ids(&second), vec!["c", "d"]);
    let third = provider()
        .sync_messages("INBOX", second.next)
        .await
        .unwrap();
    assert_eq!(message_ids(&third), vec!["e"]);
    let done = cursor(&third);
    assert_eq!(done["history_id"], "10");
    assert!(done.get("history_partial").is_none());

    std::env::remove_var("SATCHEL_GMAIL_HISTORY_FETCHES");
    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn a_failing_continuation_page_returns_the_pages_before_it() {
    let _guard = env_lock().await;
    let (base, _requests) = spawn_fake_gmail(|line| {
        if line.contains("pageToken=page-3") {
            return ("500 Internal Server Error", r#"{"error":"boom"}"#.into());
        }
        paged_history(line)
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);

    let batch = provider()
        .sync_messages("INBOX", checkpoint(serde_json::json!({"history_id": "5"})))
        .await
        .expect("progress is returned, not discarded");
    assert!(batch.interruption.is_some());
    assert_eq!(message_ids(&batch), vec!["msg-1", "msg-2", "shared"]);
    assert_eq!(cursor(&batch)["history_id"], "20");

    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn read_and_star_changes_are_settled_from_labels_without_a_full_fetch() {
    let _guard = env_lock().await;
    let (base, requests) = spawn_fake_gmail(|line| {
        if !line.contains("/history") {
            return message(line, &["INBOX", "STARRED"]);
        }
        let records = serde_json::json!([
            {"id": "10", "labelsRemoved": [label_change("flagged", &["UNREAD"])]},
            {"id": "20", "labelsAdded": [label_change("moved", &["Label_work"])]},
        ]);
        (
            "200 OK",
            serde_json::json!({"history": records, "historyId": "20"}).to_string(),
        )
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);

    let batch = provider()
        .sync_messages("INBOX", checkpoint(serde_json::json!({"history_id": "5"})))
        .await
        .expect("run");
    // The flag-only change arrives as a flag update; the label change that can
    // move a message between folders is still fetched in full.
    assert_eq!(message_ids(&batch), vec!["moved"]);
    assert_eq!(batch.flag_updates.len(), 1);
    let update = &batch.flag_updates[0];
    assert_eq!(update.remote_id, "flagged");
    assert!(update.is_read && update.is_starred);
    assert_eq!(count(&requests, "/messages/flagged?format=minimal"), 1);
    assert_eq!(count(&requests, "/messages/flagged?format=full"), 0);

    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn a_message_changed_between_history_pages_is_fetched_after_the_last_one() {
    let _guard = env_lock().await;
    let history_calls = Arc::new(Mutex::new(0usize));
    let calls = history_calls.clone();
    let (base, _requests) = spawn_fake_gmail(move |line| {
        if line.contains("/history") {
            let page = {
                let mut calls = calls.lock().unwrap();
                *calls += 1;
                *calls
            };
            let record = serde_json::json!({
                "id": (page * 10).to_string(),
                "labelsRemoved": [label_change("x", &["INBOX"])],
            });
            let mut body = serde_json::json!({"history": [record], "historyId": "900"});
            if page < 3 {
                body["nextPageToken"] = format!("page-{}", page + 1).into();
            }
            return ("200 OK", body.to_string());
        }
        // `x` becomes unread while the later pages are listed.
        let unread = *calls.lock().unwrap() >= 3;
        message(
            line,
            if unread {
                &["INBOX", "UNREAD"]
            } else {
                &["INBOX"]
            },
        )
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);

    let batch = provider()
        .sync_messages("INBOX", checkpoint(serde_json::json!({"history_id": "5"})))
        .await
        .expect("run");
    let x = batch
        .messages
        .iter()
        .find(|message| message.remote_id == "x")
        .expect("x");
    assert!(!x.is_read, "the fetch must postdate every record it covers");

    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn a_flag_update_carries_a_cursor_that_resumes_before_its_record() {
    let _guard = env_lock().await;
    let (base, _requests) = spawn_fake_gmail(|line| {
        if !line.contains("/history") {
            return message(line, &["INBOX"]);
        }
        let records = serde_json::json!([
            {"id": "10", "labelsRemoved": [label_change("early", &["UNREAD"])]},
            {"id": "20", "messagesAdded": [added("fresh")]},
            {"id": "30", "labelsAdded": [label_change("late", &["STARRED"])]},
            {"id": "40", "labelsAdded": [label_change("sorted", &["CATEGORY_UPDATES"])]},
        ]);
        (
            "200 OK",
            serde_json::json!({"history": records, "historyId": "30"}).to_string(),
        )
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);

    let start = serde_json::json!({"history_id": "5"});
    let batch = provider()
        .sync_messages("INBOX", checkpoint(start.clone()))
        .await
        .expect("run");
    let by_id = |id: &str| {
        batch
            .flag_updates
            .iter()
            .find(|update| update.remote_id == id)
            .unwrap_or_else(|| panic!("no update for {id}"))
    };
    let resume = |id: &str| -> serde_json::Value {
        serde_json::from_str(by_id(id).resume_cursor.as_deref().expect("a resume cursor")).unwrap()
    };
    // Nothing completed before the first record: the run's own cursor.
    assert_eq!(resume("early")["history_id"], "5");
    // `late` follows records 10 and 20.
    assert_eq!(resume("late")["history_id"], "20");
    assert_eq!(resume("late")["history_behind"], true);
    // A category change feeds stored labels and category: fetched in full.
    assert!(batch
        .flag_updates
        .iter()
        .all(|update| update.remote_id != "sorted"));
    assert!(batch
        .messages
        .iter()
        .any(|message| message.remote_id == "sorted"));

    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn three_hundred_and_one_touched_messages_leave_the_run_marked_behind() {
    let _guard = env_lock().await;
    let ids = (0..301).map(|n| format!("m{n:03}")).collect::<Vec<_>>();
    let listed = ids.clone();
    let (base, _requests) = spawn_fake_gmail(move |line| {
        if !line.contains("/history") {
            return message(line, &["INBOX"]);
        }
        let record = serde_json::json!({
            "id": "10",
            "messagesAdded": listed.iter().map(|id| added(id)).collect::<Vec<_>>(),
        });
        (
            "200 OK",
            serde_json::json!({"history": [record], "historyId": "10"}).to_string(),
        )
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);

    let first = provider()
        .sync_messages("INBOX", checkpoint(serde_json::json!({"history_id": "5"})))
        .await
        .expect("first run");
    assert_eq!(first.messages.len(), 300);
    assert_eq!(cursor(&first)["history_behind"], true);

    let second = provider().sync_messages("INBOX", first.next).await.unwrap();
    assert_eq!(second.messages.len(), 1);
    assert!(cursor(&second).get("history_behind").is_none());

    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn a_draft_version_is_its_current_message_id_and_empty_once_gone() {
    let _guard = env_lock().await;
    let (base, _requests) = spawn_fake_gmail(|line| {
        if line.contains("/drafts/gone") {
            return ("404 Not Found", "{}".to_string());
        }
        (
            "200 OK",
            serde_json::json!({"id": "d1", "message": {"id": "m9"}}).to_string(),
        )
    })
    .await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);
    assert_eq!(
        provider()
            .remote_draft_version("d1")
            .await
            .unwrap()
            .as_deref(),
        Some("m9")
    );
    assert_eq!(
        provider()
            .remote_draft_version("gone")
            .await
            .unwrap()
            .as_deref(),
        Some("")
    );
    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}
