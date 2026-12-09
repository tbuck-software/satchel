//! Write-back, conflicts, pull and autocomplete against SQLite and a fake server.

use std::sync::{Arc, Mutex};

use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::remote::{RemoteCard, RemoteError};
use super::sync::apply_pull;
use super::writeback::*;
use super::*;
use crate::db::contact_cards::{self as store, CardError};
use crate::db::contacts::ContactRepository;
use crate::providers::dav::DavConfig;
use crate::sync::errors::SyncError;
use crate::sync::queue::{QueuedAction, SyncQueue};
use crate::utils::oauth::{GOOGLE_CONTACTS_SCOPE, GOOGLE_CONTACTS_WRITE_SCOPE, GOOGLE_MAIL_SCOPE};

#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    target: String,
    headers: String,
    body: String,
}

/// A request that has arrived is held until `go` is released.
#[derive(Clone, Default)]
struct Gate {
    reached: Arc<tokio::sync::Notify>,
    go: Arc<tokio::sync::Notify>,
}

struct Reply(
    u16,
    &'static [(&'static str, &'static str)],
    String,
    Option<Gate>,
);

fn reply(status: u16, body: &str) -> Reply {
    Reply(status, &[], body.to_owned(), None)
}

fn gated(gate: &Gate, status: u16, body: &str) -> Reply {
    Reply(status, &[], body.to_owned(), Some(gate.clone()))
}

type Handler = Box<dyn Fn(&Recorded) -> Reply + Send + Sync>;

/// Answers the queued replies in order and records every request.
async fn fake(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Recorded>>>) {
    let replies = Mutex::new(std::collections::VecDeque::from(replies));
    fake_with(Box::new(move |_| {
        replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(reply(500, "no reply queued"))
    }))
    .await
}

/// Answers every request through `handler`, which can enforce the server's contract.
async fn fake_with(handler: Handler) -> (String, Arc<Mutex<Vec<Recorded>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut raw = Vec::new();
            let (head, body_start) = loop {
                let mut buf = [0u8; 4096];
                let read = stream.read(&mut buf).await.unwrap();
                if read == 0 {
                    break (String::new(), 0);
                }
                raw.extend_from_slice(&buf[..read]);
                if let Some(at) = raw.windows(4).position(|part| part == b"\r\n\r\n") {
                    break (String::from_utf8_lossy(&raw[..at]).into_owned(), at + 4);
                }
            };
            let length = head
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                })
                .unwrap_or(0);
            while raw.len() < body_start + length {
                let mut buf = [0u8; 4096];
                let read = stream.read(&mut buf).await.unwrap();
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..read]);
            }
            let mut first = head.lines().next().unwrap_or("").split_whitespace();
            let recorded = Recorded {
                method: first.next().unwrap_or("").to_owned(),
                target: first.next().unwrap_or("").to_owned(),
                headers: head.to_ascii_lowercase(),
                body: String::from_utf8_lossy(&raw[body_start..]).into_owned(),
            };
            log.lock().unwrap().push(recorded.clone());
            let Reply(status, headers, body, gate) = handler(&recorded);
            if let Some(gate) = gate {
                gate.reached.notify_one();
                gate.go.notified().await;
            }
            let extra: String = headers
                .iter()
                .map(|(name, value)| format!("{name}: {value}\r\n"))
                .collect();
            let response = format!(
                "HTTP/1.1 {status} X\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    (base, seen)
}

async fn pool() -> SqlitePool {
    crate::utils::crypto::seed_master_key_for_tests();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    pool
}

async fn account(pool: &SqlitePool, id: &str, provider: &str, config: serde_json::Value) {
    sqlx::query(
        "INSERT INTO accounts (id, display_name, email, provider, config, credentials_ref, created_at, updated_at)
         VALUES (?, 'Fixture', ?, ?, ?, 'encrypted-in-config', '2026-01-01', '2026-01-01')",
    )
    .bind(id)
    .bind(format!("{id}@example.test"))
    .bind(provider)
    .bind(crate::accounts::encrypt_account_config(id, &config.to_string()).unwrap())
    .execute(pool)
    .await
    .unwrap();
}

fn google_config(scopes: &[&str]) -> serde_json::Value {
    serde_json::json!({"oauth": {"provider": "gmail", "client_id": "c", "access_token": "tok", "scope": scopes.join(" ")}})
}

fn fields(name: &str, emails: &[&str]) -> CardFields {
    CardFields {
        display_name: Some(name.into()),
        emails: emails
            .iter()
            .map(|value| CardEmail {
                value: (*value).into(),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn google(base: &str) -> Session {
    Session::Google {
        token: "tok".into(),
        base: base.into(),
    }
}

async fn queued(pool: &SqlitePool) -> Vec<(String, String)> {
    sqlx::query_as("SELECT action_type, payload FROM sync_queue ORDER BY rowid")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn run(
    pool: &SqlitePool,
    session: &Session,
    account_id: &str,
    card_id: &str,
) -> Result<(), SyncError> {
    run_write(
        pool,
        session,
        &reqwest::Client::new(),
        account_id,
        ContactWritePayload::Upsert {
            card_id: card_id.into(),
        },
    )
    .await
}

const WRITE: [&str; 3] = [
    GOOGLE_MAIL_SCOPE,
    GOOGLE_CONTACTS_SCOPE,
    GOOGLE_CONTACTS_WRITE_SCOPE,
];

/// A file-backed pool, for tests that run a write while another call works.
async fn file_pool() -> (SqlitePool, tempfile::TempDir) {
    crate::utils::crypto::seed_master_key_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(crate::db::connection_options(&dir.path().join("t.db")))
        .await
        .unwrap();
    crate::db::init(&pool).await.unwrap();
    (pool, dir)
}

fn person_json(name: &str, etag: &str, extra: serde_json::Value) -> String {
    let mut person = serde_json::json!({
        "resourceName": "people/c1", "etag": format!("legacy-{etag}"),
        "metadata": {"sources": [{"type": "CONTACT", "id": "c1", "etag": etag}]},
        "names": [{"displayName": name, "unstructuredName": name, "metadata": {"primary": true}}],
        "emailAddresses": [{"value": "ada@example.test", "metadata": {"primary": true}}],
    });
    for (key, value) in extra.as_object().cloned().unwrap_or_default() {
        person[key] = value;
    }
    person.to_string()
}

fn person(name: &str, org: Option<&str>, etag: &str) -> String {
    let extra = match org {
        Some(org) => serde_json::json!({"organizations": [{"name": org}]}),
        None => serde_json::json!({}),
    };
    person_json(name, etag, extra)
}

/// Stores a synced Google card the way a pull does, with the server's raw person.
async fn synced_google_card(pool: &SqlitePool, raw_person: &str) -> String {
    let remote =
        super::remote::google_person_to_card(&serde_json::from_str(raw_person).unwrap()).unwrap();
    let mut conn = pool.acquire().await.unwrap();
    store::insert(
        &mut conn,
        store::NewCard {
            id: "card-1",
            account_id: Some("g1"),
            provider: "google",
            remote_id: Some(&remote.remote_id),
            etag: remote.etag.as_deref(),
            fields: &remote.fields,
            sync_state: "synced",
            extra: &[],
            raw: remote.raw.as_deref(),
            create_key: None,
            strict: false,
        },
    )
    .await
    .unwrap();
    "card-1".into()
}

async fn edit(
    pool: &SqlitePool,
    queue: &SyncQueue,
    id: &str,
    change: impl FnOnce(&mut CardFields),
) {
    let mut next = get_card(pool, id).await.unwrap().fields;
    change(&mut next);
    save_card(
        pool,
        queue,
        SaveCard {
            id: Some(id.into()),
            fields: next,
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

fn new_card(account_id: Option<&str>, fields: CardFields) -> SaveCard {
    SaveCard {
        account_id: account_id.map(str::to_owned),
        fields,
        ..Default::default()
    }
}

fn methods(seen: &Arc<Mutex<Vec<Recorded>>>) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .map(|r| format!("{} {}", r.method, r.target.split('?').next().unwrap_or("")))
        .collect()
}

// ------------------------------------------------------------ local, consent --

#[tokio::test]
async fn a_local_card_stays_local_and_nothing_is_queued() {
    let pool = pool().await;
    let card = save_card(
        &pool,
        &SyncQueue::new(),
        new_card(None, fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    assert_eq!(card.sync_state, "local");
    assert!(queued(&pool).await.is_empty());
}

#[tokio::test]
async fn a_google_edit_without_the_write_grant_asks_for_consent_and_changes_nothing() {
    let pool = pool().await;
    account(
        &pool,
        "g1",
        "gmail",
        google_config(&[GOOGLE_MAIL_SCOPE, GOOGLE_CONTACTS_SCOPE]),
    )
    .await;
    let error = save_card(
        &pool,
        &SyncQueue::new(),
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap_err();
    assert!(matches!(error, CardError::WritePermissionRequired));
    assert!(matches!(
        require_write(&pool, "g1").await,
        Err(CardError::WritePermissionRequired)
    ));
    assert!(store::list(&pool).await.unwrap().is_empty());
    let destinations = contact_destinations(&pool).await.unwrap();
    assert_eq!(
        (destinations[0].provider, destinations[0].can_write),
        (CardProvider::Google, false)
    );
}

#[tokio::test]
async fn deleting_a_provider_card_without_the_write_grant_asks_for_consent_and_keeps_it() {
    let pool = pool().await;
    account(
        &pool,
        "g1",
        "gmail",
        google_config(&[GOOGLE_MAIL_SCOPE, GOOGLE_CONTACTS_SCOPE]),
    )
    .await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let error = delete_card(&pool, &SyncQueue::new(), &id)
        .await
        .unwrap_err();
    assert!(matches!(error, CardError::WritePermissionRequired));
    assert_eq!(store::list(&pool).await.unwrap().len(), 1);
    assert!(queued(&pool).await.is_empty());
}

// -------------------------------------------------------------- Google --

#[tokio::test]
async fn google_update_quotes_the_source_etag_and_the_server_refuses_it_otherwise() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.organization = Some("Engines".into())
    })
    .await;
    // The fake enforces the People API contract: no source etag, no update.
    let (url, seen) = fake_with(Box::new(|request| {
        if request.method != "PATCH" {
            return reply(200, &person("Ada", None, "e1"));
        }
        let body: serde_json::Value = serde_json::from_str(&request.body).unwrap_or_default();
        let source = &body["metadata"]["sources"][0];
        if source["type"] == "CONTACT" && source["id"] == "c1" && source["etag"] == "e1" {
            reply(200, &person("Ada", Some("Engines"), "e2"))
        } else {
            reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#)
        }
    }))
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.etag.as_deref()),
        ("synced", Some("e2"))
    );
    let patch = seen.lock().unwrap()[0].clone();
    assert!(patch.target.contains("updatePersonFields=organizations"));
    assert!(patch.target.contains("personFields=metadata"));
}

#[tokio::test]
async fn a_create_carries_a_durable_marker_then_updates_through_the_returned_source() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    assert_eq!(card.sync_state, "pending");
    assert!(card.create_key.is_some(), "identity exists before sending");
    assert_eq!(queued(&pool).await.len(), 1);

    let created = person("Ada", None, "e1");
    let (url, seen) = fake(vec![
        reply(200, &created),
        reply(200, &person("Ada", Some("Engines"), "e2")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &card.id).await.unwrap();
    let synced = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (synced.remote_id.as_deref(), synced.etag.as_deref()),
        (Some("people/c1"), Some("e1"))
    );
    edit(&pool, &queue, &card.id, |f| {
        f.organization = Some("Engines".into())
    })
    .await;
    run(&pool, &google(&url), "g1", &card.id).await.unwrap();

    let requests = seen.lock().unwrap().clone();
    let marker: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        marker["clientData"][0]["value"].as_str(),
        card.create_key.as_deref()
    );
    assert!(
        marker.get("userDefined").is_none(),
        "no field the contact's page shows"
    );
    let patch: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(patch["metadata"]["sources"][0]["etag"], "e1");
}

#[tokio::test]
async fn a_notes_only_edit_patches_only_notes_and_keeps_every_organization() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let raw = person_json(
        "Ada",
        "e1",
        serde_json::json!({"organizations": [
            {"name": "Engines", "title": "Programmer", "department": "R&D", "metadata": {"primary": true}},
            {"name": "Society"}
        ]}),
    );
    let id = synced_google_card(&pool, &raw).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.notes = Some("met at a talk".into())
    })
    .await;
    let (url, seen) = fake(vec![reply(200, &raw)]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let request = seen.lock().unwrap()[0].clone();
    assert!(request.target.contains("updatePersonFields=biographies"));
    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
    assert!(body.get("organizations").is_none() && body.get("names").is_none());
    assert_eq!(body["biographies"][0]["value"], "met at a talk");
}

#[tokio::test]
async fn an_organization_edit_keeps_the_second_organization_and_the_department() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let raw = person_json(
        "Ada",
        "e1",
        serde_json::json!({"organizations": [
            {"name": "Engines", "department": "R&D"}, {"name": "Society"}
        ]}),
    );
    let id = synced_google_card(&pool, &raw).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let (url, seen) = fake(vec![reply(200, &raw)]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let body: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
    assert_eq!(body["organizations"][0]["department"], "R&D");
    assert_eq!(body["organizations"][0]["title"], "Programmer");
    assert_eq!(body["organizations"][1]["name"], "Society");
}

#[tokio::test]
async fn a_refused_etag_is_a_conflict_even_when_the_modelled_fields_are_unchanged() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let (url, seen) = fake(vec![
        reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#),
        reply(200, &person("Ada", None, "e9")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.conflict_kind.as_deref()),
        ("conflict", Some("changed"))
    );
    assert_eq!(card.fields.job_title.as_deref(), Some("Programmer"));
    assert_eq!(card.conflict.and_then(|server| server.job_title), None);
    assert_eq!(
        methods(&seen),
        ["PATCH /people/c1:updateContact", "GET /people/c1"]
    );
}

#[tokio::test]
async fn a_form_opened_before_a_queued_write_settled_does_not_save_over_it() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.display_name = Some("Ada Lovelace".into())
    })
    .await;
    // A second editor opens while that rename is still on its way.
    let opened = get_card(&pool, &id).await.unwrap();
    let (url, _) = fake(vec![reply(200, &person("Ada Lovelace", None, "e2"))]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let settled = get_card(&pool, &id).await.unwrap();
    assert_eq!(settled.revision, opened.revision, "only the etag moved");
    let sends = queued(&pool).await.len();

    let mut form = opened.fields.clone();
    form.job_title = Some("Programmer".into());
    let saved = save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(id.clone()),
            fields: form,
            changed: Some(vec!["job_title".into()]),
            base: Some(SaveBase {
                revision: opened.revision,
                etag: opened.etag.clone(),
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (saved.sync_state.as_str(), saved.conflict_kind.as_deref()),
        ("conflict", Some("changed"))
    );
    assert_eq!(saved.fields.job_title.as_deref(), Some("Programmer"));
    assert_eq!(saved.conflict.and_then(|server| server.job_title), None);
    assert_eq!(queued(&pool).await.len(), sends, "nothing is sent");
}

#[tokio::test]
async fn a_changed_server_copy_is_a_conflict_not_a_merge_even_without_overlap() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.display_name = Some("Ada L.".into())
    })
    .await;
    let (url, seen) = fake(vec![
        reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#),
        reply(200, &person("Ada", Some("Engines"), "e5")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.conflict_kind.as_deref()),
        ("conflict", Some("changed"))
    );
    assert_eq!(
        card.conflict
            .as_ref()
            .and_then(|c| c.organization.as_deref()),
        Some("Engines")
    );
    // The edit and the server's change were disjoint, and still nothing was merged.
    assert_eq!(card.fields.display_name.as_deref(), Some("Ada L."));
    assert_eq!(card.fields.organization, None);
    assert_eq!(
        card.etag.as_deref(),
        Some("e5"),
        "the next write is against the new etag"
    );
    assert_eq!(seen.lock().unwrap().len(), 2);
    let again = save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(id.clone()),
            fields: card.fields.clone(),
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(again, Err(CardError::ConflictUnresolved)));
    let taken = resolve_conflict(&pool, &queue, &id, false, None)
        .await
        .unwrap();
    assert_eq!(
        (
            taken.sync_state.as_str(),
            taken.fields.display_name.as_deref()
        ),
        ("synced", Some("Ada"))
    );
    assert_eq!(taken.fields.organization.as_deref(), Some("Engines"));
}

