//! What the window needs for event reminders: whether the system lets them
//! through, the way to its settings, and the word that a toast was shown.

use satchel_core::calendar::due::{self, DeliveryState};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::commands::error::{CommandError, CommandResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/calendar_reminders/")
)]
#[serde(rename_all = "snake_case")]
pub enum NotificationPermission {
    Granted,
    Denied,
    /// Never asked; the app can still show the system's question (iOS).
    Prompt,
    /// This platform does not tell (Linux, Windows, unbundled macOS builds).
    Unknown,
}

impl NotificationPermission {
    /// Whether it is worth handing a notification to the system.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub fn allows(self) -> bool {
        matches!(self, Self::Granted | Self::Unknown)
    }
}

pub async fn permission(app: &tauri::AppHandle) -> NotificationPermission {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        crate::commands::mobile_notifications::notification_permission(app)
            .await
            .unwrap_or(NotificationPermission::Unknown)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        match crate::utils::mac_notify::notifications_allowed().await {
            Some(true) => NotificationPermission::Granted,
            Some(false) => NotificationPermission::Denied,
            None => NotificationPermission::Unknown,
        }
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "macos")))]
    {
        let _ = app;
        NotificationPermission::Unknown
    }
}

#[tauri::command]
pub async fn notification_permission_status(
    app: tauri::AppHandle,
) -> CommandResult<NotificationPermission> {
    Ok(permission(&app).await)
}

/// Open the system's notification settings for Satchel.
#[tauri::command]
pub async fn open_notification_settings(app: tauri::AppHandle) -> CommandResult<()> {
    let failed = || CommandError::new("backend.errors.notificationSettingsUnavailable");
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        crate::commands::mobile_notifications::open_notification_settings(&app)
            .await
            .map_err(|error| {
                tracing::warn!(%error, "could not open notification settings");
                failed()
            })
    }
    #[cfg(target_os = "macos")]
    {
        use tauri_plugin_opener::OpenerExt;
        let url = format!(
            "x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={}",
            app.config().identifier
        );
        app.opener().open_url(url, None::<&str>).map_err(|error| {
            tracing::warn!(%error, "could not open notification settings");
            failed()
        })
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "macos")))]
    {
        let _ = app;
        Err(failed())
    }
}

/// One reminder of a `calendar:reminder` event, as the window echoes it back.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/calendar_reminders/")
)]
pub struct ShownReminder {
    pub log_id: String,
    pub occurrence_at: String,
    pub minutes: i64,
}

/// The window showed a reminder the system refused; stop offering it.
#[tauri::command]
pub async fn confirm_calendar_reminder_shown(
    pool: tauri::State<'_, SqlitePool>,
    reminders: Vec<ShownReminder>,
) -> CommandResult<()> {
    for reminder in reminders {
        due::confirm(
            pool.inner(),
            &reminder.log_id,
            &reminder.occurrence_at,
            reminder.minutes,
            chrono::Utc::now(),
            DeliveryState::InApp,
        )
        .await?;
    }
    Ok(())
}
