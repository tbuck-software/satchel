use std::sync::Mutex;

use super::*;
use crate::calendar::due::{claim_due, mark_delivered, DeliveryState};
use crate::db::calendar::{CalendarEventWrite, CalendarRepository, EventFlags};

async fn pool() -> SqlitePool {
    crate::utils::crypto::seed_master_key_for_tests();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, sync_state, color, is_active, created_at, updated_at) VALUES ('a', 'Me', 'me@example.com', 'imap', '{}', '', '{}', '', 1, 'now', 'now')").execute(&pool).await.unwrap();
    pool
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

async fn put(
    pool: &SqlitePool,
    id: &str,
    starts: DateTime<Utc>,
    reminders: &str,
    raw: Option<&str>,
) {
    let starts_at = due::stamp(starts);
    let ends_at = due::stamp(starts + Duration::hours(1));
    CalendarRepository::new(pool)
        .upsert_event(CalendarEventWrite {
            id,
            account_id: "a",
            uid: id,
            title: id,
            description: None,
            location: None,
            starts_at: &starts_at,
            ends_at: &ends_at,
            all_day: false,
            attendees_json: "[]",
            source: "local",
            remote_href: None,
            remote_etag: None,
            collection_href: None,
            raw_ics: raw,
            flags: EventFlags::default(),
            reminders_json: Some(reminders),
            response_status: None,
        })
        .await
        .unwrap();
}

const HERE: &str = "this-phone";

async fn upcoming(
    pool: &SqlitePool,
    now: DateTime<Utc>,
) -> Result<Vec<PlannedReminder>, CalendarError> {
    Ok(survey(pool, now).await?.plan)
}

/// The system's pending list, as the platform code treats it.
#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<Vec<(String, DateTime<Utc>)>>>,
    keeps: Mutex<Vec<Vec<String>>>,
    refuse: bool,
    /// Requests due by then are too late to schedule.
    clock: Option<DateTime<Utc>>,
    /// Firings the receiver could not show, reported with the next answer.
    refused: Mutex<Vec<String>>,
}

impl Fake {
    fn calls(&self) -> Vec<Vec<(String, DateTime<Utc>)>> {
        self.calls.lock().unwrap().clone()
    }
}

impl Alarms for Fake {
    async fn replace(&self, plan: &[PlannedReminder], keep: &[String]) -> Result<Held, String> {
        self.calls.lock().unwrap().push(
            plan.iter()
                .map(|planned| (planned.reminder.title.clone(), planned.fire_at))
                .collect(),
        );
        self.keeps.lock().unwrap().push(keep.to_vec());
        Ok(Held {
            accepted: plan
                .iter()
                .filter(|planned| {
                    !self.refuse && self.clock.is_none_or(|clock| planned.fire_at > clock)
                })
                .map(|planned| planned.id.clone())
                .collect(),
            refused: self.refused.lock().unwrap().clone(),
        })
    }
}

/// One worker pass, as the app runs it.
async fn pass(
    pool: &SqlitePool,
    scheduler: &mut Scheduler,
    alarms: &Fake,
    permitted: bool,
    now: DateTime<Utc>,
) -> Vec<DueReminder> {
    scheduler
        .pass(pool, alarms, HERE, permitted, || now)
        .await
        .unwrap()
}