#[tokio::test]
async fn keeping_the_local_version_sends_it_against_the_refetched_etag() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.display_name = Some("Ada L.".into())
    })
    .await;
    let (url, seen) = fake(vec![
        reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#),
        reply(200, &person("Ada Lovelace", None, "e5")),
        reply(200, &person("Ada L.", None, "e6")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let before = queued(&pool).await.len();
    let kept = resolve_conflict(&pool, &queue, &id, true, None)
        .await
        .unwrap();
    assert_eq!(kept.sync_state, "pending");
    assert_eq!(queued(&pool).await.len(), before + 1);
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.etag.as_deref()),
        ("synced", Some("e6"))
    );
    let last: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[2].body).unwrap();
    assert_eq!(last["metadata"]["sources"][0]["etag"], "e5");
}

#[tokio::test]
async fn a_server_deleted_card_is_a_conflict_not_a_silent_recreate() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let (url, seen) = fake(vec![reply(404, "")]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.conflict_kind.as_deref()),
        ("conflict", Some("deleted"))
    );
    assert_eq!(
        card.fields.job_title.as_deref(),
        Some("Programmer"),
        "the edit is kept"
    );
    assert_eq!(
        methods(&seen),
        ["PATCH /people/c1:updateContact"],
        "no POST"
    );

    // Keeping it asks for a create, with an identity of its own.
    let kept = resolve_conflict(&pool, &queue, &id, true, None)
        .await
        .unwrap();
    assert_eq!(
        (kept.sync_state.as_str(), kept.remote_id.clone()),
        ("pending", None)
    );
    assert!(kept.create_key.is_some());
}

#[tokio::test]
async fn accepting_the_servers_deletion_removes_the_card() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let (url, _) = fake(vec![reply(404, "")]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    resolve_conflict(&pool, &queue, &id, false, None)
        .await
        .unwrap();
    assert!(store::list(&pool).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_delete_of_a_card_changed_on_the_server_is_a_conflict_and_sends_no_delete() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    delete_card(&pool, &queue, &id).await.unwrap();
    assert!(
        store::list(&pool).await.unwrap().is_empty(),
        "hidden while it waits"
    );
    let (url, seen) = fake(vec![reply(200, &person("Ada", Some("Engines"), "e7"))]).await;
    let payload = ContactWritePayload::Delete {
        card_id: id.clone(),
    };
    run_write(
        &pool,
        &google(&url),
        &reqwest::Client::new(),
        "g1",
        payload.clone(),
    )
    .await
    .unwrap();
    assert_eq!(methods(&seen), ["GET /people/c1"], "nothing was deleted");
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.conflict_kind.as_deref()),
        ("conflict", Some("changed"))
    );

    // Keeping the delete carries it out against what the server holds now.
    resolve_conflict(&pool, &queue, &id, true, None)
        .await
        .unwrap();
    let (url, seen) = fake(vec![
        reply(200, &person("Ada", Some("Engines"), "e7")),
        reply(200, "{}"),
    ])
    .await;
    run_write(&pool, &google(&url), &reqwest::Client::new(), "g1", payload)
        .await
        .unwrap();
    assert_eq!(
        methods(&seen),
        ["GET /people/c1", "DELETE /people/c1:deleteContact"]
    );
    assert!(get_card(&pool, &id).await.is_err());
}

#[tokio::test]
async fn a_delete_leaves_a_tombstone_until_a_later_listing_proves_the_card_gone() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    delete_card(&pool, &SyncQueue::new(), &id).await.unwrap();
    let remote = super::remote::google_person_to_card(
        &serde_json::from_str(&person("Ada", None, "e1")).unwrap(),
    )
    .unwrap();
    // A listing that still shows it does not bring it back.
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote],
        "9999-01-01",
    )
    .await
    .unwrap();
    assert!(store::list(&pool).await.unwrap().is_empty());

    let (url, _) = fake(vec![reply(404, "")]).await;
    run_write(
        &pool,
        &google(&url),
        &reqwest::Client::new(),
        "g1",
        ContactWritePayload::Delete { card_id: id },
    )
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(
        store::tombstones(&mut conn, "g1").await.unwrap().len(),
        1,
        "kept until a listing no longer shows it"
    );
    drop(conn);
    // A listing that began before the delete may be stale: the tombstone stays.
    apply_pull(&pool, "g1", CardProvider::Google, vec![], "2000-01-01")
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(store::tombstones(&mut conn, "g1").await.unwrap().len(), 1);
    drop(conn);
    apply_pull(&pool, "g1", CardProvider::Google, vec![], "9999-01-01")
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(store::tombstones(&mut conn, "g1").await.unwrap().is_empty());
}

// --------------------------------------------- creates that may have arrived --

#[tokio::test]
async fn a_lost_create_answer_is_reconciled_by_its_marker_before_posting_again() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let card = save_card(
        &pool,
        &SyncQueue::new(),
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let key = card.create_key.clone().unwrap();
    let (url, seen) = fake(vec![reply(503, "")]).await;
    assert!(run(&pool, &google(&url), "g1", &card.id).await.is_err());

    // The request did arrive: the listing shows the contact with our marker.
    let found = person_json(
        "Ada",
        "e1",
        serde_json::json!({"userDefined": [{"key": "Satchel ID", "value": key}]}),
    );
    let listing = serde_json::json!({"connections": [serde_json::from_str::<serde_json::Value>(&found).unwrap()]}).to_string();
    let (url, seen2) = fake(vec![reply(200, &listing)]).await;
    run(&pool, &google(&url), "g1", &card.id).await.unwrap();
    assert_eq!(methods(&seen), ["POST /people:createContact"]);
    assert!(
        methods(&seen2).iter().all(|m| !m.starts_with("POST")),
        "{:?}",
        methods(&seen2)
    );
    let card = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.remote_id.as_deref()),
        ("synced", Some("people/c1"))
    );
}

#[tokio::test]
async fn a_delete_during_an_in_flight_create_ends_with_the_remote_deleted() {
    let (pool, _dir) = file_pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let gate = Gate::default();
    let (url, seen) = fake_with({
        let gate = gate.clone();
        Box::new(move |request| match request.method.as_str() {
            "POST" => gated(&gate, 200, &person("Ada", None, "e1")),
            "GET" => reply(200, &person("Ada", None, "e1")),
            _ => reply(200, "{}"),
        })
    })
    .await;
    let create = tokio::spawn({
        let (pool, url, id) = (pool.clone(), url.clone(), card.id.clone());
        async move { run(&pool, &google(&url), "g1", &id).await }
    });
    gate.reached.notified().await;
    delete_card(&pool, &queue, &card.id).await.unwrap();
    gate.go.notify_one();
    create.await.unwrap().unwrap();

    run_write(
        &pool,
        &google(&url),
        &reqwest::Client::new(),
        "g1",
        ContactWritePayload::Delete {
            card_id: card.id.clone(),
        },
    )
    .await
    .unwrap();
    assert!(methods(&seen).contains(&"DELETE /people/c1:deleteContact".to_owned()));
    assert!(get_card(&pool, &card.id).await.is_err());
}

#[tokio::test]
async fn a_result_for_an_edit_that_changed_meanwhile_is_dropped_and_the_card_read_again() {
    let (pool, _dir) = file_pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let gate = Gate::default();
    let (url, _) = fake_with({
        let gate = gate.clone();
        let patches = Mutex::new(0);
        Box::new(move |request| match request.method.as_str() {
            "PATCH" => {
                let mut sent = patches.lock().unwrap();
                *sent += 1;
                if *sent == 1 {
                    gated(&gate, 400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#)
                } else {
                    reply(200, &person("Ada", Some("Engines"), "e11"))
                }
            }
            _ => reply(200, &person("Ada", Some("Engines"), "e9")),
        })
    })
    .await;
    let write = tokio::spawn({
        let (pool, url, id) = (pool.clone(), url.clone(), id.clone());
        async move { run(&pool, &google(&url), "g1", &id).await }
    });
    gate.reached.notified().await;
    // The user edits again while the first send is in flight.
    edit(&pool, &queue, &id, |f| {
        f.birthday = Some("1815-12-10".into())
    })
    .await;
    gate.go.notify_one();
    write.await.unwrap().unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(card.sync_state, "synced");
    assert_eq!(card.fields.job_title.as_deref(), Some("Programmer"));
    assert_eq!(
        card.fields.birthday.as_deref(),
        Some("1815-12-10"),
        "the newer edit survived the older round trip"
    );
}

// -------------------------------------------------------- queue and state --

#[tokio::test]
async fn a_rejected_write_marks_the_card_failed_and_a_retry_runs_the_original_row() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let (url, _) = fake(vec![reply(403, ""), reply(429, "")]).await;
    assert!(
        matches!(run(&pool, &google(&url), "g1", &card.id).await, Err(SyncError::Permanent(key)) if key == WRITE_PERMISSION_KEY)
    );
    assert!(matches!(
        run(&pool, &google(&url), "g1", &card.id).await,
        Err(SyncError::RateLimited { .. })
    ));

    // The queue gives the row up: the card says so, and a retry requeues that row.
    sqlx::query("UPDATE sync_queue SET status = 'failed'")
        .execute(&pool)
        .await
        .unwrap();
    let row = queued(&pool).await.remove(0);
    let action = QueuedAction::new(
        "g1".into(),
        ACTION_CONTACT_WRITE,
        serde_json::from_str(&row.1).unwrap(),
    );
    on_action_failed(
        &pool,
        &action,
        "backend.errors.contactsWritePermissionRequired",
    )
    .await;
    let failed = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (failed.sync_state.as_str(), failed.sync_error.as_deref()),
        ("failed", Some(WRITE_PERMISSION_KEY))
    );
    let retried = retry_card(&pool, &queue, &card.id).await.unwrap();
    assert_eq!(retried.sync_state, "pending");
    let rows: Vec<(String,)> = sqlx::query_as("SELECT status FROM sync_queue")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1, "the original row, not a second one");
    assert_ne!(rows[0].0, "failed");
}

