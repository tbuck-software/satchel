//! Event reminders while the app runs, and on phones the hand-over of the
//! coming ones to the system, which fires them while the app is suspended.

use std::time::Duration;

use satchel_core::calendar::due::{self, DeliveryState, DueReminder};
use satchel_core::calendar::schedule;
#[cfg(any(target_os = "android", target_os = "ios"))]
use satchel_core::calendar::schedule::{Alarms, Held, PlannedReminder, Scheduler};
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter};
use tracing::warn;

use crate::commands::notifications::{ReminderDelivery, ReminderNotification};

static NUDGE: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Held for a whole pass, so the worker and a sync never run one at once.
#[cfg(any(target_os = "android", target_os = "ios"))]
static PASS: tokio::sync::Mutex<Scheduler> = tokio::sync::Mutex::const_new(Scheduler::new());
#[cfg(not(any(target_os = "android", target_os = "ios")))]
static PASS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Run a pass soon: an edit changed what is due or pending.
pub fn nudge() {
    NUDGE.notify_one();
}

pub fn spawn_calendar_reminder_worker(pool: SqlitePool, app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = interval.tick() => {}
                _ = NUDGE.notified() => {}
            }
            reconcile(&pool, &app).await;
        }
    });
}

/// Report a calendar edit's result only once the phone's alarms follow it: a
/// phone may be suspended right after, with a deleted event's alarm still armed.
pub async fn after_write<T, E>(
    pool: &SqlitePool,
    app: &AppHandle,
    write: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, E> {
    schedule::confirmed(write, async {
        if cfg!(any(target_os = "android", target_os = "ios")) {
            reconcile(pool, app).await;
        } else {
            nudge();
        }
    })
    .await
}

/// `work`, then a reconciliation even when it failed: part of the calendar may
/// have been written.
pub async fn reconciled<T>(
    pool: &SqlitePool,
    app: &AppHandle,
    work: impl std::future::Future<Output = T>,
) -> T {
    schedule::then_reconcile(work, reconcile(pool, app)).await
}

/// Bring notifications in line with the calendar before returning; a phone may
/// be suspended right after a sync.
pub async fn reconcile(pool: &SqlitePool, app: &AppHandle) {
    #[cfg_attr(
        not(any(target_os = "android", target_os = "ios")),
        allow(unused_mut, unused_variables)
    )]
    let mut scheduler = PASS.lock().await;
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let due = phone_pass(pool, app, &mut scheduler).await;
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let due = due::claim_due(pool, chrono::Utc::now())
        .await
        .map_err(|err| err.to_string());
    match due {
        Ok(due) => {
            for reminder in due {
                deliver(pool, app, &reminder).await;
            }
        }
        Err(err) => warn!(target: "satchel::reminders", "calendar reminders failed: {err}"),
    }
}

/// Hand over, log what the system fired and claim the rest, on one reading
/// of the clock.
#[cfg(any(target_os = "android", target_os = "ios"))]
async fn phone_pass(
    pool: &SqlitePool,
    app: &AppHandle,
    scheduler: &mut Scheduler,
) -> Result<Vec<DueReminder>, String> {
    use tauri::Manager;
    let permitted = crate::commands::calendar_reminders::permission(app)
        .await
        .allows();
    let installation = app
        .path()
        .app_cache_dir()
        .map_err(|error| error.to_string())
        .and_then(|dir| schedule::installation_id(&dir).map_err(|error| error.to_string()))?;
    scheduler
        .pass(
            pool,
            &PhoneAlarms(app),
            &installation,
            permitted,
            chrono::Utc::now,
        )
        .await
}

async fn deliver(pool: &SqlitePool, app: &AppHandle, reminder: &DueReminder) {
    let shown =
        crate::commands::notifications::show_calendar_reminder(app, &notification(reminder)).await;
    match shown {
        Ok(ReminderDelivery::Shown) => {
            // A phone shows its notification over the app; a toast would repeat it.
            if !cfg!(any(target_os = "android", target_os = "ios")) {
                announce(app, reminder, false);
            }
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
    async fn replace(&self, plan: &[PlannedReminder], keep: &[String]) -> Result<Held, String> {
        let reminders: Vec<_> = plan
            .iter()
            .map(|planned| {
                let mut notification = notification(&planned.reminder);
                notification.id = planned.id.clone();
                (notification, planned.fire_at.timestamp_millis())
            })
            .collect();
        crate::commands::mobile_notifications::schedule_calendar_reminders(self.0, &reminders, keep)
            .await
    }
}