async fn states(pool: &SqlitePool) -> Vec<(i64, Option<String>)> {
    sqlx::query_as("SELECT minutes, delivery_state FROM calendar_reminder_log ORDER BY minutes")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn rows(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM calendar_reminder_schedule")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_plan_covers_seven_days_soonest_first() {
    let pool = pool().await;
    let now = at("2026-12-08T09:00:00Z");
    put(&pool, "past", at("2026-12-08T09:10:00Z"), "[15]", None).await;
    put(&pool, "soon", at("2026-12-08T10:00:00Z"), "[15, 45]", None).await;
    put(&pool, "edge", at("2026-12-15T09:15:00Z"), "[15]", None).await;
    put(&pool, "beyond", at("2026-12-15T09:16:00Z"), "[15]", None).await;
    // Four weeks ahead, but its reminder is due inside the window.
    put(&pool, "early", at("2027-01-09T09:00:00Z"), "[40320]", None).await;

    let plan = upcoming(&pool, now).await.unwrap();
    let seen: Vec<_> = plan
        .iter()
        .map(|planned| (planned.reminder.event_id.as_str(), planned.reminder.minutes))
        .collect();
    assert_eq!(
        seen,
        [("soon", 45), ("soon", 15), ("early", 40320), ("edge", 15)]
    );
    let ids: std::collections::HashSet<_> = plan.iter().map(|planned| &planned.id).collect();
    assert_eq!(ids.len(), plan.len());
}

#[tokio::test]
async fn the_plan_keeps_the_soonest_sixty_four() {
    let pool = pool().await;
    let now = at("2026-12-08T09:00:00Z");
    for index in 0..70 {
        let starts = now + Duration::hours(2) + Duration::minutes(index);
        put(&pool, &format!("e{index:02}"), starts, "[15]", None).await;
    }
    let plan = upcoming(&pool, now).await.unwrap();
    assert_eq!(plan.len(), MAX_PENDING);
    assert_eq!(plan[0].reminder.event_id, "e00");
    assert_eq!(plan[63].reminder.event_id, "e63");
}

#[tokio::test]
async fn a_series_is_planned_per_occurrence() {
    let pool = pool().await;
    let raw = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261001T100000Z\r\nDTEND:20261001T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:s\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    put(&pool, "s", at("2026-10-01T10:00:00Z"), "[15]", Some(raw)).await;
    let plan = upcoming(&pool, at("2026-12-08T09:00:00Z")).await.unwrap();
    assert_eq!(plan.len(), 7);
    assert_eq!(plan[0].fire_at, at("2026-12-08T09:45:00Z"));
    assert_eq!(plan[6].fire_at, at("2026-12-14T09:45:00Z"));
}

#[tokio::test]
async fn edits_reschedule_and_deletes_cancel_and_nothing_is_resent_unchanged() {
    let pool = pool().await;
    let now = at("2026-12-08T09:00:00Z");
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-09T10:00:00Z"), "[15]", None).await;

    pass(&pool, &mut scheduler, &alarms, true, now).await;
    let changes = || async {
        sqlx::query_scalar::<_, i64>("SELECT total_changes()")
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let before = changes().await;
    scheduler
        .sync(&pool, &alarms, HERE, true, now + Duration::minutes(1))
        .await
        .unwrap();
    // A new process resends, but an unchanged plan rewrites no row.
    Scheduler::default()
        .sync(&pool, &alarms, HERE, true, now + Duration::minutes(2))
        .await
        .unwrap();
    settle(&pool, HERE, true, now + Duration::minutes(2))
        .await
        .unwrap();
    assert_eq!(changes().await, before);
    assert_eq!(alarms.calls().len(), 2);

    put(&pool, "e", at("2026-12-10T10:00:00Z"), "[15]", None).await;
    scheduler
        .sync(&pool, &alarms, HERE, true, now)
        .await
        .unwrap();
    assert_eq!(
        alarms.calls()[2],
        [("e".into(), at("2026-12-10T09:45:00Z"))]
    );

    sqlx::query("DELETE FROM calendar_events")
        .execute(&pool)
        .await
        .unwrap();
    scheduler
        .sync(&pool, &alarms, HERE, true, now)
        .await
        .unwrap();
    assert_eq!(alarms.calls()[3], []);
    assert_eq!(rows(&pool).await, 0);
}

#[tokio::test]
async fn a_new_process_sends_even_an_empty_plan_to_drop_stale_requests() {
    let pool = pool().await;
    let alarms = Fake::default();
    Scheduler::default()
        .sync(&pool, &alarms, HERE, true, at("2026-12-08T09:00:00Z"))
        .await
        .unwrap();
    assert_eq!(alarms.calls().len(), 1);
}

#[tokio::test]
async fn what_the_system_accepted_is_not_posted_again() {
    let pool = pool().await;
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:00:00Z"),
    )
    .await;

    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:46:00Z"),
    )
    .await;
    assert!(due.is_empty());
    assert_eq!(states(&pool).await, [(15, Some("os".into()))]);
    assert_eq!(rows(&pool).await, 0);
}

#[tokio::test]
async fn a_reminder_fired_while_suspended_is_logged_days_later() {
    let pool = pool().await;
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:00:00Z"),
    )
    .await;

    // The due scan no longer looks this far back.
    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-11T08:00:00Z"),
    )
    .await;
    assert!(due.is_empty());
    assert_eq!(states(&pool).await, [(15, Some("os".into()))]);
}

#[tokio::test]
async fn a_request_too_late_to_schedule_is_posted_at_once() {
    let pool = pool().await;
    // The phone's clock passed the first firing before the request arrived.
    let alarms = Fake {
        clock: Some(at("2026-12-08T09:45:00Z")),
        ..Fake::default()
    };
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[5, 15]", None).await;
    scheduler
        .sync(&pool, &alarms, HERE, true, at("2026-12-08T09:44:59Z"))
        .await
        .unwrap();
    assert_eq!(rows(&pool).await, 1);

    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:45:00Z"),
    )
    .await;
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].minutes, 15);
}