// ----------------------------------------------------------------- Graph --

#[tokio::test]
async fn graph_notes_edit_sends_only_notes_against_the_etag_and_keeps_email_names() {
    let (url, seen) = fake(vec![
        reply(412, ""),
        reply(200, r#"{"id":"AAA","@odata.etag":"W/\"2\""}"#),
    ])
    .await;
    let client = reqwest::Client::new();
    let graph = super::remote::GraphClient {
        client: &client,
        token: "tok",
        base: &url,
    };
    let raw = serde_json::json!({
        "id": "AAA", "@odata.etag": "W/\"1\"", "displayName": "Ada",
        "emailAddresses": [{"name": "Ada at work", "address": "a@example.test"}],
    })
    .to_string();
    let card = super::remote::graph_contact_to_card(&serde_json::from_str(&raw).unwrap()).unwrap();
    let mut next = card.fields.clone();
    next.notes = Some("hello".into());
    let result = graph
        .update("AAA", Some("W/\"1\""), &raw, &card.fields, &next)
        .await;
    assert_eq!(result, Err(RemoteError::Conflict));
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.method, "PATCH");
    assert_eq!(request.target, "/me/contacts/AAA");
    assert!(request.headers.contains("if-match: w/\"1\""));
    let body: serde_json::Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body, serde_json::json!({"personalNotes": "hello"}));

    // An email edit keeps the name the address was stored with.
    let mut more = card.fields.clone();
    more.emails.push(CardEmail {
        value: "b@example.test".into(),
        ..Default::default()
    });
    graph
        .update("AAA", Some("W/\"1\""), &raw, &card.fields, &more)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[1].body).unwrap();
    assert_eq!(body["emailAddresses"][0]["name"], "Ada at work");
}

#[tokio::test]
async fn graph_limits_are_refused_before_the_edit_is_accepted() {
    let pool = pool().await;
    account(
        &pool,
        "o1",
        "outlook",
        serde_json::json!({"oauth": {"provider": "outlook", "client_id": "c", "access_token": "t",
            "scope": format!("offline_access {}", crate::utils::oauth::OUTLOOK_CONTACTS_WRITE_SCOPE)}}),
    )
    .await;
    let many = fields(
        "Ada",
        &[
            "a@example.test",
            "b@example.test",
            "c@example.test",
            "d@example.test",
        ],
    );
    let error = save_card(&pool, &SyncQueue::new(), new_card(Some("o1"), many))
        .await
        .unwrap_err();
    assert!(
        matches!(error, CardError::ProviderLimit(ref key) if key == "backend.errors.contactGraphEmailLimit"),
        "{error:?}"
    );
    assert!(store::list(&pool).await.unwrap().is_empty());
    assert!(queued(&pool).await.is_empty());
}

#[test]
fn graph_contacts_map_to_cards_through_typed_buckets() {
    let contact = serde_json::json!({
        "id": "AAA", "@odata.etag": "W/\"1\"", "displayName": "Ada Lovelace", "givenName": "Ada", "surname": "Lovelace",
        "companyName": "Engines", "jobTitle": "Programmer", "birthday": "0001-12-10T00:00:00Z",
        "emailAddresses": [{"name": "Ada", "address": "ADA@example.test"}],
        "businessPhones": ["+44 1"], "homePhones": ["+44 2"], "mobilePhone": "+44 3",
        "homeAddress": {"street": "1 Square", "city": "London", "countryOrRegion": "UK"},
        "personalNotes": "hello", "categories": ["Friends"]
    });
    let card = super::remote::graph_contact_to_card(&contact).unwrap();
    assert_eq!(card.etag.as_deref(), Some("W/\"1\""));
    assert_eq!(card.fields.birthday.as_deref(), Some("--12-10"));
    assert_eq!(card.fields.phones.len(), 3);
    assert_eq!(card.fields.emails[0].value, "ada@example.test");
    assert!(card.raw.is_some());
}

// --------------------------------------------------------------- CardDAV --

fn dav_config(url: &str) -> DavConfig {
    DavConfig {
        server: format!("{url}/dav/"),
        username: "u".into(),
        password: "p".into(),
    }
}

const RAW_VCARD: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:abc\r\nFN:Ada\r\nN:Lovelace;Ada;Augusta;;\r\nORG:Engines;R&D\r\nADR;TYPE=home:;Flat 2;1 Square;London;;;UK\r\nEMAIL:a@example.test\r\nNOTE:old\r\nX-KEEP:1\r\nEND:VCARD\r\n";

#[tokio::test]
async fn carddav_edit_patches_the_stored_card_and_keeps_name_parts_org_units_and_addresses() {
    let (url, seen) = fake(vec![Reply(204, &[("ETag", "\"v2\"")], String::new(), None)]).await;
    let config = dav_config(&url);
    let client = reqwest::Client::new();
    let dav = crate::providers::dav::contacts::CardDavClient {
        client: &client,
        config: &config,
    };
    let base = super::vcard::parse_vcards(RAW_VCARD).remove(0).fields;
    let mut next = base.clone();
    next.notes = Some("new".into());
    let href = format!("{url}/dav/book/a.vcf");
    let written = dav
        .update(&href, Some("\"v1\""), RAW_VCARD, &base, &next, &[])
        .await
        .unwrap();
    assert_eq!(written.etag.as_deref(), Some("\"v2\""));
    let put = seen.lock().unwrap()[0].clone();
    assert_eq!(put.method, "PUT");
    assert!(put.headers.contains("if-match: \"v1\""));
    for kept in [
        "N:Lovelace;Ada;Augusta;;",
        "ORG:Engines;R&D",
        "Flat 2",
        "X-KEEP:1",
        "UID:abc",
        "NOTE:new",
    ] {
        assert!(put.body.contains(kept), "{kept} in {}", put.body);
    }
}

#[tokio::test]
async fn carddav_writes_are_never_unconditional_and_a_missing_etag_means_read_first() {
    let (url, seen) = fake(vec![]).await;
    let config = dav_config(&url);
    let client = reqwest::Client::new();
    let dav = crate::providers::dav::contacts::CardDavClient {
        client: &client,
        config: &config,
    };
    let base = fields("Ada", &["a@example.test"]).normalized();
    let href = format!("{url}/dav/book/a.vcf");
    assert_eq!(
        dav.update(&href, None, RAW_VCARD, &base, &base, &[]).await,
        Err(RemoteError::Conflict)
    );
    assert_eq!(dav.delete(&href, None).await, Err(RemoteError::Conflict));
    assert!(seen.lock().unwrap().is_empty(), "nothing left the machine");
}

#[tokio::test]
async fn a_carddav_card_without_an_etag_is_fetched_before_it_is_written() {
    let pool = pool().await;
    let (url, seen) = fake_with(Box::new(|request| match request.method.as_str() {
        "GET" => Reply(200, &[("ETag", "\"v5\"")], RAW_VCARD.into(), None),
        _ => Reply(204, &[("ETag", "\"v6\"")], String::new(), None),
    }))
    .await;
    account(
        &pool,
        "d1",
        "caldav",
        serde_json::json!({"imap": {}, "carddav": {"server": format!("{url}/dav/"), "username": "u", "password": "p"}}),
    )
    .await;
    let href = format!("{url}/dav/book/a.vcf");
    let parsed = super::vcard::parse_vcards(RAW_VCARD).remove(0);
    {
        let mut conn = pool.acquire().await.unwrap();
        store::insert(
            &mut conn,
            store::NewCard {
                id: "card-d",
                account_id: Some("d1"),
                provider: "carddav",
                remote_id: Some(&href),
                etag: None,
                fields: &parsed.fields,
                sync_state: "synced",
                extra: &parsed.extra,
                raw: Some(RAW_VCARD),
                create_key: None,
                strict: false,
            },
        )
        .await
        .unwrap();
    }
    edit(&pool, &SyncQueue::new(), "card-d", |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let session = Session::Dav {
        config: dav_config(&url),
    };
    run(&pool, &session, "d1", "card-d").await.unwrap();
    let seen = methods(&seen);
    assert_eq!(seen[0], "GET /dav/book/a.vcf");
    assert!(seen.iter().any(|m| m.starts_with("PUT")));
}

#[tokio::test]
async fn carddav_create_uses_a_key_named_resource_and_refuses_to_overwrite() {
    let (url, seen) = fake(vec![reply(201, "")]).await;
    let config = dav_config(&url);
    let client = reqwest::Client::new();
    let dav = crate::providers::dav::contacts::CardDavClient {
        client: &client,
        config: &config,
    };
    let book = reqwest::Url::parse(&format!("{url}/dav/book")).unwrap();
    let written = dav
        .create(
            &book,
            &fields("Ada", &["a@example.test"]).normalized(),
            "key-1",
        )
        .await
        .unwrap();
    let put = seen.lock().unwrap()[0].clone();
    assert_eq!(put.target, "/dav/book/key-1.vcf");
    assert!(put.headers.contains("if-none-match: *"));
    assert!(put.body.contains("UID:key-1"));
    assert!(put.body.contains("X-SATCHEL-ID:key-1"));
    assert!(written.remote_id.ends_with("/key-1.vcf"));
}

// ------------------------------------------------- cards, contacts, pulls --

#[tokio::test]
async fn every_address_of_a_card_is_found_by_autocomplete_and_leaves_with_the_card() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(
            None,
            fields("Ada Lovelace", &["ada@work.test", "ada.private@home.test"]),
        ),
    )
    .await
    .unwrap();
    let repo = ContactRepository::new(&pool);
    for needle in ["ada@work", "private@home", "lovelace"] {
        let found = repo.search(needle, None).await.unwrap();
        assert!(
            found
                .iter()
                .any(|c| c.card_id.as_deref() == Some(card.id.as_str())),
            "{needle}"
        );
    }
    let clash = save_card(
        &pool,
        &queue,
        new_card(None, fields("Other", &["ada@work.test"])),
    )
    .await;
    assert!(matches!(clash, Err(CardError::EmailInUse(_))));

    // Removing an address keeps a mail-history row as a plain contact.
    sqlx::query("UPDATE contacts SET frequency = 4 WHERE email = 'ada.private@home.test'")
        .execute(&pool)
        .await
        .unwrap();
    edit(&pool, &queue, &card.id, |f| f.emails.truncate(1)).await;
    assert_eq!(
        repo.find_by_email("ada.private@home.test")
            .await
            .unwrap()
            .unwrap()
            .card_id,
        None
    );
    delete_card(&pool, &queue, &card.id).await.unwrap();
    assert!(repo.find_by_email("ada@work.test").await.unwrap().is_none());
    assert!(repo
        .find_by_email("ada.private@home.test")
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn a_removed_address_without_mail_history_goes_with_it() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(None, fields("Ada", &["ada@work.test", "ada@home.test"])),
    )
    .await
    .unwrap();
    edit(&pool, &queue, &card.id, |f| f.emails.truncate(1)).await;
    let repo = ContactRepository::new(&pool);
    assert!(
        repo.find_by_email("ada@home.test").await.unwrap().is_none(),
        "a row without history goes with the address"
    );
}

#[tokio::test]
async fn a_personal_note_stays_local_and_is_never_sent_or_overwritten_by_a_pull() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    sqlx::query("UPDATE contacts SET notes = 'my private note' WHERE email = 'ada@example.test'")
        .execute(&pool)
        .await
        .unwrap();
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let (url, seen) = fake(vec![reply(200, &person("Ada", None, "e2"))]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    assert!(!seen.lock().unwrap()[0].body.contains("my private note"));

    let changed = super::remote::google_person_to_card(
        &serde_json::from_str(&person("Ada Lovelace", None, "e3")).unwrap(),
    )
    .unwrap();
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![changed],
        "9999-01-01",
    )
    .await
    .unwrap();
    let note: Option<String> =
        sqlx::query_scalar("SELECT notes FROM contacts WHERE email = 'ada@example.test'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(note.as_deref(), Some("my private note"));
}

