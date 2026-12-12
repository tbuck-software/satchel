use chrono::{Duration, Utc};
use satchel_core::{
    backup,
    db::{
        sender_sweep::{SenderSweepRepository, SweepAction, SweepRuleUpsert},
        webhooks::WebhookRepository,
    },
    mail_actions::sweep::{run_sweep_rule, run_sweep_rules, SweepGate},
    providers::traits::{RemoteMessageState, WorkflowMarkerReport, WorkflowMarkerWrite},
    sync::{
        folder_reconcile::reconcile_imap_folder_snapshot,
        queue::SyncQueue,
        workflow_markers::{
            apply_marker_report, enqueue_workflow_marker_in_transaction, mark_snapshot_baseline,
            reconcile_remote_workflow_markers, MarkedThread,
        },
    },
    workflow::remote_marker::{Snooze, WorkflowMarker},
};
use sqlx::{sqlite::SqlitePoolOptions, SqlitePool};

async fn database(url: &str, provider: &str) -> SqlitePool {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(url)
        .await
        .unwrap();
    sqlx::migrate!("./src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO accounts (id,display_name,email,provider,config,credentials_ref,created_at,updated_at)
                 VALUES ('acc','Test','test@example.org',?,'{}','','','')")
        .bind(provider).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO folders (id,account_id,name,full_path,folder_type,remote_id,uidvalidity,created_at,updated_at)
                 VALUES ('INBOX','acc','INBOX','INBOX','inbox','INBOX',7,'','')")
        .execute(&pool).await.unwrap();
    pool
}

async fn restored_profile() -> (tempfile::TempDir, SqlitePool) {
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("source.db");
    let pool = database(&format!("sqlite://{}?mode=rwc", db.display()), "imap").await;
    sqlx::raw_sql(r#"INSERT INTO sync_queue (id,account_id,action_type,payload,created_at,updated_at)
                     VALUES ('folder','acc','remote_mutation','{"kind":"delete_folder","path":"Projects"}','','');
                     INSERT INTO local_webhooks (id,url,created_at,updated_at) VALUES ('hook','https://hook.example.org','','');
                     INSERT INTO webhook_deliveries (id,webhook_id,event_name,idempotency_key,payload_json,next_attempt_at,created_at,updated_at)
                     VALUES ('delivery','hook','mail:new','key','{}','','','');"#).execute(&pool).await.unwrap();
    pool.close().await;
    let profile = temp.path().join("restored");
    backup::stage_restore(&profile, &db, &[], None)
        .await
        .unwrap();
    assert!(backup::apply_pending_restore(&profile, None).await.unwrap());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&format!(
            "sqlite://{}",
            profile.join("satchel.db").display()
        ))
        .await
        .unwrap();
    (temp, pool)
}

#[tokio::test]
async fn restore_holds_folder_deletes() {
    let (_temp, pool) = restored_profile().await;
    let job = SyncQueue::new().claim_next(&pool).await.unwrap();
    assert_eq!(job.map(|row| row.id), None);
}

#[tokio::test]
async fn restore_holds_webhook_deliveries() {
    let (_temp, pool) = restored_profile().await;
    let repo = WebhookRepository::new(&pool);
    let deliveries = repo.load_due().await.unwrap();
    for row in deliveries {
        let job = repo.claim(&row.id).await.unwrap();
        assert_eq!(job.map(|row| row.id), None);
    }
}

#[tokio::test]
async fn restore_holds_recurring_sweeps_until_their_rules_are_saved_again() {
    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("source.db");
    let pool = database(&format!("sqlite://{}?mode=rwc", source.display()), "imap").await;
    sqlx::raw_sql(
        "INSERT INTO folders (id,account_id,name,full_path,folder_type,remote_id,created_at,updated_at)
         VALUES ('news','acc','News','News','custom','News','','');
         INSERT INTO threads (id,account_id,last_message_date,workflow_state,created_at,updated_at)
         VALUES ('t','acc','2020-01-01','inbox','','');
         INSERT INTO messages (id,account_id,folder_id,thread_id,from_address,to_addresses,date,
                               remote_id,remote_uidvalidity,created_at,updated_at)
         VALUES ('m','acc','INBOX','t','sender@example.org','[]','2020-01-01','41',7,'','');",
    )
    .execute(&pool)
    .await
    .unwrap();
    let repo = SenderSweepRepository::new(&pool);
    let input = SweepRuleUpsert {
        account_id: "acc".into(),
        sender_email: "sender@example.org".into(),
        action: SweepAction::Move,
        older_than_days: None,
        keep_latest: false,
        target_folder_id: Some("news".into()),
    };
    let rule = repo.upsert_rule(input.clone()).await.unwrap();
    let archive_rule = repo
        .upsert_rule(SweepRuleUpsert {
            sender_email: "archive@example.org".into(),
            action: SweepAction::Archive,
            older_than_days: Some(10),
            target_folder_id: None,
            ..input.clone()
        })
        .await
        .unwrap();
    let queue = SyncQueue::new();
    let now = Utc::now();
    let first = run_sweep_rule(&pool, &queue, &rule, now, 10).await.unwrap();
    assert_eq!(first.swept, ["t"]);
    assert_eq!(pending_sweep_folder(&pool).await.as_deref(), Some("news"));
    let original = repo.get_rule(&rule.id).await.unwrap();
    pool.close().await;

    let profile = temp.path().join("restored");
    backup::stage_restore(&profile, &source, &[], None)
        .await
        .unwrap();
    assert!(backup::apply_pending_restore(&profile, None).await.unwrap());
    let restored = SqlitePoolOptions::new()
        .connect(&format!(
            "sqlite://{}",
            profile.join("satchel.db").display()
        ))
        .await
        .unwrap();
    let repo = SenderSweepRepository::new(&restored);
    let held = repo.get_rule(&rule.id).await.unwrap();
    assert_eq!(held.held_after_restore, Some(true));
    assert_eq!(held.target_folder_id, original.target_folder_id);
    assert_eq!(held.last_run_at, original.last_run_at);
    assert_eq!(held.last_swept_count, original.last_swept_count);
    assert_eq!(held.updated_at, original.updated_at);
    assert_eq!(
        repo.get_rule(&archive_rule.id)
            .await
            .unwrap()
            .held_after_restore,
        Some(true)
    );
    assert_eq!(pending_sweep_folder(&restored).await, None);

    let later = now + Duration::days(1);
    assert!(run_sweep_rules(&restored, &queue, later, 10)
        .await
        .unwrap()
        .is_empty());
    let gate = SweepGate::default();
    assert!(gate
        .run_rule_now(&restored, &queue, &held.id, later)
        .await
        .unwrap()
        .swept
        .is_empty());
    assert!(run_sweep_rule(&restored, &queue, &original, later, 10)
        .await
        .unwrap()
        .swept
        .is_empty());
    assert_eq!(repo.get_rule(&held.id).await.unwrap(), held);
    assert_eq!(pending_sweep_folder(&restored).await, None);
    assert!(queue.claim_next(&restored).await.unwrap().is_none());
    assert!(repo
        .upsert_rule(SweepRuleUpsert {
            target_folder_id: Some("missing".into()),
            ..input.clone()
        })
        .await
        .is_err());
    assert_eq!(
        repo.get_rule(&held.id).await.unwrap().held_after_restore,
        Some(true)
    );

    let fresh = repo
        .upsert_rule(SweepRuleUpsert {
            sender_email: "fresh@example.org".into(),
            ..input.clone()
        })
        .await
        .unwrap();
    assert_eq!(fresh.held_after_restore, None);
    let active = run_sweep_rules(&restored, &queue, later, 10).await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].rule_id, fresh.id);

    let saved = repo.upsert_rule(input).await.unwrap();
    assert_eq!(saved.id, held.id);
    assert_eq!(saved.held_after_restore, None);
    assert_eq!(
        repo.get_rule(&archive_rule.id)
            .await
            .unwrap()
            .held_after_restore,
        Some(true)
    );
    let reviewed = gate
        .run_rule_now(&restored, &queue, &saved.id, later)
        .await
        .unwrap();
    assert_eq!(reviewed.swept, ["t"]);
    assert_eq!(
        pending_sweep_folder(&restored).await.as_deref(),
        Some("news")
    );
    assert!(queue.claim_next(&restored).await.unwrap().is_some());
}

