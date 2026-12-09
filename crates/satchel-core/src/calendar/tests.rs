use super::*;
use crate::accounts::encrypt_account_config as seal;

async fn pool() -> SqlitePool {
    crate::utils::crypto::seed_master_key_for_tests();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    sqlx::query("INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, sync_state, color, is_active, created_at, updated_at) VALUES ('a', 'Me', 'me@example.com', 'imap', '{}', '', '{}', '', 1, 'now', 'now')").execute(&pool).await.unwrap();
    let config = crate::accounts::encrypt_account_config("a", "{}").unwrap();
    sqlx::query("UPDATE accounts SET config = ? WHERE id = 'a'")
        .bind(config)
        .execute(&pool)
        .await
        .unwrap();
    pool
}

fn input() -> EventInput {
    EventInput {
        id: Some("event".into()),
        expected_updated_at: None,
        account_id: "a".into(),
        title: "Planning".into(),
        description: None,
        location: None,
        starts_at: "2026-03-28T10:00:00Z".into(),
        ends_at: "2026-03-28T11:00:00Z".into(),
        all_day: false,
        attendees: vec!["guest@example.com".into()],
        send_invites: false,
        ..Default::default()
    }
}

async fn create_event(pool: &SqlitePool, mut event: EventInput) -> CalendarEventRecord {
    event.id = None;
    let saved = save_event(pool, &SyncQueue::new(), event).await.unwrap();
    sqlx::query("UPDATE calendar_events SET id = 'event' WHERE id = ?")
        .bind(&saved.id)
        .execute(pool)
        .await
        .unwrap();
    saved
}

async fn raw(pool: &SqlitePool) -> String {
    sqlx::query_scalar("SELECT raw_ics FROM calendar_events WHERE id = 'event'")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn title_edit_preserves_recurrence_alarms_exceptions_and_participation() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nX-CALENDAR-META:keep\r\nBEGIN:VEVENT\r\nUID:series\r\nSUMMARY:Planning\r\nDTSTART;TZID=Europe/Berlin:20260328T110000\r\nDTEND;TZID=Europe/Berlin:20260328T120000\r\nRRULE:FREQ=DAILY;COUNT=3\r\nEXDATE;TZID=Europe/Berlin:20260329T110000\r\nSEQUENCE:8\r\nORGANIZER;CN=\"Original organizer\";SENT-BY=\"mailto:delegate@example.com\":mailto:me@example.com\r\nATTENDEE;CN=Guest;PARTSTAT=ACCEPTED;RSVP=FALSE:mailto:guest@example.com\r\nX-VENDOR;TYPE=custom:keep\r\n continuation\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Alarm\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:series\r\nRECURRENCE-ID;TZID=Europe/Berlin:20260330T110000\r\nDTSTART;TZID=Europe/Berlin:20260330T140000\r\nDTEND;TZID=Europe/Berlin:20260330T150000\r\nSUMMARY:Exception\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    sqlx::query("UPDATE calendar_events SET uid = 'series', raw_ics = ? WHERE id = 'event'")
        .bind(original)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.title = "New title".into();
    edit.scope = RecurrenceScope::All;
    save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    let edited = raw(&pool).await;
    for property in ["RRULE:FREQ=DAILY;COUNT=3", "EXDATE;TZID=Europe/Berlin:20260329T110000", "BEGIN:VALARM", "SEQUENCE:9", "ORGANIZER;CN=\"Original organizer\";SENT-BY=\"mailto:delegate@example.com\":mailto:me@example.com", "ATTENDEE;CN=Guest;PARTSTAT=ACCEPTED;RSVP=FALSE:mailto:guest@example.com", "X-VENDOR;TYPE=custom:keep\r\n continuation", "RECURRENCE-ID;TZID=Europe/Berlin:20260330T110000", "SUMMARY:Exception", "DTSTART;TZID=Europe/Berlin:20260328T110000"] {
        assert!(edited.contains(property), "lost {property}: {edited}");
    }
    assert!(edited.contains("SUMMARY:New title"));
}

#[tokio::test]
async fn attendee_storage_is_independent_of_mail_notification_intent() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sync_queue")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    assert!(raw(&pool).await.contains("mailto:guest@example.com"));
}

#[tokio::test]
async fn all_day_accepts_dates_and_stores_exclusive_date_boundaries() {
    let pool = pool().await;
    let mut event = input();
    event.all_day = true;
    event.starts_at = "2026-03-28".into();
    event.ends_at = "2026-03-31".into();
    let saved = create_event(&pool, event.clone()).await;
    assert_eq!(saved.starts_at, "2026-03-28");
    assert_eq!(saved.ends_at, "2026-03-31");
    event.title = "Edited holiday".into();
    save_event(&pool, &SyncQueue::new(), event).await.unwrap();
    let ics = raw(&pool).await;
    assert!(ics.contains("DTSTART;VALUE=DATE:20260328\r\n"));
    assert!(ics.contains("DTEND;VALUE=DATE:20260331\r\n"));
}
#[tokio::test]
async fn local_save_and_invitation_queue_are_atomic_and_retryable() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let queue = SyncQueue::new();
    sqlx::query("CREATE TRIGGER reject_invitation BEFORE INSERT ON sync_queue BEGIN SELECT RAISE(ABORT, 'queue unavailable'); END").execute(&pool).await.unwrap();
    let mut edit = input();
    edit.title = "Changed".into();
    edit.send_invites = true;
    assert!(save_event(&pool, &queue, edit.clone()).await.is_err());
    assert_eq!(
        CalendarRepository::new(&pool)
            .get_event("a", "event")
            .await
            .unwrap()
            .title,
        "Planning"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("DROP TRIGGER reject_invitation")
        .execute(&pool)
        .await
        .unwrap();
    save_event(&pool, &queue, edit.clone()).await.unwrap();
    save_event(&pool, &queue, edit).await.unwrap();
    let (status, payload): (String, String) =
        sqlx::query_as("SELECT status, payload FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "pending");
    let payload: SendActionPayload = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload.input.to, ["guest@example.com"]);
    use base64::Engine as _;
    let attachment = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(&payload.input.attachments[0].content_base64)
            .unwrap(),
    )
    .unwrap();
    assert!(attachment.contains("METHOD:REQUEST\r\n"));
    assert!(attachment.contains("SUMMARY:Changed\r\n"));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn unsupported_edits_leave_the_original_resource_untouched() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = raw(&pool).await.replace(
        "END:VEVENT",
        "RRULE:FREQ=DAILY;COUNT=3\r\nEXDATE:20260329T100000Z\r\nEND:VEVENT",
    );
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(&original)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.starts_at = "2026-03-28T09:00:00Z".into();
    edit.scope = RecurrenceScope::All;
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
    let mut edit = input();
    edit.attendees.clear();
    edit.scope = RecurrenceScope::All;
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
    assert_eq!(raw(&pool).await, original);
    sqlx::query("UPDATE calendar_events SET raw_ics = NULL WHERE id = 'event'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), input()).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
}

#[tokio::test]
async fn deleted_event_is_not_recreated_by_a_stale_editor() {
    let pool = pool().await;
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), input()).await,
        Err(SaveError::Calendar(CalendarError::EventNotFound))
    ));
}

/// An AUDIO alarm and more reminders than the editor shows (five).
const FOREIGN_ALARMS: &str = "BEGIN:VALARM\r\nACTION:AUDIO\r\nATTACH;FMTTYPE=audio/basic:https://example.com/bell.aud\r\nREPEAT:2\r\nDURATION:PT1M\r\nTRIGGER:-PT5M\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT7M\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT30M\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-P1D\r\nEND:VALARM\r\n";

