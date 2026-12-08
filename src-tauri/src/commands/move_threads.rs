use serde::Deserialize;
use sqlx::SqlitePool;

use satchel_core::mail_actions::TrashReceipt;

use crate::commands::error::CommandResult;
use crate::AppState;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/move_threads/", optional_fields = nullable))]
pub struct MoveThreadsInput {
    pub thread_ids: Vec<String>,
    pub target_folder_id: String,
}

/// Queue a durable move without changing confirmed provider identities.
///
/// Moving mail out of Spam into a folder that is not Trash tells the spam
/// filter that mail was wanted. The receipt carries the Undo token; a move a
/// later batch stopped returns what it moved and what it left, and only an
/// error means nothing moved.
#[tauri::command]
pub async fn move_threads_to_folder(
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, AppState>,
    input: MoveThreadsInput,
) -> CommandResult<TrashReceipt> {
    move_threads_to_folder_inner(pool.inner(), state.inner(), input).await
}

pub(crate) async fn move_threads_to_folder_inner(
    pool: &SqlitePool,
    state: &AppState,
    input: MoveThreadsInput,
) -> CommandResult<TrashReceipt> {
    let mut rescued = rescued_from_spam(pool, &input).await;
    let receipt = satchel_core::mail_actions::move_threads_to_folder_with_undo(
        pool,
        &state.queue,
        &input.thread_ids,
        &input.target_folder_id,
    )
    .await?;
    if let Some(stopped) = &receipt.stopped_early {
        rescued.retain(|id| stopped.applied.contains(id));
    }
    if !rescued.is_empty() {
        // One example per sender and thread, like every other training path.
        if let Err(error) = satchel_core::spam::train_threads(
            pool,
            &rescued,
            satchel_core::spam::Label::Ham,
            satchel_core::spam::Signal::Explicit,
            // Under the receipt, so Undo unlearns it.
            receipt.undo_token.as_deref(),
        )
        .await
        {
            tracing::warn!(%error, "spam filter training failed after a move out of Spam");
        }
    }
    Ok(receipt)
}

