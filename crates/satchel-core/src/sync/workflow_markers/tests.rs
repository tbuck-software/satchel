use super::*;
use crate::providers::traits::KeywordSupport;

async fn local_only(pool: &SqlitePool) -> Vec<String> {
    list_local_only_accounts(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|account| account.account_id)
        .collect()
}

async fn reasons(pool: &SqlitePool) -> Vec<String> {
    list_local_only_accounts(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|account| account.reason)
        .collect()
}
use crate::providers::traits::{FlagUpdate, MailProvider, RemoteFolder, SyncBatch, SyncCheckpoint};
use chrono::{Duration, Utc};
use sqlx::sqlite::SqlitePoolOptions;

async fn pool(provider: &str) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .expect("pool");
    sqlx::migrate!("./src/db/migrations")
        .run(&pool)
        .await
        .expect("migrations");
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES ('acc', 'Me', 'me@example.com', ?, ?, '', ?, ?)",
    )
    .bind(provider)
    .bind(crate::accounts::encrypt_account_config("acc", "{}").unwrap())
    .bind(&now)
    .bind(&now)
    .execute(&pool)
    .await
    .expect("account");
    for (id, kind) in [("INBOX", "inbox"), ("Archive", "archive")] {
        sqlx::query(
            "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, uidvalidity, created_at, updated_at)
             VALUES (?, 'acc', ?, ?, ?, ?, 7, ?, ?)",
        )
        .bind(id)
        .bind(id)
        .bind(id)
        .bind(kind)
        .bind(id)
        .bind(&now)
        .bind(&now)
        .execute(&pool)
        .await
        .expect("folder");
    }
    thread(&pool, "t").await;
    message(&pool, "m1", "t", "INBOX", "41", None).await;
    pool
}

async fn thread(pool: &SqlitePool, id: &str) {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at)
         VALUES (?, 'acc', 'Subject', ?, 'inbox', 'inbox', ?, ?)",
    )
    .bind(id)
    .bind(&now)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .expect("thread");
}

async fn message(
    pool: &SqlitePool,
    id: &str,
    thread: &str,
    folder: &str,
    uid: &str,
    marker: Option<&str>,
) {
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, remote_id, remote_workflow_marker, created_at, updated_at)
         VALUES (?, 'acc', ?, ?, 'a@example.com', '[]', ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(folder)
    .bind(thread)
    .bind(&now)
    .bind(uid)
    .bind(marker)
    .bind(&now)
    .bind(&now)
    .execute(pool)
    .await
    .expect("message");
}

type QueuedRow = (
    String,
    WorkflowMarker,
    Vec<String>,
    Vec<Option<WorkflowMarker>>,
);

/// (row id, marker, thread ids, expected markers) of every queued row.
async fn queued(pool: &SqlitePool) -> Vec<QueuedRow> {
    sqlx::query_as::<_, (String, String)>(
        "SELECT id, payload FROM sync_queue WHERE json_extract(payload, '$.kind') = 'workflow_marker' ORDER BY rowid",
    )
    .fetch_all(pool)
    .await
    .expect("queue")
    .into_iter()
    .map(|(id, payload)| match serde_json::from_str(&payload).expect("payload") {
        RemoteMutationPayload::WorkflowMarker {
            threads, marker, ..
        } => (
            id,
            marker,
            threads.iter().map(|t| t.thread_id.clone()).collect(),
            threads.iter().map(|t| t.expected).collect(),
        ),
        other => panic!("unexpected payload {other:?}"),
    })
    .collect()
}

async fn queued_threads(pool: &SqlitePool) -> Vec<MarkedThread> {
    let payload: String = sqlx::query_scalar(
        "SELECT payload FROM sync_queue WHERE json_extract(payload, '$.kind') = 'workflow_marker'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    match serde_json::from_str(&payload).unwrap() {
        RemoteMutationPayload::WorkflowMarker { threads, .. } => threads,
        other => panic!("unexpected payload {other:?}"),
    }
}

async fn push_for(pool: &SqlitePool, thread: &str, marker: WorkflowMarker) -> Vec<String> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.expect("tx");
    let ids =
        enqueue_workflow_marker_in_transaction(&mut tx, &SyncQueue::new(), thread, &marker, None)
            .await
            .expect("enqueue");
    tx.commit().await.expect("commit");
    ids
}

async fn push(pool: &SqlitePool, marker: WorkflowMarker) -> Vec<String> {
    push_for(pool, "t", marker).await
}

async fn wake(pool: &SqlitePool) -> Vec<String> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.expect("tx");
    let ids = enqueue_wake_clear_in_transaction(&mut tx, &SyncQueue::new(), "t")
        .await
        .expect("wake");
    tx.commit().await.expect("commit");
    ids
}

async fn state(pool: &SqlitePool) -> (String, Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT workflow_state, snooze_until, remote_workflow_marker FROM threads WHERE id = 't'",
    )
    .fetch_one(pool)
    .await
    .expect("thread")
}

async fn set_server(pool: &SqlitePool, marker: &WorkflowMarker) {
    sqlx::query("UPDATE messages SET remote_workflow_marker = ? WHERE thread_id = 't'")
        .bind(marker.as_column())
        .execute(pool)
        .await
        .expect("server marker");
}

async fn record(pool: &SqlitePool, marker: &WorkflowMarker) {
    sqlx::query("UPDATE threads SET remote_workflow_marker = ? WHERE id = 't'")
        .bind(marker.as_column())
        .execute(pool)
        .await
        .expect("recorded marker");
}

async fn pull(pool: &SqlitePool) -> bool {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let applied = reconcile_thread(&mut tx, "t").await.unwrap();
    tx.commit().await.unwrap();
    applied
}

fn snooze_at(wake: chrono::DateTime<Utc>, generation: u8) -> WorkflowMarker {
    WorkflowMarker::Snoozed(Snooze {
        wake: Some(chrono::DateTime::from_timestamp(wake.timestamp(), 0).unwrap()),
        generation,
    })
}

fn imap_snooze(generation: u8) -> WorkflowMarker {
    WorkflowMarker::Snoozed(Snooze {
        wake: None,
        generation,
    })
}