#[tokio::test]
async fn editing_reminders_rewrites_only_the_ones_that_changed() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = raw(&pool)
        .await
        .replace("END:VEVENT", &format!("{FOREIGN_ALARMS}END:VEVENT"));
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(&original)
        .execute(&pool)
        .await
        .unwrap();
    // The editor shows 5, 10, 15, 30, 60; the user turns 10 into 20.
    let mut edit = input();
    edit.reminders = Some(vec![5, 15, 20, 30, 60]);
    save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    let ics = raw(&pool).await;
    for kept in [
        "ACTION:AUDIO\r\nATTACH;FMTTYPE=audio/basic:https://example.com/bell.aud\r\nREPEAT:2\r\nDURATION:PT1M\r\nTRIGGER:-PT5M",
        "ACTION:EMAIL\r\nTRIGGER:-PT7M",
        // The sixth reminder, which the editor never saw.
        "TRIGGER:-P1D",
        "TRIGGER:-PT20M",
    ] {
        assert!(ics.contains(kept), "{kept} missing in {ics}");
    }
    assert!(!ics.contains("TRIGGER:-PT10M"));
    assert_eq!(ics.matches("BEGIN:VALARM").count(), 7);
}

#[tokio::test]
async fn single_event_time_change_preserves_alarm_and_unknown_properties() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = raw(&pool).await.replace("END:VEVENT", "X-PRIVATE:keep\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nDESCRIPTION:Reminder\r\nTRIGGER:-PT15M\r\nEND:VALARM\r\nEND:VEVENT");
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(&original)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.starts_at = "2026-03-28T09:00:00Z".into();
    save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    let ics = raw(&pool).await;
    assert!(ics.contains("DTSTART:20260328T090000Z"));
    assert!(ics.contains("DESCRIPTION:Reminder"));
    assert!(ics.contains("X-PRIVATE:keep"));
}

async fn dav_server(status: u16) -> (String, tokio::task::JoinHandle<String>) {
    dav_server_with_hook(status, || async {}).await
}

async fn dav_server_with_hook<F, Fut>(
    status: u16,
    before_response: F,
) -> (String, tokio::task::JoinHandle<String>)
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        loop {
            let mut buffer = [0; 4096];
            let count = socket.read(&mut buffer).await.unwrap();
            assert!(count > 0);
            bytes.extend_from_slice(&buffer[..count]);
            if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&bytes[..end]);
                let length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if bytes.len() >= end + 4 + length {
                    break;
                }
            }
        }
        before_response().await;
        let response = format!("HTTP/1.1 {status} Result\r\nETag: \"v2\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8(bytes).unwrap()
    });
    (address, task)
}

async fn remote_event(pool: &SqlitePool, server: &str) {
    create_event(pool, input()).await;
    let config = crate::accounts::encrypt_account_config(
        "a",
        &serde_json::json!({"caldav": {"server": server, "username": "test", "password": "test"}})
            .to_string(),
    )
    .unwrap();
    sqlx::query("UPDATE accounts SET config = ? WHERE id = 'a'")
        .bind(config)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE calendar_events SET source = 'caldav', remote_href = ?, remote_etag = '\"v1\"' WHERE id = 'event'").bind(format!("{server}calendar/event.ics")).execute(pool).await.unwrap();
}

#[tokio::test]
async fn dav_put_preserves_guests_without_requesting_email_invitations() {
    let pool = pool().await;
    let (server, request) = dav_server(204).await;
    remote_event(&pool, &server).await;
    let mut edit = input();
    edit.title = "Remote edit".into();
    let saved = save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    let request = tokio::time::timeout(std::time::Duration::from_secs(5), request)
        .await
        .unwrap()
        .unwrap();
    assert!(request.starts_with("PUT /calendar/event.ics "));
    assert!(request.to_ascii_lowercase().contains("if-match: \"v1\""));
    assert!(request.contains("mailto:guest@example.com"));
    assert!(request.contains("SUMMARY:Remote edit"));
    assert!(!request.contains("METHOD:REQUEST"));
    assert_eq!(saved.source, "caldav");
    assert_eq!(saved.attendees_json, "[\"guest@example.com\"]");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn dav_conflict_does_not_change_the_local_event_or_queue_mail() {
    let pool = pool().await;
    let (server, request) = dav_server(412).await;
    remote_event(&pool, &server).await;
    let original = raw(&pool).await;
    let mut edit = input();
    edit.title = "Conflict".into();
    edit.send_invites = true;
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Remote(_))
    ));
    request.await.unwrap();
    assert_eq!(raw(&pool).await, original);
    assert_eq!(
        CalendarRepository::new(&pool)
            .get_event("a", "event")
            .await
            .unwrap()
            .title,
        "Planning"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_queue")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn remote_commit_followed_by_local_failure_requires_sync() {
    let pool = pool().await;
    let (server, request) = dav_server(204).await;
    remote_event(&pool, &server).await;
    sqlx::query("CREATE TRIGGER reject_event BEFORE UPDATE ON calendar_events BEGIN SELECT RAISE(ABORT, 'local write failed'); END").execute(&pool).await.unwrap();
    let mut edit = input();
    edit.title = "Saved remotely".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::RemoteCommittedLocalFailed(_))
    ));
    request.await.unwrap();
    assert_eq!(
        CalendarRepository::new(&pool)
            .get_event("a", "event")
            .await
            .unwrap()
            .title,
        "Planning"
    );
}

#[tokio::test]
async fn remote_events_need_a_version_and_cannot_be_downgraded_to_local() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    sqlx::query("UPDATE calendar_events SET source = 'caldav', remote_href = 'https://calendar.example/event.ics', remote_etag = NULL WHERE id = 'event'").execute(&pool).await.unwrap();
    let mut edit = input();
    edit.title = "Unsafe".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit.clone()).await,
        Err(SaveError::Validation(
            "backend.errors.calendarRemoteUnavailable"
        ))
    ));
    sqlx::query("UPDATE calendar_events SET remote_etag = '\"v1\"' WHERE id = 'event'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarRemoteUnavailable"
        ))
    ));
    assert_eq!(
        CalendarRepository::new(&pool)
            .get_event("a", "event")
            .await
            .unwrap()
            .source,
        "caldav"
    );
}

#[tokio::test]
async fn cannot_replace_another_organizers_event_or_reset_its_sequence() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = raw(&pool).await;
    let foreign = original.replace("mailto:me@example.com", "mailto:organizer@example.com");
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(&foreign)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.title = "Unsafe".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit.clone()).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
    let invalid_sequence = original.replace("END:VEVENT", "SEQUENCE:not-a-number\r\nEND:VEVENT");
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(&invalid_sequence)
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
    assert_eq!(raw(&pool).await, invalid_sequence);
}

#[tokio::test]
async fn deletion_conflict_leaves_the_local_event_available_for_sync() {
    let pool = pool().await;
    let (server, request) = dav_server(412).await;
    remote_event(&pool, &server).await;
    assert!(matches!(
        delete_event(
            &pool,
            &SyncQueue::new(),
            "event",
            Some(RecurrenceScope::All)
        )
        .await,
        Err(SaveError::Remote(_))
    ));
    let request = request.await.unwrap();
    assert!(request.starts_with("DELETE /calendar/event.ics "));
    assert!(request.to_ascii_lowercase().contains("if-match: \"v1\""));
    assert!(CalendarRepository::new(&pool)
        .get_event("a", "event")
        .await
        .is_ok());
}

#[tokio::test]
async fn legacy_offset_all_day_inputs_keep_the_written_date_across_dst() {
    for (start, end, expected_start, expected_end) in [
        (
            "2026-03-29T00:00:00+01:00",
            "2026-03-30T00:00:00+02:00",
            "20260329",
            "20260330",
        ),
        (
            "2026-10-25T00:00:00+02:00",
            "2026-10-26T00:00:00+01:00",
            "20261025",
            "20261026",
        ),
        (
            "2026-03-08T00:00:00-08:00",
            "2026-03-09T00:00:00-07:00",
            "20260308",
            "20260309",
        ),
        (
            "2026-11-01T00:00:00-07:00",
            "2026-11-02T00:00:00-08:00",
            "20261101",
            "20261102",
        ),
    ] {
        let pool = pool().await;
        let mut event = input();
        event.all_day = true;
        event.starts_at = start.into();
        event.ends_at = end.into();
        create_event(&pool, event).await;
        let ics = raw(&pool).await;
        assert!(
            ics.contains(&format!("DTSTART;VALUE=DATE:{expected_start}\r\n")),
            "{ics}"
        );
        assert!(
            ics.contains(&format!("DTEND;VALUE=DATE:{expected_end}\r\n")),
            "{ics}"
        );
    }
}

