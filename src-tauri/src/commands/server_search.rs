//! Server-side search: Gmail's `q=` and Microsoft Graph's `$search=`.
//! For IMAP we already have the local FTS5 index, plus a basic IMAP SEARCH path
//! in providers/imap.rs. This command unifies the surface for the frontend.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use sqlx::{QueryBuilder, Sqlite, SqlitePool};

use crate::commands::error::{CommandError, CommandResult};
use crate::providers::gmail::GmailProvider;
use crate::providers::outlook::OutlookProvider;
use crate::providers::traits::MessageEnvelope;
use crate::sync::{
    gmail_reconcile::ensure_gmail_archive_folder, message_ingest::upsert_provider_message,
};
use crate::utils::oauth::{access_token_from_account_config, OAuthProvider};
use satchel_core::db::messages::{plan_remote_search, RemoteAccount, RemoteDialect, RemoteRequest};

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/server_search/", optional_fields = nullable))]
pub struct ServerSearchInput {
    pub account_id: String,
    pub query: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_search/")
)]
pub struct ServerSearchHit {
    pub remote_id: String,
    pub subject: String,
    pub snippet: String,
    pub from: String,
    pub date: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_search/")
)]
pub struct ServerSearchResult {
    pub hits: Vec<ServerSearchHit>,
    /// Operators the provider cannot check; that part was not asked.
    pub unsupported: Vec<String>,
}

const GMAIL_API_BASE: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const SEARCH_LIMIT: usize = 30;
/// The most ids `messages.list` returns in one page.
const GMAIL_PAGE_MAX: usize = 500;

#[tauri::command]
pub async fn server_search(
    pool: tauri::State<'_, SqlitePool>,
    input: ServerSearchInput,
) -> CommandResult<ServerSearchResult> {
    server_search_impl(pool.inner(), &input).await
}

pub(crate) async fn server_search_impl(
    pool: &SqlitePool,
    input: &ServerSearchInput,
) -> CommandResult<ServerSearchResult> {
    let row: (String, String, String, String, Option<String>) = sqlx::query_as(
        "SELECT provider, config, email, display_name, label FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(&input.account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| err.to_string())?;
    let (provider, stored_config, email, display_name, label) = row;
    // Decided before any request: only accounts the query names are asked,
    // and only with what their provider can check.
    let local_only: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM account_workflow_sync WHERE account_id = ? AND mode = 'local_only')",
    )
    .bind(&input.account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| err.to_string())?;
    let account = RemoteAccount {
        email: &email,
        display_name: &display_name,
        label: label.as_deref(),
        workflow_labels: provider == "gmail" && !local_only,
    };
    let dialect = match provider.as_str() {
        "gmail" => Some(RemoteDialect::Gmail),
        "outlook" => Some(RemoteDialect::Graph),
        _ => None,
    };
    // For IMAP the local FTS index already covers everything the server
    // knows. Returning empty keeps the frontend on local results.
    let Some(dialect) = dialect else {
        return Ok(ServerSearchResult::default());
    };
    let plan = plan_remote_search(&input.query, dialect, &account);
    if plan.requests.is_empty() {
        return Ok(ServerSearchResult {
            hits: Vec::new(),
            unsupported: plan.unsupported,
        });
    }
    let config = crate::utils::oauth::refresh_account_config(
        pool,
        &input.account_id,
        &provider,
        &stored_config,
    )
    .await
    .map_err(|err| err.encoded())?;
    let hits = match dialect {
        RemoteDialect::Gmail => {
            let token = access_token_from_account_config(OAuthProvider::Gmail, &config)
                .await
                .map_err(|err| err.encoded())?;
            gmail_search(GMAIL_API_BASE, &token, &plan.requests).await?
        }
        // Graph has no label conditions, so there is only ever one request.
        RemoteDialect::Graph => outlook_search(&config, &plan.requests[0].query).await?,
    };
    // Retained headers need not match locally when their bodies were evicted.
    let hits = drop_local_query_matches(pool, &input.account_id, &input.query, hits)
        .await
        .map_err(CommandError::from)?;
    Ok(ServerSearchResult {
        hits,
        unsupported: plan.unsupported,
    })
}

/// Removes hits only when the same message matches the local query.
pub(crate) async fn drop_local_query_matches(
    pool: &SqlitePool,
    account_id: &str,
    query: &str,
    hits: Vec<ServerSearchHit>,
) -> Result<Vec<ServerSearchHit>, String> {
    if hits.is_empty() {
        return Ok(hits);
    }

    let ids = hits
        .iter()
        .map(|hit| hit.remote_id.clone())
        .collect::<Vec<_>>();
    let known: HashSet<String> = crate::db::messages::MessageSearchRepository::new(pool)
        .matching_remote_ids(account_id, query, &ids)
        .await
        .map_err(|err| err.to_string())?
        .into_iter()
        .collect();

    Ok(hits
        .into_iter()
        .filter(|hit| !known.contains(&hit.remote_id))
        .collect())
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/server_search/", optional_fields = nullable))]
pub struct FetchServerHitInput {
    pub account_id: String,
    pub remote_id: String,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/server_search/")
)]
pub struct FetchedServerHit {
    pub message_id: String,
    pub thread_id: String,
}

