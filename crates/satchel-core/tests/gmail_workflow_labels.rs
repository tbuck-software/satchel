//! Done and Snooze as Gmail labels (ADR 0009), against a fake Gmail API.
//!
//! One test function on purpose: the API base is a process-wide variable,
//! and parallel tests in this binary would point each other's providers at
//! the wrong fake.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::TimeZone;
use satchel_core::mail_actions::discard_failed_sync_action;
use satchel_core::providers::gmail::GmailProvider;
use satchel_core::providers::traits::{
    FlagUpdate, MailProvider, MarkerTarget, MessageRef, WorkflowMarker, WorkflowMarkerReport,
    WorkflowMarkerWrite,
};
use satchel_core::sync::{
    queue::SyncQueue,
    worker::{settle_action, Outcome},
    workflow_markers::{
        enqueue_workflow_markers_in_transaction, execute_claimed_marker_write,
        reconcile_remote_workflow_markers, record_workflow_marker_observation,
    },
};
use satchel_core::workflow::{
    remote_marker::Snooze,
    states::WorkflowState,
    transitions::{transition_thread_inner, TransitionInput},
};
use serde_json::{json, Value};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::SqlitePool;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone)]
struct Request {
    line: String,
    body: Value,
}

/// The label list request fails while set.
static LABELS_DOWN: AtomicBool = AtomicBool::new(false);
/// Another device has created `Satchel/Done` as `Label_77` while set.
static LABEL_77_EXISTS: AtomicBool = AtomicBool::new(false);
static REJECT_BATCH_TAIL: AtomicBool = AtomicBool::new(false);
static BATCH_WAKE_LABEL: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
enum DoneLabelCreate {
    Default,
    Conflict,
    RacingExact,
    RacedExact,
    UnexpectedName,
}

static DONE_LABEL_CREATE: Mutex<DoneLabelCreate> = Mutex::new(DoneLabelCreate::Default);