#[tokio::test]
async fn title_edit_preserves_the_stored_participant_projection() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let attendees = r#"[{"email":"guest@example.com","partstat":"ACCEPTED","name":"Guest"}]"#;
    sqlx::query("UPDATE calendar_events SET attendees_json = ? WHERE id = 'event'")
        .bind(attendees)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.title = "Updated".into();
    let saved = save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    assert_eq!(saved.attendees_json, attendees);
    assert!(raw(&pool).await.contains("mailto:guest@example.com"));
}

#[tokio::test]
async fn editing_text_retains_language_and_quoted_vendor_parameters() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = raw(&pool).await.replace(
        "SUMMARY:Planning",
        "SUMMARY;LANGUAGE=en;X-VENDOR=\"a:b\":Planning",
    );
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(original)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.title = "Changed".into();
    save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    assert!(raw(&pool)
        .await
        .contains("SUMMARY;LANGUAGE=en;X-VENDOR=\"a:b\":Changed"));
}

#[tokio::test]
async fn moving_a_single_zoned_event_keeps_its_timezone_across_dst() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = raw(&pool)
        .await
        .replace(
            "DTSTART:20260328T100000Z",
            "DTSTART;TZID=Europe/Berlin:20260328T110000",
        )
        .replace(
            "DTEND:20260328T110000Z",
            "DTEND;TZID=Europe/Berlin:20260328T120000",
        );
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(original)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.starts_at = "2026-03-29T09:00:00Z".into();
    edit.ends_at = "2026-03-29T10:00:00Z".into();
    save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    let ics = raw(&pool).await;
    assert!(ics.contains("DTSTART;TZID=Europe/Berlin:20260329T110000"));
    assert!(ics.contains("DTEND;TZID=Europe/Berlin:20260329T120000"));
}

async fn single_zoned_event(pool: &SqlitePool, zone: chrono_tz::Tz) -> String {
    let event = input();
    create_event(pool, event.clone()).await;
    let mut original = raw(pool).await;
    for (key, value) in [("DTSTART", &event.starts_at), ("DTEND", &event.ends_at)] {
        let instant = chrono::DateTime::parse_from_rfc3339(value).unwrap();
        original = original.replace(
            &format!("{key}:{}", instant.format("%Y%m%dT%H%M%SZ")),
            &format!(
                "{key};TZID={zone}:{}",
                instant.with_timezone(&zone).format("%Y%m%dT%H%M%S")
            ),
        );
    }
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(&original)
        .execute(pool)
        .await
        .unwrap();
    original
}

#[tokio::test]
async fn zoned_fall_back_second_occurrence_is_rejected_without_changing_event_or_queue() {
    for (zone, first, second, end) in [
        (
            chrono_tz::Europe::Berlin,
            "2026-10-25T00:15:00Z",
            "2026-10-25T01:15:00Z",
            "2026-10-25T01:45:00Z",
        ),
        (
            chrono_tz::America::Los_Angeles,
            "2026-11-01T08:15:00Z",
            "2026-11-01T09:15:00Z",
            "2026-11-01T09:45:00Z",
        ),
    ] {
        let pool = pool().await;
        let original = single_zoned_event(&pool, zone).await;
        let repository = CalendarRepository::new(&pool);
        let before = repository.get_event("a", "event").await.unwrap();
        // Check DTSTART, then a representable DTSTART with an ambiguous DTEND.
        for start in [second, first] {
            let mut edit = input();
            edit.starts_at = start.into();
            edit.ends_at = end.into();
            edit.send_invites = true;
            assert!(
                matches!(
                    save_event(&pool, &SyncQueue::new(), edit).await,
                    Err(SaveError::Validation(
                        "backend.errors.calendarEditUnsupported"
                    ))
                ),
                "{zone}: {start} to {end}"
            );
            assert_eq!(raw(&pool).await, original);
            let after = repository.get_event("a", "event").await.unwrap();
            assert_eq!(after.starts_at, before.starts_at);
            assert_eq!(after.ends_at, before.ends_at);
            assert_eq!(after.updated_at, before.updated_at);
            assert_eq!(
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sync_queue")
                    .fetch_one(&pool)
                    .await
                    .unwrap(),
                0
            );
        }
    }
}

#[tokio::test]
async fn zoned_fall_back_first_occurrence_round_trips_without_shifting() {
    for (zone, start, end) in [
        (
            chrono_tz::Europe::Berlin,
            "2026-10-25T00:15:00Z",
            "2026-10-25T00:45:00Z",
        ),
        (
            chrono_tz::America::Los_Angeles,
            "2026-11-01T08:15:00Z",
            "2026-11-01T08:45:00Z",
        ),
    ] {
        let pool = pool().await;
        single_zoned_event(&pool, zone).await;
        let mut edit = input();
        edit.starts_at = start.into();
        edit.ends_at = end.into();
        save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
        let ics = raw(&pool).await;
        assert!(ics.contains(&format!("DTSTART;TZID={zone}:")));
        assert!(ics.contains(&format!("DTEND;TZID={zone}:")));
        let parsed = crate::email::calendar::parse_invite(&ics).unwrap();
        assert_eq!(parsed.starts_at.as_deref(), Some(start));
        assert_eq!(parsed.ends_at.as_deref(), Some(end));
    }
}

#[tokio::test]
async fn floating_and_unknown_zone_time_changes_are_refused_without_loss() {
    for start in [
        "DTSTART:20260328T100000",
        "DTSTART;TZID=Custom/Zone:20260328T100000",
    ] {
        let pool = pool().await;
        create_event(&pool, input()).await;
        let original = raw(&pool).await.replace("DTSTART:20260328T100000Z", start);
        sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
            .bind(&original)
            .execute(&pool)
            .await
            .unwrap();
        let mut edit = input();
        edit.starts_at = "2026-03-28T09:00:00Z".into();
        assert!(matches!(
            save_event(&pool, &SyncQueue::new(), edit).await,
            Err(SaveError::Validation(
                "backend.errors.calendarEditUnsupported"
            ))
        ));
        assert_eq!(raw(&pool).await, original);
    }
}

#[tokio::test]
async fn a_display_fallback_end_cannot_overwrite_duration_only_events() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = raw(&pool)
        .await
        .replace("DTEND:20260328T110000Z", "DURATION:PT2H");
    sqlx::query("UPDATE calendar_events SET raw_ics = ?, ends_at = starts_at WHERE id = 'event'")
        .bind(&original)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.title = "New title".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
    assert_eq!(raw(&pool).await, original);
}

#[tokio::test]
async fn whitespace_etags_cannot_trigger_an_unconditional_put() {
    let pool = pool().await;
    let (server, request) = dav_server(204).await;
    remote_event(&pool, &server).await;
    sqlx::query("UPDATE calendar_events SET remote_etag = '   ' WHERE id = 'event'")
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.title = "Unsafe".into();
    let result = save_event(&pool, &SyncQueue::new(), edit).await;
    request.abort();
    assert!(matches!(
        result,
        Err(SaveError::Validation(
            "backend.errors.calendarRemoteUnavailable"
        ))
    ));
    assert_eq!(
        CalendarRepository::new(&pool)
            .get_event("a", "event")
            .await
            .unwrap()
            .title,
        "Planning"
    );
}

#[tokio::test]
async fn a_stale_editor_cannot_overwrite_fields_refreshed_by_sync() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let original = CalendarRepository::new(&pool)
        .get_event("a", "event")
        .await
        .unwrap();
    let newer = raw(&pool).await.replace(
        "SUMMARY:Planning",
        "SUMMARY:Synced title\r\nLOCATION:New location",
    );
    sqlx::query("UPDATE calendar_events SET title = 'Synced title', location = 'New location', raw_ics = ?, updated_at = 'new-version' WHERE id = 'event'")
        .bind(&newer).execute(&pool).await.unwrap();
    let mut edit = input();
    edit.expected_updated_at = Some(original.updated_at);
    edit.title = "My title".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Calendar(CalendarError::EventChanged))
    ));
    assert_eq!(raw(&pool).await, newer);
    assert_eq!(
        CalendarRepository::new(&pool)
            .get_event("a", "event")
            .await
            .unwrap()
            .location
            .as_deref(),
        Some("New location")
    );
}

