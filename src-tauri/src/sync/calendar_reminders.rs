//! Event reminders while the app runs, and on phones the hand-over of the
//! coming ones to the system, which fires them while the app is suspended.

use std::time::Duration;

use satchel_core::calendar::due::{self, DeliveryState, DueReminder};
use satchel_core::calendar::schedule::Scheduler;
#[cfg(any(target_os = "android", target_os = "ios"))]
use satchel_core::calendar::schedule::{self, Alarms, Handover, PlannedReminder};
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter};
use tracing::warn;

use crate::commands::notifications::{ReminderDelivery, ReminderNotification};

static NUDGE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Run a pass now: an edit or sync changed what is due or pending.
pub fn nudge() {
    NUDGE.notify_one();
}

pub fn spawn_calendar_reminder_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut scheduler = Scheduler::default();
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = NUDGE.notified() => {}
            }
            pass(&pool, &app, &mut scheduler).await;
        }
    });
}

async fn pass(pool: &SqlitePool, app: &AppHandle, scheduler: &mut Scheduler) {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let permitted = crate::commands::calendar_reminders::permission(app)
        .await
        .allows();
    match due::claim_due(pool, chrono::Utc::now()).await {
        Ok(due) => {
            for reminder in due {
                // What the system was handed ahead of time it has shown itself.
                #[cfg(any(target_os = "android", target_os = "ios"))]
                if permitted
                    && schedule::handed_over(pool, &reminder)
                        .await
                        .unwrap_or(false)
                {
                    announce(app, &reminder, false);
                    confirm(pool, &reminder).await;
                    continue;
                }
                deliver(pool, app, &reminder).await;
            }
        }
        Err(err) => warn!(target: "satchel::reminders", "calendar reminders failed: {err}"),
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    if let Err(err) = scheduler
        .sync(pool, &PhoneAlarms(app), permitted, chrono::Utc::now())
        .await
    {
        warn!(target: "satchel::reminders", "scheduling reminders failed: {err}");
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let _ = scheduler;
}

async fn deliver(pool: &SqlitePool, app: &AppHandle, reminder: &DueReminder) {
    let shown =
        crate::commands::notifications::show_calendar_reminder(app, &notification(reminder)).await;
    match shown {
        Ok(ReminderDelivery::Shown) => {
            announce(app, reminder, false);
            confirm(pool, reminder).await;
        }
        // Stays claimed until the window says it showed it, so a reminder
        // that comes due before the window listens is offered again.
        Ok(ReminderDelivery::PermissionDenied) => announce(app, reminder, true),
        Err(err) => {
            warn!(target: "satchel::reminders", "calendar reminder not shown, will retry: {err}");
            announce(app, reminder, false);
        }
    }
}

async fn confirm(pool: &SqlitePool, reminder: &DueReminder) {
    if let Err(err) =
        due::mark_delivered(pool, reminder, chrono::Utc::now(), DeliveryState::Os).await
    {
        warn!(target: "satchel::reminders", "calendar reminder not confirmed: {err}");
    }
}

/// `calendar:reminder` for the window's toast.
fn announce(app: &AppHandle, reminder: &DueReminder, in_app_only: bool) {
    let keys: Vec<_> = reminder
        .claimed
        .iter()
        .map(|key| {
            serde_json::json!({
                "log_id": key.log_id,
                "occurrence_at": key.occurrence_at,
                "minutes": key.minutes,
            })
        })
        .collect();
    if let Err(err) = app.emit(
        "calendar:reminder",
        serde_json::json!({
            "event_id": reminder.event_id,
            "title": reminder.title,
            "starts_at": reminder.starts_at,
            "ends_at": reminder.ends_at,
            "all_day": reminder.all_day,
            "location": reminder.location,
            "minutes": reminder.minutes,
            "in_app_only": in_app_only,
            "keys": keys,
        }),
    ) {
        warn!(target: "satchel::reminders", "calendar reminder event failed: {err}");
    }
}

fn notification(reminder: &DueReminder) -> ReminderNotification {
    ReminderNotification {
        id: reminder
            .claimed
            .first()
            .map(satchel_core::calendar::schedule::identifier)
            .unwrap_or_default(),
        numeric_id: stable_notification_id(reminder),
        title: reminder.title.clone(),
        body: body(reminder),
        event_id: reminder.event_id.clone(),
        starts_at: reminder.starts_at.clone(),
    }
}

/// The same reminder always gets the same id, so showing it again after a
/// crash replaces the earlier notification instead of stacking a second.
fn stable_notification_id(reminder: &DueReminder) -> i32 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (&reminder.event_id, &reminder.starts_at).hash(&mut hasher);
    (hasher.finish() & 0x7fff_ffff) as i32
}

/// The notification text: when the event is, and where.
fn body(reminder: &DueReminder) -> String {
    let when = if reminder.all_day {
        reminder.starts_at.get(..10).unwrap_or_default().to_string()
    } else {
        chrono::DateTime::parse_from_rfc3339(&reminder.starts_at)
            .map(|start| {
                start
                    .with_timezone(&chrono::Local)
                    .format("%H:%M")
                    .to_string()
            })
            .unwrap_or_default()
    };
    match reminder
        .location
        .as_deref()
        .filter(|place| !place.is_empty())
    {
        Some(place) => format!("{when} · {place}"),
        None => when,
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
struct PhoneAlarms<'a>(&'a AppHandle);

#[cfg(any(target_os = "android", target_os = "ios"))]
impl Alarms for PhoneAlarms<'_> {
    async fn replace(&self, plan: &[PlannedReminder]) -> Result<Handover, String> {
        let reminders: Vec<_> = plan
            .iter()
            .map(|planned| {
                let mut notification = notification(&planned.reminder);
                notification.id = planned.id.clone();
                (notification, planned.fire_at.timestamp_millis())
            })
            .collect();
        crate::commands::mobile_notifications::schedule_calendar_reminders(self.0, &reminders).await
    }
}
