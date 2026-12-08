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
use crate::sync::queue::SyncQueue;
use crate::utils::oauth::{GOOGLE_CONTACTS_SCOPE, GOOGLE_CONTACTS_WRITE_SCOPE, GOOGLE_MAIL_SCOPE};

#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    target: String,
    headers: String,
    body: String,
}

struct Reply(u16, &'static [(&'static str, &'static str)], String);

fn reply(status: u16, body: &str) -> Reply {
    Reply(status, &[], body.to_owned())
}

/// Answers the queued replies in order and records every request.
async fn fake(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<Recorded>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let replies = Arc::new(Mutex::new(std::collections::VecDeque::from(replies)));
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
            log.lock().unwrap().push(Recorded {
                method: first.next().unwrap_or("").to_owned(),
                target: first.next().unwrap_or("").to_owned(),
                headers: head.to_ascii_lowercase(),
                body: String::from_utf8_lossy(&raw[body_start..]).into_owned(),
            });
            let Reply(status, headers, body) = replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Reply(500, &[], "no reply queued".into()));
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

#[tokio::test]
async fn a_local_card_stays_local_and_nothing_is_queued() {
    let pool = pool().await;
    let card = save_card(
        &pool,
        &SyncQueue::new(),
        SaveCard {
            id: None,
            account_id: None,
            fields: fields("Ada", &["ada@example.test"]),
        },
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
        SaveCard {
            id: None,
            account_id: Some("g1".into()),
            fields: fields("Ada", &["ada@example.test"]),
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, CardError::WritePermissionRequired));
    assert!(store::list(&pool).await.unwrap().is_empty());
    let destinations = contact_destinations(&pool).await.unwrap();
    assert_eq!(
        (destinations[0].provider, destinations[0].can_write),
        (CardProvider::Google, false)
    );
}

#[tokio::test]
async fn a_save_and_its_queue_row_commit_together_and_the_write_creates_then_updates() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        SaveCard {
            id: None,
            account_id: Some("g1".into()),
            fields: fields("Ada", &["ada@example.test"]),
        },
    )
    .await
    .unwrap();
    assert_eq!(card.sync_state, "pending");
    let rows = queued(&pool).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, ACTION_CONTACT_WRITE);

    let (base, seen) = fake(vec![
        reply(200, r#"{"resourceName":"people/c1","etag":"e1"}"#),
        reply(200, r#"{"resourceName":"people/c1","etag":"e2"}"#),
    ])
    .await;
    run(&pool, &google(&base), "g1", &card.id).await.unwrap();
    let synced = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (
            synced.sync_state.as_str(),
            synced.remote_id.as_deref(),
            synced.etag.as_deref()
        ),
        ("synced", Some("people/c1"), Some("e1"))
    );

    let mut edited = synced.fields.clone();
    edited.organization = Some("Engines".into());
    save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(card.id.clone()),
            account_id: None,
            fields: edited,
        },
    )
    .await
    .unwrap();
    run(&pool, &google(&base), "g1", &card.id).await.unwrap();

    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests[0].method, "POST");
    assert!(requests[0].target.starts_with("/people:createContact"));
    assert!(requests[0].headers.contains("authorization: bearer tok"));
    assert!(requests[0].body.contains("ada@example.test"));
    assert_eq!(requests[1].method, "PATCH");
    assert!(
        requests[1]
            .target
            .starts_with("/people/c1:updateContact?updatePersonFields="),
        "{}",
        requests[1].target
    );
    let body: serde_json::Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(body["etag"], "e1");
    assert_eq!(body["organizations"][0]["name"], "Engines");
    assert_eq!(
        get_card(&pool, &card.id).await.unwrap().etag.as_deref(),
        Some("e2")
    );
}

async fn synced_google_card(pool: &SqlitePool, base: &CardFields) -> String {
    let mut conn = pool.acquire().await.unwrap();
    store::insert(
        &mut conn,
        store::NewCard {
            id: "card-1",
            account_id: Some("g1"),
            provider: "google",
            remote_id: Some("people/c1"),
            etag: Some("e1"),
            fields: base,
            sync_state: "synced",
            extra: &[],
            strict: false,
        },
    )
    .await
    .unwrap();
    "card-1".into()
}