#[tokio::test]
async fn unchanged_writes_keep_the_editor_revision_but_changes_advance_it() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    sqlx::query("UPDATE calendar_events SET updated_at = 'original-version' WHERE id = 'event'")
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.expected_updated_at = Some("original-version".into());
    let same = save_event(&pool, &SyncQueue::new(), edit.clone())
        .await
        .unwrap();
    assert_eq!(same.updated_at, "original-version");
    edit.title = "Changed".into();
    let changed = save_event(&pool, &SyncQueue::new(), edit).await.unwrap();
    assert_ne!(changed.updated_at, "original-version");
}

#[tokio::test]
async fn sync_during_a_put_cannot_be_overwritten_by_its_late_local_commit() {
    let pool = pool().await;
    let hook_pool = pool.clone();
    let (server, request) = dav_server_with_hook(204, move || async move {
        let newer = raw(&hook_pool).await.replace("SUMMARY:Planning", "SUMMARY:Newer sync");
        sqlx::query("UPDATE calendar_events SET title = 'Newer sync', raw_ics = ?, remote_etag = '\"v3\"', updated_at = 'new-version' WHERE id = 'event'")
            .bind(newer).execute(&hook_pool).await.unwrap();
    }).await;
    remote_event(&pool, &server).await;
    let mut edit = input();
    edit.title = "My title".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::RemoteCommittedLocalFailed(
            CalendarError::EventChanged
        ))
    ));
    request.await.unwrap();
    let current = CalendarRepository::new(&pool)
        .event_edit_state("a", "event")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.event.title, "Newer sync");
    assert_eq!(current.remote_etag.as_deref(), Some("\"v3\""));
    assert!(current.raw_ics.unwrap().contains("SUMMARY:Newer sync"));
}

#[tokio::test]
async fn concurrent_local_edits_of_one_revision_have_a_single_winner() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let current = CalendarRepository::new(&pool)
        .get_event("a", "event")
        .await
        .unwrap();
    let mut first = input();
    first.expected_updated_at = Some(current.updated_at.clone());
    first.title = "First".into();
    let mut second = first.clone();
    second.title = "Second".into();
    let queue = SyncQueue::new();
    let (first, second) = tokio::join!(
        save_event(&pool, &queue, first),
        save_event(&pool, &queue, second)
    );
    assert_eq!(usize::from(first.is_ok()) + usize::from(second.is_ok()), 1);
    let loser = if first.is_err() { first } else { second };
    assert!(matches!(
        loser,
        Err(SaveError::Calendar(CalendarError::EventChanged))
    ));
}

#[tokio::test]
async fn embedded_timezone_definitions_survive_text_edits_but_block_time_changes() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let timezone = "BEGIN:VTIMEZONE\r\nTZID:Europe/Berlin\r\nBEGIN:STANDARD\r\nDTSTART:19700101T000000\r\nTZOFFSETFROM:+0300\r\nTZOFFSETTO:+0300\r\nEND:STANDARD\r\nEND:VTIMEZONE\r\n";
    let original = raw(&pool)
        .await
        .replace("BEGIN:VEVENT", &format!("{timezone}BEGIN:VEVENT"))
        .replace(
            "DTSTART:20260328T100000Z",
            "DTSTART;TZID=Europe/Berlin:20260328T110000",
        )
        .replace(
            "DTEND:20260328T110000Z",
            "DTEND;TZID=Europe/Berlin:20260328T120000",
        );
    sqlx::query("UPDATE calendar_events SET raw_ics = ? WHERE id = 'event'")
        .bind(&original)
        .execute(&pool)
        .await
        .unwrap();
    let mut edit = input();
    edit.title = "New title".into();
    save_event(&pool, &SyncQueue::new(), edit.clone())
        .await
        .unwrap();
    let before_move = raw(&pool).await;
    assert!(before_move.contains(timezone));
    assert!(before_move.contains("SUMMARY:New title"));

    // A resource's definition can differ from the system's IANA database even
    // when its TZID has a familiar name. Do not reinterpret that definition.
    edit.starts_at = "2026-03-28T12:00:00Z".into();
    edit.ends_at = "2026-03-28T13:00:00Z".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
    assert_eq!(raw(&pool).await, before_move);
}

#[tokio::test]
async fn all_day_sync_writes_keep_date_boundaries_and_editor_revision() {
    let pool = pool().await;
    let mut edit = input();
    edit.all_day = true;
    edit.starts_at = "2026-03-28".into();
    edit.ends_at = "2026-03-31".into();
    create_event(&pool, edit.clone()).await;
    sqlx::query("UPDATE calendar_events SET updated_at = 'original-version' WHERE id = 'event'")
        .execute(&pool)
        .await
        .unwrap();
    let repository = CalendarRepository::new(&pool);
    let state = repository
        .event_edit_state("a", "event")
        .await
        .unwrap()
        .unwrap();
    let mirrored = repository
        .upsert_event(CalendarEventWrite {
            id: "event",
            account_id: "a",
            uid: &state.event.uid,
            title: &state.event.title,
            description: state.event.description.as_deref(),
            location: state.event.location.as_deref(),
            starts_at: "2026-03-28T00:00:00Z",
            ends_at: "2026-03-31T00:00:00Z",
            all_day: true,
            attendees_json: &state.event.attendees_json,
            source: &state.event.source,
            remote_href: state.remote_href.as_deref(),
            remote_etag: state.remote_etag.as_deref(),
            collection_href: state.event.collection_href.as_deref(),
            raw_ics: state.raw_ics.as_deref(),
            flags: Default::default(),
            reminders_json: state.event.reminders_json.as_deref(),
            response_status: None,
        })
        .await
        .unwrap();
    assert_eq!(mirrored.starts_at, "2026-03-28");
    assert_eq!(mirrored.ends_at, "2026-03-31");
    assert_eq!(mirrored.updated_at, "original-version");
    edit.expected_updated_at = Some(mirrored.updated_at);
    edit.title = "After sync".into();
    assert_eq!(
        save_event(&pool, &SyncQueue::new(), edit)
            .await
            .unwrap()
            .title,
        "After sync"
    );
}

fn series_input(count: u32) -> EventInput {
    let first = (Utc::now() + Duration::days(1))
        .date_naive()
        .and_hms_opt(8, 0, 0)
        .unwrap()
        .and_utc();
    EventInput {
        id: None,
        title: "Standup".into(),
        starts_at: first.to_rfc3339(),
        ends_at: (first + Duration::minutes(30)).to_rfc3339(),
        attendees: Vec::new(),
        reminders: Some(vec![15]),
        recurrence: Some(RecurrenceInput {
            frequency: "daily".into(),
            interval: 1,
            weekdays: Vec::new(),
            until: None,
            count: Some(count),
        }),
        time_zone: Some("Europe/Berlin".into()),
        ..input()
    }
}

async fn listed(pool: &SqlitePool) -> Vec<CalendarEventRecord> {
    list_events(pool, Some("a")).await.unwrap()
}

/// The `n`th occurrence as the grid hands it back, with the series' revision.
fn occurrence(events: &[CalendarEventRecord], n: usize, scope: RecurrenceScope) -> EventInput {
    let event = &events[n];
    EventInput {
        id: Some(event.id.clone()),
        expected_updated_at: Some(event.updated_at.clone()),
        title: event.title.clone(),
        starts_at: event.starts_at.clone(),
        ends_at: event.ends_at.clone(),
        scope,
        reminders: None,
        recurrence: None,
        ..series_input(1)
    }
}

#[tokio::test]
async fn a_new_series_is_written_in_its_zone_with_its_alarm_and_listed_by_occurrence() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(4)).await.unwrap();
    let raw: String = sqlx::query_scalar("SELECT raw_ics FROM calendar_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(raw.contains("RRULE:FREQ=DAILY;COUNT=4\r\n"));
    assert!(raw.contains("DTSTART;TZID=Europe/Berlin:"));
    assert!(raw.contains("TRIGGER:-PT15M\r\n"));
    let events = listed(&pool).await;
    assert_eq!(events.len(), 4);
    assert!(events.iter().all(|event| event.id.contains("#occ:")));
    assert!(events.iter().all(|event| event.recurrence_instance == 1));
    assert_eq!(events[0].reminders_json.as_deref(), Some("[15]"));
    assert_ne!(events[0].starts_at, events[1].starts_at);
}