/// The threads this move takes mail out of Spam for, if its target is a
/// folder where wanted mail lives.
async fn rescued_from_spam(pool: &SqlitePool, input: &MoveThreadsInput) -> Vec<String> {
    let target: Option<String> =
        sqlx::query_scalar("SELECT LOWER(COALESCE(folder_type, '')) FROM folders WHERE id = ?")
            .bind(&input.target_folder_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    if target
        .as_deref()
        .is_none_or(|kind| matches!(kind, "spam" | "trash"))
    {
        return Vec::new();
    }
    let mut rescued = Vec::new();
    for thread_id in &input.thread_ids {
        let in_spam =
            satchel_core::spam::spam_folder_messages(pool, std::slice::from_ref(thread_id))
                .await
                .map(|messages| !messages.is_empty())
                .unwrap_or(false);
        if in_spam && !rescued.contains(thread_id) {
            rescued.push(thread_id.clone());
        }
    }
    rescued
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    /// A thread of three messages from one sender and one from another,
    /// moved out of Spam: two examples, not four.
    #[tokio::test]
    async fn moving_out_of_spam_trains_one_example_per_sender() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@example.test', 'pop3', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (id, kind) in [("spam", "spam"), ("work", "custom")] {
            sqlx::query(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'acc', ?, ?, ?, ?, '', '')",
            )
            .bind(id)
            .bind(id)
            .bind(id)
            .bind(kind)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at)
             VALUES ('thread', 'acc', 'Order', '', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (id, from) in [
            ("m1", "shop@store.example"),
            ("m2", "shop@store.example"),
            ("m3", "shop@store.example"),
            ("m4", "help@store.example"),
        ] {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, subject, body_text, date, created_at, updated_at)
                 VALUES (?, 'acc', 'spam', 'thread', ?, '[]', 'Your order', 'Your order has shipped', ?, '', '')",
            )
            .bind(id)
            .bind(from)
            .bind(format!("2026-01-0{}", &id[1..]))
            .execute(&pool)
            .await
            .unwrap();
        }

        move_threads_to_folder_inner(
            &pool,
            &AppState::default(),
            MoveThreadsInput {
                thread_ids: vec!["thread".into()],
                target_folder_id: "work".into(),
            },
        )
        .await
        .expect("move");

        let status = satchel_core::spam::status(&pool).await.unwrap();
        assert_eq!((status.spam_messages, status.ham_messages), (0, 2));
    }

    /// Three threads out of Spam, one per batch; the third batch fails. The
    /// command returns what moved and what stayed instead of an error, and
    /// the filter learns only from what moved.
    #[tokio::test]
    async fn a_move_a_later_batch_stops_returns_what_moved_and_trains_on_that() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@example.test', 'pop3', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (id, kind) in [("spam", "spam"), ("work", "custom")] {
            sqlx::query(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'acc', ?, ?, ?, ?, '', '')",
            )
            .bind(id)
            .bind(id)
            .bind(id)
            .bind(kind)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        for n in 1..=3 {
            sqlx::query(
                "INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at)
                 VALUES (?, 'acc', 'Order', '', '', '')",
            )
            .bind(format!("t{n}"))
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, subject, body_text, date, created_at, updated_at)
                 VALUES (?, 'acc', 'spam', ?, ?, '[]', 'Your order', 'Your order has shipped', '2026-01-01', '', '')",
            )
            .bind(format!("m{n}"))
            .bind(format!("t{n}"))
            .bind(format!("shop{n}@store.example"))
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "CREATE TRIGGER stop_bulk_move BEFORE UPDATE ON messages WHEN new.thread_id = 't3'
             BEGIN SELECT RAISE(ABORT, 'database is locked'); END",
        )
        .execute(&pool)
        .await
        .unwrap();

        let stamps_before: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, workflow_state, workflow_changed_at FROM threads ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        satchel_core::mail_actions::set_move_batch_threads_for_tests(Some(1));
        let stopped = move_threads_to_folder_inner(
            &pool,
            &AppState::default(),
            MoveThreadsInput {
                thread_ids: vec!["t1".into(), "t2".into(), "t3".into()],
                target_folder_id: "work".into(),
            },
        )
        .await;
        satchel_core::mail_actions::set_move_batch_threads_for_tests(None);

        let receipt = stopped.expect("the first batches committed");
        assert!(
            receipt.undo_token.is_some(),
            "the batches that ran can be undone"
        );
        let stopped = receipt.stopped_early.expect("stopped early");
        assert_eq!(stopped.applied, ["t1", "t2"]);
        assert_eq!(stopped.remaining, ["t3"]);
        assert_eq!(stopped.reason_key, "backend.errors.mailMoveInterrupted");
        let folders: Vec<String> = sqlx::query_scalar("SELECT folder_id FROM messages ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(folders, ["work", "work", "spam"]);
        let status = satchel_core::spam::status(&pool).await.unwrap();
        assert_eq!(status.ham_messages, 2, "one example per moved thread");

        // Redeeming the receipt of the partial move files the applied threads
        // back and touches no workflow stamp.
        satchel_core::mail_actions::undo::undo_trash(
            &pool,
            &AppState::default().queue,
            receipt.undo_token.as_deref().unwrap(),
        )
        .await
        .expect("undo of the applied part");
        let folders: Vec<String> = sqlx::query_scalar("SELECT folder_id FROM messages ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(folders, ["spam", "spam", "spam"]);
        let stamps_after: Vec<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, workflow_state, workflow_changed_at FROM threads ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(stamps_after, stamps_before);
    }

    /// A move into a folder hands back an Undo receipt. Undo files the mail
    /// where it was, leaves the thread's workflow state alone and unlearns the
    /// training the rescue gave the spam filter.
    #[tokio::test]
    async fn undo_of_a_folder_move_restores_the_mail_and_unlearns_the_rescue() {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("pool");
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .expect("migrations");
        sqlx::query(
            "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
             VALUES ('acc', 'Me', 'me@example.test', 'pop3', '{}', '', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        for (id, kind) in [("spam", "spam"), ("work", "custom")] {
            sqlx::query(
                "INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at)
                 VALUES (?, 'acc', ?, ?, ?, ?, '', '')",
            )
            .bind(id)
            .bind(id)
            .bind(id)
            .bind(kind)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO threads (id, account_id, subject, last_message_date, workflow_state, board_column, workflow_changed_at, created_at, updated_at)
             VALUES ('thread', 'acc', 'Order', '', 'todo', 'todo', '2026-01-01T00:00:00Z', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses, subject, body_text, date, created_at, updated_at)
             VALUES ('m1', 'acc', 'spam', 'thread', 'shop@store.example', '[]', 'Your order', 'Your order has shipped', '2026-01-01', '', '')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let state = AppState::default();
        let receipt = move_threads_to_folder_inner(
            &pool,
            &state,
            MoveThreadsInput {
                thread_ids: vec!["thread".into()],
                target_folder_id: "work".into(),
            },
        )
        .await
        .expect("move");
        let token = receipt.undo_token.expect("a receipt to undo with");
        assert_eq!(receipt.undo_thread_ids, ["thread"]);
        assert_eq!(
            satchel_core::spam::status(&pool)
                .await
                .unwrap()
                .ham_messages,
            1
        );

        satchel_core::mail_actions::undo::undo_trash(&pool, &state.queue, &token)
            .await
            .expect("undo");

        let folder: String = sqlx::query_scalar("SELECT folder_id FROM messages WHERE id = 'm1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(folder, "spam");
        let workflow: String =
            sqlx::query_scalar("SELECT workflow_state FROM threads WHERE id = 'thread'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(workflow, "todo");
        assert_eq!(
            satchel_core::spam::status(&pool)
                .await
                .unwrap()
                .ham_messages,
            0
        );
    }
}