fn person(name: &str, org: Option<&str>, etag: &str) -> String {
    serde_json::json!({
        "resourceName": "people/c1", "etag": etag,
        "names": [{"displayName": name, "metadata": {"primary": true}}],
        "emailAddresses": [{"value": "ada@example.test", "metadata": {"primary": true}}],
        "organizations": org.map(|org| vec![serde_json::json!({"name": org})]).unwrap_or_default(),
    })
    .to_string()
}

#[tokio::test]
async fn an_etag_mismatch_refetches_merges_and_sends_again_with_the_new_etag() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let base = fields("Ada", &["ada@example.test"]).normalized();
    let id = synced_google_card(&pool, &base).await;
    let mut local = base.clone();
    local.job_title = Some("Programmer".into());
    save_card(
        &pool,
        &SyncQueue::new(),
        SaveCard {
            id: Some(id.clone()),
            account_id: None,
            fields: local,
        },
    )
    .await
    .unwrap();

    let (url, seen) = fake(vec![
        reply(400, r#"{"error":{"status":"FAILED_PRECONDITION"}}"#),
        reply(200, &person("Ada", Some("Engines"), "e9")),
        reply(200, r#"{"resourceName":"people/c1","etag":"e10"}"#),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();

    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(card.sync_state, "synced");
    assert_eq!(card.etag.as_deref(), Some("e10"));
    assert_eq!(
        card.fields.organization.as_deref(),
        Some("Engines"),
        "the server's edit is kept"
    );
    assert_eq!(
        card.fields.job_title.as_deref(),
        Some("Programmer"),
        "the local edit is kept"
    );
    let requests = seen.lock().unwrap().clone();
    assert_eq!(
        requests
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["PATCH", "GET", "PATCH"]
    );
    let last: serde_json::Value = serde_json::from_str(&requests[2].body).unwrap();
    assert_eq!(last["etag"], "e9");
    assert_eq!(last["organizations"][0]["name"], "Engines");
}

#[tokio::test]
async fn a_field_changed_on_both_sides_becomes_a_visible_conflict_until_resolved() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let base = fields("Ada", &["ada@example.test"]).normalized();
    let id = synced_google_card(&pool, &base).await;
    let queue = SyncQueue::new();
    let mut local = base.clone();
    local.display_name = Some("Ada L.".into());
    save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(id.clone()),
            account_id: None,
            fields: local,
        },
    )
    .await
    .unwrap();

    let (url, seen) = fake(vec![
        reply(412, ""),
        reply(200, &person("Ada Lovelace", None, "e5")),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(card.sync_state, "conflict");
    assert_eq!(
        card.conflict
            .as_ref()
            .and_then(|c| c.display_name.as_deref()),
        Some("Ada Lovelace")
    );
    assert_eq!(card.fields.display_name.as_deref(), Some("Ada L."));
    assert_eq!(
        seen.lock().unwrap().len(),
        2,
        "nothing is sent while the conflict stands"
    );
    // Edits wait for the user's decision.
    let again = save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(id.clone()),
            account_id: None,
            fields: card.fields.clone(),
        },
    )
    .await;
    assert!(matches!(again, Err(CardError::ConflictUnresolved)));

    let taken = resolve_conflict(&pool, &queue, &id, false).await.unwrap();
    assert_eq!(
        (
            taken.sync_state.as_str(),
            taken.fields.display_name.as_deref()
        ),
        ("synced", Some("Ada Lovelace"))
    );
}