async fn pending_sweep_folder(pool: &SqlitePool) -> Option<String> {
    sqlx::query_scalar("SELECT pending_folder_id FROM messages WHERE id = 'm'")
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn inbox() -> (SqlitePool, WorkflowMarker) {
    let pool = database("sqlite::memory:", "imap").await;
    sqlx::raw_sql("INSERT INTO threads (id,account_id,subject,last_message_date,workflow_state,board_column,created_at,updated_at)
                    VALUES ('t','acc','Subject','','inbox','inbox','','');
                    INSERT INTO messages (id,account_id,folder_id,thread_id,from_address,to_addresses,date,remote_id,created_at,updated_at)
                    VALUES ('m1','acc','INBOX','t','sender@example.org','[]','','41','','');").execute(&pool).await.unwrap();
    let wake = Utc::now() + Duration::days(7);
    let marker = WorkflowMarker::Snoozed(Snooze {
        wake: Some(wake),
        generation: 1,
    });
    sqlx::query("UPDATE threads SET workflow_state='snoozed',snooze_until=?")
        .bind(wake.to_rfc3339())
        .execute(&pool)
        .await
        .unwrap();
    mark_snapshot_baseline(&pool, "acc").await.unwrap();
    (pool, marker)
}

#[tokio::test]
async fn retry_does_not_restore_a_withdrawn_snooze() {
    let (pool, marker) = inbox().await;
    let q = SyncQueue::new();
    let mut tx = pool.begin().await.unwrap();
    enqueue_workflow_marker_in_transaction(&mut tx, &q, "t", &marker, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    sqlx::query("UPDATE sync_queue SET status='failed'")
        .execute(&pool)
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("UPDATE threads SET workflow_state='inbox',snooze_until=NULL")
        .execute(&mut *tx)
        .await
        .unwrap();
    enqueue_workflow_marker_in_transaction(&mut tx, &q, "t", &WorkflowMarker::None, None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    q.requeue_failed_remote_mutations(&pool).await.unwrap();
    if let Some(job) = q.claim_next(&pool).await.unwrap() {
        assert_ne!(job.payload["marker"], serde_json::to_value(marker).unwrap());
    }
}

#[tokio::test]
async fn snapshot_observes_wake_before_the_first_read_after_store() {
    let (pool, marker) = inbox().await;
    let mut tx = pool.begin().await.unwrap();
    enqueue_workflow_marker_in_transaction(&mut tx, &SyncQueue::new(), "t", &marker, None)
        .await
        .unwrap();
    let payload: String = sqlx::query_scalar("DELETE FROM sync_queue RETURNING payload")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let payload: serde_json::Value = serde_json::from_str(&payload).unwrap();
    let targets: Vec<MarkedThread> = serde_json::from_value(payload["threads"].clone()).unwrap();
    apply_marker_report(
        &pool,
        "acc",
        &targets,
        &marker,
        &WorkflowMarkerReport {
            targets: vec![WorkflowMarkerWrite::Applied],
            refused_in_inbox: false,
            applied_in_inbox: true,
        },
    )
    .await
    .unwrap();
    let states = [RemoteMessageState {
        remote_id: "41".into(),
        is_read: Some(false),
        is_starred: Some(false),
        workflow_marker: Some(WorkflowMarker::None),
    }];
    let changes = reconcile_imap_folder_snapshot(&pool, "acc", "INBOX", "INBOX", &states, Some(7))
        .await
        .unwrap();
    reconcile_remote_workflow_markers(&pool, &changes.marker_threads)
        .await
        .unwrap();
    let state: String = sqlx::query_scalar("SELECT workflow_state FROM threads")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "inbox");
}

#[tokio::test]
async fn a_sweep_never_purges_a_thread_trashed_between_batches() {
    let pool = database("sqlite::memory:", "pop3").await;
    // Simulate a change to the final target during the first batch. All 201
    // dates match, so the final target in descending id order is t001.
    sqlx::raw_sql("INSERT INTO folders (id,account_id,name,full_path,folder_type,remote_id,created_at,updated_at)
                    VALUES ('trash','acc','Trash','Trash','trash','Trash','','');
                    WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<201)
                    INSERT INTO threads (id,account_id,subject,last_message_date,workflow_state,board_column,created_at,updated_at)
                    SELECT printf('t%03d',i),'acc','Subject','2020-01-01T00:00:00Z','inbox','inbox','','' FROM n;
                    INSERT INTO messages (id,account_id,folder_id,thread_id,from_address,to_addresses,date,created_at,updated_at)
                    SELECT 'm'||id,'acc','INBOX',id,'sender@example.org','[]','2020-01-01T00:00:00Z','','' FROM threads;
                    CREATE TRIGGER move_last AFTER UPDATE OF folder_id ON messages WHEN NEW.thread_id='t201'
                    BEGIN
                        UPDATE messages SET folder_id='trash' WHERE thread_id='t001';
                        UPDATE threads SET workflow_state='done' WHERE id='t001';
                    END;").execute(&pool).await.unwrap();
    let rule = SenderSweepRepository::new(&pool)
        .upsert_rule(SweepRuleUpsert {
            account_id: "acc".into(),
            sender_email: "sender@example.org".into(),
            action: SweepAction::Trash,
            older_than_days: Some(1),
            keep_latest: false,
            target_folder_id: None,
        })
        .await
        .unwrap();
    run_sweep_rule(&pool, &SyncQueue::new(), &rule, Utc::now(), 201)
        .await
        .unwrap();
    let remaining: Vec<String> =
        sqlx::query_scalar("SELECT folder_id FROM messages WHERE thread_id='t001'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, ["trash"]);
}
