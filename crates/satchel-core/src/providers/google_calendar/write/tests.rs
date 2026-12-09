//! Google event writes against a scripted Calendar API.

use super::*;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Debug, Clone)]
struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

type Route = Box<dyn Fn(&Request) -> (u16, Value) + Send + Sync>;

struct Fake {
    base: String,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Fake {
    async fn start(route: impl Fn(&Request) -> (u16, Value) + Send + Sync + 'static) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/calendar/v3", listener.local_addr().unwrap());
        let log: Arc<Mutex<Vec<Request>>> = Arc::default();
        let route: Arc<Route> = Arc::new(Box::new(route));
        let server_log = log.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (log, route) = (server_log.clone(), route.clone());
                tokio::spawn(async move {
                    while let Some(request) = read_request(&mut socket).await {
                        log.lock().unwrap().push(request.clone());
                        let (status, body) = route(&request);
                        let payload = if body.is_null() {
                            String::new()
                        } else {
                            body.to_string()
                        };
                        let head = format!(
                            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                            payload.len()
                        );
                        if socket
                            .write_all(format!("{head}{payload}").as_bytes())
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                });
            }
        });
        Self { base, log }
    }

    fn session(&self) -> Session {
        Session::for_tests("account", self.base.clone())
    }

    fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }
}

async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = head.lines();
    let mut request_line = lines.next()?.split_whitespace();
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    while buffer.len() < header_end + length {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body =
        serde_json::from_slice(&buffer[header_end..header_end + length]).unwrap_or(Value::Null);
    Some(Request {
        method,
        target,
        headers,
        body,
    })
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .unwrap()
        .with_timezone(&Utc)
}

fn berlin() -> Tz {
    "Europe/Berlin".parse().unwrap()
}

fn fields<'a>() -> EventFields<'a> {
    EventFields {
        title: "Standup",
        description: Some("Daily"),
        location: Some("Room 1"),
        starts_at: at("2026-12-08T08:00:00Z"),
        ends_at: at("2026-12-08T08:30:00Z"),
        all_day: false,
        zone: berlin(),
        attendees: &[],
        reminders: None,
        recurrence: None,
    }
}

fn answer(id: &str) -> Value {
    json!({
        "id": id,
        "etag": "\"e1\"",
        "iCalUID": format!("{id}@google.com"),
        "summary": "Standup",
        "start": { "dateTime": "2026-12-08T09:00:00+01:00", "timeZone": "Europe/Berlin" },
        "end": { "dateTime": "2026-12-08T09:30:00+01:00", "timeZone": "Europe/Berlin" },
        "reminders": { "useDefault": false, "overrides": [{ "method": "popup", "minutes": 10 }] },
    })
}

#[test]
fn a_new_series_carries_its_zone_rule_and_reminders() {
    let rule = vec!["RRULE:FREQ=WEEKLY;BYDAY=MO,WE".to_string()];
    let guests = vec!["guest@example.com".to_string()];
    let mut fields = fields();
    fields.recurrence = Some(&rule);
    fields.reminders = Some(&[10, 60]);
    fields.attendees = &guests;
    let body = create_body(&fields, true, "abc123");
    assert_eq!(body["id"], "abc123");
    assert_eq!(body["start"]["dateTime"], "2026-12-08T09:00:00+01:00");
    assert_eq!(body["start"]["timeZone"], "Europe/Berlin");
    assert_eq!(body["recurrence"], json!(rule));
    assert_eq!(body["reminders"]["useDefault"], false);
    assert_eq!(body["reminders"]["overrides"][1]["minutes"], 60);
    assert_eq!(body["attendees"][0]["email"], "guest@example.com");
    // Without invitations nobody is listed, so nobody is mailed.
    assert!(create_body(&fields, false, "abc123")
        .get("attendees")
        .is_none());
}

#[test]
fn an_edit_sends_only_what_changed() {
    let previous = MirroredView {
        title: "Standup",
        description: Some("Daily"),
        location: Some("Room 1"),
        starts_at: "2026-12-08T08:00:00Z",
        ends_at: "2026-12-08T08:30:00Z",
        all_day: false,
        rich_description: false,
        reminders: Some(vec![10]),
    };
    let mut changed = fields();
    changed.title = "Standup 2";
    changed.reminders = Some(&[10]);
    assert_eq!(
        patch_body(&previous, &changed),
        json!({ "summary": "Standup 2" })
    );
    changed.reminders = Some(&[30]);
    let patch = patch_body(&previous, &changed);
    assert_eq!(patch["reminders"]["overrides"][0]["minutes"], 30);
    // Reminders the editor never touched stay as they are.
    changed.reminders = None;
    assert!(patch_body(&previous, &changed).get("reminders").is_none());
}

