//! Mail notifications on mobile: display, dismissal and tap routing.
//!
//! Nothing here talks to a server. Notifications are produced locally by the
//! in-process sync (Android additionally by `BackgroundMailSyncWorker` on its
//! periodic schedule); this module only hands them to the platform and
//! carries a tap back to the frontend.

use serde::Serialize;

use crate::commands::error::CommandResult;

#[cfg(target_os = "android")]
use tauri::{
    ipc::{Channel, InvokeResponseBody},
    Emitter,
};

#[cfg(any(target_os = "android", target_os = "ios"))]
use tauri::{plugin::PluginHandle, Manager, Runtime};

#[cfg(any(target_os = "android", target_os = "ios"))]
struct NativeMailNotifications<R: Runtime>(PluginHandle<R>);

#[cfg(target_os = "android")]
#[derive(Serialize)]
struct AndroidNavigationEventHandler {
    handler: Channel,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeMailNotification<'a> {
    event_id: &'a str,
    thread_id: &'a str,
    account_id: &'a str,
    account_label: &'a str,
    sender: &'a str,
    subject: &'a str,
    preview: &'a str,
    sound: bool,
    /// Android only (`BannerReply`).
    reply: &'a str,
    reply_target: Option<&'a str>,
    otp_code: Option<&'a str>,
    otp_archive_on_copy: bool,
    /// Android only: the sender's picture as a raster data URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    avatar: Option<&'a str>,
}

#[cfg(target_os = "ios")]
type IosPluginInitializer = unsafe extern "C" fn() -> *const std::ffi::c_void;

#[cfg(target_os = "ios")]
static IOS_PLUGIN_INITIALIZER: std::sync::OnceLock<IosPluginInitializer> =
    std::sync::OnceLock::new();

#[cfg(target_os = "ios")]
unsafe fn initialize_ios_mail_plugin() -> *const std::ffi::c_void {
    // Tauri requires a Rust-ABI wrapper around the C initializer. Its raw
    // pointer return has no swift-rs retain adjustment. PluginManager retains
    // the returned NSObject, just as for the pinned notification plugin.
    IOS_PLUGIN_INITIALIZER
        .get()
        .expect("iOS mail initializer must be resolved before registration")()
}

pub fn init<R: tauri::Runtime>() -> tauri::plugin::TauriPlugin<R> {
    let builder = tauri::plugin::Builder::new("satchel-mail-notifications");
    #[cfg(target_os = "android")]
    let builder = builder.setup(|app, api| {
        let handle =
            api.register_android_plugin("de.tbuck.satchel.background", "MailNotificationPlugin")?;
        let app_handle = app.clone();
        handle.run_mobile_plugin::<()>(
            "setNavigationEventHandler",
            AndroidNavigationEventHandler {
                handler: Channel::new(move |_event: InvokeResponseBody| {
                    let _ = app_handle.emit("mobile:notification-navigation", ());
                    Ok(())
                }),
            },
        )?;
        app.manage(NativeMailNotifications(handle));
        Ok(())
    });
    #[cfg(target_os = "ios")]
    let builder = builder.setup(|app, api| {
        // lib.rs registers this plugin after tauri-plugin-notification. Native
        // registration is synchronous, so its delegate is installed before ours.
        // build.rs links this Swift initializer into libapp.a, and main.mm's
        // hook table carries it into the final executable. Rust's cdylib link
        // never loads it, so resolve it at setup rather than linking against it.
        let initialize = unsafe {
            ios_native_symbol::<IosPluginInitializer>(c"init_plugin_satchel_mail_notifications")
        }
        .map_err(std::io::Error::other)?;
        let _ = IOS_PLUGIN_INITIALIZER.set(initialize);
        let handle = api.register_ios_plugin(initialize_ios_mail_plugin)?;
        app.manage(NativeMailNotifications(handle));
        Ok(())
    });
    builder.build()
}