fn labels() -> Value {
    let mut listed = json!({"labels":[
        {"id":"INBOX","name":"INBOX","type":"system"},
        {"id":"UNREAD","name":"UNREAD","type":"system"},
        {"id":"Label_1","name":"Projects","type":"user"},
        {"id":"Label_7","name":"Satchel/Done","type":"user"},
        {"id":"Label_8","name":"Satchel/Wake/20200101T080000Z","type":"user"},
        {"id":"Label_9","name":"Satchel/Snoozed","type":"user"},
        {"id":"Label_10","name":"Satchel/Invoices","type":"user"},
        {"id":"Label_11","name":"satchel/done","type":"user"},
        {"id":"Label_12","name":"Satchel/Wake/20200101T080000Z ","type":"user"}
    ]});
    let create = *DONE_LABEL_CREATE.lock().unwrap();
    if !matches!(create, DoneLabelCreate::Default) {
        listed["labels"]
            .as_array_mut()
            .unwrap()
            .retain(|label| label["id"] != "Label_7");
    }
    if matches!(create, DoneLabelCreate::RacedExact)
        || matches!(create, DoneLabelCreate::Default) && LABEL_77_EXISTS.load(Ordering::SeqCst)
    {
        listed["labels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"Label_77","name":"Satchel/Done","type":"user"}));
    }
    if BATCH_WAKE_LABEL.load(Ordering::SeqCst) {
        listed["labels"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":"Label_batch","name":"Satchel/Wake/20990101T080000Z","type":"user"}));
    }
    listed
}

fn message(id: &str, labels: &[&str]) -> Value {
    json!({
        "id": id, "threadId": id, "historyId": "5",
        "labelIds": labels,
        "internalDate": "1780000000000",
        "payload": {
            "mimeType": "text/plain",
            "headers": [
                {"name": "Subject", "value": "Angebot"},
                {"name": "From", "value": "kunde@example.test"}
            ],
            "body": {"size": 0}
        }
    })
}

fn route(request: &Request) -> (&'static str, Value) {
    let line = &request.line;
    if line.starts_with("GET") && line.contains("/labels") {
        if LABELS_DOWN.load(Ordering::SeqCst) {
            return ("503 Service Unavailable", json!({}));
        }
        return ("200 OK", labels());
    }
    if line.contains("/messages/m77") {
        return ("200 OK", message("m77", &["Label_77"]));
    }
    if line.contains("/messages/mnew") {
        return ("200 OK", message("mnew", &["Label_new"]));
    }
    if line.contains("/messages/mcase") {
        return ("200 OK", message("mcase", &["Label_11", "Label_12"]));
    }
    if line.starts_with("POST") && line.contains("/labels") {
        let name = request.body["name"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if name == "Satchel/Done" {
            let mut create = DONE_LABEL_CREATE.lock().unwrap();
            match *create {
                DoneLabelCreate::Conflict => return ("409 Conflict", json!({})),
                DoneLabelCreate::RacingExact => {
                    *create = DoneLabelCreate::RacedExact;
                    return ("409 Conflict", json!({}));
                }
                DoneLabelCreate::UnexpectedName => {
                    return (
                        "200 OK",
                        json!({"id":"Label_11","name":"satchel/done","type":"user"}),
                    );
                }
                DoneLabelCreate::Default | DoneLabelCreate::RacedExact => {}
            }
        }
        return (
            "200 OK",
            json!({"id": "Label_new", "name": name, "type": "user"}),
        );
    }
    // The messages still carrying the expired wake label.
    if line.contains("/messages?") && line.contains("labelIds=Label_8") {
        return ("200 OK", json!({"messages": [{"id": "old"}]}));
    }
    if line.starts_with("DELETE") && line.contains("/labels/") {
        return ("204 No Content", Value::Null);
    }
    if line.contains("/messages/batchModify") {
        let ids = request.body["ids"].as_array().expect("batch ids");
        if ids.len() > 1000
            || (REJECT_BATCH_TAIL.load(Ordering::SeqCst)
                && ids.last().and_then(Value::as_str) == Some("batch-id-1000"))
        {
            return ("400 Bad Request", json!({}));
        }
        return ("204 No Content", Value::Null);
    }
    if line.contains("/messages/m1") {
        return (
            "200 OK",
            json!({
                "id": "m1", "threadId": "t1", "historyId": "5",
                "labelIds": ["Label_1", "Label_7", "UNREAD"],
                "internalDate": "1780000000000",
                "payload": {
                    "mimeType": "text/plain",
                    "headers": [
                        {"name": "Subject", "value": "Angebot"},
                        {"name": "From", "value": "kunde@example.test"}
                    ],
                    "body": {"size": 0}
                }
            }),
        );
    }
    ("404 Not Found", json!({}))
}

async fn spawn_fake_gmail() -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Request>::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let recorded = recorded.clone();
            tokio::spawn(async move {
                let (reader, mut writer) = socket.into_split();
                let mut reader = BufReader::new(reader);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).await.is_err() {
                    return;
                }
                let request = Request {
                    line: line.trim_end().to_string(),
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                };
                let (status, payload) = route(&request);
                recorded.lock().unwrap().push(request);
                let payload = if payload.is_null() {
                    String::new()
                } else {
                    payload.to_string()
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = writer.write_all(response.as_bytes()).await;
                let _ = writer.flush().await;
            });
        }
    });
    (format!("http://{address}"), requests)
}

fn reference(id: &str) -> MessageRef {
    MessageRef {
        remote_id: id.into(),
        source_folder: Some("INBOX".into()),
        source_uidvalidity: None,
    }
}

fn target(ids: &[&str]) -> MarkerTarget {
    MarkerTarget {
        refs: ids.iter().map(|id| reference(id)).collect(),
        expected: None,
    }
}

fn batch_modifies(requests: &Arc<Mutex<Vec<Request>>>) -> Vec<Value> {
    requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.line.contains("/messages/batchModify"))
        .map(|request| request.body.clone())
        .collect()
}