#[tokio::test]
async fn create_posts_with_the_bearer_token_and_the_invitation_choice() {
    let fake = Fake::start(|_| (200, answer("abc123"))).await;
    let session = fake.session();
    let body = create_body(&fields(), false, "abc123");
    let written = session
        .create("me@example.com", &body, false, &[])
        .await
        .unwrap();
    assert_eq!(written.event.etag.as_deref(), Some("\"e1\""));
    assert_eq!(written.event.reminders_json.as_deref(), Some("[10]"));
    let request = &fake.requests()[0];
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.target,
        "/calendar/v3/calendars/me@example.com/events?sendUpdates=none"
    );
    assert_eq!(
        request.header("authorization"),
        Some("Bearer calendar-token")
    );
}

#[tokio::test]
async fn a_repeated_create_returns_the_event_the_first_one_made() {
    let fake = Fake::start(|request| match request.method.as_str() {
        "POST" => (409, json!({ "error": { "code": 409 } })),
        _ => (200, answer("abc123")),
    })
    .await;
    let body = create_body(&fields(), false, "abc123");
    let written = fake
        .session()
        .create("primary", &body, false, &[])
        .await
        .unwrap();
    assert_eq!(written.event.remote_href, "abc123/primary");
}

#[tokio::test]
async fn a_patch_is_guarded_by_the_etag_and_a_changed_event_is_reported() {
    let fake = Fake::start(|request| match request.header("if-match") {
        Some("\"e1\"") => (200, answer("evt")),
        _ => (412, json!({})),
    })
    .await;
    let session = fake.session();
    let patch = json!({ "summary": "Moved" });
    session
        .patch("cal", "evt", Some("\"e1\""), &patch, true, &[])
        .await
        .unwrap();
    let stale = session
        .patch("cal", "evt", Some("\"e0\""), &patch, true, &[])
        .await;
    assert!(matches!(stale, Err(WriteError::Changed)));
    assert!(fake.requests()[0].target.ends_with("sendUpdates=all"));
}

#[tokio::test]
async fn refusals_are_told_apart() {
    for (status, body, expected) in [
        (401, json!({}), "not granted"),
        (
            403,
            json!({ "error": { "errors": [{ "reason": "insufficientPermissions" }] } }),
            "not granted",
        ),
        (
            403,
            json!({ "error": { "errors": [{ "reason": "forbidden" }] } }),
            "forbidden",
        ),
        (404, json!({}), "gone"),
        (500, json!({}), "remote"),
    ] {
        let fake = Fake::start(move |_| (status, body.clone())).await;
        let error = fake
            .session()
            .patch("cal", "evt", None, &json!({}), false, &[])
            .await
            .unwrap_err();
        let kind = match error {
            WriteError::NotGranted => "not granted",
            WriteError::Forbidden => "forbidden",
            WriteError::Gone => "gone",
            WriteError::Remote(_) => "remote",
            WriteError::Changed => "changed",
            WriteError::TooManyReminders => "too many",
        };
        assert_eq!(kind, expected, "status {status}");
    }
}

#[tokio::test]
async fn deleting_an_event_that_is_gone_counts_as_deleted() {
    let fake = Fake::start(|_| (410, json!({}))).await;
    fake.session()
        .delete("cal", "evt", Some("\"e1\""), false)
        .await
        .unwrap();
    let request = &fake.requests()[0];
    assert_eq!(request.method, "DELETE");
    assert_eq!(request.header("if-match"), Some("\"e1\""));
}