#[tokio::test]
async fn a_pull_creates_updates_and_removes_cards_but_leaves_unsent_edits_alone() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let remote = |id: &str, name: &str, etag: &str| RemoteCard {
        remote_id: id.into(),
        etag: Some(etag.into()),
        fields: fields(name, &[&format!("{}@example.test", name.to_lowercase())]).normalized(),
        extra: vec![],
        raw: None,
        create_key: None,
    };
    let later = "9999-01-01";
    let summary = apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![
            remote("people/1", "Ada", "a"),
            remote("people/2", "Bob", "b"),
            remote("people/3", "Cy", "c"),
        ],
        later,
    )
    .await
    .unwrap();
    assert_eq!(summary.created, 3);

    let mut conn = pool.acquire().await.unwrap();
    let ada = store::find_by_remote(&mut conn, "g1", "people/1")
        .await
        .unwrap()
        .unwrap();
    drop(conn);
    edit(&pool, &SyncQueue::new(), &ada.id, |f| {
        f.job_title = Some("Local edit".into())
    })
    .await;

    let mut changed = remote("people/1", "Ada", "a2");
    changed.fields.organization = Some("Server edit".into());
    let summary = apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![changed, remote("people/2", "Bobby", "b2")],
        later,
    )
    .await
    .unwrap();
    assert_eq!((summary.updated, summary.removed), (1, 1));
    let ada = get_card(&pool, &ada.id).await.unwrap();
    assert_eq!(ada.sync_state, "pending");
    assert_eq!(
        ada.fields.organization, None,
        "an unsent edit is not overwritten"
    );
    assert_eq!(store::list(&pool).await.unwrap().len(), 2);

    // An empty listing next to a populated book is a failed read, not a wipe.
    let many: Vec<_> = (10..18)
        .map(|index| remote(&format!("people/{index}"), &format!("P{index}"), "x"))
        .collect();
    apply_pull(&pool, "g1", CardProvider::Google, many, later)
        .await
        .unwrap();
    let before = store::list(&pool).await.unwrap().len();
    let summary = apply_pull(&pool, "g1", CardProvider::Google, vec![], later)
        .await
        .unwrap();
    assert_eq!(
        (summary.removed, store::list(&pool).await.unwrap().len()),
        (0, before)
    );
}

#[tokio::test]
async fn a_listing_that_began_before_a_local_settle_cannot_change_or_remove_the_card() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    // The card settled just now; the listing began long before.
    sqlx::query("UPDATE contact_cards SET synced_at = ? WHERE id = ?")
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let stale = super::remote::google_person_to_card(
        &serde_json::from_str(&person("Old name", None, "e0")).unwrap(),
    )
    .unwrap();
    let summary = apply_pull(&pool, "g1", CardProvider::Google, vec![stale], "2000-01-01")
        .await
        .unwrap();
    assert_eq!(summary.updated, 0);
    assert_eq!(
        get_card(&pool, &id)
            .await
            .unwrap()
            .fields
            .display_name
            .as_deref(),
        Some("Ada")
    );
    let gone = apply_pull(&pool, "g1", CardProvider::Google, vec![], "2000-01-01")
        .await
        .unwrap();
    assert_eq!(gone.removed, 0);
    assert!(get_card(&pool, &id).await.is_ok());
}

// ------------------------------------------------------ no automatic merging --

fn remote_of(raw_person: &str) -> RemoteCard {
    super::remote::google_person_to_card(&serde_json::from_str(raw_person).unwrap()).unwrap()
}

#[tokio::test]
async fn an_edit_opened_before_a_pull_changed_the_card_becomes_a_conflict() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let opened = get_card(&pool, &id).await.unwrap();
    // A pull brings the server's newer copy while the editor is open.
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&person("Ada", Some("Engines"), "e2"))],
        "9999-01-01",
    )
    .await
    .unwrap();
    let mut edited = opened.fields.clone();
    edited.job_title = Some("Programmer".into());
    let queue = SyncQueue::new();
    let saved = save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(id.clone()),
            fields: edited,
            changed: Some(vec!["job_title".into()]),
            base: Some(SaveBase {
                revision: opened.revision,
                etag: opened.etag.clone(),
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        (saved.sync_state.as_str(), saved.conflict_kind.as_deref()),
        ("conflict", Some("changed"))
    );
    assert_eq!(saved.fields.job_title.as_deref(), Some("Programmer"));
    assert_eq!(
        saved.conflict.as_ref().map(|c| c.job_title.clone()),
        Some(None),
        "the server's side is the copy the pull brought"
    );
    assert!(queued(&pool).await.is_empty(), "nothing is sent");
}

#[tokio::test]
async fn a_save_on_the_current_revision_sends_only_the_changed_groups() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", Some("Engines"), "e1")).await;
    let current = get_card(&pool, &id).await.unwrap();
    // The form still shows an old organization it never touched.
    let mut form = current.fields.clone();
    form.organization = Some("Stale Corp".into());
    form.job_title = Some("Programmer".into());
    let saved = save_card(
        &pool,
        &SyncQueue::new(),
        SaveCard {
            id: Some(id.clone()),
            fields: form,
            changed: Some(vec!["job_title".into()]),
            base: Some(SaveBase {
                revision: current.revision,
                etag: current.etag.clone(),
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(saved.sync_state, "pending");
    assert_eq!(saved.fields.organization.as_deref(), Some("Engines"));
    assert_eq!(saved.fields.job_title.as_deref(), Some("Programmer"));
}

#[tokio::test]
async fn a_pull_never_replaces_the_etag_a_pending_edit_was_made_on() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&person("Ada", Some("Engines"), "e2"))],
        "9999-01-01",
    )
    .await
    .unwrap();
    let (url, seen) = fake(vec![
        reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#),
        reply(200, &person("Ada", Some("Engines"), "e2")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let first: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
    assert_eq!(first["metadata"]["sources"][0]["etag"], "e1");
    assert_eq!(get_card(&pool, &id).await.unwrap().sync_state, "conflict");
}

#[tokio::test]
async fn a_create_is_claimed_only_while_the_card_is_the_revision_that_was_read() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let read = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    // Edited between the read and the claim.
    edit(&pool, &queue, &read.id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let mut conn = pool.acquire().await.unwrap();
    assert!(!store::claim_create(
        &mut conn,
        &read.id,
        read.revision,
        &read.fields,
        None,
        false
    )
    .await
    .unwrap());
    drop(conn);
    // Deleted between the read and the claim.
    let read = get_card(&pool, &read.id).await.unwrap();
    delete_card(&pool, &queue, &read.id).await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(!store::claim_create(
        &mut conn,
        &read.id,
        read.revision,
        &read.fields,
        None,
        false
    )
    .await
    .unwrap());
    // A first claim is made once.
    drop(conn);
    let fresh = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Bob", &["bob@example.test"])),
    )
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(store::claim_create(
        &mut conn,
        &fresh.id,
        fresh.revision,
        &fresh.fields,
        None,
        false
    )
    .await
    .unwrap());
    assert!(!store::claim_create(
        &mut conn,
        &fresh.id,
        fresh.revision,
        &fresh.fields,
        None,
        false
    )
    .await
    .unwrap());
}

#[tokio::test]
async fn a_pull_adopts_the_listing_of_our_own_pending_create_instead_of_inserting_a_second_card() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let key = card.create_key.clone().unwrap();
    let mut conn = pool.acquire().await.unwrap();
    store::claim_create(
        &mut conn,
        &card.id,
        card.revision,
        &card.fields,
        None,
        false,
    )
    .await
    .unwrap();
    drop(conn);
    let found = person_json(
        "Ada",
        "e1",
        serde_json::json!({"userDefined": [{"key": "Satchel ID", "value": key}]}),
    );
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&found)],
        "9999-01-01",
    )
    .await
    .unwrap();
    let all = store::list(&pool).await.unwrap();
    assert_eq!(all.len(), 1, "no second card");
    assert_eq!(all[0].id, card.id);
    assert_eq!(all[0].remote_id.as_deref(), Some("people/c1"));
    assert_eq!(all[0].sync_state, "pending");
}

#[tokio::test]
async fn a_lost_create_whose_server_copy_differs_from_what_was_sent_is_a_conflict() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let card = save_card(
        &pool,
        &SyncQueue::new(),
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let key = card.create_key.clone().unwrap();
    let (url, _) = fake(vec![reply(503, "")]).await;
    assert!(run(&pool, &google(&url), "g1", &card.id).await.is_err());
    let sent = get_card(&pool, &card.id).await.unwrap();
    assert!(
        sent.create_payload.is_some(),
        "the payload that was sent is kept"
    );

    let found = person_json(
        "Ada",
        "e1",
        serde_json::json!({
            "userDefined": [{"key": "Satchel ID", "value": key}],
            "organizations": [{"name": "Edited elsewhere"}],
        }),
    );
    let listing = serde_json::json!({"connections": [serde_json::from_str::<serde_json::Value>(&found).unwrap()]}).to_string();
    let (url, seen) = fake(vec![reply(200, &listing)]).await;
    run(&pool, &google(&url), "g1", &card.id).await.unwrap();
    assert!(methods(&seen).iter().all(|m| !m.starts_with("POST")));
    let card = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.conflict_kind.as_deref()),
        ("conflict", Some("changed"))
    );
    assert_eq!(
        card.conflict.and_then(|c| c.organization).as_deref(),
        Some("Edited elsewhere")
    );
}

#[tokio::test]
async fn a_person_at_the_listing_cap_is_read_whole_before_its_emails_are_patched() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let emails: Vec<serde_json::Value> = (0..100)
        .map(|n| serde_json::json!({"value": format!("a{n}@example.test")}))
        .collect();
    let listed = person_json("Ada", "e1", serde_json::json!({"emailAddresses": emails}));
    let id = synced_google_card(&pool, &listed).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.emails.push(CardEmail {
            value: "new@example.test".into(),
            ..Default::default()
        })
    })
    .await;
    let mut whole: Vec<serde_json::Value> = (0..101)
        .map(|n| serde_json::json!({"value": format!("a{n}@example.test")}))
        .collect();
    whole.last_mut().unwrap()["formattedType"] = serde_json::json!("kept");
    let whole = person_json("Ada", "e1", serde_json::json!({"emailAddresses": whole}));
    let (url, seen) = fake_with(Box::new(move |request| match request.method.as_str() {
        "GET" => reply(200, &whole),
        _ => reply(200, &person("Ada", None, "e2")),
    }))
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    assert_eq!(
        methods(&seen),
        ["GET /people/c1", "PATCH /people/c1:updateContact"]
    );
    let patch: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[1].body).unwrap();
    assert_eq!(patch["emailAddresses"].as_array().unwrap().len(), 102);
}

#[tokio::test]
async fn a_person_that_moved_on_while_read_whole_is_a_conflict() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let emails: Vec<serde_json::Value> = (0..100)
        .map(|n| serde_json::json!({"value": format!("a{n}@example.test")}))
        .collect();
    let id = synced_google_card(
        &pool,
        &person_json(
            "Ada",
            "e1",
            serde_json::json!({"emailAddresses": emails.clone()}),
        ),
    )
    .await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let whole = person_json(
        "Ada",
        "e2",
        serde_json::json!({"emailAddresses": emails, "organizations": [{"name": "Engines"}]}),
    );
    let (url, seen) = fake_with(Box::new(move |request| match request.method.as_str() {
        "GET" => reply(200, &whole),
        _ => reply(500, ""),
    }))
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    assert!(methods(&seen).iter().all(|m| !m.starts_with("PATCH")));
    assert_eq!(get_card(&pool, &id).await.unwrap().sync_state, "conflict");
}

#[test]
fn a_custom_type_the_user_did_not_touch_is_kept_and_not_flattened_to_other() {
    let raw = serde_json::json!({
        "resourceName": "people/c1",
        "metadata": {"sources": [{"type": "CONTACT", "id": "c1", "etag": "e1"}]},
        "emailAddresses": [{"value": "a@example.test", "type": "customLabel", "formattedType": "Club"}],
    });
    let base = super::remote::google_person_to_card(&raw).unwrap().fields;
    let mut next = base.clone();
    next.emails.push(CardEmail {
        value: "b@example.test".into(),
        ..Default::default()
    });
    let (body, _) = super::remote::google_update_body(&raw, &base, &next).unwrap();
    assert_eq!(body["emailAddresses"][0]["type"], "customLabel");
    assert!(body["emailAddresses"][1].get("type").is_none());
}

#[test]
fn addresses_are_matched_by_value_never_by_position() {
    let raw = serde_json::json!({
        "resourceName": "people/c1",
        "metadata": {"sources": [{"type": "CONTACT", "id": "c1", "etag": "e1"}]},
        "addresses": [
            {"streetAddress": "1 First St", "city": "A", "poBox": "PO 1"},
            {"streetAddress": "2 Second St", "city": "B", "poBox": "PO 2"},
        ],
    });
    let base = super::remote::google_person_to_card(&raw).unwrap().fields;
    // The first address is removed: the second keeps its own details.
    let mut next = base.clone();
    next.addresses.remove(0);
    let (body, _) = super::remote::google_update_body(&raw, &base, &next).unwrap();
    let items = body["addresses"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["poBox"], "PO 2");
    assert_eq!(items[0]["streetAddress"], "2 Second St");
    // An edited address keeps the details of the one it was.
    let mut edited = base.clone();
    edited.addresses[1].city = Some("B2".into());
    let (body, _) = super::remote::google_update_body(&raw, &base, &edited).unwrap();
    assert_eq!(body["addresses"][1]["poBox"], "PO 2");
    assert_eq!(body["addresses"][1]["city"], "B2");
    assert_eq!(body["addresses"][0]["poBox"], "PO 1");
}