/// Hand one mail to the native mobile plugin and return its answer verbatim.
///
/// The plugin resolves for a notification it dropped too — `{"shown": false,
/// "reason": …}` — so the answer has to reach the caller. Only a failed
/// handover rejects. [`crate::commands::notifications::mobile_delivery_outcome`]
/// turns the answer into the outcome the notification outbox records.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub async fn show_mobile_mail_notification(
    app: &tauri::AppHandle,
    event_id: &str,
    account_id: &str,
    account_label: &str,
    sender: &str,
    subject: &str,
    preview: &str,
    thread_id: &str,
    sound: bool,
    reply: &str,
    reply_target: Option<&str>,
    otp_code: Option<&str>,
    otp_archive_on_copy: bool,
    avatar: Option<&str>,
) -> Result<serde_json::Value, String> {
    let input = NativeMailNotification {
        event_id,
        thread_id,
        account_id,
        account_label,
        sender,
        subject,
        preview,
        sound,
        reply,
        reply_target,
        otp_code,
        otp_archive_on_copy,
        avatar,
    };
    app.state::<NativeMailNotifications<tauri::Wry>>()
        .0
        .run_mobile_plugin_async::<serde_json::Value>("showMailNotification", &input)
        .await
        .map_err(|error| format!("Unable to show mail notification: {error}"))
}

/// One calendar reminder for the native side; `fire_at_ms` only when scheduled.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct NativeCalendarReminder {
    id: String,
    title: String,
    body: String,
    event_id: String,
    starts_at: String,
    fire_at_ms: Option<i64>,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
impl NativeCalendarReminder {
    fn new(
        reminder: &crate::commands::notifications::ReminderNotification,
        fire_at_ms: Option<i64>,
    ) -> Self {
        Self {
            id: reminder.id.clone(),
            title: reminder.title.clone(),
            body: reminder.body.clone(),
            event_id: reminder.event_id.clone(),
            starts_at: reminder.starts_at.clone(),
            fire_at_ms,
        }
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
async fn call_native<T: serde::de::DeserializeOwned + Send + 'static>(
    app: &tauri::AppHandle,
    command: &str,
    payload: impl Serialize,
) -> Result<T, String> {
    app.state::<NativeMailNotifications<tauri::Wry>>()
        .0
        .run_mobile_plugin_async::<T>(command, payload)
        .await
        .map_err(|error| format!("{command} failed: {error}"))
}

/// Post one reminder now; answers like `showMailNotification`.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub async fn show_calendar_reminder(
    app: &tauri::AppHandle,
    reminder: &crate::commands::notifications::ReminderNotification,
) -> Result<serde_json::Value, String> {
    call_native(
        app,
        "showCalendarReminder",
        NativeCalendarReminder::new(reminder, None),
    )
    .await
}

/// Schedule these, leave the late ones named in `keep` and drop the rest.
/// Answers with the ids the system holds or has shown, and those it fired
/// but could not show.
#[cfg(any(target_os = "android", target_os = "ios"))]
pub async fn schedule_calendar_reminders(
    app: &tauri::AppHandle,
    reminders: &[(crate::commands::notifications::ReminderNotification, i64)],
    keep: &[String],
) -> Result<satchel_core::calendar::schedule::Held, String> {
    #[derive(Serialize)]
    struct Plan<'a> {
        reminders: Vec<NativeCalendarReminder>,
        keep: &'a [String],
    }
    #[derive(serde::Deserialize)]
    struct Answer {
        accepted: Vec<String>,
        #[serde(default)]
        refused: Vec<String>,
    }
    let plan = Plan {
        reminders: reminders
            .iter()
            .map(|(reminder, at)| NativeCalendarReminder::new(reminder, Some(*at)))
            .collect(),
        keep,
    };
    let answer: Answer = call_native(app, "scheduleCalendarReminders", plan).await?;
    Ok(satchel_core::calendar::schedule::Held {
        accepted: answer.accepted,
        refused: answer.refused,
    })
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub async fn reminder_status(
    app: &tauri::AppHandle,
) -> Result<crate::commands::calendar_reminders::ReminderStatus, String> {
    call_native(app, "notificationPermission", serde_json::json!({})).await
}

#[cfg(target_os = "android")]
pub async fn open_exact_alarm_settings(app: &tauri::AppHandle) -> Result<(), String> {
    call_native::<serde_json::Value>(app, "openExactAlarmSettings", serde_json::json!({}))
        .await
        .map(|_| ())
}

#[cfg(any(target_os = "android", target_os = "ios"))]
pub async fn open_notification_settings(app: &tauri::AppHandle) -> Result<(), String> {
    call_native::<serde_json::Value>(app, "openNotificationSettings", serde_json::json!({}))
        .await
        .map(|_| ())
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/mobile_notifications/")
)]
pub struct PendingMobileNotification {
    thread_id: Option<String>,
    action_id: Option<String>,
    /// The announced message, for a Reply.
    message_id: Option<String>,
    /// The banner was a chat's.
    chat: bool,
}

