//! Gmail filters and Outlook inbox rules over HTTP, against fake APIs
//! (ADR 0026). The API bases are process-wide variables, so the two tests
//! use different ones and each keeps to a single function.

use std::sync::{Arc, Mutex};

use satchel_core::accounts::AccountConfig;
use satchel_core::providers::gmail::GmailProvider;
use satchel_core::providers::outlook::OutlookProvider;
use satchel_core::providers::traits::{MailProvider, RemoteRule};
use satchel_core::sync::errors::SyncError;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

const CONFIG: &str = r#"{"oauth":{"access_token":"test-token"}}"#;

#[derive(Debug, Clone)]
struct Request {
    method: String,
    path: String,
    body: Value,
}

type Route = Arc<dyn Fn(&Request) -> (&'static str, Value) + Send + Sync>;

async fn spawn(route: Route) -> (String, Arc<Mutex<Vec<Request>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::<Request>::new()));
    let recorded = requests.clone();
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let (recorded, route) = (recorded.clone(), route.clone());
            tokio::spawn(async move {
                let (reader, mut writer) = socket.into_split();
                let mut reader = BufReader::new(reader);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut length = 0usize;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let mut body = vec![0u8; length];
                if reader.read_exact(&mut body).await.is_err() {
                    return;
                }
                let mut parts = line.split_whitespace();
                let request = Request {
                    method: parts.next().unwrap_or_default().to_string(),
                    path: parts.next().unwrap_or_default().to_string(),
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                };
                let (status, payload) = route(&request);
                recorded.lock().unwrap().push(request);
                let payload = if payload.is_null() {
                    String::new()
                } else {
                    payload.to_string()
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = writer.write_all(response.as_bytes()).await;
            });
        }
    });
    (format!("http://{address}"), requests)
}

fn permanent(error: SyncError) -> String {
    match error {
        SyncError::Permanent(text) => text,
        other => panic!("expected a permanent failure, got {other:?}"),
    }
}

#[tokio::test]
async fn gmail_filters_are_listed_created_and_deleted_and_failures_are_keys() {
    let route: Route = Arc::new(
        |request| match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/settings/filters") => (
                "200 OK",
                json!({"filter": [{"id": "ANe1", "criteria": {"from": "a@x.test"}, "action": {"removeLabelIds": ["INBOX"]}}]}),
            ),
            ("POST", "/settings/filters") => match request.body["criteria"]["from"].as_str() {
                Some("rejected") => (
                    "400 Bad Request",
                    json!({"error": {"message": "Invalid filter"}}),
                ),
                Some("nopermission") => (
                    "403 Forbidden",
                    json!({"error": {"message": "Insufficient Permission"}}),
                ),
                Some("down") => ("503 Service Unavailable", json!({})),
                _ => ("200 OK", json!({"id": "ANe2"})),
            },
            ("DELETE", "/settings/filters/ANe1") => ("204 No Content", Value::Null),
            ("DELETE", "/settings/filters/gone") => ("404 Not Found", json!({})),
            _ => ("404 Not Found", json!({})),
        },
    );
    let (base, requests) = spawn(route).await;
    std::env::set_var("SATCHEL_GMAIL_API_BASE", &base);
    let provider = GmailProvider::from_account_config(&AccountConfig::from_plaintext(CONFIG));

    let listed = provider.list_server_rules().await.expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "ANe1");
    let body =
        json!({"criteria": {"from": "billing@x.test"}, "action": {"addLabelIds": ["Label_7"]}});
    assert_eq!(
        provider.create_server_rule(&body).await.expect("create"),
        "ANe2"
    );
    let created = requests
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.method == "POST")
        .cloned()
        .unwrap();
    assert_eq!(
        created.body, body,
        "the provider's own JSON goes out as it is"
    );

    provider
        .delete_server_rule("ANe1", None)
        .await
        .expect("delete");
    provider
        .delete_server_rule("gone", None)
        .await
        .expect("a rule that is gone is fine");

    let refused = |from: &str| json!({"criteria": {"from": from}, "action": {}});
    assert_eq!(
        permanent(
            provider
                .create_server_rule(&refused("rejected"))
                .await
                .unwrap_err()
        ),
        "backend.errors.serverRules.remoteRejected"
    );
    assert_eq!(
        permanent(
            provider
                .create_server_rule(&refused("nopermission"))
                .await
                .unwrap_err()
        ),
        "backend.errors.serverRules.scopeMissing"
    );
    let transient = provider
        .create_server_rule(&refused("down"))
        .await
        .unwrap_err();
    assert!(!transient.is_permanent(), "{transient:?}");
    std::env::remove_var("SATCHEL_GMAIL_API_BASE");
}