#[tokio::test]
async fn one_occurrence_can_be_changed_or_dropped_without_touching_the_others() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(4)).await.unwrap();
    let events = listed(&pool).await;
    let mut edit = occurrence(&events, 1, RecurrenceScope::This);
    edit.title = "Moved".into();
    save_event(&pool, &queue, edit).await.unwrap();
    let after = listed(&pool).await;
    assert_eq!(after.len(), 4);
    assert_eq!(
        after
            .iter()
            .map(|event| event.title.as_str())
            .collect::<Vec<_>>(),
        ["Standup", "Moved", "Standup", "Standup"]
    );

    delete_event(&pool, &queue, &after[2].id, Some(RecurrenceScope::This))
        .await
        .unwrap();
    assert_eq!(listed(&pool).await.len(), 3);
}

#[tokio::test]
async fn this_and_the_following_split_the_series_and_keep_the_count() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(4)).await.unwrap();
    let events = listed(&pool).await;
    let mut edit = occurrence(&events, 1, RecurrenceScope::Following);
    edit.title = "Renamed".into();
    save_event(&pool, &queue, edit).await.unwrap();
    let after = listed(&pool).await;
    assert_eq!(after.len(), 4);
    assert_eq!(
        after
            .iter()
            .map(|event| event.title.as_str())
            .collect::<Vec<_>>(),
        ["Standup", "Renamed", "Renamed", "Renamed"]
    );
    // Two resources now: the old one ended, the new one carries on.
    let rules: Vec<String> =
        sqlx::query_scalar("SELECT raw_ics FROM calendar_events ORDER BY created_at")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(rules.iter().any(|raw| raw.contains("UNTIL=")));
    assert!(rules.iter().any(|raw| raw.contains("COUNT=3")));

    // Dropping the tail of the new series leaves the old one alone.
    delete_event(
        &pool,
        &queue,
        &after[2].id,
        Some(RecurrenceScope::Following),
    )
    .await
    .unwrap();
    assert_eq!(listed(&pool).await.len(), 2);
    delete_event(&pool, &queue, &after[0].id, Some(RecurrenceScope::All))
        .await
        .unwrap();
    assert_eq!(listed(&pool).await.len(), 1);
}

#[tokio::test]
async fn a_series_moves_as_a_whole_unless_it_has_exceptions() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(3)).await.unwrap();
    let events = listed(&pool).await;
    let mut edit = occurrence(&events, 1, RecurrenceScope::All);
    let later = DateTime::parse_from_rfc3339(&edit.starts_at).unwrap() + Duration::hours(2);
    edit.starts_at = later.to_rfc3339();
    edit.ends_at = (later + Duration::minutes(30)).to_rfc3339();
    save_event(&pool, &queue, edit).await.unwrap();
    let after = listed(&pool).await;
    assert_eq!(after.len(), 3);
    for (before, now) in events.iter().zip(&after) {
        let moved = DateTime::parse_from_rfc3339(&now.starts_at).unwrap()
            - DateTime::parse_from_rfc3339(&before.starts_at).unwrap();
        assert_eq!(moved, Duration::hours(2));
    }

    // With an override in place a move would strand it: refused.
    let mut change = occurrence(&after, 0, RecurrenceScope::This);
    change.title = "Special".into();
    save_event(&pool, &queue, change).await.unwrap();
    let after = listed(&pool).await;
    let mut shift = occurrence(&after, 1, RecurrenceScope::All);
    let later = DateTime::parse_from_rfc3339(&shift.starts_at).unwrap() + Duration::hours(1);
    shift.starts_at = later.to_rfc3339();
    shift.ends_at = (later + Duration::minutes(30)).to_rfc3339();
    assert!(matches!(
        save_event(&pool, &queue, shift).await,
        Err(SaveError::Validation(
            "backend.errors.calendarEditUnsupported"
        ))
    ));
}

#[tokio::test]
async fn reminders_and_rules_are_checked_before_anything_is_written() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    for bad in [
        EventInput {
            reminders: Some(vec![-5]),
            ..series_input(2)
        },
        EventInput {
            time_zone: Some("Mars/Base".into()),
            ..series_input(2)
        },
        EventInput {
            recurrence: Some(RecurrenceInput {
                frequency: "hourly".into(),
                interval: 1,
                weekdays: Vec::new(),
                until: None,
                count: None,
            }),
            ..series_input(2)
        },
    ] {
        assert!(matches!(
            save_event(&pool, &queue, bad).await,
            Err(SaveError::Validation(_))
        ));
    }
    assert!(listed(&pool).await.is_empty());
}

#[tokio::test]
async fn an_omitted_scope_never_deletes_a_whole_series() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(4)).await.unwrap();
    let events = listed(&pool).await;
    // A legacy call on one occurrence stays on that occurrence.
    delete_event(&pool, &queue, &events[1].id, None)
        .await
        .unwrap();
    assert_eq!(listed(&pool).await.len(), 3);
    // The master's own id needs an explicit All.
    let master: String = sqlx::query_scalar("SELECT id FROM calendar_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(matches!(
        delete_event(&pool, &queue, &master, None).await,
        Err(SaveError::Validation(
            "backend.errors.calendarScopeRequired"
        ))
    ));
    // A mangled occurrence suffix is refused, not read as "the series".
    for id in [format!("{master}#occ:garbage"), format!("{master}#occ:")] {
        assert!(matches!(
            delete_event(&pool, &queue, &id, Some(RecurrenceScope::All)).await,
            Err(SaveError::Validation(
                "backend.errors.calendarOccurrenceInvalid"
            ))
        ));
    }
    assert_eq!(listed(&pool).await.len(), 3);
    delete_event(&pool, &queue, &master, Some(RecurrenceScope::All))
        .await
        .unwrap();
    assert!(listed(&pool).await.is_empty());
}

async fn google_pool(scope: &str) -> SqlitePool {
    let pool = pool().await;
    let config = serde_json::json!({
        "oauth": { "provider": "gmail", "scope": scope, "access_token": "t" }
    })
    .to_string();
    let config = crate::accounts::encrypt_account_config("a", &config).unwrap();
    sqlx::query("UPDATE accounts SET provider = 'gmail', config = ? WHERE id = 'a'")
        .bind(config)
        .execute(&pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
async fn a_new_event_of_a_google_calendar_without_write_access_is_not_saved_locally() {
    let pool = google_pool("https://www.googleapis.com/auth/calendar.readonly").await;
    let mut event = input();
    event.id = None;
    let result = save_event(&pool, &SyncQueue::new(), event).await;
    assert!(matches!(
        result,
        Err(SaveError::Validation(
            "backend.errors.googleCalendarWriteAccessMissing"
        ))
    ));
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM calendar_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

/// A Gmail account from before grants were recorded: no scope in its token.
async fn legacy_google_pool(mirrored: bool) -> SqlitePool {
    let pool = pool().await;
    let body =
        serde_json::json!({ "oauth": { "provider": "gmail", "access_token": "t" } }).to_string();
    let sealed = seal("a", &body).unwrap();
    sqlx::query("UPDATE accounts SET provider = 'gmail', config = ? WHERE id = 'a'")
        .bind(sealed)
        .execute(&pool)
        .await
        .unwrap();
    if mirrored {
        sqlx::query(
            "INSERT INTO calendar_events (id, account_id, uid, title, starts_at, ends_at, all_day, attendees_json, source, created_at, updated_at)
             VALUES ('g1', 'a', 'g1@google.com', 'Mirrored', '2031-01-01T10:00:00Z', '2031-01-01T11:00:00Z', 0, '[]', 'google', 'now', 'now')",
        )
        .execute(&pool)
        .await
        .unwrap();
    }
    pool
}

#[tokio::test]
async fn a_legacy_google_account_with_a_mirror_is_asked_for_consent_not_saved_locally() {
    let pool = legacy_google_pool(true).await;
    let mut event = input();
    event.id = None;
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), event).await,
        Err(SaveError::Validation(
            "backend.errors.googleCalendarWriteAccessMissing"
        ))
    ));
    let local: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM calendar_events WHERE source = 'local'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(local, 0);
}