#[tokio::test]
async fn graph_deletes_against_the_checked_etag() {
    let pool = pool().await;
    account(
        &pool,
        "o1",
        "outlook",
        serde_json::json!({"oauth": {"provider": "outlook", "client_id": "c", "access_token": "t",
            "scope": format!("offline_access {}", crate::utils::oauth::OUTLOOK_CONTACTS_WRITE_SCOPE)}}),
    )
    .await;
    let contact = serde_json::json!({
        "id": "AAA", "@odata.etag": "W/\"1\"", "displayName": "Ada",
        "emailAddresses": [{"name": "Ada", "address": "ada@example.test"}],
    });
    let remote = super::remote::graph_contact_to_card(&contact).unwrap();
    {
        let mut conn = pool.acquire().await.unwrap();
        store::insert(
            &mut conn,
            store::NewCard {
                id: "card-1",
                account_id: Some("o1"),
                provider: "graph",
                remote_id: Some("AAA"),
                etag: remote.etag.as_deref(),
                fields: &remote.fields,
                sync_state: "synced",
                extra: &[],
                raw: remote.raw.as_deref(),
                create_key: None,
                strict: false,
            },
        )
        .await
        .unwrap();
    }
    delete_card(&pool, &SyncQueue::new(), "card-1")
        .await
        .unwrap();
    let body = contact.to_string();
    let (url, seen) = fake_with(Box::new(move |request| match request.method.as_str() {
        "GET" => reply(200, &body),
        _ => reply(204, ""),
    }))
    .await;
    let session = Session::Graph {
        token: "tok".into(),
        base: url,
    };
    run_write(
        &pool,
        &session,
        &reqwest::Client::new(),
        "o1",
        ContactWritePayload::Delete {
            card_id: "card-1".into(),
        },
    )
    .await
    .unwrap();
    let requests = seen.lock().unwrap().clone();
    let delete = requests.iter().find(|r| r.method == "DELETE").unwrap();
    assert!(
        delete.headers.contains("if-match: w/\"1\""),
        "{}",
        delete.headers
    );
    assert!(get_card(&pool, "card-1").await.is_err());
}

#[tokio::test]
async fn a_shared_address_the_card_already_held_does_not_block_its_save_but_a_new_one_does() {
    let pool = pool().await;
    let mut conn = pool.acquire().await.unwrap();
    let insert = |id: &'static str, emails: &'static [&'static str]| {
        let f = fields(id, emails).normalized();
        async move { f }
    };
    for (id, emails) in [
        ("card-a", &["shared@example.test", "a@example.test"][..]),
        ("card-b", &["shared@example.test", "b@example.test"][..]),
    ] {
        let f = insert(id, emails).await;
        store::insert(
            &mut conn,
            store::NewCard {
                id,
                account_id: None,
                provider: "local",
                remote_id: None,
                etag: None,
                fields: &f,
                sync_state: "local",
                extra: &[],
                raw: None,
                create_key: None,
                strict: false,
            },
        )
        .await
        .unwrap();
    }
    drop(conn);
    // card-b holds `shared` although the row belongs to card-a: saving keeps it.
    let queue = SyncQueue::new();
    let mut next = get_card(&pool, "card-b").await.unwrap().fields;
    next.organization = Some("Engines".into());
    save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some("card-b".into()),
            fields: next.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    // An address card-a holds and card-b does not is new to card-b: refused.
    next.emails.push(CardEmail {
        value: "a@example.test".into(),
        ..Default::default()
    });
    let error = save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some("card-b".into()),
            fields: next,
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, CardError::EmailInUse(_)), "{error:?}");
}

#[tokio::test]
async fn a_retry_whose_failed_row_is_gone_queues_a_new_row_in_the_same_transaction() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    sqlx::query("DELETE FROM sync_queue")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE contact_cards SET sync_state = 'failed', sync_error = 'x' WHERE id = ?")
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
    let retried = retry_card(&pool, &queue, &id).await.unwrap();
    assert_eq!(retried.sync_state, "pending");
    assert_eq!(queued(&pool).await.len(), 1);
    // A card settled meanwhile is not touched again.
    let again = retry_card(&pool, &queue, &id).await.unwrap();
    assert_eq!(again.sync_state, "pending");
    assert_eq!(queued(&pool).await.len(), 1);
}

#[tokio::test]
async fn a_listed_card_over_a_parser_limit_is_present_not_deleted() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    // The listing shows another card but not people/c1 itself...
    let other = RemoteCard {
        remote_id: "people/2".into(),
        etag: Some("b".into()),
        fields: fields("Bob", &["bob@example.test"]).normalized(),
        extra: vec![],
        raw: None,
        create_key: None,
    };
    let summary = super::sync::apply_pull_listing(
        &pool,
        "g1",
        CardProvider::Google,
        vec![other.clone()],
        vec!["people/c1".into()],
        "9999-01-01",
    )
    .await
    .unwrap();
    assert_eq!(summary.removed, 0);
    assert!(get_card(&pool, &id).await.is_ok());
    // ...and a listing that really lacks it removes it.
    let summary = super::sync::apply_pull_listing(
        &pool,
        "g1",
        CardProvider::Google,
        vec![other],
        vec![],
        "9999-02-01",
    )
    .await
    .unwrap();
    assert_eq!(summary.removed, 1);
}

#[tokio::test]
async fn a_response_body_is_read_up_to_its_bound_and_not_past_it() {
    let (url, _) = fake(vec![reply(200, &"x".repeat(100))]).await;
    let response = reqwest::get(&url).await.unwrap();
    let error = crate::utils::http::read_limited(response, 10)
        .await
        .unwrap_err();
    assert_eq!(error, crate::utils::http::LimitedReadError::TooLarge);
    let (url, _) = fake(vec![reply(200, "short")]).await;
    let response = reqwest::get(&url).await.unwrap();
    assert_eq!(
        crate::utils::http::read_limited(response, 10)
            .await
            .unwrap(),
        b"short"
    );
}

#[test]
fn a_google_group_membership_is_not_exported_as_a_category() {
    let person = serde_json::json!({
        "resourceName": "people/c1",
        "metadata": {"sources": [{"type": "CONTACT", "id": "c1", "etag": "e1"}]},
        "names": [{"displayName": "Ada"}],
        "memberships": [{"contactGroupMembership": {"contactGroupResourceName": "contactGroups/friends"}}],
    });
    let card = super::remote::google_person_to_card(&person).unwrap();
    let out = super::vcard::write_vcard(&card.fields, "u", &[], super::vcard::VcardVersion::V3);
    assert!(!out.contains("CATEGORIES"), "{out}");
}

// ------------------------------------------------------------- round 4 --

async fn queued_delete(pool: &SqlitePool) -> bool {
    queued(pool)
        .await
        .iter()
        .any(|(_, payload)| payload.contains("\"delete\"") || payload.contains("Delete"))
}

#[tokio::test]
async fn a_delete_reads_the_claim_inside_its_own_transaction() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let fresh = || new_card(Some("g1"), fields("Ada", &["ada@example.test"]));

    // Not claimed: the row goes, and a claim after that finds nothing to send.
    let unclaimed = save_card(&pool, &queue, fresh()).await.unwrap();
    delete_card(&pool, &queue, &unclaimed.id).await.unwrap();
    assert!(get_card(&pool, &unclaimed.id).await.is_err());
    let mut conn = pool.acquire().await.unwrap();
    assert!(!store::claim_create(
        &mut conn,
        &unclaimed.id,
        unclaimed.revision,
        &unclaimed.fields,
        None,
        false
    )
    .await
    .unwrap());
    drop(conn);

    // Claimed first (the worker is about to send): the delete is a remote delete.
    let other = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Bo", &["bo@example.test"])),
    )
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert!(store::claim_create(
        &mut conn,
        &other.id,
        other.revision,
        &other.fields,
        None,
        false
    )
    .await
    .unwrap());
    drop(conn);
    delete_card(&pool, &queue, &other.id).await.unwrap();
    let hidden = get_card(&pool, &other.id).await.unwrap();
    assert_eq!(
        (hidden.pending_op.as_str(), hidden.sync_state.as_str()),
        ("delete", "pending")
    );
    assert!(queued_delete(&pool).await);
}

fn listing_with(key: &str, extra: serde_json::Value) -> String {
    let mut extra = extra;
    extra["userDefined"] = serde_json::json!([{"key": "Satchel ID", "value": key}]);
    let found = person_json("Ada", "e1", extra);
    serde_json::json!({"connections": [serde_json::from_str::<serde_json::Value>(&found).unwrap()]})
        .to_string()
}

/// A card whose create was sent and whose answer was lost, then deleted.
async fn lost_create_then_deleted(pool: &SqlitePool, queue: &SyncQueue) -> (String, String) {
    let card = save_card(
        pool,
        queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let (url, _) = fake(vec![reply(503, "")]).await;
    assert!(run(pool, &google(&url), "g1", &card.id).await.is_err());
    delete_card(pool, queue, &card.id).await.unwrap();
    (card.id, card.create_key.unwrap())
}

fn delete_of(card_id: &str) -> ContactWritePayload {
    ContactWritePayload::Delete {
        card_id: card_id.into(),
    }
}

#[tokio::test]
async fn recovering_a_lost_create_never_deletes_a_copy_someone_edited() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let (id, key) = lost_create_then_deleted(&pool, &queue).await;
    let edited = listing_with(
        &key,
        serde_json::json!({"organizations": [{"name": "Edited elsewhere"}]}),
    );
    let (url, seen) = fake_with(Box::new(move |request| match request.method.as_str() {
        "GET" => reply(200, &edited),
        _ => reply(500, "unexpected"),
    }))
    .await;
    run_write(
        &pool,
        &google(&url),
        &reqwest::Client::new(),
        "g1",
        delete_of(&id),
    )
    .await
    .unwrap();
    assert!(
        methods(&seen).iter().all(|m| !m.starts_with("DELETE")),
        "{:?}",
        methods(&seen)
    );
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (
            card.sync_state.as_str(),
            card.conflict_kind.as_deref(),
            card.pending_op.as_str()
        ),
        ("conflict", Some("changed"), "delete")
    );

    // An unedited copy is deleted, as before.
    let (id, key) = {
        let card = save_card(
            &pool,
            &queue,
            new_card(Some("g1"), fields("Bo", &["bo@example.test"])),
        )
        .await
        .unwrap();
        let (url, _) = fake(vec![reply(503, "")]).await;
        assert!(run(&pool, &google(&url), "g1", &card.id).await.is_err());
        delete_card(&pool, &queue, &card.id).await.unwrap();
        (card.id, card.create_key.unwrap())
    };
    let found = {
        let mut person: serde_json::Value = serde_json::from_str(&person_json(
            "Bo",
            "e2",
            serde_json::json!({"userDefined": [{"key": "Satchel ID", "value": key}]}),
        ))
        .unwrap();
        person["emailAddresses"] = serde_json::json!([{"value": "bo@example.test"}]);
        person["resourceName"] = serde_json::json!("people/c2");
        person["metadata"]["sources"][0]["id"] = serde_json::json!("c2");
        person
    };
    let listing = serde_json::json!({"connections": [found.clone()]}).to_string();
    let single = found.to_string();
    let (url, seen) = fake_with(Box::new(move |request| {
        match (
            request.method.as_str(),
            request.target.contains("connections"),
        ) {
            ("GET", true) => reply(200, &listing),
            ("GET", false) => reply(200, &single),
            _ => reply(200, "{}"),
        }
    }))
    .await;
    run_write(
        &pool,
        &google(&url),
        &reqwest::Client::new(),
        "g1",
        delete_of(&id),
    )
    .await
    .unwrap();
    assert!(
        methods(&seen).iter().any(|m| m.starts_with("DELETE")),
        "{:?}",
        methods(&seen)
    );
}

#[tokio::test]
async fn a_pull_adopting_the_copy_of_a_pending_delete_parks_it_when_the_copy_differs() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let (id, key) = lost_create_then_deleted(&pool, &queue).await;
    let found = person_json(
        "Ada",
        "e1",
        serde_json::json!({
            "userDefined": [{"key": "Satchel ID", "value": key}],
            "organizations": [{"name": "Edited elsewhere"}],
        }),
    );
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&found)],
        "9999-01-01",
    )
    .await
    .unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (
            card.sync_state.as_str(),
            card.conflict_kind.as_deref(),
            card.pending_op.as_str()
        ),
        ("conflict", Some("changed"), "delete")
    );
    assert_eq!(store::list(&pool).await.unwrap().len(), 1, "no second card");
}