#[tokio::test]
async fn a_marker_push_carries_every_server_copy_and_records_nothing_yet() {
    let pool = pool("imap").await;
    message(&pool, "m2", "t", "Archive", "9", None).await;
    assert_eq!(push(&pool, WorkflowMarker::Done).await.len(), 1);
    let refs = queued_threads(&pool).await[0]
        .refs
        .iter()
        .map(|r| {
            (
                r.source_folder.clone().unwrap(),
                r.remote_id.clone(),
                r.source_uidvalidity,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        refs,
        vec![
            ("INBOX".into(), "41".into(), Some(7)),
            ("Archive".into(), "9".into(), Some(7))
        ]
    );
    // Recorded only once the server accepted it.
    assert_eq!(state(&pool).await.2, None);
}

#[tokio::test]
async fn threads_with_the_same_marker_share_one_row() {
    let pool = pool("imap").await;
    for (id, uid) in [("t2", "52"), ("t3", "53")] {
        thread(&pool, id).await;
        message(&pool, &format!("m-{id}"), id, "INBOX", uid, None).await;
    }
    let first = push(&pool, WorkflowMarker::Done).await;
    assert_eq!(push_for(&pool, "t2", WorkflowMarker::Done).await, first);
    assert_eq!(push_for(&pool, "t3", WorkflowMarker::Done).await, first);
    let rows = queued(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, vec!["t", "t2", "t3"]);

    // Undo of one thread takes it out of the shared row only, and the server
    // is never told about either.
    push(&pool, WorkflowMarker::None).await;
    let rows = queued(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].2, vec!["t2", "t3"]);
}

#[tokio::test]
async fn a_row_waiting_for_a_retry_is_not_joined() {
    let pool = pool("gmail").await;
    thread(&pool, "t2").await;
    message(&pool, "m2", "t2", "INBOX", "m2", None).await;
    push(&pool, WorkflowMarker::Done).await;
    sqlx::query("UPDATE sync_queue SET retry_count = 1, next_retry_at = '2999-01-01'")
        .execute(&pool)
        .await
        .unwrap();
    push_for(&pool, "t2", WorkflowMarker::Done).await;
    assert_eq!(queued(&pool).await.len(), 2);
}

#[tokio::test]
async fn a_rapid_toggle_leaves_only_the_last_marker() {
    let pool = pool("gmail").await;
    let wake = Utc::now() + Duration::hours(3);
    push(&pool, WorkflowMarker::Done).await;
    push(&pool, snooze_at(wake, 1)).await;
    assert_eq!(queued(&pool).await.len(), 1);
    // Back where the server still is: nothing goes out at all.
    push(&pool, WorkflowMarker::None).await;
    assert!(queued(&pool).await.is_empty());
}

#[tokio::test]
async fn a_marker_in_flight_is_followed_by_the_new_one() {
    let pool = pool("imap").await;
    push(&pool, WorkflowMarker::Done).await;
    sqlx::query("UPDATE sync_queue SET status = 'sending'")
        .execute(&pool)
        .await
        .unwrap();
    // The Done is on its way; going back to Inbox must follow it, although
    // nothing was recorded yet.
    push(&pool, WorkflowMarker::None).await;
    let rows = queued(&pool).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].1, WorkflowMarker::None);
}

#[tokio::test]
async fn individual_and_bulk_retries_keep_only_threads_with_current_intent() {
    let pool = pool("imap").await;
    let queue = SyncQueue::new();
    thread(&pool, "other").await;
    message(&pool, "m2", "other", "INBOX", "42", None).await;
    thread(&pool, "solo").await;
    message(&pool, "m3", "solo", "INBOX", "43", None).await;
    let marker = snooze_at(Utc::now() + Duration::hours(3), 1);
    let shared = push(&pool, marker).await.remove(0);
    assert_eq!(push_for(&pool, "other", marker).await, vec![shared.clone()]);
    queue
        .mark_failed_permanent(&pool, &shared, "failed")
        .await
        .unwrap();
    let single = push_for(&pool, "solo", WorkflowMarker::Done)
        .await
        .remove(0);
    queue
        .mark_failed_permanent(&pool, &single, "failed")
        .await
        .unwrap();

    // Choosing Inbox needs no write. It must still remove older work, even
    // when the account cannot send markers at the moment.
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::NotAllowed)
        .await
        .unwrap();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    assert!(enqueue_workflow_markers_in_transaction(
        &mut tx,
        &queue,
        &["t".into(), "solo".into(), "t".into()],
        &WorkflowMarker::None,
        None,
    )
    .await
    .unwrap()
    .is_empty());
    tx.commit().await.unwrap();

    assert!(!queue
        .requeue_failed_sync_action(&pool, &single)
        .await
        .unwrap());
    assert!(queue
        .requeue_failed_sync_action(&pool, &shared)
        .await
        .unwrap());
    queue
        .mark_failed_permanent(&pool, &shared, "failed")
        .await
        .unwrap();
    assert_eq!(
        queue.requeue_failed_remote_mutations(&pool).await.unwrap(),
        1
    );
    let action = queue.claim_next(&pool).await.unwrap().unwrap();
    assert_eq!(action.id, shared);
    let RemoteMutationPayload::WorkflowMarker {
        threads,
        marker: retried,
        ..
    } = serde_json::from_value(action.payload).unwrap()
    else {
        panic!("expected a marker row");
    };
    assert_eq!(retried, marker);
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0].thread_id, "other");
    assert_eq!(threads[0].refs[0].remote_id, "42");
}