#[tokio::test]
async fn a_legacy_gmail_account_without_a_mirror_still_saves_locally() {
    let pool = legacy_google_pool(false).await;
    let mut event = input();
    event.id = None;
    save_event(&pool, &SyncQueue::new(), event).await.unwrap();
}

#[tokio::test]
async fn a_gmail_account_without_a_calendar_keeps_saving_locally() {
    let pool = google_pool("https://www.googleapis.com/auth/gmail.modify").await;
    let mut event = input();
    event.id = None;
    save_event(&pool, &SyncQueue::new(), event).await.unwrap();
}

async fn series_raw(pool: &SqlitePool) -> String {
    sqlx::query_scalar("SELECT raw_ics FROM calendar_events ORDER BY created_at LIMIT 1")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A CalDAV server that answers each request with the next status and keeps the requests.
async fn dav_recorder(
    statuses: Vec<u16>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}/", listener.local_addr().unwrap());
    let log: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
    let seen = log.clone();
    tokio::spawn(async move {
        for status in statuses {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut bytes = Vec::new();
            loop {
                let mut buffer = [0; 4096];
                let count = socket.read(&mut buffer).await.unwrap_or(0);
                if count == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..count]);
                if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                    let length = headers
                        .lines()
                        .find_map(|line| {
                            line.strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            seen.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&bytes).to_string());
            let response = format!(
                "HTTP/1.1 {status} Result\r\nETag: \"v2\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    (address, log)
}

/// The series of `series_input` as a CalDAV resource in `<server>work/`.
async fn remote_series(pool: &SqlitePool, server: &str, input: EventInput) {
    save_event(pool, &SyncQueue::new(), input).await.unwrap();
    let config = crate::accounts::encrypt_account_config(
        "a",
        &serde_json::json!({"caldav": {"server": server, "username": "test", "password": "test"}})
            .to_string(),
    )
    .unwrap();
    sqlx::query("UPDATE accounts SET config = ? WHERE id = 'a'")
        .bind(config)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE calendar_events SET source = 'caldav', remote_href = ?, remote_etag = '\"v1\"', collection_href = ?")
        .bind(format!("{server}work/series.ics"))
        .bind(format!("{server}work/"))
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_caldav_series_is_never_split_and_nothing_reaches_the_server() {
    let pool = pool().await;
    let (server, log) = dav_recorder(vec![]).await;
    remote_series(&pool, &server, series_input(4)).await;
    let before = series_raw(&pool).await;
    let events = listed(&pool).await;
    let mut edit = occurrence(&events, 1, RecurrenceScope::Following);
    edit.title = "Renamed".into();
    assert!(matches!(
        save_event(&pool, &SyncQueue::new(), edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarFollowingRemoteUnsupported"
        ))
    ));
    assert!(matches!(
        delete_event(
            &pool,
            &SyncQueue::new(),
            &events[1].id,
            Some(RecurrenceScope::Following)
        )
        .await,
        Err(SaveError::Validation(
            "backend.errors.calendarFollowingRemoteUnsupported"
        ))
    ));
    assert!(log.lock().unwrap().is_empty());
    assert_eq!(series_raw(&pool).await, before);
    assert_eq!(listed(&pool).await.len(), 4);
}

#[tokio::test]
async fn a_single_event_scope_never_reaches_the_series_master() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(4)).await.unwrap();
    let before = series_raw(&pool).await;
    let master: String = sqlx::query_scalar("SELECT id FROM calendar_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    // An explicit This on the bare master id is an error, not the series.
    assert!(matches!(
        delete_event(&pool, &queue, &master, Some(RecurrenceScope::This)).await,
        Err(SaveError::Validation(
            "backend.errors.calendarOccurrenceInvalid"
        ))
    ));
    // An edit without an occurrence is an error unless it says All.
    let events = listed(&pool).await;
    let mut bare = occurrence(&events, 1, RecurrenceScope::This);
    bare.id = Some(master.clone());
    bare.title = "Hijacked".into();
    assert!(matches!(
        save_event(&pool, &queue, bare.clone()).await,
        Err(SaveError::Validation(
            "backend.errors.calendarOccurrenceInvalid"
        ))
    ));
    assert_eq!(series_raw(&pool).await, before);
    bare.scope = RecurrenceScope::All;
    bare.starts_at = events[0].starts_at.clone();
    bare.ends_at = events[0].ends_at.clone();
    save_event(&pool, &queue, bare).await.unwrap();
    assert!(series_raw(&pool).await.contains("SUMMARY:Hijacked"));
}

#[tokio::test]
async fn a_set_of_extra_dates_is_a_series_for_the_scope_rules() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(1)).await.unwrap();
    let raw = series_raw(&pool)
        .await
        .replace("RRULE:FREQ=DAILY;COUNT=1\r\n", "RDATE:20310101T080000Z\r\n");
    assert!(raw.contains("RDATE:"));
    sqlx::query("UPDATE calendar_events SET raw_ics = ?")
        .bind(&raw)
        .execute(&pool)
        .await
        .unwrap();
    let id: String = sqlx::query_scalar("SELECT id FROM calendar_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(matches!(
        delete_event(&pool, &queue, &id, Some(RecurrenceScope::This)).await,
        Err(SaveError::Validation(
            "backend.errors.calendarOccurrenceInvalid"
        ))
    ));
    assert_eq!(series_raw(&pool).await, raw);
}

#[tokio::test]
async fn renaming_a_moved_occurrence_for_all_does_not_move_the_series() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(4)).await.unwrap();
    let events = listed(&pool).await;
    let master_start = events[0].starts_at.clone();
    let planned_second = events[1].starts_at.clone();
    // The second occurrence moves two hours later, on its own.
    let mut moved = occurrence(&events, 1, RecurrenceScope::This);
    let later = DateTime::parse_from_rfc3339(&moved.starts_at).unwrap() + Duration::hours(2);
    moved.starts_at = later.to_rfc3339();
    moved.ends_at = (later + Duration::minutes(30)).to_rfc3339();
    save_event(&pool, &queue, moved).await.unwrap();
    let events = listed(&pool).await;
    assert_ne!(events[1].starts_at, planned_second);
    // Renaming it for the whole series keeps the series where it was.
    let mut rename = occurrence(&events, 1, RecurrenceScope::All);
    rename.title = "Renamed".into();
    rename.expected_updated_at = None;
    save_event(&pool, &queue, rename).await.unwrap();
    let after = listed(&pool).await;
    assert_eq!(after[0].starts_at, master_start);
    assert_eq!(after[0].title, "Renamed");
}

#[tokio::test]
async fn a_split_keeps_guests_alarms_and_the_exceptions_after_it() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    let mut series = series_input(4);
    series.attendees = vec!["guest@example.com".into()];
    save_event(&pool, &queue, series).await.unwrap();
    let events = listed(&pool).await;
    let mut special = occurrence(&events, 2, RecurrenceScope::This);
    special.title = "Special".into();
    special.attendees = vec!["guest@example.com".into()];
    save_event(&pool, &queue, special).await.unwrap();
    let events = listed(&pool).await;
    let mut edit = occurrence(&events, 1, RecurrenceScope::Following);
    edit.title = "Renamed".into();
    edit.attendees = vec!["guest@example.com".into()];
    save_event(&pool, &queue, edit).await.unwrap();
    let after = listed(&pool).await;
    assert_eq!(
        after
            .iter()
            .map(|event| event.title.as_str())
            .collect::<Vec<_>>(),
        ["Standup", "Renamed", "Special", "Renamed"]
    );
    let resources: Vec<String> =
        sqlx::query_scalar("SELECT raw_ics FROM calendar_events ORDER BY created_at")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(resources.len(), 2);
    let continued = resources
        .iter()
        .find(|raw| raw.contains("SUMMARY:Renamed"))
        .unwrap();
    assert!(continued.contains("mailto:guest@example.com"));
    assert!(continued.contains("TRIGGER:-PT15M"));
    assert!(continued.contains("RECURRENCE-ID"));
    // The exception moved with its half: the ended series no longer holds it.
    let ended = resources.iter().find(|raw| raw.contains("UNTIL=")).unwrap();
    assert!(!ended.contains("RECURRENCE-ID"));
}

