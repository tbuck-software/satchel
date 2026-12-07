//! Quick reply typed into a mail notification (macOS `UNTextInputNotificationAction`).
//!
//! The reply goes through `send_message_inner` in composer mode, so it is
//! queued in the outbox with the undo-send window like any other send. It is
//! never sent directly.

// Only the macOS notification delegate calls into this; other targets build it for tests.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use sqlx::SqlitePool;
use tauri::AppHandle;

use crate::commands::messages::{
    parse_address_json, send_message_inner, OutgoingMessageInput, SendMode,
};

/// The longest reply the notification accepts. The field is for a line or two.
const MAX_REPLY_CHARS: usize = 4000;

/// What a reply needs from the message it answers.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReplyTarget {
    pub account_id: String,
    pub thread_id: String,
    pub subject: String,
    pub to: String,
}

/// `Re: ` unless the subject already carries a reply prefix.
pub(crate) fn reply_subject(subject: &str) -> String {
    let trimmed = subject.trim();
    let has_prefix = trimmed.split_once(':').is_some_and(|(label, _)| {
        crate::email::subject::REPLY_PREFIXES.contains(&label.trim().to_lowercase().as_str())
    });
    match (has_prefix, trimmed.is_empty()) {
        (true, _) => trimmed.to_string(),
        (false, true) => "Re:".to_string(),
        (false, false) => format!("Re: {trimmed}"),
    }
}

pub(crate) async fn load_reply_target(
    pool: &SqlitePool,
    message_id: &str,
) -> Result<ReplyTarget, String> {
    let row = sqlx::query_as::<_, (String, String, Option<String>, String, Option<String>)>(
        "SELECT account_id, thread_id, subject, from_address, reply_to
         FROM messages WHERE id = ? LIMIT 1",
    )
    .bind(message_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| format!("load reply target: {error}"))?
    .ok_or_else(|| "reply target message is gone".to_string())?;
    let (account_id, thread_id, subject, from_address, reply_to) = row;
    let to = parse_address_json(reply_to)
        .into_iter()
        .next()
        .filter(|address| !address.trim().is_empty())
        .unwrap_or_else(|| from_address.trim().to_string());
    if to.is_empty() {
        return Err("reply target has no address".into());
    }
    Ok(ReplyTarget {
        account_id,
        thread_id,
        subject: reply_subject(&subject.unwrap_or_default()),
        to,
    })
}

/// Queue `text` as a plain-text reply to `message_id`. Returns the thread id.
pub(crate) async fn queue_reply(
    app: &AppHandle,
    pool: &SqlitePool,
    state: &crate::AppState,
    message_id: &str,
    text: &str,
) -> Result<String, String> {
    let body: String = text.trim().chars().take(MAX_REPLY_CHARS).collect();
    if body.is_empty() {
        return Err("reply is empty".into());
    }
    let target = load_reply_target(pool, message_id).await?;
    let input = OutgoingMessageInput {
        to: vec![target.to],
        subject: target.subject,
        body,
        thread_id: Some(target.thread_id.clone()),
        reply_to_message_id: Some(message_id.to_string()),
        ..Default::default()
    };
    send_message_inner(
        app.clone(),
        state,
        pool,
        target.account_id,
        input,
        SendMode::Composer,
        None,
    )
    .await
    .map_err(|error| error.encoded())?;
    Ok(target.thread_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subject_gets_one_reply_prefix() {
        assert_eq!(reply_subject("Lunch"), "Re: Lunch");
        assert_eq!(reply_subject("  Lunch "), "Re: Lunch");
        assert_eq!(reply_subject("Re: Lunch"), "Re: Lunch");
        assert_eq!(reply_subject("AW: Mittag"), "AW: Mittag");
        assert_eq!(reply_subject(""), "Re:");
    }

    #[tokio::test]
    async fn target_prefers_reply_to_over_from() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&pool)
            .await
            .unwrap();
        for (id, reply_to) in [("m1", Some("[\"desk@example.test\"]")), ("m2", None)] {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address, to_addresses,
                                       subject, reply_to, date, created_at, updated_at)
                 VALUES (?, 'a', 'f', 't', 'boss@example.test', '[]', 'Lunch', ?,
                         '2026-01-01', '2026-01-01', '2026-01-01')",
            )
            .bind(id)
            .bind(reply_to)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(
            load_reply_target(&pool, "m1").await.unwrap().to,
            "desk@example.test"
        );
        let plain = load_reply_target(&pool, "m2").await.unwrap();
        assert_eq!(
            (plain.to.as_str(), plain.subject.as_str()),
            ("boss@example.test", "Re: Lunch")
        );
        assert!(load_reply_target(&pool, "missing").await.is_err());
    }
}