/// Downloads a single server-search hit through the regular ingest pipeline
/// (threading, sanitizing, FTS via triggers) so it becomes a normal local
/// message, and returns the ids needed to open it.
#[tauri::command]
pub async fn fetch_server_search_hit(
    pool: tauri::State<'_, SqlitePool>,
    input: FetchServerHitInput,
) -> CommandResult<FetchedServerHit> {
    fetch_server_search_hit_impl(pool.inner(), &input)
        .await
        .map_err(CommandError::from)
}

pub(crate) async fn fetch_server_search_hit_impl(
    pool: &SqlitePool,
    input: &FetchServerHitInput,
) -> Result<FetchedServerHit, String> {
    // Keep the existing identity and local state. The normal body loader also
    // handles retained headers whose bodies have been evicted, and short-circuits
    // for cached bodies without contacting the provider.
    if let Some(existing) = find_local_message(pool, &input.account_id, &input.remote_id).await? {
        crate::commands::message_body::load_message_body_with_pools(
            pool,
            pool,
            &existing.message_id,
        )
        .await
        .map_err(|err| err.encoded())?;
        return Ok(existing);
    }

    let row: (String, String, String, String) = sqlx::query_as(
        "SELECT provider, email, display_name, config FROM accounts WHERE id = ? LIMIT 1",
    )
    .bind(&input.account_id)
    .fetch_one(pool)
    .await
    .map_err(|err| err.to_string())?;
    let (provider, email, display_name, config) = row;
    let config =
        crate::utils::oauth::refresh_account_config(pool, &input.account_id, &provider, &config)
            .await
            .map_err(|err| err.encoded())?;

    let (envelope, folder_hint) = match provider.as_str() {
        "gmail" => (
            GmailProvider::from_stored_account(pool, &input.account_id, &config)
                .fetch_message_by_id(&input.remote_id)
                .await
                .map_err(|error| error.to_string())?,
            None,
        ),
        "outlook" => OutlookProvider::from_account_config(&config)
            .fetch_message_by_id(&input.remote_id)
            .await
            .map_err(|error| error.to_string())?,
        other => {
            return Err(format!(
                "targeted download is not supported for provider {other}"
            ))
        }
    };

    let (folder_id, folder_remote_id, folder_type) =
        resolve_target_folder(pool, &input.account_id, &provider, &envelope, folder_hint).await?;

    upsert_provider_message(
        None,
        pool,
        &provider,
        &input.account_id,
        &email,
        &display_name,
        &config,
        &folder_id,
        &folder_remote_id,
        &folder_type,
        &envelope,
        None,
    )
    .await?;

    find_local_message(pool, &input.account_id, &input.remote_id)
        .await?
        .ok_or_else(|| "fetched message was not persisted".to_string())
}

async fn find_local_message(
    pool: &SqlitePool,
    account_id: &str,
    remote_id: &str,
) -> Result<Option<FetchedServerHit>, String> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT id, thread_id FROM messages WHERE account_id = ? AND remote_id = ? LIMIT 1",
    )
    .bind(account_id)
    .bind(remote_id)
    .fetch_optional(pool)
    .await
    .map_err(|err| err.to_string())?;
    Ok(row.map(|(message_id, thread_id)| FetchedServerHit {
        message_id,
        thread_id,
    }))
}