#[tokio::test]
async fn done_and_snooze_travel_as_satchel_labels() {
    let (base, requests) = spawn_fake_gmail().await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);
    let provider =
        GmailProvider::from_account_config(&satchel_core::accounts::AccountConfig::from_plaintext(
            r#"{"oauth":{"access_token":"test-token"}}"#,
        ));

    // Snooze: the existing Snoozed label is reused, the wake label is
    // created, Done and every other Satchel label come off, the person's own
    // labels are not mentioned at all.
    let wake = chrono::Utc.with_ymd_and_hms(2026, 11, 7, 8, 0, 0).unwrap();
    let outcome = provider
        .set_workflow_marker(
            // Two threads in one row; a message listed twice is sent once.
            &[target(&["m1", "m2"]), target(&["m1"])],
            &WorkflowMarker::Snoozed(Snooze {
                wake: Some(wake),
                generation: 1,
            }),
        )
        .await
        .expect("snooze labels");
    assert_eq!(
        outcome,
        WorkflowMarkerReport {
            targets: vec![WorkflowMarkerWrite::Applied; 2],
            refused_in_inbox: false,
            applied_in_inbox: false,
        }
    );
    let created = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request.line.starts_with("POST") && request.line.contains("/labels"))
        .map(|request| {
            (
                request.body["name"].clone(),
                request.body["labelListVisibility"].clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        created,
        vec![(json!("Satchel/Wake/20261107T080000Z"), json!("labelHide"))]
    );
    // User labels, including variants of reserved names, are never touched.
    assert_eq!(
        batch_modifies(&requests),
        vec![
            json!({
                "ids": ["m1", "m2"],
                "addLabelIds": ["Label_9", "Label_new"],
                "removeLabelIds": ["Label_7", "Label_8"],
            }),
            // The snooze that ran out with the expired wake label is cleared
            // on exactly the messages that still carry that label.
            json!({
                "ids": ["old"],
                "addLabelIds": [],
                "removeLabelIds": ["Label_9", "Label_8"],
            }),
        ]
    );
    let lists = |requests: &Arc<Mutex<Vec<Request>>>| {
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| request.line.starts_with("GET") && request.line.contains("/labels "))
            .count()
    };
    let lists_after_snooze = lists(&requests);
    // The wake label this device created above is in the cache already: a
    // message carrying it needs no list and is not mistaken for a folder.
    let created = provider
        .fetch_message_by_id("mnew")
        .await
        .expect("created label");
    assert!(created.mailbox_ids.is_empty());
    assert_eq!(lists(&requests), lists_after_snooze);

    // Then the expired label itself goes.
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .any(|request| request.line.starts_with("DELETE")
            && request.line.contains("/labels/Label_8")));

    // Back to the Inbox: only removals.
    requests.lock().unwrap().clear();
    provider
        .set_workflow_marker(&[target(&["m1"])], &WorkflowMarker::None)
        .await
        .expect("clear labels");
    assert_eq!(
        batch_modifies(&requests)[0],
        json!({
            "ids": ["m1"],
            "addLabelIds": [],
            "removeLabelIds": ["Label_7", "Label_8", "Label_9"],
        })
    );

    // Reading: the Done label becomes the envelope's marker and leaves the
    // mailbox list, where sync would otherwise make a folder of it.
    let envelope = provider.fetch_message_by_id("m1").await.expect("message");
    assert_eq!(envelope.workflow_marker, Some(WorkflowMarker::Done));
    assert_eq!(envelope.mailbox_ids, vec!["Label_1", "UNREAD"]);

    // And the folder list never shows Satchel's labels.
    let folders = provider.sync_folders().await.expect("folders");
    let names = folders
        .iter()
        .map(|folder| folder.name.as_str())
        .collect::<Vec<_>>();
    assert!(names.contains(&"Projects"));
    assert!(names.contains(&"Satchel/Invoices"));
    // A different case or a trailing space belongs to the user.
    assert!(names.contains(&"satchel/done"));
    assert!(names.contains(&"Satchel/Wake/20200101T080000Z "));
    for marker in [
        "Satchel/Done",
        "Satchel/Snoozed",
        "Satchel/Wake/20200101T080000Z",
    ] {
        assert!(!names.contains(&marker));
    }

    // The label list was read once for the message above and is reused
    // while the token lasts; a second fetch asks for no list.
    let before = lists(&requests);
    provider
        .fetch_message_by_id("m1")
        .await
        .expect("message again");
    assert_eq!(lists(&requests), before);

    // A label id the cache has never seen (made on another device) is not
    // guessed at: without the list, the page fails and is retried.
    LABEL_77_EXISTS.store(true, Ordering::SeqCst);
    LABELS_DOWN.store(true, Ordering::SeqCst);
    assert!(provider.fetch_message_by_id("m77").await.is_err());
    LABELS_DOWN.store(false, Ordering::SeqCst);
    let retried = provider
        .fetch_message_by_id("m77")
        .await
        .expect("retried page");
    assert_eq!(retried.workflow_marker, Some(WorkflowMarker::Done));
    assert!(retried.mailbox_ids.is_empty());
    LABEL_77_EXISTS.store(false, Ordering::SeqCst);

    let refs = (0..1001)
        .map(|i| reference(&format!("batch-id-{i}")))
        .collect::<Vec<_>>();
    requests.lock().unwrap().clear();
    let flags = FlagUpdate {
        read: Some(true),
        starred: Some(true),
    };
    REJECT_BATCH_TAIL.store(true, Ordering::SeqCst);
    assert!(provider.set_flags(&refs, flags.clone()).await.is_err());
    REJECT_BATCH_TAIL.store(false, Ordering::SeqCst);
    provider.set_flags(&refs, flags).await.unwrap();
    let writes = batch_modifies(&requests);
    assert_eq!(writes.len(), 4);
    assert_eq!(&writes[..2], &writes[2..]);
    assert_eq!(writes[0]["ids"].as_array().unwrap().len(), 1000);
    assert_eq!(writes[1]["ids"], json!(["batch-id-1000"]));
    assert_eq!(writes[1]["addLabelIds"], json!(["STARRED"]));
    assert_eq!(writes[1]["removeLabelIds"], json!(["UNREAD"]));

    requests.lock().unwrap().clear();
    provider.move_messages(&refs, "Label_1").await.unwrap();
    let writes = batch_modifies(&requests);
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0]["ids"].as_array().unwrap().len(), 1000);
    assert_eq!(writes[1]["ids"], json!(["batch-id-1000"]));
    assert_eq!(writes[1]["addLabelIds"], json!(["Label_1"]));

    requests.lock().unwrap().clear();
    assert!(provider
        .delete_messages(&refs[..1])
        .await
        .unwrap_err()
        .is_permanent());
    assert!(requests.lock().unwrap().is_empty());

    undo_after_a_partially_applied_snooze(&provider, &requests).await;
    unsnooze_after_discarding_a_partially_applied_snooze(&provider, &requests).await;
    exact_done_label_names(&provider, &requests).await;
}