#[tokio::test]
async fn keeping_the_local_version_after_a_conflict_queues_a_write_against_the_new_etag() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let base = fields("Ada", &["ada@example.test"]).normalized();
    let id = synced_google_card(&pool, &base).await;
    let queue = SyncQueue::new();
    let mut local = base.clone();
    local.display_name = Some("Ada L.".into());
    save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(id.clone()),
            account_id: None,
            fields: local,
        },
    )
    .await
    .unwrap();
    let (url, _) = fake(vec![
        reply(412, ""),
        reply(200, &person("Ada Lovelace", None, "e5")),
        reply(200, r#"{"etag":"e6"}"#),
    ])
    .await;
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let before = queued(&pool).await.len();
    let kept = resolve_conflict(&pool, &queue, &id, true).await.unwrap();
    assert_eq!(kept.sync_state, "pending");
    assert_eq!(queued(&pool).await.len(), before + 1);
    run(&pool, &google(&url), "g1", &id).await.unwrap();
    let card = get_card(&pool, &id).await.unwrap();
    assert_eq!(
        (
            card.sync_state.as_str(),
            card.etag.as_deref(),
            card.fields.display_name.as_deref()
        ),
        ("synced", Some("e6"), Some("Ada L."))
    );
}

#[tokio::test]
async fn a_rejected_write_is_permanent_and_marks_the_card_failed_while_a_server_error_retries() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        SaveCard {
            id: None,
            account_id: Some("g1".into()),
            fields: fields("Ada", &["ada@example.test"]),
        },
    )
    .await
    .unwrap();
    let (url, _) = fake(vec![reply(503, ""), reply(403, ""), reply(429, "")]).await;
    assert!(matches!(
        run(&pool, &google(&url), "g1", &card.id).await,
        Err(SyncError::Transient(_))
    ));
    assert_eq!(
        get_card(&pool, &card.id).await.unwrap().sync_state,
        "pending"
    );
    assert!(
        matches!(run(&pool, &google(&url), "g1", &card.id).await, Err(SyncError::Permanent(key)) if key == WRITE_PERMISSION_KEY)
    );
    let failed = get_card(&pool, &card.id).await.unwrap();
    assert_eq!(
        (failed.sync_state.as_str(), failed.sync_error.as_deref()),
        ("failed", Some(WRITE_PERMISSION_KEY))
    );
    assert!(matches!(
        run(&pool, &google(&url), "g1", &card.id).await,
        Err(SyncError::RateLimited { .. })
    ));
}

#[tokio::test]
async fn a_delete_leaves_a_tombstone_until_the_server_copy_is_gone() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let id = synced_google_card(&pool, &fields("Ada", &["ada@example.test"]).normalized()).await;
    let queue = SyncQueue::new();
    delete_card(&pool, &queue, &id).await.unwrap();
    assert!(store::list(&pool).await.unwrap().is_empty());
    let rows = queued(&pool).await;
    let payload: ContactWritePayload = serde_json::from_str(&rows[0].1).unwrap();
    assert_eq!(
        payload,
        ContactWritePayload::Delete {
            remote_id: "people/c1".into(),
            etag: Some("e1".into())
        }
    );

    // A pull that still lists it does not bring it back.
    let remote = RemoteCard {
        remote_id: "people/c1".into(),
        etag: Some("e1".into()),
        fields: fields("Ada", &["ada@example.test"]).normalized(),
        extra: vec![],
    };
    apply_pull(&pool, "g1", CardProvider::Google, vec![remote])
        .await
        .unwrap();
    assert!(store::list(&pool).await.unwrap().is_empty());

    let (url, seen) = fake(vec![reply(404, "")]).await;
    run_write(&pool, &google(&url), &reqwest::Client::new(), "g1", payload)
        .await
        .unwrap();
    assert_eq!(seen.lock().unwrap()[0].method, "DELETE");
    assert!(seen.lock().unwrap()[0]
        .target
        .starts_with("/people/c1:deleteContact"));
    let mut conn = pool.acquire().await.unwrap();
    assert!(store::tombstones(&mut conn, "g1").await.unwrap().is_empty());
}

#[tokio::test]
async fn graph_sends_if_match_and_maps_a_412_to_a_conflict_and_limits_addresses() {
    let (url, seen) = fake(vec![reply(412, "")]).await;
    let client = reqwest::Client::new();
    let graph = super::remote::GraphClient {
        client: &client,
        token: "tok",
        base: &url,
    };
    let result = graph
        .update("AAA=", Some("W/\"x\""), &fields("Ada", &["a@example.test"]))
        .await;
    assert_eq!(result, Err(RemoteError::Conflict));
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.method, "PATCH");
    assert_eq!(request.target, "/me/contacts/AAA=");
    assert!(request.headers.contains("if-match: w/\"x\""));
    let many = fields(
        "Ada",
        &[
            "a@example.test",
            "b@example.test",
            "c@example.test",
            "d@example.test",
        ],
    )
    .normalized();
    assert!(
        matches!(graph.create(&many).await, Err(RemoteError::Permanent(key)) if key == "backend.errors.contactGraphEmailLimit")
    );
}

