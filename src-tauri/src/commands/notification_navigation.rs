//! Retain a notification click until the main frontend has installed its listener.

use std::sync::Mutex;

use serde::Serialize;
use sqlx::SqlitePool;
use tauri::Emitter;

use crate::commands::error::{CommandError, CommandResult};

/// What a click on a banner asks the main window to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/notification_navigation/")
)]
#[serde(rename_all = "snake_case")]
pub enum NotificationAction {
    /// Show the thread.
    Open,
    /// Open the reply composer for `message_id`.
    Reply,
    /// Show the chat conversation (its own composer).
    Chat,
    /// Open the calendar event `thread_id` names (a calendar reminder click).
    Calendar,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/notification_navigation/")
)]
pub struct NotificationTarget {
    pub thread_id: String,
    /// The verified message a `reply` answers.
    pub message_id: Option<String>,
    pub action: NotificationAction,
}

impl NotificationTarget {
    pub fn open(thread_id: String) -> Self {
        Self {
            thread_id,
            message_id: None,
            action: NotificationAction::Open,
        }
    }
}

#[derive(Default)]
struct PendingNavigation {
    ready: bool,
    target: Option<NotificationTarget>,
}

impl PendingNavigation {
    fn publish(&mut self, target: NotificationTarget) -> Option<NotificationTarget> {
        if self.ready {
            Some(target)
        } else {
            self.target = Some(target);
            None
        }
    }

    fn take(&mut self) -> Option<NotificationTarget> {
        self.ready = true;
        self.target.take()
    }
}

static NAVIGATION: Mutex<PendingNavigation> = Mutex::new(PendingNavigation {
    ready: false,
    target: None,
});

pub fn focus_thread(app: &tauri::AppHandle, thread_id: String) {
    focus_target(app, NotificationTarget::open(thread_id));
}

/// Live while the frontend listens, retained for its first pull otherwise.
pub fn focus_target(app: &tauri::AppHandle, target: NotificationTarget) {
    let live = NAVIGATION
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .publish(target);
    if let Some(target) = live {
        let _ = app.emit("mail:focus-thread", target);
    }
}

/// A calendar reminder click rides the same pending slot: `thread_id` holds the
/// event (or invitation) id and `message_id` the occurrence's displayed start.
pub fn focus_calendar_event(app: &tauri::AppHandle, event_id: String, starts_at: Option<String>) {
    focus_target(
        app,
        NotificationTarget {
            thread_id: event_id,
            message_id: starts_at,
            action: NotificationAction::Calendar,
        },
    );
}

/// Where a mobile Reply tap goes.
#[tauri::command]
pub async fn notification_reply_target(
    pool: tauri::State<'_, SqlitePool>,
    thread_id: String,
    message_id: Option<String>,
    chat: bool,
    text: String,
) -> CommandResult<NotificationTarget> {
    mobile_reply_target(pool.inner(), &thread_id, message_id.as_deref(), chat, &text)
        .await
        .map_err(CommandError::unexpected)
}

/// A chat's Reply, by the banner or by the thread, never reaches the mail
/// composer; text typed into the notification is kept for the chat.
pub(crate) async fn mobile_reply_target(
    pool: &SqlitePool,
    thread_id: &str,
    message_id: Option<&str>,
    chat: bool,
    text: &str,
) -> Result<NotificationTarget, String> {
    let failed = |error: sqlx::Error| format!("notification reply target: {error}");
    let mut conn = pool.acquire().await.map_err(failed)?;
    let chat = chat
        || satchel_core::db::chats::holds_chat(&mut conn, thread_id)
            .await
            .map_err(failed)?;
    if !chat {
        let verified: Option<String> =
            sqlx::query_scalar("SELECT id FROM messages WHERE id = ? AND thread_id = ?")
                .bind(message_id)
                .bind(thread_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(failed)?;
        return Ok(NotificationTarget {
            thread_id: thread_id.into(),
            message_id: verified,
            action: NotificationAction::Reply,
        });
    }
    let text = text.trim();
    // An unacknowledged response is delivered again: keep the text once.
    let kept: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chat_reply_drafts WHERE thread_id = ? AND body = ?)",
    )
    .bind(thread_id)
    .bind(text)
    .fetch_one(&mut *conn)
    .await
    .map_err(failed)?;
    if !text.is_empty() && !kept {
        let account_id: String = sqlx::query_scalar("SELECT account_id FROM threads WHERE id = ?")
            .bind(thread_id)
            .fetch_one(&mut *conn)
            .await
            .map_err(failed)?;
        satchel_core::db::chats::keep_reply_draft(
            &mut conn,
            &uuid::Uuid::new_v4().to_string(),
            &account_id,
            thread_id,
            "",
            text,
        )
        .await
        .map_err(failed)?;
    }
    Ok(NotificationTarget {
        thread_id: thread_id.into(),
        message_id: None,
        action: NotificationAction::Chat,
    })
}

/// Consume a cold-start click and switch subsequent clicks to the live event feed.
#[tauri::command]
pub fn take_pending_notification_thread() -> Option<NotificationTarget> {
    NAVIGATION
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(thread: &str, message: &str) -> NotificationTarget {
        NotificationTarget {
            thread_id: thread.into(),
            message_id: Some(message.into()),
            action: NotificationAction::Reply,
        }
    }

    #[test]
    fn cold_start_click_is_taken_once_then_clicks_go_live() {
        let mut navigation = PendingNavigation::default();
        let launch = NotificationTarget::open("launch".into());
        assert_eq!(navigation.publish(launch.clone()), None);
        assert_eq!(navigation.take(), Some(launch));
        assert_eq!(navigation.take(), None);
        let live = NotificationTarget::open("live".into());
        assert_eq!(navigation.publish(live.clone()), Some(live));
        assert_eq!(navigation.take(), None);
    }

    #[test]
    fn a_calendar_click_before_readiness_keeps_its_action() {
        let mut navigation = PendingNavigation::default();
        navigation.publish(NotificationTarget {
            thread_id: "ev#occ:2026-12-08T10:00:00Z".into(),
            message_id: None,
            action: NotificationAction::Calendar,
        });
        assert_eq!(
            navigation.take().unwrap().action,
            NotificationAction::Calendar
        );
    }

    #[test]
    fn latest_click_before_readiness_wins() {
        let mut navigation = PendingNavigation::default();
        navigation.publish(NotificationTarget::open("first".into()));
        navigation.publish(NotificationTarget::open("second".into()));
        assert_eq!(navigation.take().unwrap().thread_id, "second");
    }

    /// A cold-start Reply keeps its action and message through the pull.
    #[test]
    fn a_cold_start_reply_keeps_its_message_and_action() {
        let mut navigation = PendingNavigation::default();
        navigation.publish(reply("t", "m-7"));
        let taken = navigation.take().unwrap();
        assert_eq!(taken.action, NotificationAction::Reply);
        assert_eq!(taken.message_id.as_deref(), Some("m-7"));
        let json = serde_json::to_value(&taken).unwrap();
        assert_eq!(json["action"], "reply");
        assert_eq!(json["message_id"], "m-7");
    }
}