#[tokio::test]
async fn an_unanswered_create_is_not_sent_again_unless_the_user_retries() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let (url, seen) = fake_with(Box::new(|request| match request.method.as_str() {
        "POST" => reply(503, ""),
        _ => reply(200, "{}"),
    }))
    .await;
    let session = google(&url);
    let posts = || {
        methods(&seen)
            .iter()
            .filter(|m| m.starts_with("POST"))
            .count()
    };
    let first = run(&pool, &session, "g1", &card.id).await;
    assert!(matches!(first, Err(SyncError::Permanent(ref key)) if key == CREATE_UNCERTAIN_KEY));
    let failed = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (failed.sync_state.as_str(), failed.sync_error.as_deref()),
        ("failed", Some(CREATE_UNCERTAIN_KEY))
    );
    // The search found nothing, and running it again (a restart, a requeue) still sends nothing.
    let again = run(&pool, &session, "g1", &card.id).await;
    assert!(matches!(again, Err(SyncError::Permanent(_))));
    assert_eq!(posts(), 1);

    // The user's own retry is what sends again.
    retry_card(&pool, &queue, &card.id).await.unwrap();
    let _ = run(&pool, &session, "g1", &card.id).await;
    assert_eq!(posts(), 2);
}

#[tokio::test]
async fn a_pull_that_finds_the_marker_of_an_uncertain_create_adopts_it() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let key = card.create_key.clone().unwrap();
    let (url, _) = fake_with(Box::new(|request| match request.method.as_str() {
        "POST" => reply(503, ""),
        _ => reply(200, "{}"),
    }))
    .await;
    let _ = run(&pool, &google(&url), "g1", &card.id).await;
    let found = person_json(
        "Ada",
        "e1",
        serde_json::json!({"userDefined": [{"key": "Satchel ID", "value": key}]}),
    );
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&found)],
        "9999-01-01",
    )
    .await
    .unwrap();
    let card = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.remote_id.as_deref()),
        ("synced", Some("people/c1"))
    );
    assert_eq!(store::list(&pool).await.unwrap().len(), 1);
}

#[tokio::test]
async fn keeping_mine_sends_every_field_that_differs_from_the_server_and_stores_the_provider_copy()
{
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", Some("Initech"), "e1")).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.display_name = Some("Ada L.".into())
    })
    .await;
    let (url, seen) = fake(vec![
        reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#),
        reply(200, &person("Ada", Some("Engines"), "e5")),
        reply(200, &person("Ada L.", Some("Initech"), "e6")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    resolve_conflict(&pool, &queue, &id, true, None)
        .await
        .unwrap();
    run(&pool, &google(&url), "g1", &id).await.unwrap();

    let patch: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[2].body).unwrap();
    assert_eq!(
        patch["organizations"][0]["name"], "Initech",
        "the server's edit is overwritten knowingly"
    );
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.etag.as_deref()),
        ("synced", Some("e6"))
    );
    assert_eq!(card.fields.organization.as_deref(), Some("Initech"));
    assert_eq!(card.base.as_ref(), Some(&card.fields));
    assert!(
        card.remote_raw.as_deref().unwrap().contains("Ada L."),
        "the representation is the provider's answer"
    );
    // A later pull of the same server state changes nothing.
    let summary = apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&person("Ada L.", Some("Initech"), "e6"))],
        "9999-01-01",
    )
    .await
    .unwrap();
    assert_eq!(summary.updated, 0);
}

#[tokio::test]
async fn a_form_opened_on_an_older_version_never_replaces_a_saved_local_one() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let stale = |id: &str, revision: i64, name: &str| SaveCard {
        id: Some(id.into()),
        fields: fields(name, &["ada@example.test"]),
        changed: Some(vec!["display_name".into()]),
        base: Some(SaveBase {
            revision,
            etag: None,
        }),
        ..Default::default()
    };

    // A create that has not been sent.
    let created = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    edit(&pool, &queue, &created.id, |f| {
        f.display_name = Some("Ada Two".into())
    })
    .await;
    let result = save_card(
        &pool,
        &queue,
        stale(&created.id, created.revision, "Old form"),
    )
    .await;
    assert!(matches!(result, Err(CardError::Stale)));
    let now = get_card(&pool, &created.id).await.unwrap();
    assert_eq!(now.fields.display_name.as_deref(), Some("Ada Two"));

    // An edit of a synced card that has not been sent.
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let opened = get_card(&pool, &id).await.unwrap();
    edit(&pool, &queue, &id, |f| {
        f.display_name = Some("First edit".into())
    })
    .await;
    let result = save_card(&pool, &queue, stale(&id, opened.revision, "Old form")).await;
    assert!(matches!(result, Err(CardError::Stale)));
    let now = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (now.fields.display_name.as_deref(), now.sync_state.as_str()),
        (Some("First edit"), "pending")
    );
}

#[tokio::test]
async fn an_address_the_editor_cannot_show_is_sent_back_unchanged() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let raw = person_json(
        "Ada",
        "e1",
        serde_json::json!({"addresses": [
            {"poBox": "Box 7", "type": "work"},
            {"streetAddress": "1 Main St", "city": "Town", "type": "home"},
        ]}),
    );
    let id = synced_google_card(&pool, &raw).await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.addresses[0].city = Some("Village".into())
    })
    .await;
    let (url, seen) = fake(vec![reply(200, &person("Ada", None, "e2"))]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let patch: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
    let addresses = patch["addresses"].as_array().unwrap();
    assert_eq!(addresses.len(), 2);
    assert!(
        addresses.iter().any(|item| item["poBox"] == "Box 7"),
        "{patch}"
    );
    assert!(addresses.iter().any(|item| item["city"] == "Village"));
}

#[tokio::test]
async fn a_plain_delete_cannot_remove_an_address_a_card_owns() {
    let pool = pool().await;
    let card = save_card(
        &pool,
        &SyncQueue::new(),
        new_card(None, fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let repo = ContactRepository::new(&pool);
    let row = repo.get_by_email("ada@example.test").await.unwrap();
    assert_eq!(row.card_id.as_deref(), Some(card.id.as_str()));
    let result = repo.delete(&row.id).await;
    assert!(matches!(
        result,
        Err(crate::db::contacts::ContactError::BelongsToCard)
    ));
    assert!(repo
        .find_by_email("ada@example.test")
        .await
        .unwrap()
        .is_some());
}

// ------------------------------------------------------------ the marker --

#[test]
fn a_create_marker_is_read_from_client_data_and_from_the_shown_field() {
    for extra in [
        serde_json::json!({"clientData": [{"key": "satchelId", "value": "k1"}]}),
        serde_json::json!({"userDefined": [{"key": "Satchel ID", "value": "k1"}]}),
    ] {
        assert_eq!(
            remote_of(&person_json("Ada", "e1", extra))
                .create_key
                .as_deref(),
            Some("k1")
        );
    }
}

#[tokio::test]
async fn the_shown_marker_moves_to_client_data_with_the_next_edit() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let raw = person_json(
        "Ada",
        "e1",
        serde_json::json!({"userDefined": [
            {"key": "Satchel ID", "value": "k1"}, {"key": "Locker", "value": "12"},
        ]}),
    );
    let id = synced_google_card(&pool, &raw).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.notes = Some("hello".into())
    })
    .await;
    // What the whole person holds besides: data the older read never asked for.
    let full = person_json(
        "Ada",
        "e1",
        serde_json::json!({
            "userDefined": [{"key": "Satchel ID", "value": "k1"}, {"key": "Locker", "value": "12"}],
            "clientData": [{"key": "otherApp", "value": "keep", "metadata": {}}],
        }),
    );
    let (url, seen) = fake(vec![
        reply(200, &full),
        reply(200, &person("Ada", None, "e2")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let requests = seen.lock().unwrap().clone();
    assert!(requests[1]
        .target
        .contains("updatePersonFields=biographies%2CclientData%2CuserDefined"));
    let patch: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(
        patch["userDefined"],
        serde_json::json!([{"key": "Locker", "value": "12"}])
    );
    assert_eq!(
        patch["clientData"],
        serde_json::json!([
            {"key": "otherApp", "value": "keep"}, {"key": "satchelId", "value": "k1"},
        ])
    );
}

// --------------------------------------------------------------- renames --

fn named(given: &str, family: &str, display: &str) -> serde_json::Value {
    serde_json::json!({"names": [{
        "displayName": display, "givenName": given, "familyName": family,
        "metadata": {"primary": true},
    }]})
}

async fn row_name(pool: &SqlitePool, email: &str) -> Option<String> {
    ContactRepository::new(pool)
        .get_by_email(email)
        .await
        .unwrap()
        .display_name
}

#[tokio::test]
async fn renaming_the_name_parts_renames_the_card_and_its_addresses() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    let mut start = fields("Ada Byron", &["ada@example.test"]);
    start.given_name = Some("Ada".into());
    start.family_name = Some("Byron".into());
    let card = save_card(&pool, &queue, new_card(None, start))
        .await
        .unwrap();
    edit(&pool, &queue, &card.id, |f| {
        f.family_name = Some("Lovelace".into())
    })
    .await;
    let card = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(card.fields.display_name.as_deref(), Some("Ada Lovelace"));
    assert_eq!(
        row_name(&pool, "ada@example.test").await.as_deref(),
        Some("Ada Lovelace")
    );

    // A display name chosen on its own is not recomposed.
    edit(&pool, &queue, &card.id, |f| {
        f.display_name = Some("Countess".into())
    })
    .await;
    edit(&pool, &queue, &card.id, |f| {
        f.given_name = Some("Augusta".into())
    })
    .await;
    let card = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(card.fields.display_name.as_deref(), Some("Countess"));
}

#[tokio::test]
async fn only_the_card_names_an_address_it_owns() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(None, fields("Ada Lovelace", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let repo = ContactRepository::new(&pool);
    // What a photo or address-book import still calls them.
    repo.upsert_carddav("ada@example.test", Some("Ada Byron"), None)
        .await
        .unwrap();
    repo.upsert_avatar(
        "ada@example.test",
        Some("Ada Byron"),
        "data:image/png;base64,AA==",
        crate::db::contacts::AvatarSource::ProviderContact,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        row_name(&pool, "ada@example.test").await.as_deref(),
        Some("Ada Lovelace")
    );
    // A card that loses its name takes it off the address too.
    edit(&pool, &queue, &card.id, |f| f.display_name = None).await;
    assert_eq!(row_name(&pool, "ada@example.test").await, None);
    // Mail that still calls them something does not put it back.
    repo.touch("ada@example.test", Some("Ada Byron"))
        .await
        .unwrap();
    let mut tx = pool.begin().await.unwrap();
    crate::db::contacts::touch_contacts_tx(&mut tx, &[("ada@example.test", Some("Ada Byron"))])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(row_name(&pool, "ada@example.test").await, None);
}

#[tokio::test]
async fn a_remote_rename_applies_to_an_unchanged_card() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    synced_google_card(
        &pool,
        &person_json("Ada Byron", "e1", named("Ada", "Byron", "Ada Byron")),
    )
    .await;
    let renamed = person_json(
        "Ada Lovelace",
        "e2",
        named("Ada", "Lovelace", "Ada Lovelace"),
    );
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&renamed)],
        "9999-01-01",
    )
    .await
    .unwrap();
    let card = get_card(&pool, "card-1").await.unwrap();
    assert_eq!(card.fields.family_name.as_deref(), Some("Lovelace"));
    assert_eq!(
        row_name(&pool, "ada@example.test").await.as_deref(),
        Some("Ada Lovelace")
    );
}

#[tokio::test]
async fn a_rename_on_both_sides_is_a_conflict() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada Byron", None, "e1")).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.display_name = Some("Ada L.".into())
    })
    .await;
    let theirs = person("Countess Ada", None, "e2");
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&theirs)],
        "9999-01-01",
    )
    .await
    .unwrap();
    assert_eq!(
        row_name(&pool, "ada@example.test").await.as_deref(),
        Some("Ada L.")
    );
    let (url, _) = fake(vec![
        reply(400, r#"{"error": {"status": "FAILED_PRECONDITION"}}"#),
        reply(200, &theirs),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.conflict_kind.as_deref()),
        ("conflict", Some("changed"))
    );
    assert_eq!(card.fields.display_name.as_deref(), Some("Ada L."));
}

#[tokio::test]
async fn a_google_rename_of_the_whole_name_is_sent_and_read_back() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(
        &pool,
        &person_json("Ada Byron", "e1", named("Ada", "Byron", "Ada Byron")),
    )
    .await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.display_name = Some("Ada King".into())
    })
    .await;
    let sent = get_card(&pool, &id).await.unwrap();
    let (url, seen) = fake(vec![reply(
        200,
        &person_json("Ada King", "e2", named("Ada", "King", "Ada King")),
    )])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let patch: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[0].body).unwrap();
    assert_eq!(patch["names"][0]["unstructuredName"], "Ada King");
    assert!(patch["names"][0].get("familyName").is_none(), "{patch}");
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(card.fields.family_name.as_deref(), Some("King"));
    assert_eq!(
        (card.sync_state.as_str(), card.revision),
        ("synced", sent.revision),
        "reading our own write back is not a change under an open editor"
    );
}

// ---------------------------------------------------------------- groups --

