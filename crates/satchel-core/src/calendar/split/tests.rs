//! "This and following" against scripted servers: both phases, a failure
//! between them, lost answers, a refused cut and states nobody can prove.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{
    dismiss, resume_pending, stop, take_reverted, unfinished, SeriesSplitProgress, ATTENTION,
    LOCKED, PENDING,
};
use crate::calendar::{delete_event, save_event, EventInput, RecurrenceScope, SaveError};
use crate::db::calendar::{CalendarEventWrite, CalendarRepository, EventFlags};
use crate::sync::queue::SyncQueue;

const UNSUPPORTED: &str = "backend.errors.calendarEditUnsupported";

#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    headers: String,
    body: String,
}

impl Request {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    fn param(&self, name: &str) -> &str {
        self.query.get(name).map_or("", String::as_str)
    }

    /// Whether an `If-Match`, if sent, names `etag`.
    fn matches(&self, etag: &Value) -> bool {
        let Some(sent) = self.headers.split("if-match: ").nth(1) else {
            return true;
        };
        let own = etag.as_str().unwrap_or_default().to_ascii_lowercase();
        sent.lines().next() == Some(own.as_str())
    }
}

/// One scripted failure: the next matching request answers `status`, after
/// having taken effect when `applied`.
#[derive(Debug, Clone)]
struct Fault {
    method: &'static str,
    path: &'static str,
    status: u16,
    applied: bool,
}

#[derive(Default)]
struct World {
    /// Resources or events by their name.
    items: BTreeMap<String, Value>,
    faults: Vec<Fault>,
    log: Vec<Request>,
}

type Handler = fn(&mut World, &Request) -> (u16, Option<String>, String);

#[derive(Clone)]
struct Server {
    base: String,
    world: Arc<Mutex<World>>,
}

impl Server {
    async fn start(handler: Handler) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let world: Arc<Mutex<World>> = Arc::default();
        let server = world.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let Some(request) = read(&mut socket).await else {
                    continue;
                };
                let (status, etag, body) = {
                    let mut world = server.lock().unwrap();
                    world.log.push(request.clone());
                    let fault = world.faults.iter().position(|fault| {
                        fault.method == request.method && request.path.ends_with(fault.path)
                    });
                    match fault.map(|index| world.faults.remove(index)) {
                        Some(fault) => {
                            if fault.applied {
                                handler(&mut world, &request);
                            }
                            (fault.status, None, String::new())
                        }
                        None => handler(&mut world, &request),
                    }
                };
                let etag = etag.map_or_else(String::new, |etag| format!("ETag: {etag}\r\n"));
                let answer = format!(
                    "HTTP/1.1 {status} X\r\n{etag}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            }
        });
        Self { base, world }
    }

    fn fail(&self, method: &'static str, path: &'static str, status: u16, applied: bool) {
        self.world.lock().unwrap().faults.push(Fault {
            method,
            path,
            status,
            applied,
        });
    }

    fn item(&self, name: &str) -> Option<Value> {
        self.world.lock().unwrap().items.get(name).cloned()
    }

    fn put(&self, name: &str, item: Value) {
        self.world.lock().unwrap().items.insert(name.into(), item);
    }

    fn remove(&self, name: &str) {
        self.world.lock().unwrap().items.remove(name);
    }

    fn sent(&self, method: &str, path: &str) -> Vec<Request> {
        self.world
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|request| request.method == method && request.path.ends_with(path))
            .cloned()
            .collect()
    }
}

async fn read(socket: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    loop {
        let count = socket.read(&mut buffer).await.ok()?;
        if count == 0 {
            return None;
        }
        bytes.extend_from_slice(&buffer[..count]);
        let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let headers = String::from_utf8_lossy(&bytes[..end]).to_string();
        let length = headers
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| line.strip_prefix("content-length:")?.trim().parse().ok())
            .unwrap_or(0usize);
        if bytes.len() < end + 4 + length {
            continue;
        }
        let mut line = headers.lines().next()?.split_whitespace();
        let method = line.next()?.to_string();
        let target = line.next()?;
        let path = target.split('?').next().unwrap_or(target);
        let query = reqwest::Url::parse(&format!("http://x{target}"))
            .ok()?
            .query_pairs()
            .into_owned()
            .collect();
        return Some(Request {
            method,
            path: path.replace("%40", "@"),
            query,
            headers: headers.to_ascii_lowercase(),
            body: String::from_utf8_lossy(&bytes[end + 4..end + 4 + length]).to_string(),
        });
    }
}

fn found(item: Option<&Value>) -> (u16, Option<String>, String) {
    match item {
        Some(item) => (200, None, item.to_string()),
        None => (404, None, String::new()),
    }
}

fn list(key: &str, items: Vec<Value>) -> (u16, Option<String>, String) {
    (200, None, json!({ key: items }).to_string())
}

async fn database(provider: &str, config: &str) -> SqlitePool {
    crate::utils::crypto::seed_master_key_for_tests();
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES ('a', 'Me', 'me@example.com', ?, ?, '', '2026-01-01', '2026-01-01')",
    )
    .bind(provider)
    .bind(crate::accounts::encrypt_account_config("a", config).unwrap())
    .execute(&pool)
    .await
    .unwrap();
    pool
}

/// The mirrored row of the occurrence of 31 March, 09:00 Berlin time.
async fn occurrence_row(pool: &SqlitePool, source: &str, href: &str, etag: &str) {
    let times = ("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z");
    occurrence_at(pool, source, href, etag, times).await;
}

async fn occurrence_at(
    pool: &SqlitePool,
    source: &str,
    href: &str,
    etag: &str,
    times: (&str, &str),
) {
    CalendarRepository::new(pool)
        .upsert_event(CalendarEventWrite {
            id: "row",
            account_id: "a",
            uid: "series@example.com",
            title: "Standup",
            description: None,
            location: None,
            starts_at: times.0,
            ends_at: times.1,
            all_day: false,
            attendees_json: "[\"guest@example.com\"]",
            source,
            remote_href: Some(href),
            remote_etag: Some(etag),
            collection_href: Some("cal"),
            raw_ics: None,
            flags: EventFlags {
                recurrence_instance: true,
                ..EventFlags::default()
            },
            reminders_json: None,
            response_status: None,
        })
        .await
        .unwrap();
}

fn following(title: &str) -> EventInput {
    EventInput {
        id: Some("row".into()),
        account_id: "a".into(),
        title: title.into(),
        starts_at: "2026-03-31T07:00:00Z".into(),
        ends_at: "2026-03-31T07:30:00Z".into(),
        attendees: vec!["guest@example.com".into()],
        scope: RecurrenceScope::Following,
        ..Default::default()
    }
}

async fn save(pool: &SqlitePool, input: EventInput) -> Option<&'static str> {
    match save_event(pool, &SyncQueue::new(), input).await {
        Ok(_) => None,
        Err(SaveError::Validation(key)) => Some(key),
        Err(error) => panic!("{error}"),
    }
}

async fn resume(pool: &SqlitePool) -> usize {
    resume_pending(pool, Utc::now() + Duration::hours(2))
        .await
        .unwrap()
}

/// Progress and the last seen state of both halves of every unfinished split.
async fn splits(pool: &SqlitePool) -> Vec<(SeriesSplitProgress, String, String)> {
    unfinished(pool, false)
        .await
        .unwrap()
        .into_iter()
        .map(|split| (split.progress, split.original, split.continuation))
        .collect()
}

fn status(
    progress: SeriesSplitProgress,
    original: &str,
    continuation: &str,
) -> (SeriesSplitProgress, String, String) {
    (progress, original.into(), continuation.into())
}