#[tokio::test]
async fn another_phones_rows_do_not_silence_this_one() {
    let pool = pool().await;
    let alarms = Fake::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    // A backup carries what the other phone had been handed.
    Scheduler::default()
        .sync(
            &pool,
            &alarms,
            "old-phone",
            true,
            at("2026-12-08T09:00:00Z"),
        )
        .await
        .unwrap();
    settle(&pool, HERE, true, at("2026-12-08T09:46:00Z"))
        .await
        .unwrap();
    assert!(states(&pool).await.is_empty());
    assert_eq!(rows(&pool).await, 0);
    assert_eq!(
        claim_due(&pool, at("2026-12-08T09:46:00Z"))
            .await
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn the_installation_id_stays_with_its_directory() {
    let dir = tempfile::tempdir().unwrap();
    let id = installation_id(dir.path()).unwrap();
    assert_eq!(installation_id(dir.path()).unwrap(), id);
    let other = tempfile::tempdir().unwrap();
    assert_ne!(installation_id(other.path()).unwrap(), id);
}

#[tokio::test]
async fn a_late_alarm_is_kept_while_its_event_exists() {
    let pool = pool().await;
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    scheduler
        .sync(&pool, &alarms, HERE, true, at("2026-12-08T09:00:00Z"))
        .await
        .unwrap();
    let planned = upcoming(&pool, at("2026-12-08T09:00:00Z")).await.unwrap()[0]
        .id
        .clone();
    scheduler
        .sync(&pool, &alarms, HERE, true, at("2026-12-08T09:46:00Z"))
        .await
        .unwrap();
    assert_eq!(alarms.keeps.lock().unwrap()[1], [planned]);

    sqlx::query("DELETE FROM calendar_events")
        .execute(&pool)
        .await
        .unwrap();
    scheduler
        .sync(&pool, &alarms, HERE, true, at("2026-12-08T09:47:00Z"))
        .await
        .unwrap();
    assert!(alarms.keeps.lock().unwrap()[2].is_empty());
}

#[tokio::test]
async fn a_moved_firing_is_not_mistaken_for_the_one_handed_over() {
    let pool = pool().await;
    let raw = |hour: &str| {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART:20261201T100000Z\r\nDTEND:20261201T110000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:s\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID:20261208T100000Z\r\nDTSTART:20261208T{hour}0000Z\r\nDTEND:20261208T{hour}3000Z\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n")
    };
    let first = raw("12");
    put(&pool, "s", at("2026-12-01T10:00:00Z"), "[]", Some(&first)).await;
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    scheduler
        .sync(&pool, &alarms, HERE, true, at("2026-12-08T09:00:00Z"))
        .await
        .unwrap();
    // The occurrence moves earlier; its new reminder is already due.
    let moved = raw("10");
    put(&pool, "s", at("2026-12-01T10:00:00Z"), "[]", Some(&moved)).await;
    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:50:00Z"),
    )
    .await;
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].starts_at, "2026-12-08T10:00:00Z");
}

#[tokio::test]
async fn without_permission_everything_is_withdrawn() {
    let pool = pool().await;
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:00:00Z"),
    )
    .await;
    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        false,
        at("2026-12-08T09:46:00Z"),
    )
    .await;
    assert_eq!(alarms.calls()[1], []);
    assert_eq!(due.len(), 1);
}

#[tokio::test]
async fn a_refused_handover_is_not_recorded_and_is_tried_again() {
    let pool = pool().await;
    let alarms = Fake {
        refuse: true,
        ..Fake::default()
    };
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    let now = at("2026-12-08T09:00:00Z");
    pass(&pool, &mut scheduler, &alarms, true, now).await;
    pass(&pool, &mut scheduler, &alarms, true, now).await;
    assert_eq!(alarms.calls().len(), 2);
    assert_eq!(rows(&pool).await, 0);
    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:46:00Z"),
    )
    .await;
    assert_eq!(due.len(), 1);
}