fn memberships(groups: &[&str]) -> serde_json::Value {
    serde_json::json!({"memberships": groups
        .iter()
        .map(|group| serde_json::json!({"contactGroupMembership": {
            "contactGroupResourceName": format!("contactGroups/{group}"),
        }}))
        .collect::<Vec<_>>()})
}

fn group_json(id: &str, name: &str, etag: &str, kind: &str) -> serde_json::Value {
    serde_json::json!({
        "resourceName": format!("contactGroups/{id}"), "name": name, "formattedName": name,
        "etag": etag, "groupType": kind,
    })
}

async fn seed_groups(pool: &SqlitePool, ids: &[(&str, bool)]) {
    let groups: Vec<_> = ids
        .iter()
        .map(|(id, system)| super::remote::RemoteGroup {
            resource_name: format!("contactGroups/{id}"),
            name: (*id).to_owned(),
            system: *system,
            etag: Some("g1".into()),
        })
        .collect();
    crate::db::contact_groups::replace(pool, "g1", &groups)
        .await
        .unwrap();
}

fn groups_of(card: &store::ContactCard) -> Vec<&str> {
    card.fields.groups.iter().map(String::as_str).collect()
}

#[tokio::test]
async fn a_membership_edit_replaces_the_groups_and_keeps_my_contacts() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    seed_groups(
        &pool,
        &[("friends", false), ("work", false), ("starred", true)],
    )
    .await;
    let raw = person_json(
        "Ada",
        "e1",
        memberships(&["myContacts", "friends", "starred"]),
    );
    let id = synced_google_card(&pool, &raw).await;
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        groups_of(&card),
        ["contactGroups/friends", "contactGroups/starred"],
        "myContacts is not a group anyone picked"
    );
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.groups = vec![
            "contactGroups/starred".into(),
            "contactGroups/work".into(),
            "contactGroups/unknown".into(),
        ]
    })
    .await;
    let after = person_json("Ada", "e2", memberships(&["myContacts", "starred", "work"]));
    let (url, seen) = fake(vec![reply(200, &after)]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let request = seen.lock().unwrap()[0].clone();
    assert!(request.target.contains("updatePersonFields=memberships"));
    let patch: serde_json::Value = serde_json::from_str(&request.body).unwrap();
    let mut expected = memberships(&["myContacts", "starred", "work"]);
    assert_eq!(patch["memberships"], expected["memberships"].take());
    assert_eq!(patch["metadata"]["sources"][0]["etag"], "e1");
    assert_eq!(get_card(&pool, &id).await.unwrap().sync_state, "synced");
}

#[tokio::test]
async fn groups_changed_on_the_server_meanwhile_are_a_conflict() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    seed_groups(&pool, &[("friends", false), ("work", false)]).await;
    // Stored before memberships were read, so the copy says nothing about them.
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.groups = vec!["contactGroups/work".into()]
    })
    .await;
    let theirs = person_json("Ada", "e1", memberships(&["myContacts", "friends"]));
    let (url, seen) = fake(vec![reply(200, &theirs), reply(200, &theirs)]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    assert!(
        methods(&seen).iter().all(|m| m.starts_with("GET")),
        "{:?}",
        methods(&seen)
    );
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(card.sync_state, "conflict");
    assert_eq!(card.conflict.unwrap().groups, ["contactGroups/friends"]);
}

#[tokio::test]
async fn a_pull_fills_in_the_groups_of_a_card_whose_etag_did_not_move() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let listed = person_json("Ada", "e1", memberships(&["myContacts", "friends"]));
    apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![remote_of(&listed)],
        "9999-01-01",
    )
    .await
    .unwrap();
    let card = get_card(&pool, "card-1").await.unwrap();
    assert_eq!(groups_of(&card), ["contactGroups/friends"]);
}

#[tokio::test]
async fn groups_belong_to_google_cards_only() {
    let pool = pool().await;
    let mut start = fields("Ada", &["ada@example.test"]);
    start.groups = vec!["contactGroups/friends".into()];
    let card = save_card(&pool, &SyncQueue::new(), new_card(None, start))
        .await
        .unwrap();
    assert!(card.fields.groups.is_empty());
}

#[tokio::test]
async fn a_user_group_is_created_renamed_and_deleted_on_the_server() {
    use super::groups::{create_group, delete_group, rename_group};
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let client = reqwest::Client::new();
    let (url, seen) = fake(vec![
        reply(
            200,
            &group_json("abc", "Chess", "1", "USER_CONTACT_GROUP").to_string(),
        ),
        reply(
            200,
            &group_json("abc", "Chess club", "2", "USER_CONTACT_GROUP").to_string(),
        ),
        reply(200, "{}"),
    ])
    .await;
    let session = google(&url);
    let group = create_group(&pool, &session, &client, "g1", "  Chess ")
        .await
        .unwrap();
    assert_eq!(group.name, "Chess");

    let id = synced_google_card(
        &pool,
        &person_json("Ada", "e1", memberships(&["myContacts", "abc"])),
    )
    .await;
    let group = rename_group(
        &pool,
        &session,
        &client,
        "g1",
        &group.resource_name,
        "Chess club",
        Some("1"),
    )
    .await
    .unwrap();
    assert_eq!(group.name, "Chess club");
    let renamed: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[1].body).unwrap();
    assert_eq!(renamed["contactGroup"]["etag"], "1");

    delete_group(&pool, &session, &client, "g1", &group.resource_name)
        .await
        .unwrap();
    assert_eq!(
        methods(&seen),
        [
            "POST /contactGroups",
            "PUT /contactGroups/abc",
            "DELETE /contactGroups/abc",
        ]
    );
    assert_eq!(
        seen.lock().unwrap()[2].target,
        "/contactGroups/abc?deleteContacts=false"
    );
    assert!(crate::db::contact_groups::list(&pool)
        .await
        .unwrap()
        .is_empty());
    let card = get_card(&pool, &id).await.unwrap();
    assert!(
        card.fields.groups.is_empty(),
        "the contact stays, without it"
    );
    assert!(card.base.unwrap().groups.is_empty());
    assert_eq!(card.sync_state, "synced");
}

#[tokio::test]
async fn a_system_group_is_never_changed_and_a_stale_rename_reads_the_groups_again() {
    use super::groups::{delete_group, rename_group};
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    seed_groups(&pool, &[("starred", true), ("abc", false)]).await;
    let client = reqwest::Client::new();
    let listing = serde_json::json!({"contactGroups": [
        group_json("myContacts", "My Contacts", "1", "SYSTEM_CONTACT_GROUP"),
        group_json("abc", "Renamed elsewhere", "9", "USER_CONTACT_GROUP"),
    ]})
    .to_string();
    let (url, seen) = fake(vec![
        reply(400, r#"{"error": {"status": "FAILED_PRECONDITION"}}"#),
        reply(200, &listing),
    ])
    .await;
    let session = google(&url);
    assert!(matches!(
        delete_group(&pool, &session, &client, "g1", "contactGroups/starred").await,
        Err(CardError::Group("backend.errors.contactGroupReadOnly"))
    ));
    assert!(methods(&seen).is_empty());
    assert!(matches!(
        rename_group(
            &pool,
            &session,
            &client,
            "g1",
            "contactGroups/abc",
            "Mine",
            Some("g1"),
        )
        .await,
        Err(CardError::Group("backend.errors.contactGroupConflict"))
    ));
    let stored = crate::db::contact_groups::list(&pool).await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(
        (stored[0].name.as_str(), stored[0].etag.as_deref()),
        ("Renamed elsewhere", Some("9"))
    );
}

// ------------------------------------------------- settling and recovery --

/// A Google card with a queued job title, and a server answering with a name of its own.
async fn composed_write(trigger: &str) -> (SqlitePool, String, Result<(), SyncError>) {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    sqlx::query(&format!(
        "CREATE TRIGGER names BEFORE UPDATE OF display_name ON contact_cards
         BEGIN SELECT RAISE({trigger}); END"
    ))
    .execute(&pool)
    .await
    .unwrap();
    let (url, _) = fake(vec![reply(200, &person("Ada King", None, "e2"))]).await;
    let result = run(&pool, &google(&url), "g1", &id).await;
    (pool, id, result)
}

#[tokio::test]
async fn a_write_and_the_names_it_returned_are_recorded_together_or_not_at_all() {
    let (pool, id, result) = composed_write("ABORT, 'fixture'").await;
    assert!(result.is_err());
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (card.sync_state.as_str(), card.etag.as_deref()),
        ("pending", Some("e1"))
    );
}

#[tokio::test]
async fn server_names_that_no_longer_apply_leave_the_addresses_alone() {
    // The guarded update matches no row, as when the card has moved on.
    let (pool, _, result) = composed_write("IGNORE").await;
    result.unwrap();
    assert_eq!(
        row_name(&pool, "ada@example.test").await.as_deref(),
        Some("Ada")
    );
}

#[tokio::test]
async fn a_card_at_the_expected_address_is_adopted_only_with_the_creates_own_marker() {
    // (marker, UID, whether it is the card the create made); "key" stands for the create key.
    for (marker, uid, ours) in [
        (Some("other"), "key", false),
        (None, "other", false),
        (None, "key", true),
        (Some("key"), "rewritten", true),
    ] {
        let pool = pool().await;
        let queue = SyncQueue::new();
        let slot: Arc<Mutex<String>> = Arc::default();
        let body = slot.clone();
        let (url, seen) = fake_with(Box::new(move |request| match request.method.as_str() {
            "GET" => Reply(
                200,
                &[("ETag", "\"v1\"")],
                body.lock().unwrap().clone(),
                None,
            ),
            _ => Reply(204, &[("ETag", "\"v2\"")], String::new(), None),
        }))
        .await;
        account(
            &pool,
            "d1",
            "caldav",
            serde_json::json!({"imap": {}, "carddav": {"server": format!("{url}/dav/"), "username": "u", "password": "p"}}),
        )
        .await;
        let card = save_card(
            &pool,
            &queue,
            new_card(Some("d1"), fields("Ada", &["ada@example.test"])),
        )
        .await
        .unwrap();
        let key = card.create_key.clone().unwrap();
        let named = |value: &str| value.replace("key", &key);
        let extra: Vec<String> = marker
            .iter()
            .map(|marker| format!("X-SATCHEL-ID:{}", named(marker)))
            .collect();
        // Every field matches what was sent: only the identity can tell.
        *slot.lock().unwrap() = super::vcard::write_vcard(
            &card.fields,
            &named(uid),
            &extra,
            super::vcard::VcardVersion::V3,
        );
        let mut conn = pool.acquire().await.unwrap();
        let book = format!("{url}/dav/book/");
        assert!(store::claim_create(
            &mut conn,
            &card.id,
            card.revision,
            &card.fields,
            Some(&book),
            false
        )
        .await
        .unwrap());
        drop(conn);
        let session = Session::Dav {
            config: dav_config(&url),
        };
        let result = run(&pool, &session, "d1", &card.id).await;
        assert_eq!(methods(&seen)[0], format!("GET /dav/book/{key}.vcf"));
        let after = get_card(&pool, &card.id).await.unwrap();
        assert_eq!(after.remote_id.is_some(), ours, "{marker:?} {uid}");
        if !ours {
            assert!(result.is_err());
            assert_eq!(after.sync_state, "failed", "the create stays unresolved");
            assert_eq!(methods(&seen).len(), 1, "nothing is written");
        }
    }
}

#[tokio::test]
async fn moving_the_shown_marker_keeps_a_hidden_one_that_differs() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let raw = person_json(
        "Ada",
        "e1",
        serde_json::json!({
            "userDefined": [{"key": "Satchel ID", "value": "shown"}],
            "clientData": [{"key": "satchelId", "value": "hidden"}],
        }),
    );
    let id = synced_google_card(&pool, &raw).await;
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.notes = Some("hello".into())
    })
    .await;
    let (url, seen) = fake(vec![
        reply(200, &raw),
        reply(200, &person("Ada", None, "e2")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let patch: serde_json::Value = serde_json::from_str(&seen.lock().unwrap()[1].body).unwrap();
    assert_eq!(
        patch["clientData"],
        serde_json::json!([{"key": "satchelId", "value": "hidden"}])
    );
    assert_eq!(patch["userDefined"], serde_json::json!([]));
}

// ---------------------------------------------------- Google's own groups --

/// `team` is the user's; `starred` and `family` are Google's.
async fn groups_fixture(pool: &SqlitePool) {
    let mut conn = pool.acquire().await.unwrap();
    for (id, system) in [("team", false), ("starred", true), ("family", true)] {
        crate::db::contact_groups::upsert(
            &mut conn,
            "g1",
            &super::remote::RemoteGroup {
                resource_name: format!("contactGroups/{id}"),
                name: id.into(),
                system,
                etag: None,
            },
        )
        .await
        .unwrap();
    }
}

fn group_names(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| format!("contactGroups/{id}")).collect()
}

#[tokio::test]
async fn a_save_keeps_googles_groups_and_cannot_add_one() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    groups_fixture(&pool).await;
    let id = synced_google_card(
        &pool,
        &person_json("Ada", "e1", memberships(&["myContacts", "starred"])),
    )
    .await;
    let queue = SyncQueue::new();
    // A form that only knows the user's own groups sends just those.
    edit(&pool, &queue, &id, |f| f.groups = group_names(&["team"])).await;
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(card.fields.groups, group_names(&["starred", "team"]));

    let mut form = card.fields.clone();
    form.groups = group_names(&["family", "starred", "team"]);
    let added = save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(id.clone()),
            fields: form,
            ..Default::default()
        },
    )
    .await;
    assert!(matches!(added, Err(CardError::Group(_))));
    let mut starred = fields("Grace", &["grace@example.test"]);
    starred.groups = group_names(&["starred"]);
    let created = save_card(&pool, &queue, new_card(Some("g1"), starred)).await;
    assert!(matches!(created, Err(CardError::Group(_))));
    assert_eq!(
        get_card(&pool, &id).await.unwrap().fields.groups,
        group_names(&["starred", "team"])
    );
}