fn instant(value: &Value) -> chrono::DateTime<Utc> {
    chrono::DateTime::parse_from_rfc3339(value.as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

async fn journal(pool: &SqlitePool) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM calendar_series_splits")
        .fetch_all(pool)
        .await
        .unwrap()
}

mod google {
    use super::*;

    const UNTIL: &str = "RRULE:FREQ=DAILY;UNTIL=20260331T065959Z";

    fn handler(world: &mut World, request: &Request) -> (u16, Option<String>, String) {
        let Some(rest) = request.path.strip_prefix("/calendars/cal/events") else {
            return (500, None, String::new());
        };
        let parts: Vec<&str> = rest.split('/').filter(|part| !part.is_empty()).collect();
        let version = json!(format!("e{}", world.log.len()));
        match (request.method.as_str(), parts.as_slice()) {
            ("GET", []) => {
                let uid = request.param("iCalUID");
                let deleted = request.param("showDeleted") == "true";
                let exceptions = world.items.values().filter(|event| {
                    event["recurringEventId"].is_string()
                        && (uid.is_empty() || event["iCalUID"] == uid)
                        && (deleted || event["status"] != "cancelled")
                });
                list("items", exceptions.cloned().collect())
            }
            ("GET", [series, "instances"]) => {
                let original = request.param("originalStart");
                if original.len() < 10 {
                    // Unfiltered, the first instance is not the wanted one.
                    return list("items", vec![json!({ "id": format!("{series}_first") })]);
                }
                let id = format!("{series}_{}", original[..10].replace('-', ""));
                let mut inherited = world.items[*series].clone();
                let length = instant(&inherited["end"]["dateTime"])
                    - instant(&inherited["start"]["dateTime"]);
                let end = instant(&json!(original)) + length;
                let instance = world.items.entry(id.clone()).or_insert_with(|| {
                    // An instance reads as the series, with its own dates.
                    inherited["id"] = json!(id);
                    inherited["etag"] = json!("fresh");
                    inherited["recurringEventId"] = json!(series);
                    inherited["originalStartTime"] = json!({ "dateTime": original });
                    inherited["start"] = json!({ "dateTime": original });
                    inherited["end"] = json!({ "dateTime": end.to_rfc3339() });
                    inherited.as_object_mut().unwrap().remove("recurrence");
                    inherited
                });
                list("items", vec![instance.clone()])
            }
            ("GET", [id]) => found(world.items.get(*id)),
            ("POST", []) => {
                let mut body = request.json();
                let id = body["id"].as_str().unwrap().to_string();
                if world.items.contains_key(&id) {
                    return (409, None, String::new());
                }
                body["etag"] = version;
                body["iCalUID"] = json!(format!("{id}@google.com"));
                world.items.insert(id, body);
                (200, None, "{}".into())
            }
            ("PATCH", [id]) => {
                let ignores = world.items.contains_key("ignores-summary");
                let Some(event) = world.items.get_mut(*id) else {
                    return (404, None, String::new());
                };
                if !request.headers.contains("if-match: ") {
                    return (428, None, String::new());
                }
                if !request.matches(&event["etag"]) {
                    return (412, None, String::new());
                }
                for (key, value) in request.json().as_object().unwrap() {
                    if key == "summary" && ignores && event["recurringEventId"].is_string() {
                        continue;
                    }
                    if key == "extendedProperties" {
                        for (name, own) in value["private"].as_object().unwrap() {
                            event[key]["private"][name] = own.clone();
                        }
                    } else {
                        event[key] = value.clone();
                    }
                }
                event["etag"] = version;
                (200, None, event.to_string())
            }
            ("DELETE", [id]) => {
                let Some(event) = world.items.get_mut(*id) else {
                    return (404, None, String::new());
                };
                if !request.headers.contains("if-match: ") {
                    return (428, None, String::new());
                }
                if !request.matches(&event["etag"]) {
                    return (412, None, String::new());
                }
                if event["recurringEventId"].is_string() {
                    event["status"] = json!("cancelled");
                    event["etag"] = version;
                } else {
                    world.items.remove(*id);
                    world
                        .items
                        .retain(|_, event| event["recurringEventId"] != **id);
                }
                (204, None, String::new())
            }
            _ => (500, None, String::new()),
        }
    }

    fn time(at: &str) -> Value {
        json!({ "dateTime": at, "timeZone": "Europe/Berlin" })
    }

    /// An exception of the series `series`, on the day of April given.
    fn exception(series: &str, uid: &str, day: u32, from: &str, summary: &str) -> Value {
        json!({
            "id": format!("{series}_0{day}"), "etag": format!("x{day}"),
            "recurringEventId": series, "iCalUID": uid, "summary": summary,
            "originalStartTime": time(&format!("2026-04-0{day}T09:00:00+02:00")),
            "start": time(&format!("2026-04-0{day}T{from}:00+02:00")),
            "end": time(&format!("2026-04-0{day}T{from}:00+02:00").replace(":00:00+", ":30:00+")),
            "attendees": [{ "email": "guest@example.com", "responseStatus": "accepted" }],
        })
    }

    /// Whether the exception is removed or cancelled.
    fn gone(server: &Server, id: &str) -> bool {
        server
            .item(id)
            .is_none_or(|event| event["status"] == "cancelled")
    }

    fn created_id(server: &Server) -> String {
        server.sent("POST", "/events")[0].json()["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn setup() -> (Server, SqlitePool) {
        let server = Server::start(handler).await;
        crate::providers::google_calendar::TEST_API_BASE
            .with(|base| *base.borrow_mut() = Some(server.base.clone()));
        let config = json!({"oauth": {
            "provider": "gmail", "client_id": "fixture", "access_token": "token",
            "refresh_token": "refresh", "expires_at": "2099-01-01T00:00:00Z",
            "scope": "https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/calendar.events"
        }})
        .to_string();
        let pool = database("gmail", &config).await;
        server.put(
            "m",
            json!({
                "id": "m", "etag": "m1", "status": "confirmed", "summary": "Standup",
                "iCalUID": "series@example.com",
                "start": time("2026-03-27T09:00:00+01:00"),
                "end": time("2026-03-27T09:30:00+01:00"),
                "recurrence": ["RRULE:FREQ=DAILY;COUNT=10"],
                "attendees": [{ "email": "guest@example.com", "responseStatus": "accepted" }],
                "organizer": { "email": "me@example.com", "self": true },
            }),
        );
        server.put(
            "m_31",
            json!({
                "id": "m_31", "etag": "i1", "recurringEventId": "m",
                "iCalUID": "series@example.com", "summary": "Standup",
                "originalStartTime": time("2026-03-31T09:00:00+02:00"),
                "start": time("2026-03-31T09:00:00+02:00"),
                "end": time("2026-03-31T09:30:00+02:00"),
                "attendees": [{ "email": "guest@example.com", "responseStatus": "accepted" }],
            }),
        );
        // Two later exceptions: one renamed, one moved.
        let uid = "series@example.com";
        server.put("m_02", exception("m", uid, 2, "09:00", "Retro"));
        server.put("m_03", exception("m", uid, 3, "15:00", "Standup"));
        // Another series with an exception on the same date.
        server.put(
            "other",
            json!({ "id": "other", "etag": "o1", "iCalUID": "other@example.com" }),
        );
        server.put(
            "other_02",
            exception("other", "other@example.com", 2, "09:00", "Decoy"),
        );
        occurrence_row(&pool, "google", "m_31/cal", "i1").await;
        (server, pool)
    }

    #[tokio::test]
    async fn creates_the_new_series_then_cuts_the_old_one() {
        let (server, pool) = setup().await;
        assert_eq!(save(&pool, following("Renamed")).await, None);
        let created = server.sent("POST", "/events")[0].json();
        assert_eq!(created["summary"], "Renamed");
        // Four occurrences ran before the split, across the change to summer time.
        assert_eq!(created["recurrence"], json!(["RRULE:FREQ=DAILY;COUNT=6"]));
        assert_eq!(created["start"]["dateTime"], "2026-03-31T09:00:00+02:00");
        assert_eq!(created["attendees"][0]["responseStatus"], "accepted");
        assert_eq!(server.item("m").unwrap()["recurrence"], json!([UNTIL]));
        let id = created["id"].as_str().unwrap();
        let second = server.item(&format!("{id}_20260402")).unwrap();
        assert_eq!(second["summary"], "Retro");
        let third = server.item(&format!("{id}_20260403")).unwrap();
        assert_eq!(
            instant(&third["start"]["dateTime"]),
            instant(&json!("2026-04-03T15:00:00+02:00"))
        );
        // A moved occurrence keeps the new series' name, not the old one.
        assert!(third
            .get("summary")
            .is_none_or(|summary| summary == "Renamed"));
        assert!(gone(&server, "m_02") && gone(&server, "m_03"));
        assert_eq!(server.item("other_02").unwrap()["summary"], "Decoy");
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_failed_cut_is_resumed_without_a_second_series() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        assert_eq!(journal(&pool).await, ["created"]);
        assert_eq!(resume(&pool).await, 1);
        assert_eq!(server.item("m").unwrap()["recurrence"], json!([UNTIL]));
        assert_eq!(server.sent("POST", "/events").len(), 1);
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn lost_answers_of_both_phases_keep_both_halves() {
        let (server, pool) = setup().await;
        server.fail("POST", "/events", 500, true);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        server.fail("PATCH", "/events/m", 500, true);
        assert_eq!(resume(&pool).await, 0);
        assert_eq!(resume(&pool).await, 1);
        let created = server.sent("POST", "/events");
        assert_eq!(created.len(), 1);
        let id = created[0].json()["id"].as_str().unwrap().to_string();
        assert!(server.item(&id).is_some());
        assert_eq!(server.item("m").unwrap()["recurrence"], json!([UNTIL]));
    }

    #[tokio::test]
    async fn a_series_changed_before_the_cut_takes_the_new_one_back() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 412, false);
        assert_eq!(
            save(&pool, following("Renamed")).await,
            Some("backend.errors.googleEventChangedRemotely")
        );
        let id = server.sent("POST", "/events")[0].json()["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(server.item(&id).is_none());
        assert!(!gone(&server, "m_02"));
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_revert_in_the_background_is_reported_once() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        let mut master = server.item("m").unwrap();
        master["etag"] = json!("m2");
        server.put("m", master);
        assert_eq!(resume(&pool).await, 1);
        assert_eq!(take_reverted(&pool).await.unwrap(), ["Standup"]);
        assert!(take_reverted(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn another_write_settles_the_pending_split_first() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        let again = save_event(&pool, &SyncQueue::new(), following("Again")).await;
        assert!(again.is_err());
        assert_eq!(server.item("m").unwrap()["recurrence"], json!([UNTIL]));
        assert_eq!(server.sent("POST", "/events").len(), 1);
    }

    #[tokio::test]
    async fn a_stale_mirror_never_splits_a_series_twice() {
        let (server, pool) = setup().await;
        assert_eq!(save(&pool, following("Renamed")).await, None);
        // The resync failed here, so the old occurrence is still mirrored.
        assert_eq!(
            save(&pool, following("Again")).await,
            Some("backend.errors.googleEventChangedRemotely")
        );
        assert_eq!(server.sent("POST", "/events").len(), 1);
    }

    #[tokio::test]
    async fn deleting_this_and_following_only_cuts() {
        let (server, pool) = setup().await;
        delete_event(
            &pool,
            &SyncQueue::new(),
            "row",
            Some(RecurrenceScope::Following),
        )
        .await
        .unwrap();
        assert_eq!(server.item("m").unwrap()["recurrence"], json!([UNTIL]));
        assert!(server.sent("POST", "/events").is_empty());
        assert!(gone(&server, "m_02"));
    }

    #[tokio::test]
    async fn a_moved_occurrence_ends_at_the_time_it_was_given() {
        let (server, pool) = setup().await;
        let mut moved = server.item("m_31").unwrap();
        moved["start"] = time("2026-03-31T11:00:00+02:00");
        moved["end"] = time("2026-03-31T11:30:00+02:00");
        server.put("m_31", moved);
        let shown = ("2026-03-31T09:00:00Z", "2026-03-31T09:30:00Z");
        occurrence_at(&pool, "google", "m_31/cal", "i1", shown).await;
        let input = EventInput {
            starts_at: "2026-03-31T10:00:00Z".into(),
            ends_at: "2026-03-31T10:30:00Z".into(),
            ..following("Standup")
        };
        assert_eq!(save(&pool, input).await, None);
        let first = server
            .item(&format!("{}_20260331", created_id(&server)))
            .unwrap();
        assert_eq!(
            instant(&first["start"]["dateTime"]),
            instant(&json!("2026-03-31T12:00:00+02:00"))
        );
        assert_eq!(
            instant(&first["end"]["dateTime"]),
            instant(&json!("2026-03-31T12:30:00+02:00"))
        );
    }

    #[tokio::test]
    async fn only_a_proven_organizer_may_split() {
        for original_start in ["2026-03-31T09:00:00+02:00", "2026-03-27T09:00:00+01:00"] {
            let (server, pool) = setup().await;
            let mut master = server.item("m").unwrap();
            master["organizer"] = json!({ "email": "boss@example.com" });
            server.put("m", master);
            let mut instance = server.item("m_31").unwrap();
            instance["originalStartTime"] = time(original_start);
            server.put("m_31", instance);
            assert_eq!(save(&pool, following("Renamed")).await, Some(UNSUPPORTED));
            for method in ["POST", "PATCH", "DELETE"] {
                assert!(server.sent(method, "").is_empty(), "{method}");
            }
        }
    }

    #[tokio::test]
    async fn a_cut_by_somebody_else_keeps_both_series_and_waits_for_the_user() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        let mut master = server.item("m").unwrap();
        master["etag"] = json!("m2");
        master["recurrence"] = json!([UNTIL]);
        master["extendedProperties"] = json!({ "private": { "satchelSplit": "another" } });
        server.put("m", master);
        assert_eq!(resume(&pool).await, 1);
        assert!(server.item(&created_id(&server)).is_some());
        assert!(server.sent("DELETE", "").is_empty());
        let attention = SeriesSplitProgress::Attention;
        assert_eq!(
            splits(&pool).await,
            [status(attention, "cut_elsewhere", "present")]
        );
        assert_eq!(resume(&pool).await, 0);
        assert_eq!(save(&pool, following("Again")).await, Some(LOCKED));
    }

    #[tokio::test]
    async fn stopping_releases_the_series_and_keeps_the_journal() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        let id = unfinished(&pool, false).await.unwrap()[0].id.clone();
        stop(&pool, &id).await.unwrap();
        let stopped = SeriesSplitProgress::Stopped;
        assert_eq!(splits(&pool).await, [status(stopped, "unknown", "present")]);
        assert_eq!(resume(&pool).await, 0);
        // The series is free: the next change runs as a new operation.
        assert_eq!(save(&pool, following("Again")).await, None);
        assert_eq!(journal(&pool).await, ["created"]);
        dismiss(&pool, &id).await.unwrap();
        assert!(splits(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_refused_read_or_removal_keeps_the_step() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        server.fail("GET", "/events/m", 403, false);
        assert_eq!(resume(&pool).await, 1);
        assert_eq!(journal(&pool).await, ["created"]);
        assert_eq!(splits(&pool).await[0].0, SeriesSplitProgress::Attention);

        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 412, false);
        server.fail("DELETE", "", 403, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(ATTENTION));
        assert_eq!(journal(&pool).await, ["reverting"]);
        assert!(server.item(&created_id(&server)).is_some());
        assert!(take_reverted(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_exception_changed_meanwhile_is_carried_again_before_it_goes() {
        let (server, pool) = setup().await;
        server.fail("DELETE", "/events/m_02", 412, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        assert_eq!(journal(&pool).await, ["truncated"]);
        let mut changed = server.item("m_02").unwrap();
        changed["etag"] = json!("x9");
        changed["summary"] = json!("Retro, later");
        server.put("m_02", changed);
        assert_eq!(resume(&pool).await, 1);
        let carried = server
            .item(&format!("{}_20260402", created_id(&server)))
            .unwrap();
        assert_eq!(carried["summary"], "Retro, later");
        assert!(gone(&server, "m_02"));
        let deletes = server.sent("DELETE", "/events/m_02");
        assert!(deletes
            .iter()
            .all(|sent| sent.headers.contains("if-match:")));
    }

    #[tokio::test]
    async fn a_resumed_cleanup_needs_the_original_to_be_cut_by_this_operation() {
        let (server, pool) = setup().await;
        server.fail("DELETE", "/events/m_02", 412, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        assert_eq!(journal(&pool).await, ["truncated"]);
        let deletes = server.sent("DELETE", "").len();
        // Somebody else rewrote the cut: the mark and the version are gone.
        let mut master = server.item("m").unwrap();
        master["etag"] = json!("m9");
        master["recurrence"] = json!(["RRULE:FREQ=DAILY;UNTIL=20260331T065959Z"]);
        master.as_object_mut().unwrap().remove("extendedProperties");
        server.put("m", master);
        assert_eq!(resume(&pool).await, 1);
        assert_eq!(server.sent("DELETE", "").len(), deletes);
        assert!(!gone(&server, "m_03"));
        let attention = SeriesSplitProgress::Attention;
        assert_eq!(
            splits(&pool).await,
            [status(attention, "cut_elsewhere", "present")]
        );
    }

    #[tokio::test]
    async fn a_revert_with_both_halves_gone_needs_attention() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/m", 412, false);
        server.fail("DELETE", "", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        assert_eq!(journal(&pool).await, ["reverting"]);
        server.remove("m");
        server.remove(&created_id(&server));
        assert_eq!(resume(&pool).await, 1);
        assert_eq!(journal(&pool).await, ["reverting"]);
        assert_eq!(splits(&pool).await[0].0, SeriesSplitProgress::Attention);
        assert!(take_reverted(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_new_series_that_was_edited_is_not_adopted() {
        type Edit = fn(&mut Value, &Server, &str);
        let edits: [(&str, Edit); 4] = [
            ("title", |event, _, _| event["summary"] = json!("Edited")),
            ("guests", |event, _, _| {
                event["attendees"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "email": "extra@example.com" }));
            }),
            ("reminders", |event, _, _| {
                event["reminders"] = json!({
                    "useDefault": false,
                    "overrides": [{ "method": "popup", "minutes": 5 }],
                });
            }),
            ("a stray exception", |_, server, id| {
                server.put(
                    &format!("{id}_0405"),
                    json!({
                        "id": format!("{id}_0405"), "etag": "s1", "recurringEventId": id,
                        "iCalUID": format!("{id}@google.com"), "summary": "Stray",
                        "originalStartTime": time("2026-04-05T09:00:00+02:00"),
                        "start": time("2026-04-05T09:00:00+02:00"),
                        "end": time("2026-04-05T09:30:00+02:00"),
                    }),
                );
            }),
        ];
        for (name, edit) in edits {
            let (server, pool) = setup().await;
            server.fail("POST", "/events", 500, true);
            assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
            let id = created_id(&server);
            let mut event = server.item(&id).unwrap();
            edit(&mut event, &server, &id);
            server.put(&id, event);
            assert_eq!(resume(&pool).await, 1, "{name}");
            assert!(server.sent("PATCH", "/events/m").is_empty(), "{name}");
            assert!(server.sent("DELETE", "").is_empty(), "{name}");
            assert_eq!(
                splits(&pool).await[0].0,
                SeriesSplitProgress::Attention,
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn a_series_without_a_version_is_not_split() {
        let (server, pool) = setup().await;
        let mut master = server.item("m").unwrap();
        master.as_object_mut().unwrap().remove("etag");
        server.put("m", master);
        assert_eq!(save(&pool, following("Renamed")).await, Some(UNSUPPORTED));
        for method in ["POST", "PATCH", "DELETE"] {
            assert!(server.sent(method, "").is_empty(), "{method}");
        }
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn an_exception_without_a_version_is_not_removed() {
        let (server, pool) = setup().await;
        let mut early = server.item("m_02").unwrap();
        early.as_object_mut().unwrap().remove("etag");
        server.put("m_02", early);
        assert!(save(&pool, following("Renamed")).await.is_some());
        assert!(!gone(&server, "m_02"));
        assert!(server.sent("DELETE", "/events/m_02").is_empty());
        assert_eq!(journal(&pool).await, ["truncated"]);
        assert_eq!(splits(&pool).await[0].0, SeriesSplitProgress::Attention);
    }

    #[tokio::test]
    async fn a_carry_the_server_does_not_take_keeps_the_old_exception() {
        let (server, pool) = setup().await;
        server.put("ignores-summary", json!({}));
        assert!(save(&pool, following("Renamed")).await.is_some());
        assert!(!gone(&server, "m_02"));
        assert!(server.sent("PATCH", "/events/m").is_empty());
        assert_eq!(splits(&pool).await[0].0, SeriesSplitProgress::Attention);
    }

    #[tokio::test]
    async fn a_split_reports_when_each_half_was_last_verified() {
        let (server, pool) = setup().await;
        server.fail("DELETE", "/events/m_02", 412, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        let split = unfinished(&pool, false).await.unwrap().remove(0);
        assert!(split.original_seen_at.is_some() && split.continuation_seen_at.is_some());
        assert!(split
            .split_at
            .is_some_and(|at| at.starts_with("2026-03-31")));
        assert!(!split.calendar.is_empty());
        stop(&pool, &split.id).await.unwrap();
        dismiss(&pool, &split.id).await.unwrap();
        assert!(unfinished(&pool, false).await.unwrap().is_empty());
        let kept = unfinished(&pool, true).await.unwrap();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].progress, SeriesSplitProgress::Dismissed);
    }
}

mod outlook {
    use super::*;

    /// A Graph resource returns collections and properties only when asked.
    fn view(item: &Value, request: &Request) -> Value {
        let mut view = item.clone();
        let selected = |name: &str| request.param("$select").split(',').any(|own| own == name);
        let expand = request.param("$expand");
        let fields = view.as_object_mut().unwrap();
        if !selected("cancelledOccurrences") {
            fields.remove("cancelledOccurrences");
        }
        if !(selected("exceptionOccurrences") && expand.contains("exceptionOccurrences")) {
            fields.remove("exceptionOccurrences");
        } else if let Some(Value::Array(exceptions)) = fields.get_mut("exceptionOccurrences") {
            // An expanded exception carries only the fields that were selected.
            for exception in exceptions {
                exception
                    .as_object_mut()
                    .unwrap()
                    .retain(|name, _| name == "id" || selected(name));
            }
        }
        if let Some(Value::Array(properties)) = fields.remove("singleValueExtendedProperties") {
            let wanted: Vec<Value> = properties
                .into_iter()
                .filter(|own| expand.contains(&format!("'{}'", own["id"].as_str().unwrap())))
                .collect();
            if !wanted.is_empty() {
                fields.insert("singleValueExtendedProperties".into(), json!(wanted));
            }
        }
        view
    }

    /// Add, replace or drop the exception of `series` standing for `original`.
    fn note_exception(world: &mut World, series: &str, original: &Value, now: Option<Value>) {
        if let Some(list) = world
            .items
            .get_mut(series)
            .and_then(|master| master["exceptionOccurrences"].as_array_mut())
        {
            list.retain(|own| &own["originalStart"] != original);
            list.extend(now);
        }
    }

    fn handler(world: &mut World, request: &Request) -> (u16, Option<String>, String) {
        let parts: Vec<&str> = request.path.split('/').filter(|p| !p.is_empty()).collect();
        let version = json!(format!("k{}", world.log.len()));
        match (request.method.as_str(), parts.as_slice()) {
            ("GET", ["me", "events", id]) => match world.items.get(*id) {
                Some(item) => (200, None, view(item, request).to_string()),
                None => (404, None, String::new()),
            },
            ("GET", ["me", "events", series, "instances"]) => {
                let from = request.param("startDateTime");
                let to = request.param("endDateTime");
                if from.len() < 19 || to.len() < 19 {
                    return (400, None, String::new());
                }
                let instances = world.items.iter().filter(|(name, instance)| {
                    let at = instance["start"]["dateTime"].as_str().unwrap_or_default();
                    name.starts_with(&format!("{series}_")) && at >= &from[..19] && at < &to[..19]
                });
                list("value", instances.map(|(_, own)| own.clone()).collect())
            }
            ("GET", ["me", "calendars", "cal", "events"]) => {
                let wanted = request
                    .param("$filter")
                    .split("ep/value eq '")
                    .nth(1)
                    .and_then(|rest| rest.split('\'').next());
                let series = world.items.values().filter(|item| {
                    item["type"] == "seriesMaster"
                        && wanted.is_none_or(|wanted| {
                            item["singleValueExtendedProperties"]
                                .as_array()
                                .is_some_and(|own| own.iter().any(|own| own["value"] == wanted))
                        })
                });
                list("value", series.cloned().collect())
            }
            ("POST", ["me", "calendars", "cal", "events"]) => {
                let mut body = request.json();
                body["id"] = json!("new");
                body["changeKey"] = json!("n1");
                body["@odata.etag"] = json!("W/\"n1\"");
                body["type"] = json!("seriesMaster");
                body["cancelledOccurrences"] = json!([]);
                body["exceptionOccurrences"] = json!([]);
                let first = body["recurrence"]["range"]["startDate"].as_str().unwrap();
                let first = chrono::NaiveDate::parse_from_str(first, "%Y-%m-%d").unwrap();
                for day in first.iter_days().take(8) {
                    let name = format!("new_{}", day.format("%m%d"));
                    world.items.insert(
                        name.clone(),
                        instance(
                            &name,
                            "new",
                            &day.to_string(),
                            body["subject"].as_str().unwrap(),
                        ),
                    );
                }
                world.items.insert("new".into(), body.clone());
                (201, None, body.to_string())
            }
            ("PATCH", ["me", "events", id]) => {
                let resets = world.items.contains_key("resets");
                let drops = world.items.contains_key("drops-subject");
                let Some(event) = world.items.get_mut(*id) else {
                    return (404, None, String::new());
                };
                if event.get("@odata.etag").is_some() && request.headers.contains("if-match: ") {
                    let current = event["@odata.etag"].clone();
                    if !request.matches(&current) {
                        return (412, None, String::new());
                    }
                }
                let mut reset = false;
                for (key, value) in request.json().as_object().unwrap() {
                    if key == "subject" && drops && event["seriesMasterId"] == "master" {
                        continue;
                    }
                    if key == "singleValueExtendedProperties" {
                        let mut own = event[key].as_array().cloned().unwrap_or_default();
                        for added in value.as_array().unwrap() {
                            own.retain(|property| property["id"] != added["id"]);
                            own.push(added.clone());
                        }
                        event[key] = Value::Array(own);
                    } else {
                        event[key] = value.clone();
                        // Exchange may drop a series' exceptions with its range.
                        if key == "recurrence" && resets {
                            event["exceptionOccurrences"] = json!([]);
                            reset = true;
                        }
                    }
                }
                event["changeKey"] = version.clone();
                if event.get("@odata.etag").is_some() {
                    event["@odata.etag"] = json!(format!("W/\"{}\"", version.as_str().unwrap()));
                }
                let event = event.clone();
                if reset {
                    // The dates of the series that came back lose their own say.
                    let subject = event["subject"].clone();
                    for item in world.items.values_mut() {
                        if item["seriesMasterId"] == *id {
                            item["subject"] = subject.clone();
                        }
                    }
                }
                if let Some(series) = event["seriesMasterId"].as_str() {
                    let now = Some(event.clone());
                    note_exception(world, series, &event["originalStart"], now);
                }
                (200, None, event.to_string())
            }
            ("DELETE", ["me", "events", id]) => {
                if let Some(item) = world.items.get(*id) {
                    if item.get("@odata.etag").is_some()
                        && request.headers.contains("if-match: ")
                        && !request.matches(&item["@odata.etag"])
                    {
                        return (412, None, String::new());
                    }
                }
                let Some(event) = world.items.remove(*id) else {
                    return (404, None, String::new());
                };
                if let Some(series) = event["seriesMasterId"].as_str() {
                    note_exception(world, series, &event["originalStart"], None);
                    let day = &event["originalStart"].as_str().unwrap()[..10];
                    let cancelled = json!(format!("OID.{series}.{day}"));
                    if let Some(list) = world
                        .items
                        .get_mut(series)
                        .and_then(|master| master["cancelledOccurrences"].as_array_mut())
                    {
                        list.push(cancelled);
                    }
                } else {
                    world.items.retain(|_, item| item["seriesMasterId"] != **id);
                }
                (204, None, String::new())
            }
            _ => (500, None, String::new()),
        }
    }

    fn time(at: &str) -> Value {
        json!({ "dateTime": at, "timeZone": "UTC" })
    }

    /// The occurrence of `series` on `date`, 09:00 Berlin summer time.
    fn instance(id: &str, series: &str, date: &str, subject: &str) -> Value {
        json!({
            "id": id, "changeKey": "o1", "seriesMasterId": series, "type": "occurrence",
            "subject": subject,
            "originalStart": format!("{date}T07:00:00Z"),
            "start": time(&format!("{date}T07:00:00.0000000")),
            "end": time(&format!("{date}T07:30:00.0000000")),
        })
    }

    async fn setup() -> (Server, SqlitePool) {
        let server = Server::start(handler).await;
        crate::providers::outlook::calendar::TEST_API_BASE
            .with(|base| *base.borrow_mut() = Some(server.base.clone()));
        let config = json!({"oauth": {
            "provider": "outlook", "client_id": "fixture", "access_token": "token",
            "refresh_token": "refresh", "expires_at": "2099-01-01T00:00:00Z",
            "scope": "openid offline_access https://graph.microsoft.com/Calendars.ReadWrite"
        }})
        .to_string();
        let pool = database("outlook", &config).await;
        // A title of its own, after the split.
        let renamed = instance("master_0403", "master", "2026-04-03", "Demo");
        server.put(
            "master",
            json!({
                "id": "master", "changeKey": "m1", "@odata.etag": "W/\"m1\"",
                "subject": "Standup", "isOrganizer": true,
                "type": "seriesMaster", "isAllDay": false,
                "start": time("2026-03-27T08:00:00.0000000"),
                "end": time("2026-03-27T08:30:00.0000000"),
                "attendees": [{ "emailAddress": { "address": "guest@example.com" },
                    "status": { "response": "accepted" } }],
                "recurrence": {
                    "pattern": { "type": "daily", "interval": 1 },
                    "range": { "type": "numbered", "startDate": "2026-03-27",
                        "numberOfOccurrences": 10, "recurrenceTimeZone": "Europe/Berlin" }
                },
                "cancelledOccurrences": ["OID.master.2026-04-02"],
                "exceptionOccurrences": [renamed.clone()],
            }),
        );
        server.put(
            "master_0331",
            instance("master_0331", "master", "2026-03-31", "Standup"),
        );
        server.put("master_0403", renamed);
        // Another split series in the same calendar.
        server.put(
            "decoy",
            json!({
                "id": "decoy", "type": "seriesMaster", "subject": "Decoy",
                "singleValueExtendedProperties": [{
                    "id": "String {8f1e2c7a-5b0d-4a2e-9c3f-1d6a7b4e9f10} Name SatchelSeriesSplit",
                    "value": "another",
                }],
            }),
        );
        occurrence_row(&pool, "outlook", "master_0331", "o1").await;
        (server, pool)
    }

    fn assert_cut(server: &Server) {
        let range = server.item("master").unwrap()["recurrence"]["range"].clone();
        assert_eq!(range["type"], "endDate");
        assert_eq!(range["endDate"], "2026-03-30");
    }

    #[tokio::test]
    async fn creates_the_new_series_then_ends_the_old_one_by_date() {
        let (server, pool) = setup().await;
        assert_eq!(save(&pool, following("Renamed")).await, None);
        let created = server.sent("POST", "/events")[0].json();
        assert_eq!(created["subject"], "Renamed");
        assert_eq!(created["recurrence"]["range"]["numberOfOccurrences"], 6);
        assert_eq!(created["recurrence"]["range"]["startDate"], "2026-03-31");
        assert_eq!(created["start"]["dateTime"], "2026-03-31T09:00:00");
        assert!(created["attendees"][0].get("status").is_none());
        assert_cut(&server);
        // The cancelled date and the renamed one carry over to their own days.
        assert!(server.item("new_0402").is_none());
        assert_eq!(server.item("new_0403").unwrap()["subject"], "Demo");
        assert_eq!(server.item("new_0404").unwrap()["subject"], "Renamed");
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_failed_cut_is_resumed_without_a_second_series() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/master", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        assert_eq!(resume(&pool).await, 1);
        assert_cut(&server);
        assert_eq!(server.sent("POST", "/events").len(), 1);
    }

    #[tokio::test]
    async fn a_lost_create_answer_adopts_the_marked_series() {
        let (server, pool) = setup().await;
        server.fail("POST", "/events", 500, true);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        assert_eq!(resume(&pool).await, 1);
        assert_eq!(server.sent("POST", "/events").len(), 1);
        assert_cut(&server);
        assert_eq!(server.item("new_0403").unwrap()["subject"], "Demo");
        assert!(server.sent("PATCH", "/events/decoy").is_empty());
    }

    #[tokio::test]
    async fn a_refused_cut_takes_the_new_series_back() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/master", 403, false);
        assert_eq!(
            save(&pool, following("Renamed")).await,
            Some("backend.errors.calendarEventReadOnly")
        );
        assert!(server.item("new").is_none());
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_refused_rollback_is_not_reported_as_done() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/master", 403, false);
        server.fail("DELETE", "/events/new", 403, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(ATTENTION));
        assert_eq!(journal(&pool).await, ["reverting"]);
        assert!(server.item("new").is_some());
    }

    #[tokio::test]
    async fn a_lost_earlier_exception_is_not_reported_as_done() {
        let (server, pool) = setup().await;
        let early = instance("master_0328", "master", "2026-03-28", "Early");
        server.put("master_0328", early.clone());
        let mut master = server.item("master").unwrap();
        master["exceptionOccurrences"]
            .as_array_mut()
            .unwrap()
            .push(early);
        server.put("master", master);
        server.put("resets", json!({}));
        server.fail("PATCH", "/events/master_0328", 400, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(ATTENTION));
        assert_eq!(journal(&pool).await, ["truncated"]);
        let attention = SeriesSplitProgress::Attention;
        assert_eq!(splits(&pool).await, [status(attention, "cut", "present")]);
        let plan: String = sqlx::query_scalar("SELECT plan_json FROM calendar_series_splits")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(plan.contains("Early"), "the recovery data is kept: {plan}");
    }

    #[tokio::test]
    async fn exceptions_that_cannot_be_read_stop_the_split_before_it_writes() {
        let (server, pool) = setup().await;
        let mut master = server.item("master").unwrap();
        master
            .as_object_mut()
            .unwrap()
            .remove("exceptionOccurrences");
        server.put("master", master);
        assert_eq!(save(&pool, following("Renamed")).await, Some(UNSUPPORTED));
        assert!(server.sent("POST", "/events").is_empty());
        assert!(server.sent("PATCH", "").is_empty());
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_moved_occurrence_ends_at_the_time_it_was_given() {
        let (server, pool) = setup().await;
        let mut moved = server.item("master_0331").unwrap();
        moved["start"] = time("2026-03-31T09:00:00.0000000");
        moved["end"] = time("2026-03-31T09:30:00.0000000");
        server.put("master_0331", moved.clone());
        let mut master = server.item("master").unwrap();
        master["exceptionOccurrences"]
            .as_array_mut()
            .unwrap()
            .push(moved);
        server.put("master", master);
        let shown = ("2026-03-31T09:00:00Z", "2026-03-31T09:30:00Z");
        occurrence_at(&pool, "outlook", "master_0331", "o1", shown).await;
        let input = EventInput {
            starts_at: "2026-03-31T10:00:00Z".into(),
            ends_at: "2026-03-31T10:30:00Z".into(),
            ..following("Standup")
        };
        assert_eq!(save(&pool, input).await, None);
        let first = server.item("new_0331").unwrap();
        assert_eq!(first["start"]["dateTime"], "2026-03-31T12:00:00");
        assert_eq!(first["end"]["dateTime"], "2026-03-31T12:30:00");
    }

    #[tokio::test]
    async fn an_all_day_series_east_of_utc_plus_twelve_keeps_its_first_day() {
        let (server, pool) = setup().await;
        let mut master = server.item("master").unwrap();
        master["isAllDay"] = json!(true);
        // Local midnight of the 27th in Tongatapu.
        master["start"] = time("2026-03-26T11:00:00.0000000");
        master["end"] = time("2026-03-27T11:00:00.0000000");
        master["recurrence"]["range"]["recurrenceTimeZone"] = json!("Pacific/Tongatapu");
        server.put("master", master);
        let mut second = server.item("master_0331").unwrap();
        second["originalStart"] = json!("2026-03-27T11:00:00Z");
        second["start"] = time("2026-03-27T11:00:00.0000000");
        server.put("master_0331", second);
        delete_event(
            &pool,
            &SyncQueue::new(),
            "row",
            Some(RecurrenceScope::Following),
        )
        .await
        .unwrap();
        let range = server.item("master").unwrap()["recurrence"]["range"].clone();
        assert_eq!(range["endDate"], "2026-03-27");
        assert!(server.sent("DELETE", "/events/master").is_empty());
    }

    #[tokio::test]
    async fn the_new_series_is_locked_while_the_old_one_is_not_cut() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/master", 500, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
        server.fail("PATCH", "/events/master", 500, false);
        sqlx::query("UPDATE calendar_events SET remote_href = 'new_0404', uid = 'new-uid'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(save(&pool, following("Again")).await, Some(LOCKED));
        assert_eq!(server.sent("POST", "/events").len(), 1);
    }

    #[tokio::test]
    async fn a_stale_mirror_never_splits_a_series_twice() {
        let (server, pool) = setup().await;
        assert_eq!(save(&pool, following("Renamed")).await, None);
        assert_eq!(
            save(&pool, following("Again")).await,
            Some("backend.errors.outlookEventChangedRemotely")
        );
        assert_eq!(server.sent("POST", "/events").len(), 1);
    }

    #[tokio::test]
    async fn deleting_this_and_following_only_ends_the_range() {
        let (server, pool) = setup().await;
        delete_event(
            &pool,
            &SyncQueue::new(),
            "row",
            Some(RecurrenceScope::Following),
        )
        .await
        .unwrap();
        assert_cut(&server);
        assert!(server.sent("POST", "/events").is_empty());
    }

    /// An earlier exception that a cut of the range would take with it.
    fn early_exception(server: &Server) {
        let early = instance("master_0328", "master", "2026-03-28", "Early");
        server.put("master_0328", early.clone());
        let mut master = server.item("master").unwrap();
        master["exceptionOccurrences"]
            .as_array_mut()
            .unwrap()
            .push(early);
        server.put("master", master);
        server.put("resets", json!({}));
    }

    #[tokio::test]
    async fn the_exceptions_are_read_with_their_original_start() {
        let (server, pool) = setup().await;
        assert_eq!(save(&pool, following("Renamed")).await, None);
        let reads = server.sent("GET", "/events/master");
        assert!(reads.iter().any(|read| read
            .param("$select")
            .split(',')
            .any(|f| f == "originalStart")));
        // A series with a moved occurrence is split like any other.
        assert_eq!(server.item("new_0403").unwrap()["subject"], "Demo");
    }

    #[tokio::test]
    async fn the_cut_names_the_version_it_cuts() {
        let (server, pool) = setup().await;
        assert_eq!(save(&pool, following("Renamed")).await, None);
        let cut = &server.sent("PATCH", "/events/master")[0];
        assert!(
            cut.headers.contains("if-match: w/\"m1\""),
            "{}",
            cut.headers
        );
    }

    #[tokio::test]
    async fn a_cut_refused_for_its_version_keeps_both_series() {
        let (server, pool) = setup().await;
        server.fail("PATCH", "/events/master", 412, false);
        assert_eq!(save(&pool, following("Renamed")).await, Some(ATTENTION));
        assert_eq!(journal(&pool).await, ["created"]);
        assert!(server.item("new").is_some());
        assert!(server.sent("DELETE", "/events/new").is_empty());
    }

    #[tokio::test]
    async fn a_series_without_a_version_is_not_split() {
        for field in ["@odata.etag", "changeKey"] {
            let (server, pool) = setup().await;
            let mut master = server.item("master").unwrap();
            master.as_object_mut().unwrap().remove(field);
            server.put("master", master);
            assert_eq!(save(&pool, following("Renamed")).await, Some(UNSUPPORTED));
            assert!(server.sent("POST", "").is_empty(), "{field}");
            assert!(server.sent("PATCH", "").is_empty(), "{field}");
        }
    }

    #[tokio::test]
    async fn an_earlier_exception_is_restored_and_read_back() {
        let (server, pool) = setup().await;
        early_exception(&server);
        assert_eq!(save(&pool, following("Renamed")).await, None);
        assert_eq!(server.item("master_0328").unwrap()["subject"], "Early");
        assert!(journal(&pool).await.is_empty());
    }

    #[tokio::test]
    async fn a_restore_the_server_does_not_take_keeps_the_journal() {
        let (server, pool) = setup().await;
        early_exception(&server);
        server.put("drops-subject", json!({}));
        assert_eq!(save(&pool, following("Renamed")).await, Some(ATTENTION));
        assert_eq!(journal(&pool).await, ["truncated"]);
        let plan: String = sqlx::query_scalar("SELECT plan_json FROM calendar_series_splits")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(plan.contains("Early"), "the recovery data is kept: {plan}");
    }

    #[tokio::test]
    async fn a_new_series_that_was_edited_is_not_adopted() {
        type Edit = fn(&mut Value);
        let edits: [(&str, Edit); 3] = [
            ("title", |event| event["subject"] = json!("Edited")),
            ("body", |event| {
                event["body"] = json!({ "contentType": "text", "content": "Agenda" });
            }),
            ("guests", |event| {
                event["attendees"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "emailAddress": { "address": "extra@example.com" } }));
            }),
        ];
        for (name, edit) in edits {
            let (server, pool) = setup().await;
            server.fail("POST", "/events", 500, true);
            assert_eq!(save(&pool, following("Renamed")).await, Some(PENDING));
            let mut event = server.item("new").unwrap();
            edit(&mut event);
            server.put("new", event);
            assert_eq!(resume(&pool).await, 1, "{name}");
            assert!(server.sent("PATCH", "/events/master").is_empty(), "{name}");
            assert!(server.sent("DELETE", "").is_empty(), "{name}");
            assert_eq!(
                splits(&pool).await[0].0,
                SeriesSplitProgress::Attention,
                "{name}"
            );
        }
    }
}

mod caldav {
    use super::*;
    use crate::calendar::series::occurrence_id;

    fn handler(world: &mut World, request: &Request) -> (u16, Option<String>, String) {
        let name = request.path.clone();
        let current = world
            .items
            .get(&name)
            .map(|item| item["etag"].as_str().unwrap().to_string())
            .filter(|etag| !etag.is_empty());
        match request.method.as_str() {
            "GET" => match world.items.get(&name) {
                Some(item) => (200, current, item["ics"].as_str().unwrap().to_string()),
                None => (404, None, String::new()),
            },
            "PUT" => {
                if request.headers.contains("if-none-match: *") && current.is_some() {
                    return (412, None, String::new());
                }
                let guarded = request.headers.contains("if-match:");
                let matches = current
                    .as_ref()
                    .is_some_and(|etag| request.headers.contains(&format!("if-match: {etag}")));
                if guarded && !matches {
                    return (412, None, String::new());
                }
                let etag = format!("\"v{}\"", world.log.len());
                world
                    .items
                    .insert(name, json!({ "etag": etag, "ics": request.body }));
                (201, Some(etag), String::new())
            }
            "DELETE" => {
                if current.is_some() && !request.matches(&json!(current)) {
                    return (412, None, String::new());
                }
                world.items.remove(&name);
                (204, None, String::new())
            }
            _ => (500, None, String::new()),
        }
    }

    const ORIGINAL: &str = "/work/series.ics";

    /// A series with one later exception, saved locally and then served.
    async fn setup(rrule: &str, all_day: bool) -> (Server, SqlitePool) {
        setup_with(rrule, all_day, &[]).await
    }

    /// `extra` lines precede the events.
    async fn setup_with(rrule: &str, all_day: bool, extra: &[&str]) -> (Server, SqlitePool) {
        let server = Server::start(handler).await;
        let pool = database("imap", "{}").await;
        let (start, end) = if all_day {
            ("20260327", "20260328")
        } else {
            (
                "TZID=Europe/Berlin:20260327T090000",
                "TZID=Europe/Berlin:20260327T093000",
            )
        };
        let property = |name: &str, value: &str| {
            if all_day {
                format!("{name};VALUE=DATE:{value}")
            } else {
                format!("{name};{value}")
            }
        };
        let exception = if all_day {
            ("20260402", "20260402", "20260403")
        } else {
            (
                "TZID=Europe/Berlin:20260402T090000",
                "TZID=Europe/Berlin:20260402T090000",
                "TZID=Europe/Berlin:20260402T093000",
            )
        };
        let mut lines = vec![
            "BEGIN:VCALENDAR".to_string(),
            "VERSION:2.0".into(),
            "BEGIN:VEVENT".into(),
            "UID:series@example.com".into(),
            "DTSTAMP:20260101T000000Z".into(),
            property("DTSTART", start),
            property("DTEND", end),
            format!("RRULE:{rrule}"),
            "SUMMARY:Standup".into(),
            "ORGANIZER:mailto:me@example.com".into(),
            "ATTENDEE;PARTSTAT=ACCEPTED:mailto:guest@example.com".into(),
            "END:VEVENT".into(),
            "BEGIN:VEVENT".into(),
            "UID:series@example.com".into(),
            property("RECURRENCE-ID", exception.0),
            property("DTSTART", exception.1),
            property("DTEND", exception.2),
            "SUMMARY:Retro".into(),
            "END:VEVENT".into(),
            "END:VCALENDAR".into(),
            String::new(),
        ];
        lines.splice(2..2, extra.iter().map(|line| (*line).to_string()));
        let ics = lines.join("\r\n");
        server.put(ORIGINAL, json!({ "etag": "\"v0\"", "ics": ics }));
        let config = json!({"caldav": {
            "server": format!("{}/", server.base), "username": "me", "password": "secret"
        }})
        .to_string();
        sqlx::query("UPDATE accounts SET config = ? WHERE id = 'a'")
            .bind(crate::accounts::encrypt_account_config("a", &config).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        CalendarRepository::new(&pool)
            .upsert_caldav_resource(
                "row",
                "a",
                &format!("{}/work/", server.base),
                &format!("{}{ORIGINAL}", server.base),
                Some("\"v0\""),
                &ics,
            )
            .await
            .unwrap();
        (server, pool)
    }

    /// Named directly: listing expands only around today.
    fn occurrence(all_day: bool) -> String {
        let time = if all_day { "00:00:00" } else { "07:00:00" };
        occurrence_id("row", &format!("2026-03-31T{time}Z"))
    }

    fn edit(starts_at: &str, ends_at: &str, all_day: bool) -> EventInput {
        EventInput {
            id: Some(occurrence(all_day)),
            starts_at: starts_at.into(),
            ends_at: ends_at.into(),
            all_day,
            ..following("Standup")
        }
    }

    fn text(server: &Server, name: &str) -> String {
        server.item(name).unwrap()["ics"].as_str().unwrap().into()
    }

    fn continuation(server: &Server) -> Option<String> {
        server
            .world
            .lock()
            .unwrap()
            .items
            .keys()
            .find(|name| *name != ORIGINAL)
            .cloned()
    }

    #[tokio::test]
    async fn a_move_carries_the_exceptions_across_daylight_saving() {
        let (server, pool) = setup("FREQ=DAILY;UNTIL=20260410T070000Z", false).await;
        let input = edit("2026-03-31T08:00:00Z", "2026-03-31T08:30:00Z", false);
        assert_eq!(save(&pool, input).await, None);
        let new = text(&server, &continuation(&server).unwrap());
        assert!(
            new.contains("DTSTART;TZID=Europe/Berlin:20260331T100000"),
            "{new}"
        );
        assert!(
            new.contains("RECURRENCE-ID;TZID=Europe/Berlin:20260402T100000"),
            "{new}"
        );
        assert!(new.contains("UNTIL=20260410T080000Z"), "{new}");
        assert!(new.contains("PARTSTAT=ACCEPTED"));
        let old = text(&server, ORIGINAL);
        assert!(old.contains("UNTIL=20260331T065959Z"), "{old}");
        assert!(!old.contains("Retro"));
        // Both halves are mirrored; the original keeps its row.
        let rows: Vec<(String, String)> =
            sqlx::query_as("SELECT id, raw_ics FROM calendar_events ORDER BY id = 'row'")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].1.contains("Retro") && rows[1].0 == "row");
    }

    #[tokio::test]
    async fn an_all_day_series_ends_the_day_before() {
        let (server, pool) = setup("FREQ=DAILY;COUNT=10", true).await;
        let input = edit("2026-03-31", "2026-04-01", true);
        assert_eq!(save(&pool, input).await, None);
        assert!(text(&server, ORIGINAL).contains("UNTIL=20260330"));
        let new = text(&server, &continuation(&server).unwrap());
        assert!(new.contains("COUNT=6"), "{new}");
        assert!(new.contains("DTSTART;VALUE=DATE:20260331"), "{new}");
    }

    #[tokio::test]
    async fn a_failed_cut_is_resumed_and_a_lost_one_recognised() {
        for applied in [false, true] {
            let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
            server.fail("PUT", "series.ics", 500, applied);
            let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
            assert_eq!(save(&pool, input).await, Some(PENDING));
            assert_eq!(resume(&pool).await, 1);
            assert!(text(&server, ORIGINAL).contains("UNTIL=20260331T065959Z"));
            assert!(continuation(&server).is_some());
            assert!(journal(&pool).await.is_empty());
        }
    }

    #[tokio::test]
    async fn a_changed_original_takes_the_new_resource_back() {
        let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
        server.fail("PUT", "series.ics", 412, false);
        let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
        assert_eq!(
            save(&pool, input).await,
            Some("backend.errors.calendarEventChanged")
        );
        assert!(continuation(&server).is_none());
        assert!(text(&server, ORIGINAL).contains("Retro"));
        let removed = server.sent("DELETE", ".ics");
        assert!(removed[0].headers.contains("if-match:"));
    }

    #[tokio::test]
    async fn somebody_elses_resource_under_the_new_name_is_left_alone() {
        let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
        server.fail("PUT", "series.ics", 500, false);
        let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
        assert_eq!(save(&pool, input).await, Some(PENDING));
        let name = continuation(&server).unwrap();
        let foreign = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:foreign\r\nDTSTART:20260401T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        server.put(&name, json!({ "etag": "\"f1\"", "ics": foreign }));
        assert_eq!(resume(&pool).await, 1);
        assert_eq!(text(&server, &name), foreign);
        assert!(server.sent("DELETE", ".ics").is_empty());
        assert!(text(&server, ORIGINAL).contains("Retro"));
    }

    #[tokio::test]
    async fn a_cut_by_somebody_else_keeps_both_resources() {
        let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
        server.fail("PUT", "series.ics", 500, false);
        let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
        assert_eq!(save(&pool, input).await, Some(PENDING));
        let cut = text(&server, ORIGINAL).replace("COUNT=10", "UNTIL=20260331T065959Z");
        server.put(ORIGINAL, json!({ "etag": "\"other\"", "ics": cut }));
        assert_eq!(resume(&pool).await, 1);
        assert!(continuation(&server).is_some());
        assert!(server.sent("DELETE", ".ics").is_empty());
        let attention = SeriesSplitProgress::Attention;
        assert_eq!(
            splits(&pool).await,
            [status(attention, "cut_elsewhere", "present")]
        );
    }

    #[tokio::test]
    async fn a_sync_after_the_split_finds_the_row_of_the_new_resource() {
        let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
        let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
        assert_eq!(save(&pool, input).await, None);
        let name = continuation(&server).unwrap();
        let href = format!("{}{name}", server.base);
        let own = crate::db::calendar::caldav_event_id("a", &href);
        // The sync names the row after the href; the split must have too.
        for id in [own.as_str(), "dav-event-other"] {
            CalendarRepository::new(&pool)
                .upsert_caldav_resource(
                    id,
                    "a",
                    &format!("{}/work/", server.base),
                    &href,
                    Some("\"v9\""),
                    &text(&server, &name),
                )
                .await
                .unwrap();
        }
        let ids: Vec<String> =
            sqlx::query_scalar("SELECT id FROM calendar_events WHERE remote_href = ?")
                .bind(&href)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(ids, [own]);
    }

    #[tokio::test]
    async fn a_zone_redefined_by_the_resource_is_refused_before_creating() {
        let zone = [
            "BEGIN:VTIMEZONE",
            "TZID:Europe/Berlin",
            "BEGIN:STANDARD",
            "DTSTART:19700101T000000",
            "TZOFFSETFROM:+0500",
            "TZOFFSETTO:+0500",
            "END:STANDARD",
            "END:VTIMEZONE",
        ];
        let (server, pool) = setup_with("FREQ=DAILY;COUNT=10", false, &zone).await;
        let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
        assert!(save(&pool, input).await.is_some());
        assert!(server.sent("PUT", "").is_empty());
    }

    #[tokio::test]
    async fn deleting_this_and_following_only_cuts() {
        let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
        let id = occurrence(false);
        delete_event(
            &pool,
            &SyncQueue::new(),
            &id,
            Some(RecurrenceScope::Following),
        )
        .await
        .unwrap();
        assert!(text(&server, ORIGINAL).contains("UNTIL=20260331T065959Z"));
        assert!(continuation(&server).is_none());
    }

    #[tokio::test]
    async fn an_original_without_a_version_is_judged_by_what_it_still_covers() {
        // The cut is lost and the server stops naming versions.
        for (rrule, kept) in [("COUNT=3", false), ("COUNT=10", true)] {
            let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
            server.fail("PUT", "series.ics", 500, false);
            let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
            assert_eq!(save(&pool, input).await, Some(PENDING));
            let name = continuation(&server).unwrap();
            let own = text(&server, ORIGINAL).replace("COUNT=10", rrule);
            server.put(ORIGINAL, json!({ "etag": "", "ics": own }));
            assert_eq!(resume(&pool).await, 1, "{rrule}");
            assert!(server.sent("PUT", "series.ics").len() == 1, "{rrule}");
            if kept {
                // The original still covers the tail: the new resource goes.
                assert!(server.item(&name).is_none());
                assert!(splits(&pool).await.is_empty());
            } else {
                assert!(server.item(&name).is_some(), "{rrule}");
                assert!(server.sent("DELETE", ".ics").is_empty(), "{rrule}");
                assert_eq!(splits(&pool).await[0].0, SeriesSplitProgress::Attention);
            }
        }
    }

    #[tokio::test]
    async fn a_new_resource_that_was_edited_is_not_adopted() {
        let alarm = "BEGIN:VALARM\r\nTRIGGER:-PT5M\r\nACTION:DISPLAY\r\nEND:VALARM\r\nEND:VEVENT";
        let edits = [
            ("title", ("SUMMARY:Standup", "SUMMARY:Edited")),
            (
                "guests",
                (
                    "END:VEVENT",
                    "ATTENDEE:mailto:extra@example.com\r\nEND:VEVENT",
                ),
            ),
            ("alarm", ("END:VEVENT", alarm)),
        ];
        for (name, (from, to)) in edits {
            let (server, pool) = setup("FREQ=DAILY;COUNT=10", false).await;
            server.fail("PUT", ".ics", 500, true);
            let input = edit("2026-03-31T07:00:00Z", "2026-03-31T07:30:00Z", false);
            assert_eq!(save(&pool, input).await, Some(PENDING), "{name}");
            let href = continuation(&server).unwrap();
            let edited = text(&server, &href).replacen(from, to, 1);
            server.put(&href, json!({ "etag": "\"f2\"", "ics": edited }));
            assert_eq!(resume(&pool).await, 1, "{name}");
            assert!(text(&server, ORIGINAL).contains("COUNT=10"), "{name}");
            assert!(server.sent("DELETE", ".ics").is_empty(), "{name}");
            assert_eq!(
                splits(&pool).await[0].0,
                SeriesSplitProgress::Attention,
                "{name}"
            );
        }
    }
}