#[tokio::test]
async fn outlook_rules_are_listed_across_pages_created_and_deleted() {
    let base = Arc::new(Mutex::new(String::new()));
    let next_link = base.clone();
    // `pages`, `endless` (no list ever ends) or `elsewhere` (the next page is
    // on another origin).
    let mode = Arc::new(Mutex::new("pages"));
    let list_mode = mode.clone();
    let stranger = Arc::new(Mutex::new(String::new()));
    let stranger_link = stranger.clone();
    let route: Route = Arc::new(move |request| {
        let rules = "/me/mailFolders/inbox/messageRules";
        let mode = *list_mode.lock().unwrap();
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", path) if path.starts_with(rules) && mode == "endless" => {
                let page: u32 = path
                    .split("page=")
                    .nth(1)
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(1);
                (
                    "200 OK",
                    json!({"value": [{"id": format!("AQ{page}"), "sequence": page}],
                        "@odata.nextLink": format!("{}{rules}?page={}", next_link.lock().unwrap(), page + 1)}),
                )
            }
            ("GET", path) if path == rules && mode == "elsewhere" => (
                "200 OK",
                json!({"value": [{"id": "AQ1"}],
                    "@odata.nextLink": format!("{}{rules}?page=2", stranger_link.lock().unwrap())}),
            ),
            ("GET", path) if path == rules => (
                "200 OK",
                json!({"value": [{"id": "AQ1", "displayName": "Mine", "sequence": 2}],
                    "@odata.nextLink": format!("{}{rules}?page=2", next_link.lock().unwrap())}),
            ),
            ("GET", path) if path.starts_with(&format!("{rules}?page=2")) => (
                "200 OK",
                json!({"value": [{"id": "AQ2", "displayName": "Theirs", "sequence": 5}]}),
            ),
            ("POST", path) if path == rules => match request.body["displayName"].as_str() {
                Some("rejected") => (
                    "400 Bad Request",
                    json!({"error": {"code": "ErrorInvalidRule"}}),
                ),
                Some("nopermission") => (
                    "403 Forbidden",
                    json!({"error": {"code": "ErrorAccessDenied", "message": "Access is denied."}}),
                ),
                _ => ("201 Created", json!({"id": "AQ3"})),
            },
            ("DELETE", path) if path == format!("{rules}/AQ1") => ("204 No Content", Value::Null),
            _ => ("404 Not Found", json!({})),
        }
    });
    let (address, requests) = spawn(route).await;
    *base.lock().unwrap() = address.clone();
    let (other, other_requests) = spawn(Arc::new(|_| ("200 OK", json!({"value": []})))).await;
    *stranger.lock().unwrap() = other.replace("127.0.0.1", "localhost");
    std::env::set_var("SATCHEL_GRAPH_API_BASE", &address);
    let provider = OutlookProvider::from_account_config(&AccountConfig::from_plaintext(CONFIG));

    let listed: Vec<RemoteRule> = provider.list_server_rules().await.expect("list");
    assert_eq!(
        listed
            .iter()
            .map(|rule| rule.id.as_str())
            .collect::<Vec<_>>(),
        ["AQ1", "AQ2"]
    );
    assert_eq!(
        satchel_core::server_rules::remote::graph::max_sequence(&listed),
        5
    );

    let body = json!({"displayName": "Satchel: x", "isEnabled": true, "conditions": {}, "actions": {}, "sequence": 6});
    assert_eq!(
        provider.create_server_rule(&body).await.expect("create"),
        "AQ3"
    );
    provider
        .delete_server_rule("AQ1", None)
        .await
        .expect("delete");
    provider
        .delete_server_rule("AQ9", None)
        .await
        .expect("already gone");
    assert!(requests
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.method == "DELETE" && r.path.ends_with("/AQ1")));

    assert_eq!(
        permanent(
            provider
                .create_server_rule(&json!({"displayName": "rejected"}))
                .await
                .unwrap_err()
        ),
        "backend.errors.serverRules.remoteRejected"
    );
    assert_eq!(
        permanent(
            provider
                .create_server_rule(&json!({"displayName": "nopermission"}))
                .await
                .unwrap_err()
        ),
        "backend.errors.serverRules.scopeMissing"
    );

    // A list that never ends is a failure, never a short list taken for all.
    *mode.lock().unwrap() = "endless";
    let error = provider.list_server_rules().await.unwrap_err();
    assert!(
        permanent(error).contains("page limit"),
        "reaching the bound must not look like success"
    );
    // A page link that leaves the Graph origin is not followed with the token.
    *mode.lock().unwrap() = "elsewhere";
    let error = provider.list_server_rules().await.unwrap_err();
    assert!(permanent(error).contains("origin"));
    assert!(
        other_requests.lock().unwrap().is_empty(),
        "no request, and so no bearer token, went to the other origin"
    );
    std::env::remove_var("SATCHEL_GRAPH_API_BASE");
}