#[tokio::test]
async fn keeping_mine_leaves_googles_groups_as_the_server_has_them() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    groups_fixture(&pool).await;
    let id = synced_google_card(
        &pool,
        &person_json("Ada", "e1", memberships(&["myContacts", "starred", "team"])),
    )
    .await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| f.groups = Vec::new()).await;
    let moved = person_json("Ada", "e5", memberships(&["myContacts", "family", "team"]));
    let (url, _) = fake(vec![
        reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#),
        reply(200, &moved),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    resolve_conflict(&pool, &queue, &id, true, None)
        .await
        .unwrap();
    assert_eq!(
        get_card(&pool, &id).await.unwrap().fields.groups,
        group_names(&["family"])
    );
}

#[tokio::test]
async fn a_group_listing_that_began_before_a_delete_does_not_bring_the_group_back() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    groups_fixture(&pool).await;
    let id = synced_google_card(
        &pool,
        &person_json("Ada", "e1", memberships(&["myContacts"])),
    )
    .await;
    let groups = serde_json::json!({"contactGroups": [
        group_json("team", "team", "1", "USER_CONTACT_GROUP"),
    ]})
    .to_string();
    let member: serde_json::Value = serde_json::from_str(&person_json(
        "Ada",
        "e2",
        memberships(&["myContacts", "team"]),
    ))
    .unwrap();
    let people = serde_json::json!({ "connections": [member] }).to_string();
    let gate = Gate::default();
    // Two servers, so the held listing does not also hold the delete.
    let (slow, _) = fake(vec![reply(200, &groups), gated(&gate, 200, &people)]).await;
    let (url, seen) = fake(vec![reply(200, "{}")]).await;
    let client = reqwest::Client::new();
    let server = super::remote::GoogleClient {
        client: &client,
        token: "tok",
        base: &slow,
    };
    let session = google(&url);
    let pull = super::sync::pull_google(&pool, &server, "g1");
    let delete = async {
        gate.reached.notified().await;
        super::groups::delete_group(&pool, &session, &client, "g1", "contactGroups/team")
            .await
            .unwrap();
    };
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(methods(&seen).is_empty(), "the delete waits for the pull");
        gate.go.notify_one();
    };
    let (pulled, (), ()) = tokio::join!(pull, delete, release);
    pulled.unwrap();
    assert!(crate::db::contact_groups::list(&pool)
        .await
        .unwrap()
        .iter()
        .all(|group| group.resource_name != "contactGroups/team"));
    let card = get_card(&pool, &id).await.unwrap();
    assert!(card.fields.groups.is_empty());
    assert!(card.base.unwrap().groups.is_empty());
    assert!(!card.remote_raw.unwrap().contains("contactGroups/team"));
}

#[tokio::test]
async fn a_group_delete_waits_for_a_write_that_names_the_group() {
    let (pool, _dir) = file_pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    groups_fixture(&pool).await;
    let id = synced_google_card(
        &pool,
        &person_json("Ada", "e1", memberships(&["myContacts"])),
    )
    .await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| f.groups = group_names(&["team"])).await;
    let gate = Gate::default();
    let written = person_json("Ada", "e2", memberships(&["myContacts", "team"]));
    let (slow, _) = fake(vec![gated(&gate, 200, &written)]).await;
    let (url, seen) = fake(vec![reply(200, "{}")]).await;
    let client = reqwest::Client::new();
    let (writer, session) = (google(&slow), google(&url));
    let write = run(&pool, &writer, "g1", &id);
    let delete = async {
        gate.reached.notified().await;
        super::groups::delete_group(&pool, &session, &client, "g1", "contactGroups/team")
            .await
            .unwrap();
    };
    let release = async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert!(methods(&seen).is_empty(), "the delete waits for the write");
        gate.go.notify_one();
    };
    let (sent, (), ()) = tokio::join!(write, delete, release);
    sent.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(card.sync_state, "synced");
    assert!(card.fields.groups.is_empty());
    assert!(card.base.unwrap().groups.is_empty());
    assert!(!card.remote_raw.unwrap().contains("contactGroups/team"));
}

#[tokio::test]
async fn a_rename_begun_before_the_group_changed_sends_nothing() {
    use super::groups::rename_group;
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    // Pulled again since the user opened the form on etag "g0".
    seed_groups(&pool, &[("abc", false)]).await;
    let (url, seen) = fake(vec![]).await;
    assert!(matches!(
        rename_group(
            &pool,
            &google(&url),
            &reqwest::Client::new(),
            "g1",
            "contactGroups/abc",
            "Mine",
            Some("g0"),
        )
        .await,
        Err(CardError::Group("backend.errors.contactGroupConflict"))
    ));
    assert!(methods(&seen).is_empty());
}

#[tokio::test]
async fn a_late_create_answer_does_not_undo_keeping_mine() {
    let (pool, _dir) = file_pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        new_card(Some("g1"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let key = card.create_key.clone().unwrap();
    let gate = Gate::default();
    let (url, seen) = fake_with({
        let gate = gate.clone();
        Box::new(move |request| match request.method.as_str() {
            "POST" => gated(&gate, 200, &person("Ada", None, "e1")),
            _ => reply(200, &person("Ada", None, "e3")),
        })
    })
    .await;
    let create = tokio::spawn({
        let (pool, url, id) = (pool.clone(), url.clone(), card.id.clone());
        async move { run(&pool, &google(&url), "g1", &id).await }
    });
    gate.reached.notified().await;
    // A pull meets the contact before its answer does, renamed on the server.
    let renamed = person_json(
        "Ada Byron",
        "e2",
        serde_json::json!({"clientData": [{"key": "satchelId", "value": key}]}),
    );
    let found =
        super::remote::google_person_to_card(&serde_json::from_str(&renamed).unwrap()).unwrap();
    apply_pull(&pool, "g1", CardProvider::Google, vec![found], "9999-01-01")
        .await
        .unwrap();
    let kept = resolve_conflict(&pool, &queue, &card.id, true, None)
        .await
        .unwrap();
    assert_eq!(kept.sync_state, "pending");
    gate.go.notify_one();
    create.await.unwrap().unwrap();

    run(&pool, &google(&url), "g1", &card.id).await.unwrap();
    let sent = seen.lock().unwrap().clone();
    let patch = sent.iter().find(|request| request.method == "PATCH");
    let body: serde_json::Value = serde_json::from_str(&patch.expect("a PATCH").body).unwrap();
    assert_eq!(body["names"][0]["unstructuredName"], "Ada");
    assert_eq!(body["metadata"]["sources"][0]["etag"], "e2");
}

#[tokio::test]
async fn a_retry_moves_only_the_failure_it_looked_at() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    let queue = SyncQueue::new();
    let fail = |title: &'static str| {
        let (pool, queue, id) = (&pool, &queue, &id);
        async move {
            edit(pool, queue, id, |f| f.job_title = Some(title.into())).await;
            let mut conn = pool.acquire().await.unwrap();
            store::set_failed(&mut conn, id, "backend.errors.contactWriteFailed")
                .await
                .unwrap();
            drop(conn);
            get_card(pool, id).await.unwrap()
        }
    };
    let first = fail("Programmer").await;
    let second = fail("Analyst").await;
    let rows = queued(&pool).await.len();

    // A newer failure of the same card is not the one that was looked at.
    let kept = retry_inspected(&pool, &queue, first).await.unwrap();
    assert_eq!(kept.sync_state, "failed");

    let mut conn = pool.acquire().await.unwrap();
    store::set_conflict(&mut conn, &id, "deleted", None)
        .await
        .unwrap();
    drop(conn);
    let kept = retry_inspected(&pool, &queue, second).await.unwrap();
    assert_eq!(
        (kept.sync_state.as_str(), kept.conflict_kind.as_deref()),
        ("conflict", Some("deleted"))
    );
    assert_eq!(queued(&pool).await.len(), rows);
}

#[tokio::test]
async fn a_stored_etag_counts_even_without_a_stored_copy() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &person("Ada", None, "e1")).await;
    sqlx::query("UPDATE contact_cards SET remote_raw = NULL")
        .execute(&pool)
        .await
        .unwrap();
    edit(&pool, &SyncQueue::new(), &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    // Only the photo changed: no field this device models differs.
    let photo = person_json(
        "Ada",
        "e2",
        serde_json::json!({"photos": [{"url": "https://example.test/new.png"}]}),
    );
    let (url, seen) = fake(vec![reply(200, &photo)]).await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    assert_eq!(methods(&seen), ["GET /people/c1"]);
    assert_eq!(get_card(&pool, &id).await.unwrap().sync_state, "conflict");
}

#[tokio::test]
async fn restoring_a_contact_deleted_on_the_server_adds_only_the_users_groups() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    groups_fixture(&pool).await;
    let id = synced_google_card(
        &pool,
        &person_json("Ada", "e1", memberships(&["myContacts", "family", "team"])),
    )
    .await;
    let queue = SyncQueue::new();
    edit(&pool, &queue, &id, |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let (url, seen) = fake(vec![
        reply(404, "{}"),
        reply(200, &person("Ada", None, "e7")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    resolve_conflict(&pool, &queue, &id, true, None)
        .await
        .unwrap();
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let created = seen.lock().unwrap()[1].clone();
    assert_eq!(created.method, "POST");
    assert!(created.body.contains("contactGroups/team"));
    assert!(!created.body.contains("contactGroups/family"));
}

#[tokio::test]
async fn taking_theirs_takes_their_extra_properties_even_when_there_are_none() {
    let pool = pool().await;
    let theirs = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Ada King\r\nEND:VCARD\r\n";
    let (url, _) = fake_with(Box::new(move |request| match request.method.as_str() {
        "GET" => Reply(200, &[("ETag", "\"v5\"")], theirs.into(), None),
        _ => reply(412, ""),
    }))
    .await;
    account(
        &pool,
        "d1",
        "caldav",
        serde_json::json!({"imap": {}, "carddav": {"server": format!("{url}/dav/"), "username": "u", "password": "p"}}),
    )
    .await;
    let href = format!("{url}/dav/book/a.vcf");
    let parsed = super::vcard::parse_vcards(RAW_VCARD).remove(0);
    let mut conn = pool.acquire().await.unwrap();
    store::insert(
        &mut conn,
        store::NewCard {
            id: "card-d",
            account_id: Some("d1"),
            provider: "carddav",
            remote_id: Some(&href),
            etag: Some("\"v1\""),
            fields: &parsed.fields,
            sync_state: "synced",
            extra: &parsed.extra,
            raw: Some(RAW_VCARD),
            create_key: None,
            strict: false,
        },
    )
    .await
    .unwrap();
    drop(conn);
    let queue = SyncQueue::new();
    edit(&pool, &queue, "card-d", |f| {
        f.job_title = Some("Programmer".into())
    })
    .await;
    let session = Session::Dav {
        config: dav_config(&url),
    };
    run(&pool, &session, "d1", "card-d").await.unwrap();
    let taken = resolve_conflict(&pool, &queue, "card-d", false, None)
        .await
        .unwrap();
    assert_eq!(taken.sync_state, "synced");
    assert!(taken.vcard_extra.is_empty(), "{:?}", taken.vcard_extra);
}

#[tokio::test]
async fn a_write_gives_up_its_queue_slot_while_the_account_is_being_pulled() {
    let pool = pool().await;
    // An account of its own: the turn is shared by every test in the process.
    account(&pool, "g-busy", "gmail", google_config(&WRITE)).await;
    let card = save_card(
        &pool,
        &SyncQueue::new(),
        new_card(Some("g-busy"), fields("Ada", &["ada@example.test"])),
    )
    .await
    .unwrap();
    let _held = super::groups::turn("g-busy").await;
    let (url, seen) = fake(vec![]).await;
    assert!(matches!(
        run(&pool, &google(&url), "g-busy", &card.id).await,
        Err(SyncError::Transient(_))
    ));
    assert!(methods(&seen).is_empty());
    assert_eq!(
        get_card(&pool, &card.id).await.unwrap().sync_state,
        "pending"
    );
}