#[test]
fn graph_contacts_map_to_cards_and_back_through_typed_buckets() {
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
    let body = super::remote::graph_card_body(&card.fields).unwrap();
    assert_eq!(body["mobilePhone"], "+44 3");
    assert_eq!(body["homePhones"][0], "+44 2");
    assert_eq!(body["birthday"], "0001-12-10T00:00:00Z");
    assert_eq!(body["homeAddress"]["city"], "London");
    assert!(body["businessAddress"].is_null());
    assert_eq!(body["categories"][0], "Friends");
}

#[tokio::test]
async fn carddav_puts_with_if_match_maps_412_and_retries_a_delete_without_the_precondition() {
    let (url, seen) = fake(vec![
        Reply(204, &[("ETag", "\"v2\"")], String::new()),
        reply(412, ""),
        reply(412, ""),
        reply(204, ""),
    ])
    .await;
    let config = DavConfig {
        server: format!("{url}/dav/"),
        username: "u".into(),
        password: "p".into(),
    };
    let client = reqwest::Client::new();
    let dav = crate::providers::dav::contacts::CardDavClient {
        client: &client,
        config: &config,
    };
    let href = format!("{url}/dav/book/a.vcf");
    let written = dav
        .update(
            &href,
            Some("\"v1\""),
            &fields("Ada", &["a@example.test"]).normalized(),
            &["UID:abc".into(), "X-KEEP:1".into()],
        )
        .await
        .unwrap();
    assert_eq!(written.etag.as_deref(), Some("\"v2\""));
    let put = seen.lock().unwrap()[0].clone();
    assert_eq!(put.method, "PUT");
    assert!(put.headers.contains("if-match: \"v1\""));
    assert!(put.headers.contains("text/vcard"));
    assert!(put.body.contains("UID:abc\r\n") && put.body.contains("X-KEEP:1\r\n"));

    assert_eq!(
        dav.update(
            &href,
            Some("\"v1\""),
            &fields("Ada", &["a@example.test"]).normalized(),
            &[]
        )
        .await,
        Err(RemoteError::Conflict)
    );
    dav.delete(&href, Some("\"v1\"")).await.unwrap();
    let requests = seen.lock().unwrap().clone();
    assert!(requests[2].headers.contains("if-match"));
    assert!(!requests[3].headers.contains("if-match"));
}

#[tokio::test]
async fn carddav_create_uses_if_none_match_and_a_uid_named_resource() {
    let (url, seen) = fake(vec![reply(201, "")]).await;
    let config = DavConfig {
        server: format!("{url}/dav/"),
        username: "u".into(),
        password: "p".into(),
    };
    let client = reqwest::Client::new();
    let dav = crate::providers::dav::contacts::CardDavClient {
        client: &client,
        config: &config,
    };
    let book = reqwest::Url::parse(&format!("{url}/dav/book")).unwrap();
    let written = dav
        .create(&book, &fields("Ada", &["a@example.test"]).normalized())
        .await
        .unwrap();
    let put = seen.lock().unwrap()[0].clone();
    assert!(put.target.starts_with("/dav/book/") && put.target.ends_with(".vcf"));
    assert!(put.headers.contains("if-none-match: *"));
    assert!(written.remote_id.ends_with(".vcf"));
}