#[tokio::test]
async fn a_shown_reminder_is_not_planned_and_the_first_confirmation_wins() {
    let pool = pool().await;
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    let due = claim_due(&pool, at("2026-12-08T09:45:00Z")).await.unwrap();
    for state in [DeliveryState::InApp, DeliveryState::Os] {
        mark_delivered(&pool, &due[0], at("2026-12-08T09:45:01Z"), state)
            .await
            .unwrap();
    }
    let state: String = sqlx::query_scalar("SELECT delivery_state FROM calendar_reminder_log")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(state, "in_app");
    // A clock set back must not plan it again.
    assert!(upcoming(&pool, at("2026-12-08T09:00:00Z"))
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn a_firing_on_the_edge_of_a_pass_is_never_claimed_by_the_app_as_well() {
    let pool = pool().await;
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:00:00Z"),
    )
    .await;

    // The alarm is due at 09:45:00. A pass that reads the clock for the
    // hand-over just before it must not read it again for the claim just after.
    let before = at("2026-12-08T09:44:59Z") + Duration::milliseconds(900);
    let due = pass(&pool, &mut scheduler, &alarms, true, before).await;
    assert!(due.is_empty());
    assert_eq!(rows(&pool).await, 1);

    let after = at("2026-12-08T09:45:00Z") + Duration::milliseconds(100);
    let due = pass(&pool, &mut scheduler, &alarms, true, after).await;
    assert!(due.is_empty());
    assert_eq!(states(&pool).await, [(15, Some("os".into()))]);
}

#[tokio::test]
async fn a_firing_the_receiver_could_not_show_goes_to_the_app() {
    let pool = pool().await;
    let alarms = Fake::default();
    let mut scheduler = Scheduler::default();
    put(&pool, "e", at("2026-12-08T10:00:00Z"), "[15]", None).await;
    pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:00:00Z"),
    )
    .await;
    let id = upcoming(&pool, at("2026-12-08T09:00:00Z")).await.unwrap()[0]
        .id
        .clone();

    // The alarm fired at 09:45 while notifications were off and said so.
    alarms.refused.lock().unwrap().push(id);
    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:50:00Z"),
    )
    .await;
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].minutes, 15);
    // Not logged as shown by the system, and not held any longer.
    assert_eq!(rows(&pool).await, 0);
    assert_eq!(states(&pool).await, [(15, None)]);
    // The same answer again, once the app has dealt with it, changes nothing.
    let due = pass(
        &pool,
        &mut scheduler,
        &alarms,
        true,
        at("2026-12-08T09:51:00Z"),
    )
    .await;
    assert!(due.is_empty());
}

/// A device that holds the replacement open until released.
struct Slow {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Alarms for Slow {
    async fn replace(&self, _: &[PlannedReminder], _: &[String]) -> Result<Held, String> {
        self.entered.notify_one();
        self.release.notified().await;
        Ok(Held::default())
    }
}

#[tokio::test]
async fn a_delete_is_not_reported_until_the_phone_dropped_its_alarm() {
    use crate::calendar::{delete_event, save_event, EventInput};
    use crate::sync::queue::SyncQueue;

    let pool = pool().await;
    let sealed = crate::accounts::encrypt_account_config("a", "{}").unwrap();
    sqlx::query("UPDATE accounts SET config = ? WHERE id = 'a'")
        .bind(sealed)
        .execute(&pool)
        .await
        .unwrap();
    let queue = SyncQueue::new();
    let saved = save_event(
        &pool,
        &queue,
        EventInput {
            account_id: "a".into(),
            title: "Standup".into(),
            starts_at: (Utc::now() + Duration::days(1)).to_rfc3339(),
            ends_at: (Utc::now() + Duration::days(1) + Duration::hours(1)).to_rfc3339(),
            reminders: Some(vec![15]),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let slow = std::sync::Arc::new(Slow {
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
    });
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let task = {
        let (pool, slow, done) = (pool.clone(), slow.clone(), done.clone());
        let id = saved.id.clone();
        tokio::spawn(async move {
            let mut scheduler = Scheduler::default();
            let outcome = confirmed(delete_event(&pool, &queue, &id, None), async {
                let _ = scheduler.pass(&pool, &*slow, HERE, true, Utc::now).await;
            })
            .await;
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            outcome
        })
    };

    slow.entered.notified().await;
    // The event is gone, but the phone still holds its alarm.
    assert!(!done.load(std::sync::atomic::Ordering::SeqCst));
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM calendar_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(left, 0);

    slow.release.notify_one();
    task.await.unwrap().unwrap();
    assert!(done.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn a_failed_write_does_not_wait_for_the_phone() {
    let outcome = confirmed(async { Err::<(), _>("refused") }, async {
        panic!("nothing changed, nothing to reconcile")
    })
    .await;
    assert_eq!(outcome, Err("refused"));
}

#[tokio::test]
async fn a_sync_that_fails_midway_still_reconciles() {
    let ran = std::sync::atomic::AtomicBool::new(false);
    let outcome = then_reconcile(async { Err::<(), _>("second account failed") }, async {
        ran.store(true, std::sync::atomic::Ordering::SeqCst);
    })
    .await;
    assert_eq!(outcome, Err("second account failed"));
    assert!(ran.load(std::sync::atomic::Ordering::SeqCst));
}