/// Picks the local folder a fetched message belongs into: the first local
/// folder matching the provider's mailbox ids (Gmail labels resp. the Graph
/// parent folder), preferring primary mailboxes. Falls back to Gmail's
/// synthetic archive resp. the account's inbox.
pub(crate) async fn resolve_target_folder(
    pool: &SqlitePool,
    account_id: &str,
    provider: &str,
    envelope: &MessageEnvelope,
    folder_hint: Option<String>,
) -> Result<(String, String, String), String> {
    let candidates: Vec<String> = folder_hint
        .into_iter()
        .chain(envelope.mailbox_ids.iter().cloned())
        .collect();

    if !candidates.is_empty() {
        let mut query = QueryBuilder::<Sqlite>::new(
            "SELECT id, remote_id, folder_type FROM folders WHERE account_id = ",
        );
        query.push_bind(account_id.to_string());
        query.push(" AND remote_id IN (");
        let mut ids = query.separated(", ");
        for candidate in &candidates {
            ids.push_bind(candidate.clone());
        }
        query.push(")");

        let rows: Vec<(String, String, String)> = query
            .build_query_as()
            .fetch_all(pool)
            .await
            .map_err(|err| err.to_string())?;
        let rank = |folder_type: &str| match folder_type {
            "inbox" => 0,
            "sent" => 1,
            "archive" => 2,
            "drafts" => 3,
            _ => 4,
        };
        if let Some(row) = rows
            .into_iter()
            .min_by_key(|(_, _, folder_type)| rank(folder_type))
        {
            return Ok(row);
        }
    }

    if provider == "gmail" {
        let archive_id = ensure_gmail_archive_folder(pool, account_id).await?;
        return Ok((archive_id, "ARCHIVE".to_string(), "archive".to_string()));
    }

    let inbox = satchel_core::db::folders::preferred_folder_of_type(pool, account_id, "inbox")
        .await
        .map_err(|err| err.to_string())?
        .map(|folder| (folder.id, folder.remote_path, "inbox".to_string()));
    inbox.ok_or_else(|| "no local folder available for the fetched message".to_string())
}

/// Label ids by name, needed only for requests with a label condition.
async fn gmail_label_ids(
    api_base: &str,
    token: &str,
    requests: &[RemoteRequest],
) -> Result<HashMap<String, String>, String> {
    if requests
        .iter()
        .all(|r| r.labels.is_empty() && r.excluded_labels.is_empty())
    {
        return Ok(HashMap::new());
    }
    let response = satchel_core::utils::http::client()
        .get(format!("{api_base}/labels"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|err| format!("gmail label list failed: {err}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "gmail label list failed with status {}",
            response.status()
        ));
    }
    let payload: serde_json::Value = response
        .json()
        .await
        .map_err(|err| format!("gmail label list parse failed: {err}"))?;
    Ok(payload["labels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|label| {
            Some((
                label["name"].as_str()?.to_string(),
                label["id"].as_str()?.to_string(),
            ))
        })
        .collect())
}