/// Take the notification tapped while the app was not running, exactly once.
#[tauri::command]
pub async fn consume_pending_mobile_notification(
    app: tauri::AppHandle,
) -> CommandResult<PendingMobileNotification> {
    #[cfg(target_os = "android")]
    {
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct PendingNotification {
            thread_id: Option<String>,
            action_id: Option<String>,
            message_id: Option<String>,
            #[serde(default)]
            chat: bool,
            calendar_event_id: Option<String>,
            starts_at: Option<String>,
        }
        let response: PendingNotification = app
            .state::<NativeMailNotifications<tauri::Wry>>()
            .0
            .run_mobile_plugin_async("consumePendingNotification", serde_json::json!({}))
            .await
            .map_err(|error| format!("Android notification navigation failed: {error}"))?;
        // A tapped reminder travels the same way as a desktop one.
        if let Some(event_id) = response.calendar_event_id {
            super::notification_navigation::focus_calendar_event(
                &app,
                event_id,
                response.starts_at,
            );
        }
        return Ok(PendingMobileNotification {
            thread_id: response.thread_id.filter(|value| !value.trim().is_empty()),
            action_id: response.action_id,
            message_id: response.message_id,
            chat: response.chat,
        });
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = app;
        Ok(PendingMobileNotification {
            thread_id: None,
            action_id: None,
            message_id: None,
            chat: false,
        })
    }
}

#[tauri::command]
pub async fn dismiss_mobile_notifications(
    app: tauri::AppHandle,
    thread_ids: Vec<String>,
) -> CommandResult<()> {
    dismiss_mail_notifications(&app, thread_ids).await?;
    Ok(())
}

pub async fn dismiss_mail_notifications(
    app: &tauri::AppHandle,
    thread_ids: Vec<String>,
) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        app.state::<NativeMailNotifications<tauri::Wry>>()
            .0
            .run_mobile_plugin_async::<serde_json::Value>(
                "dismissNotifications",
                serde_json::json!({ "threadIds": thread_ids }),
            )
            .await
            .map_err(|error| format!("Native notification dismissal failed: {error}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        crate::utils::mac_notify::dismiss_threads(thread_ids);
    }
    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "macos")))]
    {
        let _ = (app, thread_ids);
    }
    Ok(())
}

/// Reconcile the messages actually shown by the OS. SQLite is the local
/// projection of the provider state, so changes from any client use this path.
pub(crate) async fn reconcile_mail_notifications(
    app: &tauri::AppHandle,
    pool: &sqlx::SqlitePool,
) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios", target_os = "macos"))]
    return tokio::time::timeout(std::time::Duration::from_secs(5), async {
        #[cfg(any(target_os = "android", target_os = "ios"))]
        let active_ids = {
            #[derive(serde::Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct ActiveMailNotifications {
                event_ids: Vec<String>,
            }
            app.state::<NativeMailNotifications<tauri::Wry>>()
                .0
                .run_mobile_plugin_async::<ActiveMailNotifications>(
                    "activeMailNotifications",
                    serde_json::json!({}),
                )
                .await
                .map_err(|error| error.to_string())?
                .event_ids
        };
        #[cfg(target_os = "macos")]
        let active_ids = {
            let _ = app;
            crate::utils::mac_notify::active_mail_event_ids().await
        };
        let stale = super::notifications::stale_mail_notification_ids(pool, &active_ids).await?;
        if stale.is_empty() {
            return Ok(());
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        app.state::<NativeMailNotifications<tauri::Wry>>()
            .0
            .run_mobile_plugin_async::<serde_json::Value>(
                "dismissMailEvents",
                serde_json::json!({ "eventIds": stale }),
            )
            .await
            .map_err(|error| error.to_string())?;
        #[cfg(target_os = "macos")]
        crate::utils::mac_notify::dismiss_mail_events(&stale);
        Ok(())
    })
    .await
    .map_err(|_| "Native mail notification reconciliation timed out".to_string())?;

    #[cfg(not(any(target_os = "android", target_os = "ios", target_os = "macos")))]
    {
        let _ = (app, pool);
        Ok(())
    }
}

/// Reserve a listener lease with no ID, activate it after registration, and
/// retire it on disposal. Stale lifecycle messages cannot affect newer leases.
/// Non-iOS platforms have no native route gate and return no lease.
#[tauri::command]
pub fn mobile_notifications_frontend_ready(
    listener_id: Option<u32>,
    ready: bool,
) -> CommandResult<Option<u32>> {
    if listener_id == Some(0) {
        return Err("A notification listener ID must be nonzero".into());
    }
    #[cfg(target_os = "ios")]
    {
        let update: unsafe extern "C" fn(u32, bool) -> u32 =
            unsafe { ios_native_symbol(c"satchel_mobile_frontend_ready")? };
        Ok(Some(unsafe { update(listener_id.unwrap_or(0), ready) }))
    }
    #[cfg(not(target_os = "ios"))]
    {
        let _ = (listener_id, ready);
        Ok(None)
    }
}