#[tokio::test]
async fn every_address_of_a_card_is_found_by_autocomplete_and_leaves_with_the_card() {
    let pool = pool().await;
    let queue = SyncQueue::new();
    let card = save_card(
        &pool,
        &queue,
        SaveCard {
            id: None,
            account_id: None,
            fields: fields("Ada Lovelace", &["ada@work.test", "ada.private@home.test"]),
        },
    )
    .await
    .unwrap();
    let repo = ContactRepository::new(&pool);
    for needle in ["ada@work", "private@home", "lovelace"] {
        let found = repo.search(needle, None).await.unwrap();
        assert!(
            found
                .iter()
                .any(|contact| contact.card_id.as_deref() == Some(card.id.as_str())),
            "{needle}"
        );
    }
    let secondary = repo
        .find_by_email("ada.private@home.test")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(secondary.display_name.as_deref(), Some("Ada Lovelace"));

    // An address another card owns cannot be claimed.
    let clash = save_card(
        &pool,
        &queue,
        SaveCard {
            id: None,
            account_id: None,
            fields: fields("Other", &["ada@work.test"]),
        },
    )
    .await;
    assert!(matches!(clash, Err(CardError::EmailInUse(_))));

    // Removing an address from the card keeps a mail-history row as a plain contact.
    sqlx::query("UPDATE contacts SET frequency = 4 WHERE email = 'ada.private@home.test'")
        .execute(&pool)
        .await
        .unwrap();
    let mut edited = card.fields.clone();
    edited.emails.truncate(1);
    save_card(
        &pool,
        &queue,
        SaveCard {
            id: Some(card.id.clone()),
            account_id: None,
            fields: edited,
        },
    )
    .await
    .unwrap();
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
async fn a_pull_creates_updates_and_removes_cards_but_leaves_unsent_edits_alone() {
    let pool = pool().await;
    account(&pool, "g1", "gmail", google_config(&WRITE)).await;
    let remote = |id: &str, name: &str, etag: &str| RemoteCard {
        remote_id: id.into(),
        etag: Some(etag.into()),
        fields: fields(name, &[&format!("{}@example.test", name.to_lowercase())]).normalized(),
        extra: vec![],
    };
    let summary = apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![
            remote("people/1", "Ada", "a"),
            remote("people/2", "Bob", "b"),
            remote("people/3", "Cy", "c"),
        ],
    )
    .await
    .unwrap();
    assert_eq!(summary.created, 3);
    assert_eq!(
        ContactRepository::new(&pool)
            .find_by_email("bob@example.test")
            .await
            .unwrap()
            .unwrap()
            .display_name
            .as_deref(),
        Some("Bob")
    );

    let mut conn = pool.acquire().await.unwrap();
    let ada = store::find_by_remote(&mut conn, "g1", "people/1")
        .await
        .unwrap()
        .unwrap();
    drop(conn);
    let mut edited = ada.fields.clone();
    edited.job_title = Some("Local edit".into());
    save_card(
        &pool,
        &SyncQueue::new(),
        SaveCard {
            id: Some(ada.id.clone()),
            account_id: None,
            fields: edited,
        },
    )
    .await
    .unwrap();

    let mut changed = remote("people/1", "Ada", "a2");
    changed.fields.organization = Some("Server edit".into());
    let summary = apply_pull(
        &pool,
        "g1",
        CardProvider::Google,
        vec![changed, remote("people/2", "Bobby", "b2")],
    )
    .await
    .unwrap();
    assert_eq!((summary.updated, summary.removed), (1, 1));
    let ada = get_card(&pool, &ada.id).await.unwrap();
    assert_eq!(ada.sync_state, "pending");
    assert_eq!(
        ada.fields.organization, None,
        "an unsent edit is not overwritten by a pull"
    );
    let cards = store::list(&pool).await.unwrap();
    assert_eq!(cards.len(), 2);
    assert!(cards
        .iter()
        .any(|card| card.fields.display_name.as_deref() == Some("Bobby")));

    // An empty listing next to a populated book is a failed read, not a wipe.
    let many: Vec<_> = (10..18)
        .map(|index| remote(&format!("people/{index}"), &format!("P{index}"), "x"))
        .collect();
    apply_pull(&pool, "g1", CardProvider::Google, many)
        .await
        .unwrap();
    let before = store::list(&pool).await.unwrap().len();
    let summary = apply_pull(&pool, "g1", CardProvider::Google, vec![])
        .await
        .unwrap();
    assert_eq!(
        (summary.removed, store::list(&pool).await.unwrap().len()),
        (0, before)
    );
}
