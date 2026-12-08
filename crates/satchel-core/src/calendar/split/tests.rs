//! "This and following" against scripted servers: both phases, a failure
//! between them, lost answers and a refused cut.
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::{resume_pending, take_reverted};
use crate::calendar::{delete_event, save_event, EventInput, RecurrenceScope, SaveError};
use crate::db::calendar::{CalendarEventWrite, CalendarRepository, EventFlags};
use crate::sync::queue::SyncQueue;

const PENDING: &str = "backend.errors.calendarSplitPending";

#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    headers: String,
    body: String,
}

impl Request {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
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
                        fault.method == request.method && request.path.contains(fault.path)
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
        return Some(Request {
            method,
            path: path.replace("%40", "@"),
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
    CalendarRepository::new(pool)
        .upsert_event(CalendarEventWrite {
            id: "row",
            account_id: "a",
            uid: "series@example.com",
            title: "Standup",
            description: None,
            location: None,
            starts_at: "2026-03-31T07:00:00Z",
            ends_at: "2026-03-31T07:30:00Z",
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
        match (request.method.as_str(), parts.as_slice()) {
            ("GET", []) => list(
                "items",
                world
                    .items
                    .values()
                    .filter(|event| event["recurringEventId"] == "m")
                    .cloned()
                    .collect(),
            ),
            ("GET", [series, "instances"]) => {
                let id = format!("{series}_x");
                let instance = world
                    .items
                    .entry(id.clone())
                    .or_insert_with(|| json!({ "id": id }));
                list("items", vec![instance.clone()])
            }
            ("GET", [id]) => found(world.items.get(*id)),
            ("POST", []) => {
                let body = request.json();
                let id = body["id"].as_str().unwrap().to_string();
                if world.items.contains_key(&id) {
                    return (409, None, String::new());
                }
                world.items.insert(id, body);
                (200, None, "{}".into())
            }
            ("PATCH", [id]) => {
                let Some(event) = world.items.get_mut(*id) else {
                    return (404, None, String::new());
                };
                if let Some(etag) = event["etag"].as_str() {
                    let wanted = format!("if-match: {etag}").to_ascii_lowercase();
                    if request.headers.contains("if-match:") && !request.headers.contains(&wanted) {
                        return (412, None, String::new());
                    }
                }
                for (key, value) in request.json().as_object().unwrap() {
                    event[key] = value.clone();
                }
                (200, None, event.to_string())
            }
            ("DELETE", [id]) => {
                world.items.remove(*id);
                (204, None, String::new())
            }
            _ => (500, None, String::new()),
        }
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
        let time = |at: &str| json!({ "dateTime": at, "timeZone": "Europe/Berlin" });
        server.put(
            "m",
            json!({
                "id": "m", "etag": "m1", "status": "confirmed", "summary": "Standup",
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
                "originalStartTime": time("2026-03-31T09:00:00+02:00"),
                "start": time("2026-03-31T09:00:00+02:00"),
                "end": time("2026-03-31T09:30:00+02:00"),
            }),
        );
        // A later occurrence with a title of its own.
        server.put(
            "m_02",
            json!({
                "id": "m_02", "recurringEventId": "m", "summary": "Retro",
                "originalStartTime": time("2026-04-02T09:00:00+02:00"),
                "start": time("2026-04-02T09:00:00+02:00"),
                "end": time("2026-04-02T09:30:00+02:00"),
                "attendees": [{ "email": "guest@example.com", "responseStatus": "accepted" }],
            }),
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
        assert_eq!(server.item(&format!("{id}_x")).unwrap()["summary"], "Retro");
        assert!(server.item("m_02").is_none());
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
        assert!(server.item("m_02").is_some());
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
        assert!(server.item("m_02").is_none());
    }
}

mod outlook {
    use super::*;

    fn handler(world: &mut World, request: &Request) -> (u16, Option<String>, String) {
        let parts: Vec<&str> = request.path.split('/').filter(|p| !p.is_empty()).collect();
        match (request.method.as_str(), parts.as_slice()) {
            ("GET", ["me", "events", id]) => found(world.items.get(*id)),
            ("GET", ["me", "events", series, "instances"]) => {
                let instances = world
                    .items
                    .iter()
                    .filter(|(name, _)| name.starts_with(&format!("{series}_")))
                    .map(|(_, instance)| instance.clone())
                    .collect();
                list("value", instances)
            }
            ("GET", ["me", "calendars", "cal", "events"]) => list(
                "value",
                world.items.get("new").cloned().into_iter().collect(),
            ),
            ("POST", ["me", "calendars", "cal", "events"]) => {
                let mut body = request.json();
                body["id"] = json!("new");
                body["changeKey"] = json!("n1");
                world.items.insert("new".into(), body.clone());
                world.items.insert(
                    "new_0402".into(),
                    json!({ "id": "new_0402", "start": { "dateTime": "2026-04-02T07:00:00.0000000" } }),
                );
                (201, None, body.to_string())
            }
            ("PATCH", ["me", "events", id]) => {
                let Some(event) = world.items.get_mut(*id) else {
                    return (404, None, String::new());
                };
                for (key, value) in request.json().as_object().unwrap() {
                    event[key] = value.clone();
                }
                (200, None, event.to_string())
            }
            ("DELETE", ["me", "events", id]) => {
                world.items.remove(*id);
                (204, None, String::new())
            }
            _ => (500, None, String::new()),
        }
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
        let time = |at: &str| json!({ "dateTime": at, "timeZone": "UTC" });
        server.put(
            "master",
            json!({
                "id": "master", "changeKey": "m1", "subject": "Standup", "isOrganizer": true,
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
                "exceptionOccurrences": [],
            }),
        );
        server.put(
            "occurrence",
            json!({
                "id": "occurrence", "changeKey": "o1", "seriesMasterId": "master",
                "originalStart": "2026-03-31T07:00:00Z",
                "start": time("2026-03-31T07:00:00.0000000"),
            }),
        );
        occurrence_row(&pool, "outlook", "occurrence", "o1").await;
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
        // The cancelled date after the split is cancelled in the new series too.
        assert!(server.item("new_0402").is_none());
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
}

mod caldav {
    use super::*;
    use crate::calendar::series::occurrence_id;

    fn handler(world: &mut World, request: &Request) -> (u16, Option<String>, String) {
        let name = request.path.clone();
        let current = world
            .items
            .get(&name)
            .map(|item| item["etag"].as_str().unwrap().to_string());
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
                world.items.remove(&name);
                (204, None, String::new())
            }
            _ => (500, None, String::new()),
        }
    }

    const ORIGINAL: &str = "/work/series.ics";

    /// A series with one later exception, saved locally and then served.
    async fn setup(rrule: &str, all_day: bool) -> (Server, SqlitePool) {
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
        let ics = [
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
        ]
        .join("\r\n");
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
}