async fn partially_apply_snooze(
    pool: &SqlitePool,
    queue: &SyncQueue,
    provider: &GmailProvider,
    requests: &Arc<Mutex<Vec<Request>>>,
) -> String {
    sqlx::migrate!("./src/db/migrations")
        .run(pool)
        .await
        .unwrap();
    for sql in [
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES ('acc', 'Me', 'me@example.test', 'gmail', '{}', '', '', '')",
        "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
         VALUES ('inbox', 'acc', 'INBOX', 'INBOX', 'inbox', 'INBOX', '', '')",
        "INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at,
                              workflow_state, board_column, snooze_until)
         VALUES ('undo', 'acc', 'Undo', '2026-01-01', '', '', 'snoozed', 'snoozed', '2099-01-01T08:00:00Z'),
                ('keep', 'acc', 'Keep', '2026-01-01', '', '', 'snoozed', 'snoozed', '2099-01-01T08:00:00Z')",
        "WITH RECURSIVE seq(n) AS (VALUES (0) UNION ALL SELECT n + 1 FROM seq WHERE n < 1000)
         INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses,
                               date, remote_id, created_at, updated_at)
         SELECT 'm' || n, 'acc', 'inbox', CASE WHEN n = 1000 THEN 'keep' ELSE 'undo' END,
                'a@example.test', '[]', '2026-01-01', printf('batch-id-%04d', n), '', ''
         FROM seq",
    ] {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
    let snooze = WorkflowMarker::Snoozed(Snooze {
        wake: Some(chrono::Utc.with_ymd_and_hms(2099, 1, 1, 8, 0, 0).unwrap()),
        generation: 1,
    });
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let ids = enqueue_workflow_markers_in_transaction(
        &mut tx,
        queue,
        &["undo".into(), "keep".into()],
        &snooze,
        None,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(ids.len(), 1);
    let batch = queue.claim_next(pool).await.unwrap().unwrap();
    requests.lock().unwrap().clear();
    BATCH_WAKE_LABEL.store(true, Ordering::SeqCst);
    REJECT_BATCH_TAIL.store(true, Ordering::SeqCst);
    let result = execute_claimed_marker_write(pool, "acc", &batch.id, provider).await;
    REJECT_BATCH_TAIL.store(false, Ordering::SeqCst);
    assert!(matches!(
        settle_action(pool, queue, &batch, result).await.unwrap(),
        Outcome::Failed { .. }
    ));
    let writes = batch_modifies(requests);
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0]["ids"].as_array().unwrap().len(), 1000);
    assert_eq!(writes[1]["ids"], json!(["batch-id-1000"]));
    let recorded: Option<String> =
        sqlx::query_scalar("SELECT remote_workflow_marker FROM threads WHERE id = 'undo'")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(recorded.is_none());
    batch.id
}