#[tokio::test]
async fn an_exception_is_edited_in_place_and_keeps_what_the_edit_does_not_touch() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(3)).await.unwrap();
    let events = listed(&pool).await;
    let mut first = occurrence(&events, 1, RecurrenceScope::This);
    first.title = "One".into();
    save_event(&pool, &queue, first).await.unwrap();
    // Another client adds an attachment, a reply status and its own alarm to the exception.
    let raw_now = series_raw(&pool).await;
    let patched = raw_now.replace(
        "SUMMARY:One\r\n",
        "SUMMARY:One\r\nATTACH:https://example.com/a.pdf\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:me@example.com\r\n",
    );
    assert_ne!(patched, raw_now);
    sqlx::query("UPDATE calendar_events SET raw_ics = ?")
        .bind(&patched)
        .execute(&pool)
        .await
        .unwrap();
    let events = listed(&pool).await;
    let mut again = occurrence(&events, 1, RecurrenceScope::This);
    again.title = "Two".into();
    save_event(&pool, &queue, again).await.unwrap();
    let raw_after = series_raw(&pool).await;
    assert_eq!(raw_after.matches("RECURRENCE-ID").count(), 1);
    assert!(raw_after.contains("SUMMARY:Two"));
    assert!(raw_after.contains("ATTACH:https://example.com/a.pdf"));
    assert!(raw_after.contains("PARTSTAT=ACCEPTED"));
}

#[tokio::test]
async fn a_series_somebody_else_organizes_is_not_rescheduled_from_here() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(3)).await.unwrap();
    let raw_now = series_raw(&pool).await;
    let foreign = raw_now.replace(
        "SUMMARY:Standup",
        "SUMMARY:Standup\r\nORGANIZER:mailto:boss@other.test",
    );
    assert_ne!(foreign, raw_now);
    sqlx::query("UPDATE calendar_events SET raw_ics = ?")
        .bind(&foreign)
        .execute(&pool)
        .await
        .unwrap();
    let events = listed(&pool).await;
    for scope in [RecurrenceScope::This, RecurrenceScope::Following] {
        let mut edit = occurrence(&events, 1, scope);
        edit.title = "Mine now".into();
        assert!(matches!(
            save_event(&pool, &queue, edit).await,
            Err(SaveError::Validation(
                "backend.errors.calendarEditUnsupported"
            ))
        ));
    }
    assert_eq!(series_raw(&pool).await, foreign);
}

#[tokio::test]
async fn a_weekly_series_across_daylight_saving_keeps_its_local_time_through_edits() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    // Mondays 09:00 in Berlin, starting before the March clock change.
    let mut input = series_input(6);
    input.starts_at = "2031-03-17T08:00:00Z".into();
    input.ends_at = "2031-03-17T08:30:00Z".into();
    input.recurrence = Some(RecurrenceInput {
        frequency: "weekly".into(),
        interval: 1,
        weekdays: vec!["MO".into()],
        until: None,
        count: Some(6),
    });
    save_event(&pool, &queue, input).await.unwrap();
    let raw_new = series_raw(&pool).await;
    assert!(raw_new.contains("BEGIN:VTIMEZONE"));
    assert!(raw_new.contains("TZID:Europe/Berlin"));
    // 09:00 local is 08:00Z in winter and 07:00Z once summer time began on the 30th.
    assert!(raw_new.contains("DTSTART;TZID=Europe/Berlin:20310317T090000"));
    let row: String = sqlx::query_scalar("SELECT id FROM calendar_events LIMIT 1")
        .fetch_one(&pool)
        .await
        .unwrap();
    let edit_at = |key: &str, starts: &str, ends: &str, scope| EventInput {
        id: Some(format!("{row}#occ:{key}")),
        expected_updated_at: None,
        title: "Standup".into(),
        starts_at: starts.into(),
        ends_at: ends.into(),
        scope,
        reminders: None,
        recurrence: None,
        ..series_input(1)
    };

    // An exception after the change is addressed by the instant it replaces
    // and written in the series' zone.
    let mut special = edit_at(
        "2031-03-31T07:00:00Z",
        "2031-03-31T07:00:00Z",
        "2031-03-31T07:30:00Z",
        RecurrenceScope::This,
    );
    special.title = "After the change".into();
    save_event(&pool, &queue, special).await.unwrap();
    let with_override = series_raw(&pool).await;
    assert!(with_override.contains("RECURRENCE-ID;TZID=Europe/Berlin:20310331T090000"));
    assert!(with_override.contains("DTSTART;TZID=Europe/Berlin:20310331T090000"));

    // The exception pins the series: moving all of it is refused.
    let moved = edit_at(
        "2031-03-24T08:00:00Z",
        "2031-03-24T09:00:00Z",
        "2031-03-24T09:30:00Z",
        RecurrenceScope::All,
    );
    assert!(save_event(&pool, &queue, moved).await.is_err());

    // Without it, a move across the clock change keeps the wall clock: the
    // 31st (summer time) goes back to the 28th at the same 09:00 local.
    sqlx::query("UPDATE calendar_events SET raw_ics = ?")
        .bind(&raw_new)
        .execute(&pool)
        .await
        .unwrap();
    let back = edit_at(
        "2031-03-31T07:00:00Z",
        "2031-03-28T08:00:00Z",
        "2031-03-28T08:30:00Z",
        RecurrenceScope::All,
    );
    save_event(&pool, &queue, back).await.unwrap();
    let shifted = series_raw(&pool).await;
    assert!(
        shifted.contains("DTSTART;TZID=Europe/Berlin:20310314T090000"),
        "{shifted}"
    );
}