/// Release a retained iOS response once the frontend has acted on it: native
/// drops its payload and runs the OS completion handler, once, however often
/// this repeats. The frontend calls it only for an outcome it can stand behind;
/// anything else stays retained for the next listener lease.
/// Non-iOS platforms retain no responses.
#[tauri::command]
pub fn mobile_notification_response_handled(response_id: String) -> CommandResult<()> {
    if response_id.trim().is_empty() || response_id.len() > 128 {
        return Err("A notification response ID must have 1 to 128 bytes".into());
    }
    #[cfg(target_os = "ios")]
    {
        let response_id = std::ffi::CString::new(response_id)
            .map_err(|_| "A notification response ID must not contain NUL")?;
        let handled: unsafe extern "C" fn(*const std::ffi::c_char) -> bool =
            unsafe { ios_native_symbol(c"satchel_mobile_response_handled")? };
        if !unsafe { handled(response_id.as_ptr()) } {
            return Err(crate::commands::error::CommandError::unexpected(
                "the notification response could not be removed from storage",
            ));
        }
        Ok(())
    }
    #[cfg(not(target_os = "ios"))]
    {
        let _ = response_id;
        Ok(())
    }
}

#[cfg(target_os = "ios")]
unsafe fn ios_native_symbol<T: Copy>(name: &std::ffi::CStr) -> Result<T, String> {
    let symbol = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
    if symbol.is_null() {
        return Err(format!(
            "iOS native bridge symbol `{}` is unavailable",
            name.to_string_lossy()
        ));
    }
    if std::mem::size_of::<T>() != std::mem::size_of_val(&symbol) {
        return Err("iOS native bridge function pointer has an unexpected size".to_string());
    }
    Ok(std::mem::transmute_copy(&symbol))
}

#[cfg(target_os = "ios")]
mod ios_events {
    use std::{
        collections::VecDeque,
        ffi::{c_char, CStr},
        sync::{Mutex, OnceLock},
    };

    use tauri::Emitter;

    static APP: OnceLock<tauri::AppHandle> = OnceLock::new();
    static PENDING: Mutex<VecDeque<serde_json::Value>> = Mutex::new(VecDeque::new());

    pub fn initialize(app: &tauri::AppHandle) {
        if APP.set(app.clone()).is_err() {
            return;
        }
        if let Ok(mut pending) = PENDING.lock() {
            while let Some(event) = pending.pop_front() {
                route(app, event);
            }
        }
    }

    /// Mail responses wait in the frontend's listener lease; a reminder tap
    /// needs no acknowledgement and takes the desktop's navigation slot.
    fn route(app: &tauri::AppHandle, event: serde_json::Value) {
        if event["type"] == "calendar-tap" {
            if let Some(event_id) = event["calendarEventId"].as_str() {
                crate::commands::notification_navigation::focus_calendar_event(
                    app,
                    event_id.to_string(),
                    event["startsAt"].as_str().map(str::to_string),
                );
            }
            return;
        }
        let _ = app.emit("mobile:notification-route", event);
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn satchel_mobile_event(json: *const c_char) {
        if json.is_null() {
            return;
        }
        let Ok(text) = CStr::from_ptr(json).to_str() else {
            return;
        };
        if text.len() > 1_048_576 {
            return;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        if let Some(app) = APP.get() {
            route(app, event);
        } else if let Ok(mut pending) = PENDING.lock() {
            if pending.len() == 500 {
                pending.pop_front();
            }
            pending.push_back(event);
        }
    }
}

pub fn initialize_mobile_notification_bridge(app: &tauri::AppHandle) {
    #[cfg(target_os = "ios")]
    ios_events::initialize(app);
    #[cfg(not(target_os = "ios"))]
    let _ = app;
}

#[cfg(test)]
mod tests {
    use super::mobile_notification_response_handled;

    #[test]
    fn acknowledges_only_response_ids_the_frontend_can_send() {
        for invalid in [String::new(), " ".to_string(), "x".repeat(129)] {
            assert!(mobile_notification_response_handled(invalid).is_err());
        }
        assert!(mobile_notification_response_handled("x".repeat(128)).is_ok());
    }
}