#[tokio::test]
async fn an_answer_changes_only_the_accounts_own_response() {
    let fake = Fake::start(|request| match request.method.as_str() {
        "GET" => (
            200,
            json!({
                "id": "evt", "etag": "\"e2\"", "iCalUID": "evt@google.com", "summary": "Lunch",
                "start": { "dateTime": "2026-12-08T12:00:00Z" },
                "end": { "dateTime": "2026-12-08T13:00:00Z" },
                "organizer": { "email": "boss@example.com" },
                "attendees": [
                    { "email": "boss@example.com", "responseStatus": "accepted" },
                    { "email": "me@example.com", "self": true, "responseStatus": "needsAction" }
                ],
            }),
        ),
        _ => {
            let mut event = request.body.clone();
            event["id"] = json!("evt");
            event["attendees"] = json!([{
                "email": "me@example.com", "self": true,
                "responseStatus": request.body["attendees"][0]["responseStatus"],
            }]);
            event["etag"] = json!("\"e3\"");
            event["iCalUID"] = json!("evt@google.com");
            event["summary"] = json!("Lunch");
            event["start"] = json!({ "dateTime": "2026-12-08T12:00:00Z" });
            event["end"] = json!({ "dateTime": "2026-12-08T13:00:00Z" });
            (200, event)
        }
    })
    .await;
    let written = fake
        .session()
        .respond(
            "cal",
            "evt",
            "declined",
            &["Me@Example.com".to_string()],
            &[],
        )
        .await
        .unwrap();
    assert_eq!(written.event.response_status.as_deref(), Some("declined"));
    let patch = fake
        .requests()
        .into_iter()
        .find(|r| r.method == "PATCH")
        .unwrap();
    assert_eq!(patch.header("if-match"), Some("\"e2\""));
    // Only the account's own entry travels, so other guests stay untouched.
    assert_eq!(
        patch.body["attendees"],
        json!([{ "email": "me@example.com", "responseStatus": "declined" }])
    );
    assert_eq!(patch.body["attendeesOmitted"], true);
}

async fn invited_to_a_calendar(owner_is_us: bool) -> Fake {
    let event = json!({
        "id": "evt", "etag": "\"e2\"", "iCalUID": "evt@google.com", "summary": "Lunch",
        "start": { "dateTime": "2026-12-08T12:00:00Z" },
        "end": { "dateTime": "2026-12-08T13:00:00Z" },
        "organizer": { "email": "boss@example.com" },
        "guestsCanModify": false,
        "attendees": [
            { "email": "boss@example.com", "responseStatus": "accepted" },
            { "email": if owner_is_us { "alias@example.com" } else { "owner@example.com" },
              "self": true, "responseStatus": "needsAction" }
        ],
    });
    Fake::start(move |_| (200, event.clone())).await
}

#[tokio::test]
async fn an_alias_of_the_account_may_answer_but_a_delegated_calendar_owner_may_not() {
    let aliased = invited_to_a_calendar(true).await;
    let answered = aliased
        .session()
        .respond(
            "cal",
            "evt",
            "accepted",
            &["alias@example.com".to_string()],
            &[],
        )
        .await;
    assert!(answered.is_ok());

    let delegated = invited_to_a_calendar(false).await;
    let refused = delegated
        .session()
        .respond(
            "cal",
            "evt",
            "accepted",
            &["me@example.com".to_string()],
            &[],
        )
        .await;
    assert!(matches!(refused, Err(WriteError::Forbidden)));
    // Nothing was sent for somebody else's calendar.
    assert!(delegated.requests().iter().all(|r| r.method == "GET"));
}

#[tokio::test]
async fn the_primary_calendar_is_read() {
    let fake = Fake::start(|request| {
        if request.target.contains("calendarList/primary") {
            (
                200,
                json!({
                    "id": "me@example.com", "primary": true, "accessRole": "owner",
                    "defaultReminders": [{ "method": "popup", "minutes": 30 }, { "method": "email", "minutes": 60 }],
                }),
            )
        } else {
            (200, json!({ "items": [{ "id": "a" }, { "id": "b" }, { "id": "c" }] }))
        }
    })
    .await;
    let session = fake.session();
    let (id, defaults) = session.primary().await.unwrap();
    assert_eq!((id.as_str(), defaults), ("me@example.com", vec![30]));
}

/// An event with one popup and `emails` email reminders, on a Berlin calendar.
async fn with_email_reminders(emails: usize, start: Value) -> Fake {
    Fake::start(move |request| {
        if request.target.contains("calendarList") {
            return (
                200,
                json!({ "id": "cal", "accessRole": "owner", "timeZone": "Europe/Berlin",
                        "defaultReminders": [{ "method": "email", "minutes": 600 }] }),
            );
        }
        let mut overrides = vec![json!({ "method": "popup", "minutes": 10 })];
        for index in 0..emails {
            overrides.push(json!({ "method": "email", "minutes": 100 + index }));
        }
        (
            200,
            json!({ "id": "evt", "etag": "\"1\"", "summary": "s", "start": start, "end": start,
                    "reminders": { "useDefault": false, "overrides": overrides } }),
        )
    })
    .await
}