#[tokio::test]
async fn a_marker_that_fails_after_an_undo_cannot_retry_the_undone_thread() {
    let pool = pool("imap").await;
    let queue = SyncQueue::new();
    thread(&pool, "other").await;
    message(&pool, "m2", "other", "INBOX", "42", None).await;
    let marker = snooze_at(Utc::now() + Duration::hours(3), 1);
    let shared = push(&pool, marker).await.remove(0);
    push_for(&pool, "other", marker).await;
    queue.claim_ready(&pool, &shared).await.unwrap().unwrap();
    assert_eq!(push(&pool, WorkflowMarker::None).await.len(), 1);
    queue
        .mark_failed_permanent(&pool, &shared, "failed")
        .await
        .unwrap();

    assert_eq!(
        queue.requeue_failed_remote_mutations(&pool).await.unwrap(),
        1
    );
    let retry = queue.claim_ready(&pool, &shared).await.unwrap().unwrap();
    let RemoteMutationPayload::WorkflowMarker { threads, .. } =
        serde_json::from_value(retry.payload).unwrap()
    else {
        panic!("expected a marker row");
    };
    let targets = retain_current_entries(&pool, threads).await.unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].thread_id, "other");
}

#[tokio::test]
async fn undo_compensates_after_recovering_an_interrupted_marker_attempt() {
    let pool = pool("gmail").await;
    let queue = SyncQueue::new();
    let snooze = snooze_at(Utc::now() + Duration::hours(3), 1);
    let initial = push(&pool, snooze).await.remove(0);
    queue.claim_ready(&pool, &initial).await.unwrap().unwrap();
    // The provider may have accepted the write, but the worker never
    // recorded its answer and the next process only sees the queue row.
    record_marker_attempt(&pool, "acc", &initial)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE sync_queue SET sending_session = 'departed' WHERE id = ?")
        .bind(&initial)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(queue.reset_sending(&pool).await.unwrap(), 1);
    assert_eq!(state(&pool).await.2, None);

    let clear = push(&pool, WorkflowMarker::None).await.remove(0);
    let pending = queue.peek_next_ready(&pool).await.unwrap().unwrap();
    assert_eq!(pending.id, clear);
    assert_eq!(
        queued_threads_at(&pool, &clear).await[0].refs[0].remote_id,
        "41"
    );
    // If even the compensating clear fails, a pull must not revive the
    // withdrawn snooze while the clear is waiting for manual retry.
    queue
        .mark_failed_permanent(&pool, &clear, "provider refused the clear")
        .await
        .unwrap();
    set_server(&pool, &snooze).await;
    assert!(!pull(&pool).await);
    assert_eq!(state(&pool).await.0, "inbox");
}

#[tokio::test]
async fn each_imap_snooze_takes_the_other_generation() {
    let pool = pool("imap").await;
    let wake = Utc::now() + Duration::hours(3);
    record(&pool, &snooze_at(wake, 1)).await;
    push(&pool, snooze_at(wake, 1)).await;
    assert_eq!(queued(&pool).await[0].1, snooze_at(wake, 2));
}

#[tokio::test]
async fn local_only_accounts_and_other_providers_queue_nothing() {
    let pool = pool("imap").await;
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::NotAllowed)
        .await
        .unwrap();
    assert!(push(&pool, WorkflowMarker::Done).await.is_empty());
    assert_eq!(local_only(&pool).await, vec!["acc".to_string()]);
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::Allowed)
        .await
        .unwrap();
    assert!(local_only(&pool).await.is_empty());

    let outlook = self::pool("outlook").await;
    assert!(push(&outlook, WorkflowMarker::Done).await.is_empty());
}

#[tokio::test]
async fn a_refused_inbox_store_stays_local_only_whatever_the_flags_say() {
    let pool = pool("imap").await;
    let threads = vec![MarkedThread {
        thread_id: "t".into(),
        refs: Vec::new(),
        expected: None,
    }];
    apply_marker_report(
        &pool,
        "acc",
        &threads,
        &WorkflowMarker::Done,
        &WorkflowMarkerReport {
            targets: vec![WorkflowMarkerWrite::Refused],
            refused_in_inbox: true,
            applied_in_inbox: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        state(&pool).await.2,
        None,
        "a refused write is not recorded"
    );
    // Neither losing nor regaining keyword support can shorten the hold.
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::NotAllowed)
        .await
        .unwrap();
    assert_eq!(reasons(&pool).await, [REASON_NO_CUSTOM_KEYWORDS]);
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::Allowed)
        .await
        .unwrap();
    assert_eq!(reasons(&pool).await, [REASON_STORE_REFUSED]);

    record_inbox_keyword_support(&pool, "acc", KeywordSupport::NotAllowed)
        .await
        .unwrap();
    sqlx::query("UPDATE account_workflow_sync SET checked_at = '2000-01-01T00:00:00Z'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(reasons(&pool).await, [REASON_NO_CUSTOM_KEYWORDS]);
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::Allowed)
        .await
        .unwrap();
    assert!(local_only(&pool).await.is_empty());
}

#[tokio::test]
async fn an_allowed_snapshot_cannot_overwrite_a_refusal_at_the_point_of_update() {
    let pool = pool("imap").await;
    // At INSERT time, inject the state a concurrent STORE just committed.
    // A separate read of the verdict would already have seen an empty table.
    sqlx::query(
        "CREATE TRIGGER fresh_refusal BEFORE INSERT ON account_workflow_sync
         WHEN NEW.mode = 'server' BEGIN
             INSERT INTO account_workflow_sync(account_id, mode, reason, checked_at)
             VALUES (NEW.account_id, 'local_only', 'store_refused', NEW.checked_at);
         END",
    )
    .execute(&pool)
    .await
    .unwrap();
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::Allowed)
        .await
        .unwrap();
    assert_eq!(reasons(&pool).await, [REASON_STORE_REFUSED]);
}

#[tokio::test]
async fn recheck_expands_refs_before_looking_up_messages() {
    let pool = pool("imap").await;
    let plan = sqlx::query_as::<_, (i64, i64, i64, String)>(&format!(
        "EXPLAIN QUERY PLAN {MARK_APPLIED_COPIES_FOR_RECHECK}"
    ))
    .bind("[]")
    .bind("acc")
    .fetch_all(&pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(_, _, _, detail)| detail)
    .collect::<Vec<_>>();
    let refs = plan
        .iter()
        .position(|detail| detail.contains("SCAN r VIRTUAL TABLE"));
    let lookup = plan.iter().position(|detail| {
        detail.contains("idx_messages_account_remote")
            && detail.contains("account_id=? AND remote_id=?")
    });
    assert!(
        matches!((refs, lookup), (Some(refs), Some(lookup)) if refs < lookup),
        "{plan:?}"
    );
}