/// A mirrored provider row that stands for a whole series, as a failed follow-up sync leaves it.
async fn provider_master(pool: &SqlitePool, source: &str) -> String {
    sqlx::query("INSERT INTO calendar_events (id, account_id, uid, title, starts_at, ends_at, all_day, attendees_json, source, remote_href, collection_href, recurrence_instance, created_at, updated_at)
         VALUES ('m1', 'a', 'm1@x', 'Series', '2031-01-01T10:00:00Z', '2031-01-01T11:00:00Z', 0, '[]', ?, 'm1/primary', 'primary', 0, 'now', 'now')")
        .bind(source)
        .execute(pool)
        .await
        .unwrap();
    let marked = CalendarRepository::new(pool)
        .mark_series_master("a", "m1")
        .await
        .unwrap();
    assert_eq!(marked.recurrence_instance, 2);
    marked.id
}

#[tokio::test]
async fn a_provider_series_master_is_only_changed_or_deleted_as_a_whole() {
    for source in ["google", "outlook"] {
        let pool = pool().await;
        let queue = SyncQueue::new();
        let id = provider_master(&pool, source).await;
        for scope in [
            None,
            Some(RecurrenceScope::This),
            Some(RecurrenceScope::Following),
        ] {
            let error = delete_event(&pool, &queue, &id, scope).await.unwrap_err();
            let expected = match scope {
                None => "backend.errors.calendarScopeRequired",
                Some(RecurrenceScope::Following) => {
                    "backend.errors.calendarFollowingRemoteUnsupported"
                }
                _ => "backend.errors.calendarOccurrenceInvalid",
            };
            assert!(
                matches!(error, SaveError::Validation(key) if key == expected),
                "{source} {scope:?}: {error}"
            );
        }
        // The default scope of an edit is one event: refused as well.
        let mut edit = input();
        edit.id = Some(id.clone());
        edit.attendees.clear();
        let error = save_event(&pool, &queue, edit).await.unwrap_err();
        assert!(
            matches!(
                error,
                SaveError::Validation("backend.errors.calendarOccurrenceInvalid")
            ),
            "{source}: {error}"
        );
        // The row is still there.
        assert!(CalendarRepository::new(&pool)
            .get_event("a", &id)
            .await
            .is_ok());
    }
}

#[tokio::test]
async fn a_stale_occurrence_id_never_reaches_an_override_an_exdate_or_the_resource() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(4)).await.unwrap();
    let events = listed(&pool).await;
    let master: String = sqlx::query_scalar("SELECT id FROM calendar_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    let before = series_raw(&pool).await;
    // One hour off the series: not a member.
    let first = DateTime::parse_from_rfc3339(&events[1].starts_at)
        .unwrap()
        .with_timezone(&Utc);
    let stale = series::occurrence_id(
        &master,
        &(first + Duration::hours(1))
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string(),
    );
    let mut edit = occurrence(&events, 1, RecurrenceScope::This);
    edit.id = Some(stale.clone());
    edit.expected_updated_at = None;
    assert!(matches!(
        save_event(&pool, &queue, edit).await,
        Err(SaveError::Validation(
            "backend.errors.calendarOccurrenceInvalid"
        ))
    ));
    for scope in [RecurrenceScope::This, RecurrenceScope::Following] {
        assert!(matches!(
            delete_event(&pool, &queue, &stale, Some(scope)).await,
            Err(SaveError::Validation(
                "backend.errors.calendarOccurrenceInvalid"
            ))
        ));
    }
    assert_eq!(series_raw(&pool).await, before);
    assert_eq!(listed(&pool).await.len(), 4);

    // An occurrence id of an event that no longer repeats never deletes it.
    save_event(&pool, &queue, {
        let mut single = input();
        single.id = None;
        single
    })
    .await
    .unwrap();
    let single: String = sqlx::query_scalar("SELECT id FROM calendar_events WHERE id <> ?")
        .bind(&master)
        .fetch_one(&pool)
        .await
        .unwrap();
    let id = series::occurrence_id(&single, "2026-03-28T10:00:00Z");
    assert!(matches!(
        delete_event(&pool, &queue, &id, Some(RecurrenceScope::This)).await,
        Err(SaveError::Validation(
            "backend.errors.calendarOccurrenceInvalid"
        ))
    ));
    assert!(CalendarRepository::new(&pool)
        .get_event("a", &single)
        .await
        .is_ok());
}

#[tokio::test]
async fn all_events_carries_only_what_the_edit_changed_not_the_occurrences_exceptions() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    let mut series = series_input(3);
    series.location = Some("Room A".into());
    save_event(&pool, &queue, series).await.unwrap();
    let events = listed(&pool).await;
    // The second occurrence meets in Room B.
    let mut exception = occurrence(&events, 1, RecurrenceScope::This);
    exception.location = Some("Room B".into());
    save_event(&pool, &queue, exception).await.unwrap();
    let events = listed(&pool).await;
    assert_eq!(events[1].location.as_deref(), Some("Room B"));
    // Renaming that occurrence for everyone leaves the master in Room A.
    let mut rename = occurrence(&events, 1, RecurrenceScope::All);
    rename.location = events[1].location.clone();
    rename.title = "Renamed".into();
    rename.expected_updated_at = None;
    save_event(&pool, &queue, rename).await.unwrap();
    let after = listed(&pool).await;
    assert_eq!(after[0].title, "Renamed");
    assert_eq!(after[0].location.as_deref(), Some("Room A"));
    assert_eq!(after[2].location.as_deref(), Some("Room A"));
    assert_eq!(after[1].location.as_deref(), Some("Room B"));
}

#[tokio::test]
async fn an_occurrence_moved_earlier_can_still_be_renamed() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    save_event(&pool, &queue, series_input(6)).await.unwrap();
    let events = listed(&pool).await;
    // The fifth occurrence moves back to the day of the second, an hour later.
    let mut moved = occurrence(&events, 4, RecurrenceScope::This);
    let target = DateTime::parse_from_rfc3339(&events[1].starts_at).unwrap() + Duration::hours(1);
    moved.starts_at = target.to_rfc3339();
    moved.ends_at = (target + Duration::minutes(30)).to_rfc3339();
    save_event(&pool, &queue, moved).await.unwrap();
    let events = listed(&pool).await;
    let shown = events
        .iter()
        .find(|event| {
            event.starts_at
                == target
                    .with_timezone(&Utc)
                    .to_rfc3339()
                    .replace("+00:00", "Z")
        })
        .expect("the moved occurrence is listed at its new time")
        .clone();
    let mut rename = EventInput {
        id: Some(shown.id.clone()),
        title: "Renamed".into(),
        starts_at: shown.starts_at.clone(),
        ends_at: shown.ends_at.clone(),
        scope: RecurrenceScope::This,
        reminders: None,
        recurrence: None,
        ..series_input(1)
    };
    rename.expected_updated_at = None;
    save_event(&pool, &queue, rename).await.unwrap();
    let after = listed(&pool).await;
    let renamed = after.iter().find(|event| event.id == shown.id).unwrap();
    assert_eq!(renamed.title, "Renamed");
    assert_eq!(renamed.starts_at, shown.starts_at);
}

#[tokio::test]
async fn a_timed_override_of_an_all_day_series_is_listed_as_timed() {
    let pool = pool().await;
    create_event(&pool, input()).await;
    let day = (Utc::now() + Duration::days(3)).date_naive();
    let (first, second, third) = (day, day + Duration::days(1), day + Duration::days(2));
    let date = |day: chrono::NaiveDate| day.format("%Y%m%d").to_string();
    let raw = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:s\r\nDTSTART;VALUE=DATE:{}\r\nDTEND;VALUE=DATE:{}\r\nRRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:Offsite\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:s\r\nRECURRENCE-ID;VALUE=DATE:{}\r\nDTSTART:{}T140000Z\r\nDTEND:{}T150000Z\r\nSUMMARY:Offsite\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        date(first),
        date(second),
        date(second),
        date(second),
        date(second),
    );
    sqlx::query("UPDATE calendar_events SET uid = 's', all_day = 1, starts_at = ?, ends_at = ?, raw_ics = ? WHERE id = 'event'")
        .bind(first.to_string())
        .bind(second.to_string())
        .bind(&raw)
        .execute(&pool)
        .await
        .unwrap();
    let events = listed(&pool).await;
    assert_eq!(events.len(), 3);
    let flags: Vec<(i64, String)> = events
        .iter()
        .map(|event| (event.all_day, event.starts_at.clone()))
        .collect();
    assert_eq!(flags[0], (1, first.to_string()));
    assert_eq!(flags[1], (0, format!("{second}T14:00:00Z")));
    assert_eq!(flags[2], (1, third.to_string()));
}

#[test]
fn a_finite_series_gets_a_timezone_through_its_last_occurrence() {
    assert_eq!(series_last_year("FREQ=YEARLY;COUNT=20", 2026), 2045);
    assert_eq!(series_last_year("FREQ=DAILY;COUNT=800", 2026), 2029);
    assert_eq!(
        series_last_year("FREQ=WEEKLY;INTERVAL=2;COUNT=60", 2026),
        2029
    );
    assert_eq!(
        series_last_year("FREQ=YEARLY;UNTIL=20400101T000000Z", 2026),
        2040
    );
    // A series that never ends keeps the decade.
    assert_eq!(series_last_year("FREQ=DAILY", 2026), 2036);

    let zone = chrono_tz::Africa::Casablanca;
    let start = Utc.with_ymd_and_hms(2026, 3, 1, 9, 0, 0).unwrap();
    let ics = build_request_ics(
        "u@x",
        "Yearly",
        None,
        None,
        start,
        start + Duration::hours(1),
        false,
        "me@example.com",
        None,
        &[],
        &NewSeries {
            rrule: Some("FREQ=YEARLY;COUNT=20".into()),
            zone,
            reminders: &[],
        },
    );
    let timezone = &ics[ics.find("BEGIN:VTIMEZONE").unwrap()..ics.find("END:VTIMEZONE").unwrap()];
    assert!(!timezone.contains("RRULE"), "{timezone}");
    assert!(timezone.contains("DTSTART:2037"), "{timezone}");
}