fn popups(minutes: &[i64]) -> Value {
    json!({ "reminders": reminders::google_reminders(minutes) })
}

async fn patched(fake: &Fake, body: &Value) -> Result<WrittenEvent, WriteError> {
    fake.session()
        .patch("cal", "evt", None, body, false, &[])
        .await
}

#[tokio::test]
async fn changing_popups_keeps_the_email_reminders() {
    let fake = with_email_reminders(2, json!({ "dateTime": "2026-12-09T10:00:00Z" })).await;
    patched(&fake, &popups(&[30, 60])).await.unwrap();
    let sent = fake.requests().pop().unwrap();
    assert_eq!(sent.method, "PATCH");
    assert_eq!(
        sent.body["reminders"],
        json!({ "useDefault": false, "overrides": [
            { "method": "popup", "minutes": 30 }, { "method": "popup", "minutes": 60 },
            { "method": "email", "minutes": 100 }, { "method": "email", "minutes": 101 }] })
    );
}

#[tokio::test]
async fn email_reminders_count_against_googles_five() {
    let fake = with_email_reminders(3, json!({ "dateTime": "2026-12-09T10:00:00Z" })).await;
    let refused = patched(&fake, &popups(&[5, 10, 15])).await;
    assert!(matches!(refused, Err(WriteError::TooManyReminders)));
    assert!(fake
        .requests()
        .iter()
        .all(|request| request.method == "GET"));
    patched(&fake, &popups(&[5, 10])).await.unwrap();
}

#[tokio::test]
async fn all_day_popups_are_counted_from_the_calendars_midnight() {
    let fake = with_email_reminders(0, json!({ "date": "2026-03-30" })).await;
    patched(&fake, &popups(&[2_340])).await.unwrap();
    let sent = fake
        .requests()
        .into_iter()
        .rfind(|request| request.method == "PATCH")
        .unwrap();
    let expected = crate::providers::google_calendar::all_day_leads(
        &[2_340],
        "2026-03-30",
        Some(berlin()),
        true,
    );
    assert_eq!(
        sent.body["reminders"]["overrides"][0]["minutes"],
        json!(expected[0])
    );
    // And read back as what the editor chose.
    assert_eq!(
        crate::providers::google_calendar::all_day_leads(
            &expected,
            "2026-03-30",
            Some(berlin()),
            false
        ),
        [2_340]
    );
}

#[test]
fn only_the_write_scope_unlocks_writes() {
    let config = |scope: &str| {
        json!({ "oauth": { "provider": "gmail", "scope": scope, "access_token": "t" } }).to_string()
    };
    assert!(!write_granted(&config(
        "https://www.googleapis.com/auth/calendar.readonly"
    )));
    // Events alone cannot be mirrored back: the read scope is needed as well.
    assert!(!write_granted(&config(
        "https://www.googleapis.com/auth/calendar.events"
    )));
    assert!(write_granted(&config(
        "https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/calendar.events"
    )));
}

/// "Two days before at 09:00" of an all-day event, as the editor counts it.
const TWO_DAYS_AT_NINE: i64 = 2_340;

fn all_day_view<'a>(start: &'a str, end: &'a str) -> MirroredView<'a> {
    MirroredView {
        title: "Offsite",
        description: None,
        location: None,
        starts_at: start,
        ends_at: end,
        all_day: true,
        rich_description: false,
        reminders: Some(vec![TWO_DAYS_AT_NINE]),
    }
}

fn all_day_fields<'a>(start: &str, end: &str) -> EventFields<'a> {
    EventFields {
        title: "Offsite",
        description: None,
        location: None,
        starts_at: at(&format!("{start}T00:00:00Z")),
        ends_at: at(&format!("{end}T00:00:00Z")),
        all_day: true,
        zone: berlin(),
        attendees: &[],
        reminders: None,
        recurrence: None,
    }
}