#[tokio::test]
async fn an_accepted_write_is_recorded_per_thread() {
    let pool = pool("imap").await;
    thread(&pool, "t2").await;
    let threads = ["t", "t2"]
        .map(|id| MarkedThread {
            thread_id: id.into(),
            refs: Vec::new(),
            expected: None,
        })
        .to_vec();
    apply_marker_report(
        &pool,
        "acc",
        &threads,
        &WorkflowMarker::Done,
        &WorkflowMarkerReport {
            targets: vec![WorkflowMarkerWrite::Applied, WorkflowMarkerWrite::Skipped],
            refused_in_inbox: false,
            applied_in_inbox: true,
        },
    )
    .await
    .unwrap();
    let recorded: Vec<Option<String>> =
        sqlx::query_scalar("SELECT remote_workflow_marker FROM threads ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(recorded, vec![Some("done".to_string()), None]);
    // An accepted write is proof the server takes keywords.
    assert!(local_only(&pool).await.is_empty());
}

#[tokio::test]
async fn a_confirmed_snooze_is_rechecked_only_on_a_fresh_marker_observation() {
    use crate::providers::traits::RemoteMessageState;
    use crate::sync::folder_reconcile::{
        reconcile_imap_folder_delta, reconcile_imap_folder_snapshot,
    };

    let pool = pool("imap").await;
    let marker = snooze_at(Utc::now() + Duration::hours(3), 1);
    message(&pool, "m3", "t", "INBOX", "42", None).await;
    sqlx::query("UPDATE threads SET workflow_state = 'snoozed', snooze_until = ?")
        .bind((Utc::now() + Duration::hours(3)).to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    mark_snapshot_baseline(&pool, "acc").await.unwrap();
    let id = push(&pool, marker).await.remove(0);
    let threads = queued_threads(&pool).await;
    // This copy has the same UID in another mailbox but was not in the write.
    message(&pool, "m2", "t", "Archive", "41", None).await;
    apply_marker_report(
        &pool,
        "acc",
        &threads,
        &marker,
        &report(WorkflowMarkerWrite::Applied, false, true),
    )
    .await
    .unwrap();
    SyncQueue::new().mark_completed(&pool, &id).await.unwrap();
    let mut observed = RemoteMessageState {
        remote_id: "41".into(),
        is_read: Some(false),
        is_starred: Some(false),
        workflow_marker: None,
    };
    let changes = reconcile_imap_folder_delta(
        &pool,
        "acc",
        "INBOX",
        "INBOX",
        std::slice::from_ref(&observed),
        &[],
        Some(7),
    )
    .await
    .unwrap();
    assert!(changes.marker_threads.is_empty());
    assert_eq!(state(&pool).await.0, "snoozed");

    observed.workflow_marker = Some(WorkflowMarker::None);
    let changes = reconcile_imap_folder_snapshot(
        &pool,
        "acc",
        "Archive",
        "Archive",
        std::slice::from_ref(&observed),
        Some(7),
    )
    .await
    .unwrap();
    assert!(changes.marker_threads.is_empty());

    observed.workflow_marker = Some(imap_snooze(1));
    let changes = reconcile_imap_folder_delta(
        &pool,
        "acc",
        "INBOX",
        "INBOX",
        std::slice::from_ref(&observed),
        &[],
        Some(7),
    )
    .await
    .unwrap();
    assert!(
        reconcile_remote_workflow_markers(&pool, &changes.marker_threads)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(state(&pool).await.0, "snoozed");

    let cleared = RemoteMessageState {
        remote_id: "42".into(),
        workflow_marker: Some(WorkflowMarker::None),
        ..observed.clone()
    };
    let changes = reconcile_imap_folder_delta(
        &pool,
        "acc",
        "INBOX",
        "INBOX",
        std::slice::from_ref(&cleared),
        &[],
        Some(7),
    )
    .await
    .unwrap();
    let applied = reconcile_remote_workflow_markers(&pool, &changes.marker_threads)
        .await
        .unwrap();
    assert_eq!(applied, HashSet::from(["t".to_string()]));
    assert_eq!(state(&pool).await, ("inbox".to_string(), None, None));

    let unchanged = reconcile_imap_folder_snapshot(
        &pool,
        "acc",
        "INBOX",
        "INBOX",
        &[observed, cleared],
        Some(7),
    )
    .await
    .unwrap();
    assert!(unchanged.marker_threads.is_empty());
}

#[tokio::test]
async fn a_newer_local_todo_supersedes_an_interrupted_server_snooze() {
    use crate::workflow::transitions::{transition_thread_inner, TransitionInput};

    let pool = pool("gmail").await;
    let queue = SyncQueue::new();
    let future = snooze_at(Utc::now() + Duration::hours(2), 1);
    set_server(&pool, &future).await;
    thread(&pool, "other").await;
    message(
        &pool,
        "m2",
        "other",
        "INBOX",
        "42",
        Some(&future.as_db_value()),
    )
    .await;
    let mut tx = pool.begin().await.unwrap();
    for message in ["m1", "m2"] {
        record_workflow_marker_observation(&mut tx, "acc", message)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    transition_thread_inner(
        &pool,
        &queue,
        TransitionInput {
            thread_id: "t".into(),
            from: WorkflowState::Inbox,
            to: WorkflowState::Todo,
            snooze_until: None,
        },
    )
    .await
    .unwrap();
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT message_id FROM workflow_marker_observations")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, ["m2"]);
    // The local selection also supersedes the newly observed server label.
    // Even after the queue settles it must survive replay of the other thread.
    let rows = queued(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1, WorkflowMarker::None);
    queue.mark_completed(&pool, &rows[0].0).await.unwrap();
    let applied = replay_workflow_marker_observations(&pool, "acc")
        .await
        .unwrap();
    assert_eq!(applied, HashSet::from(["other".to_string()]));
    assert_eq!(state(&pool).await.0, "todo");
}

#[tokio::test]
async fn a_committed_snapshot_clear_replays_after_interrupted_reconciliation() {
    use crate::providers::traits::RemoteMessageState;
    use crate::sync::folder_reconcile::reconcile_imap_folder_snapshot;

    let pool = pool("imap").await;
    let wake = Utc::now() + Duration::hours(3);
    let marker = snooze_at(wake, 1);
    sqlx::query("UPDATE threads SET workflow_state = 'snoozed', snooze_until = ?")
        .bind(wake.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    let id = push(&pool, marker).await.remove(0);
    apply_marker_report(
        &pool,
        "acc",
        &queued_threads(&pool).await,
        &marker,
        &report(WorkflowMarkerWrite::Applied, false, true),
    )
    .await
    .unwrap();
    SyncQueue::new().mark_completed(&pool, &id).await.unwrap();
    let cleared = [RemoteMessageState {
        remote_id: "41".into(),
        is_read: Some(false),
        is_starred: Some(false),
        workflow_marker: Some(WorkflowMarker::None),
    }];

    // The FLAGS write commits, but the process never uses its returned IDs.
    reconcile_imap_folder_snapshot(&pool, "acc", "INBOX", "INBOX", &cleared, Some(7))
        .await
        .unwrap();
    assert_eq!(state(&pool).await.0, "snoozed");
    let unchanged =
        reconcile_imap_folder_snapshot(&pool, "acc", "INBOX", "INBOX", &cleared, Some(7))
            .await
            .unwrap();
    assert!(unchanged.marker_threads.is_empty());

    sqlx::query(
        "CREATE TRIGGER interrupt_reconciliation BEFORE INSERT ON workflow_events
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert!(replay_workflow_marker_observations(&pool, "acc")
        .await
        .is_err());
    assert_eq!(state(&pool).await.0, "snoozed");
    sqlx::query("DROP TRIGGER interrupt_reconciliation")
        .execute(&pool)
        .await
        .unwrap();

    let applied = replay_workflow_marker_observations(&pool, "acc")
        .await
        .unwrap();
    assert_eq!(applied, HashSet::from(["t".to_string()]));
    assert_eq!(state(&pool).await, ("inbox".to_string(), None, None));
    assert!(replay_workflow_marker_observations(&pool, "acc")
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_local_only_snapshot_observation_cannot_replay_after_markers_are_reenabled() {
    use crate::providers::traits::RemoteMessageState;
    use crate::sync::folder_reconcile::reconcile_imap_folder_snapshot;

    let pool = pool("imap").await;
    let marker = imap_snooze(1);
    set_server(&pool, &marker).await;
    mark_snapshot_baseline(&pool, "acc").await.unwrap();
    assert!(pull(&pool).await);
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::NotAllowed)
        .await
        .unwrap();
    reconcile_imap_folder_snapshot(
        &pool,
        "acc",
        "INBOX",
        "INBOX",
        &[RemoteMessageState {
            remote_id: "41".into(),
            is_read: Some(false),
            is_starred: Some(false),
            workflow_marker: Some(WorkflowMarker::None),
        }],
        Some(7),
    )
    .await
    .unwrap();
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::Allowed)
        .await
        .unwrap();
    assert!(replay_workflow_marker_observations(&pool, "acc")
        .await
        .unwrap()
        .is_empty());
    assert_eq!(state(&pool).await.0, "snoozed");
}

/// A provider that refuses its first write the way a full keyword table does.
#[derive(Default)]
struct RefusingProvider(std::sync::atomic::AtomicUsize);

#[async_trait::async_trait]
impl MailProvider for RefusingProvider {
    async fn sync_folders(&self) -> crate::sync::errors::SyncResult<Vec<RemoteFolder>> {
        Ok(Vec::new())
    }
    async fn sync_messages(
        &self,
        _: &str,
        _: SyncCheckpoint,
    ) -> crate::sync::errors::SyncResult<SyncBatch> {
        Err("unused".into())
    }
    async fn send(
        &self,
        _: crate::providers::traits::OutgoingMessage,
    ) -> crate::sync::errors::SyncResult<()> {
        Ok(())
    }
    async fn set_flags(
        &self,
        _: &[MessageRef],
        _: FlagUpdate,
    ) -> crate::sync::errors::SyncResult<()> {
        Ok(())
    }
    async fn move_messages(
        &self,
        _: &[MessageRef],
        _: &str,
    ) -> crate::sync::errors::SyncResult<()> {
        Ok(())
    }
    async fn delete_messages(&self, _: &[MessageRef]) -> crate::sync::errors::SyncResult<()> {
        Ok(())
    }
    async fn set_workflow_marker(
        &self,
        targets: &[MarkerTarget],
        _: &WorkflowMarker,
    ) -> crate::sync::errors::SyncResult<WorkflowMarkerReport> {
        let refused = self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
        let outcome = if refused {
            WorkflowMarkerWrite::Refused
        } else {
            WorkflowMarkerWrite::Applied
        };
        Ok(WorkflowMarkerReport {
            targets: vec![outcome; targets.len()],
            refused_in_inbox: refused,
            applied_in_inbox: !refused,
        })
    }
}

#[tokio::test]
async fn a_refused_write_settles_and_leaves_the_queue_free() {
    let pool = pool("imap").await;
    push(&pool, WorkflowMarker::Done).await;
    let threads = queued_threads(&pool).await;
    // Ok, not an error: the worker completes the row, and the account's next
    // head (an archive move, a read flag) runs. See `queue_worker` for the
    // dispatcher half of this.
    execute_marker_write(
        &pool,
        "acc",
        &RefusingProvider::default(),
        &threads,
        &WorkflowMarker::Done,
    )
    .await
    .expect("a refusal is not a failure");
    assert_eq!(state(&pool).await.2, None);
    assert_eq!(local_only(&pool).await, vec!["acc".to_string()]);
    // And nothing more is queued for this account.
    sqlx::query("DELETE FROM sync_queue")
        .execute(&pool)
        .await
        .unwrap();
    assert!(push(&pool, WorkflowMarker::None).await.is_empty());
}

#[tokio::test]
async fn a_queued_marker_respects_an_inbox_refusal_until_it_expires() {
    use std::sync::atomic::Ordering;

    let pool = pool("imap").await;
    thread(&pool, "other").await;
    message(&pool, "m2", "other", "INBOX", "42", None).await;
    let provider = RefusingProvider::default();
    let first = push(&pool, WorkflowMarker::Done).await.remove(0);
    let marker = snooze_at(Utc::now() + Duration::hours(3), 1);
    let second = push_for(&pool, "other", marker).await.remove(0);
    let first = queued_threads_at(&pool, &first).await;
    let second = queued_threads_at(&pool, &second).await;
    execute_marker_write(&pool, "acc", &provider, &first, &WorkflowMarker::Done)
        .await
        .unwrap();
    execute_marker_write(&pool, "acc", &provider, &second, &marker)
        .await
        .unwrap();
    assert_eq!(provider.0.load(Ordering::Relaxed), 1);
    assert_eq!(reasons(&pool).await, vec![REASON_STORE_REFUSED]);

    sqlx::query("UPDATE account_workflow_sync SET checked_at = ?")
        .bind((Utc::now() - Duration::hours(7)).to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    execute_marker_write(&pool, "acc", &provider, &second, &marker)
        .await
        .unwrap();
    assert_eq!(provider.0.load(Ordering::Relaxed), 2);
    let mode: String = sqlx::query_scalar("SELECT mode FROM account_workflow_sync")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mode, MODE_SERVER);
}

#[tokio::test]
async fn waking_clears_only_this_devices_own_unreplaced_snooze() {
    let pool = pool("imap").await;
    let own = snooze_at(Utc::now() - Duration::minutes(1), 1);
    record(&pool, &own).await;
    assert_eq!(wake(&pool).await.len(), 1);
    let rows = queued(&pool).await;
    assert_eq!(rows[0].1, WorkflowMarker::None);
    assert_eq!(rows[0].3, vec![Some(own)]);

    let threads = queued_threads(&pool).await;
    assert_eq!(
        retain_current_entries(&pool, threads.clone())
            .await
            .unwrap()
            .len(),
        1
    );
    // Another device re-snoozed, and this device saw it before its clear ran.
    record(&pool, &imap_snooze(2)).await;
    assert!(retain_current_entries(&pool, threads)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn waking_an_adopted_or_gmail_snooze_pushes_nothing() {
    let pool = pool("imap").await;
    // Adopted from IMAP: the time is ours, not the snoozing device's.
    record(&pool, &imap_snooze(1)).await;
    assert!(wake(&pool).await.is_empty());

    let gmail = self::pool("gmail").await;
    record(&gmail, &snooze_at(Utc::now(), 1)).await;
    assert!(wake(&gmail).await.is_empty());
}

#[tokio::test]
async fn waking_cancels_a_snooze_that_never_left() {
    let pool = pool("imap").await;
    push(&pool, snooze_at(Utc::now() + Duration::minutes(1), 1)).await;
    assert!(wake(&pool).await.is_empty());
    assert!(queued(&pool).await.is_empty());
}

#[tokio::test]
async fn a_mailbox_without_markers_writes_nothing_on_pull() {
    let pool = pool("imap").await;
    let before: i64 = sqlx::query_scalar("SELECT total_changes()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!pull(&pool).await);
    assert!(!pull(&pool).await);
    let after: i64 = sqlx::query_scalar("SELECT total_changes()")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(before, after);
    assert_eq!(state(&pool).await.2, None);
}

#[tokio::test]
async fn a_gmail_snooze_from_another_device_is_adopted_and_wakes_here() {
    let pool = pool("gmail").await;
    let marker = snooze_at(Utc::now() + Duration::hours(2), 1);
    let WorkflowMarker::Snoozed(Snooze {
        wake: Some(wake), ..
    }) = marker
    else {
        unreachable!()
    };
    set_server(&pool, &marker).await;
    assert!(pull(&pool).await);
    let (state_now, until, seen) = state(&pool).await;
    assert_eq!(state_now, "snoozed");
    assert_eq!(until, Some(wake.to_rfc3339()));
    assert_eq!(seen, marker.as_column());
    // The snooze worker compares this column as text against
    // `Utc::now().to_rfc3339()`; the stored form must sort the same way.
    assert!(until.unwrap() > Utc::now().to_rfc3339());
    assert!(!pull(&pool).await);

    set_server(&pool, &WorkflowMarker::None).await;
    assert!(pull(&pool).await);
    assert_eq!(state(&pool).await.0, "inbox");
}

#[tokio::test]
async fn an_imap_snooze_from_another_device_is_adopted_for_a_day() {
    let pool = pool("imap").await;
    mark_snapshot_baseline(&pool, "acc").await.unwrap();
    set_server(&pool, &imap_snooze(1)).await;
    assert!(pull(&pool).await);
    let (state_now, until, _) = state(&pool).await;
    assert_eq!(state_now, "snoozed");
    let until = chrono::DateTime::parse_from_rfc3339(&until.unwrap()).unwrap();
    let ahead = until.with_timezone(&Utc) - Utc::now();
    assert!(ahead > Duration::hours(23) && ahead <= Duration::hours(24));
}

#[tokio::test]
async fn the_servers_silence_does_not_reset_a_local_state() {
    let pool = pool("imap").await;
    sqlx::query("UPDATE threads SET workflow_state = 'todo'")
        .execute(&pool)
        .await
        .unwrap();
    set_server(&pool, &WorkflowMarker::None).await;
    assert!(!pull(&pool).await);
    assert_eq!(state(&pool).await, ("todo".into(), None, None));
}

#[tokio::test]
async fn an_unsent_local_change_wins_over_the_server() {
    let pool = pool("imap").await;
    let wake_at = Utc::now() + Duration::hours(2);
    let marker = WorkflowMarker::for_state(WorkflowState::Snoozed, Some(&wake_at.to_rfc3339()));
    sqlx::query("UPDATE threads SET workflow_state = 'snoozed', snooze_until = ?")
        .bind(wake_at.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    push(&pool, marker).await;
    // Another device's Done shows up before ours went out.
    sqlx::query("UPDATE messages SET folder_id = 'Archive', remote_workflow_marker = 'done'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(!pull(&pool).await);
    assert_eq!(state(&pool).await.0, "snoozed");

    // Pushed, accepted and echoed back without its time: nothing to do.
    sqlx::query("DELETE FROM sync_queue")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE messages SET folder_id = 'INBOX'")
        .execute(&pool)
        .await
        .unwrap();
    record(&pool, &marker).await;
    set_server(&pool, &imap_snooze(1)).await;
    assert!(!pull(&pool).await);
    assert_eq!(state(&pool).await.0, "snoozed");
}

#[tokio::test]
async fn local_only_accounts_ignore_the_server() {
    let pool = pool("imap").await;
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::NotAllowed)
        .await
        .unwrap();
    set_server(&pool, &snooze_at(Utc::now() + Duration::hours(2), 1)).await;
    assert!(!pull(&pool).await);
    assert_eq!(state(&pool).await.0, "inbox");
}

#[tokio::test]
async fn done_elsewhere_is_applied_once_the_mail_left_the_inbox() {
    let pool = pool("imap").await;
    sqlx::query("UPDATE messages SET folder_id = 'Archive', remote_workflow_marker = 'done'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(pull(&pool).await);
    assert_eq!(state(&pool).await.0, "done");
    let reason: String =
        sqlx::query_scalar("SELECT reason FROM workflow_events WHERE thread_id = 't'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(reason, "server");
}

#[tokio::test]
async fn the_first_snapshot_records_foreign_imap_snoozes_without_adopting_them() {
    let pool = pool("imap").await;
    // A lost device left the keyword years ago; this device sees it first.
    set_server(&pool, &imap_snooze(1)).await;
    assert!(!pull(&pool).await);
    assert_eq!(state(&pool).await.0, "inbox");
    assert_eq!(state(&pool).await.2, imap_snooze(1).as_column());

    // From the baseline on, a new snooze elsewhere is adopted.
    mark_snapshot_baseline(&pool, "acc").await.unwrap();
    set_server(&pool, &imap_snooze(2)).await;
    assert!(pull(&pool).await);
    assert_eq!(state(&pool).await.0, "snoozed");
}

#[tokio::test]
async fn each_snapshot_verdict_has_its_own_reason() {
    let pool = pool("imap").await;
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::GmailHost)
        .await
        .unwrap();
    assert_eq!(reasons(&pool).await, vec![REASON_GMAIL_IMAP]);
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::NotAllowed)
        .await
        .unwrap();
    assert_eq!(reasons(&pool).await, vec![REASON_NO_CUSTOM_KEYWORDS]);
    record_inbox_keyword_support(&pool, "acc", KeywordSupport::Allowed)
        .await
        .unwrap();
    assert!(reasons(&pool).await.is_empty());
}

fn report(
    target: WorkflowMarkerWrite,
    refused_in_inbox: bool,
    applied_in_inbox: bool,
) -> WorkflowMarkerReport {
    WorkflowMarkerReport {
        targets: vec![target],
        refused_in_inbox,
        applied_in_inbox,
    }
}

fn one_thread() -> Vec<MarkedThread> {
    vec![MarkedThread {
        thread_id: "t".into(),
        refs: Vec::new(),
        expected: None,
    }]
}

#[tokio::test]
async fn a_skipped_write_says_nothing_about_the_account() {
    let pool = pool("imap").await;
    // A busy INBOX, a refused SELECT, a changed UIDVALIDITY: skipped.
    apply_marker_report(
        &pool,
        "acc",
        &one_thread(),
        &WorkflowMarker::Done,
        &report(WorkflowMarkerWrite::Skipped, false, false),
    )
    .await
    .unwrap();
    assert!(local_only(&pool).await.is_empty());
    assert_eq!(state(&pool).await.2, None);
}

#[tokio::test]
async fn a_refused_store_is_retried_after_some_hours_or_a_restart() {
    let pool = pool("imap").await;
    let refused = report(WorkflowMarkerWrite::Refused, true, false);
    apply_marker_report(&pool, "acc", &one_thread(), &WorkflowMarker::Done, &refused)
        .await
        .unwrap();
    assert_eq!(reasons(&pool).await, vec![REASON_STORE_REFUSED]);

    // Seven hours on: no longer local-only, the next push tries again.
    sqlx::query("UPDATE account_workflow_sync SET checked_at = ?")
        .bind((Utc::now() - Duration::hours(7)).to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    assert!(local_only(&pool).await.is_empty());
    assert_eq!(push(&pool, WorkflowMarker::Done).await.len(), 1);

    // Refused again in this run: holds again.
    apply_marker_report(&pool, "acc", &one_thread(), &WorkflowMarker::Done, &refused)
        .await
        .unwrap();
    assert_eq!(local_only(&pool).await, vec!["acc".to_string()]);
    // A verdict from before this process started does not hold.
    sqlx::query("UPDATE account_workflow_sync SET checked_at = '2000-01-01T00:00:00+00:00'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(local_only(&pool).await.is_empty());

    // An accepted INBOX store confirms that server mode is back.
    apply_marker_report(
        &pool,
        "acc",
        &one_thread(),
        &WorkflowMarker::Done,
        &report(WorkflowMarkerWrite::Applied, false, true),
    )
    .await
    .unwrap();
    assert!(local_only(&pool).await.is_empty());
    let mode: String = sqlx::query_scalar("SELECT mode FROM account_workflow_sync")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mode, MODE_SERVER);
}

#[tokio::test]
async fn a_wake_while_the_snooze_push_is_in_flight_clears_that_snooze() {
    let pool = pool("imap").await;
    let snooze = snooze_at(Utc::now() + Duration::minutes(1), 1);
    push(&pool, snooze).await;
    sqlx::query("UPDATE sync_queue SET status = 'sending'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(wake(&pool).await.len(), 1);
    let rows = queued(&pool).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].1, WorkflowMarker::None);
    assert_eq!(rows[1].3, vec![Some(snooze)]);
    // Once the push lands and is recorded, the clear goes ahead.
    record(&pool, &snooze).await;
    let threads = queued_threads_at(&pool, &rows[1].0).await;
    assert_eq!(
        retain_current_entries(&pool, threads).await.unwrap().len(),
        1
    );
}

async fn queued_threads_at(pool: &SqlitePool, id: &str) -> Vec<MarkedThread> {
    let payload: String = sqlx::query_scalar("SELECT payload FROM sync_queue WHERE id = ?")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap();
    match serde_json::from_str(&payload).unwrap() {
        RemoteMutationPayload::WorkflowMarker { threads, .. } => threads,
        other => panic!("unexpected payload {other:?}"),
    }
}

async fn many_threads(pool: &SqlitePool, count: usize) -> Vec<String> {
    let now = Utc::now().to_rfc3339();
    let mut tx = pool.begin().await.unwrap();
    let mut ids = Vec::with_capacity(count);
    for index in 0..count {
        let id = format!("bulk-{index}");
        sqlx::query(
            "INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, created_at, updated_at)
             VALUES (?, 'acc', 'Subject', ?, 'inbox', 'inbox', ?, ?)",
        )
        .bind(&id)
        .bind(&now)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, date, remote_id, created_at, updated_at)
             VALUES (?, 'acc', 'INBOX', ?, 'a@example.com', '[]', ?, ?, ?, ?)",
        )
        .bind(format!("m-{id}"))
        .bind(&id)
        .bind(&now)
        .bind((1000 + index).to_string())
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .unwrap();
        ids.push(id);
    }
    tx.commit().await.unwrap();
    ids
}

/// Counts writes to `sync_queue` on this (single) connection.
async fn count_queue_writes(pool: &SqlitePool) {
    for sql in [
        "CREATE TEMP TABLE queue_writes (kind TEXT NOT NULL)",
        "CREATE TEMP TRIGGER count_queue_inserts AFTER INSERT ON main.sync_queue
         BEGIN INSERT INTO queue_writes VALUES ('insert'); END",
        "CREATE TEMP TRIGGER count_queue_updates AFTER UPDATE ON main.sync_queue
         BEGIN INSERT INTO queue_writes VALUES ('update'); END",
    ] {
        sqlx::query(sql).execute(pool).await.unwrap();
    }
}

async fn queue_writes(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM temp.queue_writes")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Queueing Done for 2000 threads in one transaction (a rule archiving a
/// backlog) once joined and rewrote the waiting row per thread while holding
/// the write lock. One pass writes each row it touches once: the guard is
/// the number of writes, not the clock.
#[tokio::test]
async fn queueing_two_thousand_threads_at_once_writes_each_row_once() {
    let pool = pool("imap").await;
    let ids = many_threads(&pool, 2000).await;
    // One row already waiting with room: the batch fills it, then opens more.
    push(&pool, WorkflowMarker::Done).await;
    count_queue_writes(&pool).await;
    let started = std::time::Instant::now();
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    enqueue_workflow_markers_in_transaction(
        &mut tx,
        &SyncQueue::new(),
        &ids,
        &WorkflowMarker::Done,
        None,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let elapsed = started.elapsed();
    let rows = queued(&pool).await;
    assert_eq!(rows.iter().map(|row| row.2.len()).sum::<usize>(), 2001);
    assert_eq!(rows.len(), 2001_usize.div_ceil(THREADS_PER_ROW));
    // Per-thread joining would be about 2000 writes; one pass is one per row
    // (the filled row once, each new row once).
    assert_eq!(queue_writes(&pool).await, rows.len() as i64);
    assert!(
        queue_writes(&pool).await <= rows.len() as i64,
        "{} writes for {} rows",
        queue_writes(&pool).await,
        rows.len()
    );
    assert!(
        elapsed < std::time::Duration::from_secs(3),
        "took {elapsed:?}"
    );
}

/// A rule's archive queues every thread's Done in shared rows, all of them
/// ahead of the first move, so MOVE carries the keyword along.
#[tokio::test]
async fn archiving_many_threads_queues_shared_markers_before_any_move() {
    let pool = pool("imap").await;
    let ids = many_threads(&pool, 2 * THREADS_PER_ROW).await;
    crate::mail_actions::move_threads(
        &pool,
        &SyncQueue::new(),
        &ids,
        crate::mail_actions::MoveTarget::Archive,
    )
    .await
    .expect("archive");
    let kinds: Vec<String> =
        sqlx::query_scalar("SELECT json_extract(payload, '$.kind') FROM sync_queue ORDER BY rowid")
            .fetch_all(&pool)
            .await
            .unwrap();
    let last_marker = kinds
        .iter()
        .rposition(|kind| kind == "workflow_marker")
        .unwrap();
    let first_move = kinds
        .iter()
        .position(|kind| kind == "workflow_move")
        .unwrap();
    assert!(last_marker < first_move);
    assert_eq!(queued(&pool).await.len(), 2);
}

/// Multi-select transitions queue one thread per transaction. Each lookup
/// is a byte search per waiting row instead of parsing every waiting thread
/// per call: measured 1.5 s for the first 1000 and 1.9 s for the next 1000
/// threads, against 3.2 s and 5.9 s before. Wall time per transaction is too
/// load-sensitive for CI, so this runs on request:
/// `cargo test -p satchel-core --lib -- --ignored three_thousand_single`.
#[tokio::test]
#[ignore = "measurement: 3000 single-thread enqueues, about 6 s in a debug build"]
async fn three_thousand_single_enqueues_stay_cheap() {
    let pool = pool("gmail").await;
    let ids = many_threads(&pool, 3000).await;
    let started = std::time::Instant::now();
    for id in &ids {
        push_for(&pool, id, WorkflowMarker::Done).await;
    }
    let elapsed = started.elapsed();
    assert_eq!(queued(&pool).await.len(), 3000 / THREADS_PER_ROW);
    assert!(
        elapsed < std::time::Duration::from_secs(12),
        "took {elapsed:?}"
    );
}