async fn undo_after_a_partially_applied_snooze(
    provider: &GmailProvider,
    requests: &Arc<Mutex<Vec<Request>>>,
) {
    let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
    let queue = SyncQueue::new();
    let failed_id = partially_apply_snooze(&pool, &queue, provider, requests).await;
    // The local copy is gone but Gmail already accepted the snooze for it.
    sqlx::query("DELETE FROM messages WHERE id = 'm0'")
        .execute(&pool)
        .await
        .unwrap();
    // Retrying before Undo resets the failure fields. Only the other
    // thread may retry the snooze, and the clear still needs the old refs.
    assert_eq!(
        queue.requeue_failed_remote_mutations(&pool).await.unwrap(),
        1
    );
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let clear = enqueue_workflow_markers_in_transaction(
        &mut tx,
        &queue,
        &["undo".into()],
        &WorkflowMarker::None,
        None,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(clear.len(), 1);

    requests.lock().unwrap().clear();
    for id in [&failed_id, &clear[0]] {
        let action = queue.claim_next(&pool).await.unwrap().unwrap();
        assert_eq!(&action.id, id);
        let result = execute_claimed_marker_write(&pool, "acc", id, provider).await;
        assert!(matches!(
            settle_action(&pool, &queue, &action, result).await.unwrap(),
            Outcome::Completed
        ));
    }
    BATCH_WAKE_LABEL.store(false, Ordering::SeqCst);
    let writes = batch_modifies(requests)
        .into_iter()
        .filter(|write| write["ids"] != json!(["old"]))
        .collect::<Vec<_>>();
    assert_eq!(writes.len(), 2);
    assert_eq!(writes[0]["ids"], json!(["batch-id-1000"]));
    assert!(writes[0]["addLabelIds"]
        .as_array()
        .unwrap()
        .contains(&json!("Label_9")));
    let undone_ids = (0..1000)
        .map(|n| format!("batch-id-{n:04}"))
        .collect::<Vec<_>>();
    assert_eq!(writes[1]["ids"], json!(undone_ids));
    assert_eq!(writes[1]["addLabelIds"], json!([]));
    assert_eq!(
        writes[1]["removeLabelIds"],
        json!(["Label_7", "Label_8", "Label_9", "Label_batch"])
    );
}

async fn unsnooze_after_discarding_a_partially_applied_snooze(
    provider: &GmailProvider,
    requests: &Arc<Mutex<Vec<Request>>>,
) {
    let directory = tempfile::tempdir().unwrap();
    let options = SqliteConnectOptions::new()
        .filename(directory.path().join("mail.db"))
        .create_if_missing(true);
    let pool = SqlitePool::connect_with(options.clone()).await.unwrap();
    let queue = SyncQueue::new();
    let failed_id = partially_apply_snooze(&pool, &queue, provider, requests).await;

    requests.lock().unwrap().clear();
    assert!(discard_failed_sync_action(&pool, &failed_id).await.unwrap());
    assert!(!discard_failed_sync_action(&pool, &failed_id).await.unwrap());
    assert!(queue.claim_next(&pool).await.unwrap().is_none());
    assert!(requests.lock().unwrap().is_empty());

    pool.close().await;
    let pool = SqlitePool::connect_with(options).await.unwrap();
    let queue = SyncQueue::new();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let background_clear = enqueue_workflow_markers_in_transaction(
        &mut tx,
        &queue,
        &["undo".into()],
        &WorkflowMarker::None,
        None,
    )
    .await
    .unwrap();
    assert!(background_clear.is_empty());
    tx.commit().await.unwrap();
    for sql in [
        "DELETE FROM messages WHERE id = 'm0'",
        "UPDATE messages SET thread_id = 'keep' WHERE id = 'm1'",
        "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses,
                               date, remote_id, created_at, updated_at)
         VALUES ('new', 'acc', 'inbox', 'undo', 'a@example.test', '[]', '2026-01-02', 'unattempted', '', '')",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }
    transition_thread_inner(
        &pool,
        &queue,
        TransitionInput {
            thread_id: "undo".into(),
            from: WorkflowState::Snoozed,
            to: WorkflowState::Inbox,
            snooze_until: None,
        },
    )
    .await
    .unwrap();
    let clear = queue.claim_next(&pool).await.unwrap().unwrap();
    let result = execute_claimed_marker_write(&pool, "acc", &clear.id, provider).await;
    assert!(matches!(
        settle_action(&pool, &queue, &clear, result).await.unwrap(),
        Outcome::Completed
    ));
    assert!(queue.claim_next(&pool).await.unwrap().is_none());
    BATCH_WAKE_LABEL.store(false, Ordering::SeqCst);
    let writes = batch_modifies(requests)
        .into_iter()
        .filter(|write| write["ids"] != json!(["old"]))
        .collect::<Vec<_>>();
    let undone_ids = std::iter::once(0)
        .chain(2..1000)
        .map(|n| format!("batch-id-{n:04}"))
        .collect::<Vec<_>>();
    assert_eq!(
        writes,
        vec![json!({
            "ids": undone_ids,
            "addLabelIds": [],
            "removeLabelIds": ["Label_7", "Label_8", "Label_9", "Label_batch"],
        })]
    );

    // The other thread has no pending push. An observed server change can
    // still apply even though its discarded IDs have not been consumed.
    let later = chrono::Utc.with_ymd_and_hms(2099, 1, 2, 8, 0, 0).unwrap();
    let marker = WorkflowMarker::Snoozed(Snooze {
        wake: Some(later),
        generation: 1,
    });
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("UPDATE messages SET remote_workflow_marker = ? WHERE thread_id = 'keep'")
        .bind(marker.as_db_value())
        .execute(&mut *tx)
        .await
        .unwrap();
    record_workflow_marker_observation(&mut tx, "acc", "m1")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let keep = HashSet::from(["keep".to_string()]);
    assert_eq!(
        reconcile_remote_workflow_markers(&pool, &keep)
            .await
            .unwrap(),
        keep
    );
}

async fn exact_done_label_names(provider: &GmailProvider, requests: &Arc<Mutex<Vec<Request>>>) {
    for (scenario, diagnostic) in [
        (DoneLabelCreate::Conflict, "name conflict"),
        (DoneLabelCreate::UnexpectedName, "different name"),
    ] {
        *DONE_LABEL_CREATE.lock().unwrap() = scenario;
        requests.lock().unwrap().clear();
        let error = provider
            .set_workflow_marker(&[target(&["mcase"])], &WorkflowMarker::Done)
            .await
            .unwrap_err();
        assert!(error.is_permanent());
        assert!(error.to_string().contains(diagnostic));
        assert!(batch_modifies(requests).is_empty());
        assert!(requests.lock().unwrap().iter().any(|request| {
            request.line.starts_with("POST") && request.body["name"] == "Satchel/Done"
        }));
    }

    *DONE_LABEL_CREATE.lock().unwrap() = DoneLabelCreate::RacingExact;
    requests.lock().unwrap().clear();
    provider
        .set_workflow_marker(&[target(&["mcase"])], &WorkflowMarker::Done)
        .await
        .unwrap();
    assert_eq!(
        batch_modifies(requests)[0]["addLabelIds"],
        json!(["Label_77"])
    );
    assert!(requests.lock().unwrap().iter().all(|request| {
        !request.line.contains("/labels/Label_12") && !request.line.contains("labelIds=Label_12")
    }));
    let envelope = provider.fetch_message_by_id("mcase").await.unwrap();
    assert_eq!(envelope.workflow_marker, Some(WorkflowMarker::None));
    assert_eq!(envelope.mailbox_ids, vec!["Label_11", "Label_12"]);
}