#[tokio::test]
async fn a_date_only_move_over_the_clock_change_keeps_the_reminder_at_nine() {
    let _wall = reminders::wall_in(berlin());
    let previous = all_day_view("2026-03-16", "2026-03-17");
    let moved = all_day_fields("2026-03-30", "2026-03-31");
    // The editor sends no reminders: only the date changed.
    let patch = patch_body(&previous, &moved);
    assert_eq!(patch["start"], json!({ "date": "2026-03-30" }));
    assert_eq!(
        patch["reminders"],
        reminders::google_reminders(&[TWO_DAYS_AT_NINE])
    );

    // Google counts back from Berlin's midnight on the 30th, after the clocks
    // went forward: 09:00 two days before is 38 hours, not 39.
    let fake = with_email_reminders(0, json!({ "date": "2026-03-16" })).await;
    patched(&fake, &patch).await.unwrap();
    let sent = fake
        .requests()
        .into_iter()
        .find(|request| request.method == "PATCH")
        .unwrap();
    assert_eq!(
        sent.body["reminders"]["overrides"][0]["minutes"],
        json!(2_280)
    );
}

#[test]
fn a_date_only_move_that_crosses_no_clock_change_sends_no_reminders() {
    let _wall = reminders::wall_in(berlin());
    let previous = all_day_view("2026-03-16", "2026-03-17");
    let moved = all_day_fields("2026-03-20", "2026-03-21");
    let patch = patch_body(&previous, &moved);
    assert!(patch.get("start").is_some());
    assert!(patch.get("reminders").is_none());
}

#[tokio::test]
async fn a_title_only_rename_reads_all_day_reminders_in_the_calendars_zone() {
    let _wall = reminders::wall_in(berlin());
    let auckland: Tz = "Pacific/Auckland".parse().unwrap();
    let fake = Fake::start(|request| {
        if request.target.contains("calendarList") {
            return (
                200,
                json!({ "id": "cal", "accessRole": "owner", "timeZone": "Pacific/Auckland",
                        "defaultReminders": [{ "method": "popup", "minutes": 600 }] }),
            );
        }
        (
            200,
            json!({ "id": "evt", "etag": "\"2\"", "summary": "Renamed",
                    "start": { "date": "2026-12-09" }, "end": { "date": "2026-12-10" },
                    "reminders": { "useDefault": false,
                                   "overrides": [{ "method": "popup", "minutes": 900 }] } }),
        )
    })
    .await;
    let written = fake
        .session()
        .patch(
            "cal",
            "evt",
            None,
            &json!({ "summary": "Renamed" }),
            false,
            &[],
        )
        .await
        .unwrap();
    let in_calendar = crate::providers::google_calendar::all_day_leads(
        &[900],
        "2026-12-09",
        Some(auckland),
        false,
    );
    let on_device =
        crate::providers::google_calendar::all_day_leads(&[900], "2026-12-09", None, false);
    assert_ne!(in_calendar, on_device);
    assert_eq!(
        written.event.reminders_json.as_deref(),
        Some(reminders::to_json(&in_calendar).as_str())
    );
}

#[tokio::test]
async fn the_calendars_default_reminders_are_not_converted_twice() {
    let _wall = reminders::wall_in(berlin());
    let auckland: Tz = "Pacific/Auckland".parse().unwrap();
    let fake = Fake::start(|request| {
        if request.target.contains("calendarList") {
            return (
                200,
                json!({ "id": "cal", "accessRole": "owner", "timeZone": "Pacific/Auckland",
                        "defaultReminders": [{ "method": "popup", "minutes": 600 }] }),
            );
        }
        (
            200,
            json!({ "id": "evt", "etag": "\"2\"", "summary": "Renamed",
                    "start": { "date": "2026-12-09" }, "end": { "date": "2026-12-10" },
                    "reminders": { "useDefault": true } }),
        )
    })
    .await;
    // What the mirror holds is the editor's count, already converted.
    let stored = [1_320];
    let written = fake
        .session()
        .patch(
            "cal",
            "evt",
            None,
            &json!({ "summary": "Renamed" }),
            false,
            &stored,
        )
        .await
        .unwrap();
    let expected = crate::providers::google_calendar::all_day_leads(
        &[600],
        "2026-12-09",
        Some(auckland),
        false,
    );
    assert_eq!(
        written.event.reminders_json.as_deref(),
        Some(reminders::to_json(&expected).as_str())
    );
}