/// One page of matching message ids, newest first, and the next page's token.
async fn gmail_list_page(
    api_base: &str,
    token: &str,
    query: &str,
    label_ids: &[&str],
    limit: usize,
    page: Option<&str>,
) -> Result<(Vec<String>, Option<String>), String> {
    let limit = limit.to_string();
    let mut params = vec![("maxResults", limit.as_str())];
    if !query.is_empty() {
        params.push(("q", query));
    }
    params.extend(label_ids.iter().map(|id| ("labelIds", *id)));
    if let Some(page) = page {
        params.push(("pageToken", page));
    }
    let list = satchel_core::utils::http::client()
        .get(format!("{api_base}/messages"))
        .bearer_auth(token)
        .query(&params)
        .send()
        .await
        .map_err(|err| format!("gmail search list failed: {err}"))?;
    if !list.status().is_success() {
        let status = list.status();
        let body = list.text().await.unwrap_or_default();
        return Err(format!("gmail search failed with status {status}: {body}"));
    }
    let payload: serde_json::Value = list
        .json()
        .await
        .map_err(|err| format!("gmail search parse failed: {err}"))?;
    let ids = payload["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["id"].as_str().map(str::to_string))
        .collect();
    Ok((ids, payload["nextPageToken"].as_str().map(str::to_string)))
}

/// Up to `SEARCH_LIMIT` ids matching one request.
async fn gmail_request_ids(
    api_base: &str,
    token: &str,
    request: &RemoteRequest,
    label_ids: &HashMap<String, String>,
) -> Result<Vec<String>, String> {
    // A label the mailbox does not have is on no message.
    let required: Option<Vec<&str>> = request
        .labels
        .iter()
        .map(|name| label_ids.get(*name).map(String::as_str))
        .collect();
    let Some(required) = required else {
        return Ok(Vec::new());
    };
    // `labelIds` cannot exclude, so every labelled match is listed first: the
    // two listings share no page boundaries. Far cheaper than reading each
    // candidate's labels where most mail is Done.
    let mut excluded = HashSet::new();
    for id in request
        .excluded_labels
        .iter()
        .filter_map(|name| label_ids.get(*name))
    {
        let mut labels = required.clone();
        labels.push(id);
        let mut page = None;
        loop {
            let (ids, next) = gmail_list_page(
                api_base,
                token,
                &request.query,
                &labels,
                GMAIL_PAGE_MAX,
                page.as_deref(),
            )
            .await?;
            excluded.extend(ids);
            if next.is_none() {
                break;
            }
            page = next;
        }
    }
    let limit = if excluded.is_empty() {
        SEARCH_LIMIT
    } else {
        GMAIL_PAGE_MAX
    };
    let mut matches = Vec::new();
    let mut page = None;
    loop {
        let (ids, next) = gmail_list_page(
            api_base,
            token,
            &request.query,
            &required,
            limit,
            page.as_deref(),
        )
        .await?;
        matches.extend(ids.into_iter().filter(|id| !excluded.contains(id)));
        if matches.len() >= SEARCH_LIMIT || next.is_none() {
            break;
        }
        page = next;
    }
    matches.truncate(SEARCH_LIMIT);
    Ok(matches)
}

pub(crate) async fn gmail_search(
    api_base: &str,
    token: &str,
    requests: &[RemoteRequest],
) -> Result<Vec<ServerSearchHit>, String> {
    let client = satchel_core::utils::http::client();
    let label_ids = gmail_label_ids(api_base, token, requests).await?;
    let mut lists = Vec::with_capacity(requests.len());
    for request in requests {
        lists.push(gmail_request_ids(api_base, token, request, &label_ids).await?);
    }
    // One limit for the account, taken in turns so no alternative crowds out
    // the others.
    let mut seen = HashSet::new();
    let ids: Vec<&String> = (0..SEARCH_LIMIT)
        .flat_map(|rank| lists.iter().filter_map(move |list| list.get(rank)))
        .filter(|id| seen.insert(*id))
        .take(SEARCH_LIMIT)
        .collect();
    let mut hits: Vec<ServerSearchHit> = Vec::with_capacity(ids.len());
    for id in ids {
        let detail = client
            .get(format!("{api_base}/messages/{id}"))
            .bearer_auth(token)
            .query(&[
                ("format", "metadata"),
                ("metadataHeaders", "From"),
                ("metadataHeaders", "Subject"),
                ("metadataHeaders", "Date"),
            ])
            .send()
            .await
            .map_err(|err| format!("gmail message get failed: {err}"))?;
        if !detail.status().is_success() {
            continue;
        }
        let v: serde_json::Value = detail.json().await.unwrap_or(serde_json::Value::Null);
        let snippet = v
            .get("snippet")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        let mut subject = String::new();
        let mut from = String::new();
        let mut date = None;
        if let Some(headers) = v.pointer("/payload/headers").and_then(|h| h.as_array()) {
            for header in headers {
                let name = header.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let value = header.get("value").and_then(|v| v.as_str()).unwrap_or("");
                match name.to_ascii_lowercase().as_str() {
                    "subject" => subject = value.to_string(),
                    "from" => from = value.to_string(),
                    "date" => date = Some(value.to_string()),
                    _ => {}
                }
            }
        }
        hits.push(ServerSearchHit {
            remote_id: id.clone(),
            subject,
            snippet,
            from,
            date,
        });
    }
    Ok(hits)
}

async fn outlook_search(
    config_json: &crate::commands::accounts::AccountConfig,
    query: &str,
) -> Result<Vec<ServerSearchHit>, String> {
    let token = access_token_from_account_config(OAuthProvider::Outlook, config_json)
        .await
        .map_err(|err| err.encoded())?;
    let client = satchel_core::utils::http::client();
    // Microsoft Graph requires `ConsistencyLevel: eventual` for $search.
    let escaped = query.replace('"', "\\\"");
    let response = client
        .get("https://graph.microsoft.com/v1.0/me/messages")
        .query(&[
            ("$search", format!("\"{escaped}\"")),
            ("$top", SEARCH_LIMIT.to_string()),
            (
                "$select",
                "id,subject,bodyPreview,from,receivedDateTime".to_string(),
            ),
        ])
        .bearer_auth(&token)
        .header("ConsistencyLevel", "eventual")
        .send()
        .await
        .map_err(|err| format!("outlook search failed: {err}"))?;
    if !response.status().is_success() {
        let status = response.status();
        let body = response.text().await.unwrap_or_default();
        return Err(format!(
            "outlook search failed with status {status}: {body}"
        ));
    }
    let payload: serde_json::Value = response
        .json()
        .await
        .map_err(|err| format!("outlook search parse failed: {err}"))?;

    let value = payload
        .get("value")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut hits = Vec::with_capacity(value.len());
    for v in value {
        let from = v
            .pointer("/from/emailAddress/address")
            .and_then(|s| s.as_str())
            .unwrap_or("")
            .to_string();
        hits.push(ServerSearchHit {
            remote_id: v
                .get("id")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            subject: v
                .get("subject")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            snippet: v
                .get("bodyPreview")
                .and_then(|s| s.as_str())
                .unwrap_or("")
                .to_string(),
            from,
            date: v
                .get("receivedDateTime")
                .and_then(|s| s.as_str())
                .map(str::to_string),
        });
    }
    Ok(hits)
}
