use satchel_core::db::messages::MessageReadRepository;
use satchel_core::drafts::{self, DraftError, DraftInput};
use satchel_core::sync::{
    errors::SyncError,
    queue::SyncQueue,
    worker::{settle_action, Outcome},
};
use sqlx::sqlite::SqlitePoolOptions;

#[tokio::test]
async fn discard_entrypoint_projects_only_the_exact_pending_revision() {
    let dir = tempfile::tempdir().unwrap();
    let database = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("satchel.sqlite").display()
    );
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&database)
        .await
        .unwrap();
    sqlx::migrate!("./src/db/migrations")
        .run(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
          VALUES ('a','A','a@example.test','imap','{}','','2026-01-01','2026-01-01');
         INSERT INTO threads (id, account_id, subject, participants, message_count, unread_count, has_attachments, workflow_state, board_column, priority, last_message_date, created_at, updated_at)
          VALUES ('t','a','Subject','[]',2,0,0,'inbox','inbox',0,'2026-01-01','2026-01-01','2026-01-01');"
    ).execute(&pool).await.unwrap();
    let queue = SyncQueue::new();
    let input = |id| {
        serde_json::from_value::<DraftInput>(serde_json::json!({
        "id": id, "account_id": "a", "thread_id": "t", "subject": "Subject", "body": "unsent words"
    })).unwrap()
    };
    for id in ["d1", "d2"] {
        let outgoing = serde_json::from_value(serde_json::json!({
            "draft_id": id, "thread_id": "t", "to": ["you@example.test"], "subject": "Subject", "body": "unsent words"
        })).unwrap();
        let send = drafts::send_queue::build_send_action(
            "a".into(),
            outgoing,
            Some(chrono::Utc::now() + chrono::Duration::days(1)),
        )
        .unwrap();
        drafts::enqueue_send_with_draft(&pool, &queue, &send)
            .await
            .unwrap();
    }
    sqlx::query("UPDATE messages SET remote_draft_id = '<remote@example.test>' WHERE id = 'd1'")
        .execute(&pool)
        .await
        .unwrap();
    let shown = drafts::list(&pool).await.unwrap();
    assert_eq!(shown.len(), 2);
    let discarded = shown.into_iter().find(|draft| draft.id == "d1").unwrap();
    assert!(discarded.scheduled_for.is_some());
    assert!(drafts::discard(&pool, &queue, "d1").await.unwrap());
    let visible = drafts::list(&pool).await.unwrap();
    assert_eq!(
        visible.iter().map(|d| d.id.as_str()).collect::<Vec<_>>(),
        ["d2"]
    );
    assert!(drafts::snapshot_for_discard(&pool, "d1")
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        MessageReadRepository::new(&pool)
            .list_messages_preview("t")
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(matches!(
        drafts::save(&pool, &queue, &input("d1")).await,
        Err(DraftError::GoneElsewhere)
    ));
    let action = queue.claim_next(&pool).await.unwrap().unwrap();
    assert_eq!(
        action.payload["discard_revision"].as_i64(),
        Some(discarded.revision)
    );
    assert!(matches!(
        settle_action(
            &pool,
            &queue,
            &action,
            Err(SyncError::Transient("offline".into()))
        )
        .await
        .unwrap(),
        Outcome::Retry { .. }
    ));
    pool.close().await;

    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect(&database)
        .await
        .unwrap();
    let queue = SyncQueue::new();
    assert_eq!(drafts::list(&pool).await.unwrap().len(), 1);
    assert!(queue.claim_next(&pool).await.unwrap().is_none());
    queue.requeue(&pool, &action.id).await.unwrap();
    let retried = queue.claim_next(&pool).await.unwrap().unwrap();
    assert_eq!(retried.id, action.id);
    assert!(matches!(
        settle_action(
            &pool,
            &queue,
            &retried,
            Err(SyncError::Permanent(
                "backend.errors.imapUidExpungeUnsupported".into()
            ))
        )
        .await
        .unwrap(),
        Outcome::Failed { .. }
    ));
    assert_eq!(drafts::list(&pool).await.unwrap().len(), 2);
    let restored = drafts::snapshot_for_discard(&pool, "d1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(restored.body, "unsent words");
    assert!(restored.scheduled_for.is_none());
    assert_eq!(queue.list_mail_outbox(&pool).await.unwrap().len(), 1);
    assert!(drafts::list(&pool)
        .await
        .unwrap()
        .into_iter()
        .find(|draft| draft.id == "d2")
        .unwrap()
        .scheduled_for
        .is_some());
    assert_eq!(
        MessageReadRepository::new(&pool)
            .list_messages_preview("t")
            .await
            .unwrap()
            .len(),
        2
    );
}
