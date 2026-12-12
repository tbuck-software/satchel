//! Server-side search: Gmail's `q=` and Microsoft Graph's `$search=`.
//! For IMAP we already have the local FTS5 index, plus a basic IMAP SEARCH path
//! in providers/imap.rs. This command unifies the surface for the frontend.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::LazyLock;
use std::time::Duration;

use reqwest::{RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::commands::error::{CommandError, CommandResult};
use crate::providers::gmail::{GmailProvider, SearchRead};
use crate::providers::outlook::OutlookProvider;
use crate::providers::traits::MessageEnvelope;
use crate::sync::{
    gmail_reconcile::ensure_gmail_archive_folder, message_ingest::upsert_provider_message,
};
use crate::utils::oauth::{access_token_from_account_config, OAuthProvider};
use satchel_core::db::messages::{plan_remote_search, RemoteAccount, RemoteDialect, RemoteRequest};
use satchel_core::workflow::remote_marker::GMAIL_LABEL_DONE;
use tokio::sync::watch;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/server_search/", optional_fields = nullable))]
pub struct ServerSearchInput {
    pub account_id: String,
    pub query: String,
    /// Names this search for `cancel_server_search`.
    pub search_id: String,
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
/// `messages.list` pages one account's search may read, all alternatives together.
const GMAIL_LIST_BUDGET: usize = 10;
const SEARCH_DEADLINE: Duration = Duration::from_secs(15);

/// Searches the view gave up on. Kept, so a cancel that overtakes its search
/// still applies; only the newest few can still be running.
static CANCELLED: LazyLock<watch::Sender<VecDeque<String>>> =
    LazyLock::new(|| watch::Sender::new(VecDeque::new()));

#[tauri::command]
pub fn cancel_server_search(search_id: String) {
    CANCELLED.send_modify(|ids| {
        ids.push_back(search_id);
        if ids.len() > 64 {
            ids.pop_front();
        }
    });
}

/// Runs the remote part of a search until it ends, is cancelled (an empty
/// result nobody reads) or passes the deadline. Both drop the requests.
pub(crate) async fn bounded<T: Default>(
    search_id: &str,
    deadline: Duration,
    work: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let mut cancelled = CANCELLED.subscribe();
    tokio::select! {
        biased;
        // The block drops the watch guard, which is not `Send`.
        () = async {
            let _ = cancelled.wait_for(|ids| ids.iter().any(|id| id == search_id)).await;
        } => Ok(T::default()),
        result = tokio::time::timeout(deadline, work) => {
            // Not "timed out": the view would read that as being offline.
            result.unwrap_or_else(|_| Err("server search passed its deadline".to_string()))
        }
    }
}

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
    let row = satchel_core::db::server_search::search_account(pool, &input.account_id)
        .await
        .map_err(|err| err.to_string())?;
    let (provider, stored_config, email, display_name, label) = row;
    // Decided before any request: only accounts the query names are asked,
    // and only with what their provider can check.
    let local_only = satchel_core::db::server_search::is_local_only(pool, &input.account_id)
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
    // Tokens are refreshed before the cancellable part: a refresh dropped
    // halfway could lose a rotated refresh token.
    let (hits, left_local) = match dialect {
        RemoteDialect::Gmail => {
            let provider = GmailProvider::from_stored_account(pool, &input.account_id, &config);
            let token = provider.read_token().await.map_err(|err| err.to_string())?;
            let search = GmailSearch {
                provider: &provider,
                token: &token,
                api_base: GMAIL_API_BASE,
            };
            bounded(
                &input.search_id,
                SEARCH_DEADLINE,
                search.run(&plan.requests),
            )
            .await?
        }
        RemoteDialect::Graph => {
            let token = access_token_from_account_config(OAuthProvider::Outlook, &config)
                .await
                .map_err(|err| err.encoded())?;
            // Graph has no label conditions, so there is only ever one request.
            let search = outlook_search(&token, &plan.requests[0].query);
            let hits = bounded(&input.search_id, SEARCH_DEADLINE, search).await?;
            (hits, Vec::new())
        }
    };
    // Retained headers need not match locally when their bodies were evicted.
    let hits = drop_local_query_matches(pool, &input.account_id, &input.query, hits)
        .await
        .map_err(CommandError::from)?;
    let mut unsupported = plan.unsupported;
    unsupported.extend(left_local);
    Ok(ServerSearchResult { hits, unsupported })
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
    if let Some(existing) = load_local_hit(pool, input).await? {
        return Ok(existing);
    }

    // A new hit imports flags and workflow labels, just like a mailbox
    // snapshot. Do not let a queued write settle between fetch and ingest.
    crate::sync::mailbox_sync::account_run_exclusive(&input.account_id, async {
        #[cfg(target_os = "android")]
        {
            let lease =
                crate::sync::leases::CrossProcessSyncLease::acquire(pool, &input.account_id)
                    .await?
                    .ok_or("backend.errors.mailboxSyncBusy")?;
            let result = lease.run(fetch_missing_hit(pool, input)).await;
            lease.release().await;
            result
        }
        #[cfg(not(target_os = "android"))]
        fetch_missing_hit(pool, input).await
    })
    .await
}

async fn load_local_hit(
    pool: &SqlitePool,
    input: &FetchServerHitInput,
) -> Result<Option<FetchedServerHit>, String> {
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
        return Ok(Some(existing));
    }

    Ok(None)
}

async fn fetch_missing_hit(
    pool: &SqlitePool,
    input: &FetchServerHitInput,
) -> Result<FetchedServerHit, String> {
    // The mailbox run we waited for may already have imported the hit.
    if let Some(existing) = load_local_hit(pool, input).await? {
        return Ok(existing);
    }

    let row = satchel_core::db::server_search::fetch_account(pool, &input.account_id)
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
    let row = satchel_core::db::messages::id_and_thread_by_remote_id(pool, account_id, remote_id)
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
        let rows =
            satchel_core::db::server_search::folders_by_remote_ids(pool, account_id, &candidates)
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

/// One account's Gmail search, every request paced with the rest of its mail.
pub(crate) struct GmailSearch<'a> {
    pub provider: &'a GmailProvider,
    pub token: &'a str,
    pub api_base: &'a str,
}

/// The matches of one request; incomplete when the page budget ran out.
struct RequestIds {
    ids: Vec<String>,
    complete: bool,
}

/// The operators of a label request, as the note names them.
fn label_operators(request: &RemoteRequest) -> impl Iterator<Item = String> + '_ {
    let name = |label: &str| match label {
        GMAIL_LABEL_DONE => "is:done",
        _ => "is:snoozed",
    };
    let required = request.labels.iter().map(move |l| name(l).to_string());
    let excluded = request.excluded_labels.iter();
    required.chain(excluded.map(move |l| format!("-{}", name(l))))
}

impl GmailSearch<'_> {
    /// A paced GET. 404 is left to the caller; any other failure is an error,
    /// so a refused request never reads as "no results".
    async fn get(
        &self,
        read: SearchRead,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<Response, String> {
        let response = self
            .provider
            .send_read(self.token, read, || build().bearer_auth(self.token))
            .await
            .map_err(|err| err.to_string())?;
        let status = response.status();
        if status.is_success() || status == StatusCode::NOT_FOUND {
            return Ok(response);
        }
        let body = response.text().await.unwrap_or_default();
        Err(format!("gmail search failed with status {status}: {body}"))
    }

    async fn json(
        &self,
        read: SearchRead,
        build: impl Fn() -> RequestBuilder,
    ) -> Result<serde_json::Value, String> {
        let response = self.get(read, build).await?;
        if !response.status().is_success() {
            return Err(format!(
                "gmail search failed with status {}",
                response.status()
            ));
        }
        response
            .json()
            .await
            .map_err(|err| format!("gmail search parse failed: {err}"))
    }

    /// Label ids by name, needed only for requests with a label condition.
    async fn label_ids(
        &self,
        requests: &[RemoteRequest],
    ) -> Result<HashMap<String, String>, String> {
        if requests
            .iter()
            .all(|r| r.labels.is_empty() && r.excluded_labels.is_empty())
        {
            return Ok(HashMap::new());
        }
        let client = satchel_core::utils::http::client();
        let url = format!("{}/labels", self.api_base);
        let payload = self.json(SearchRead::Labels, || client.get(&url)).await?;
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
    async fn list_page(
        &self,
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
        let client = satchel_core::utils::http::client();
        let url = format!("{}/messages", self.api_base);
        let payload = self
            .json(SearchRead::MessageList, || client.get(&url).query(&params))
            .await?;
        let ids = payload["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|message| message["id"].as_str().map(str::to_string))
            .collect();
        Ok((ids, payload["nextPageToken"].as_str().map(str::to_string)))
    }

    /// Up to `SEARCH_LIMIT` ids matching one request, within `budget` pages.
    async fn request_ids(
        &self,
        request: &RemoteRequest,
        label_ids: &HashMap<String, String>,
        budget: &mut usize,
    ) -> Result<RequestIds, String> {
        let mut found = RequestIds {
            ids: Vec::new(),
            complete: false,
        };
        // A label the mailbox does not have is on no message.
        let required: Option<Vec<&str>> = request
            .labels
            .iter()
            .map(|name| label_ids.get(*name).map(String::as_str))
            .collect();
        let Some(required) = required else {
            found.complete = true;
            return Ok(found);
        };
        // `labelIds` cannot exclude, so every labelled match is listed first.
        // A partial set would let excluded mail through: then nothing is asked.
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
                // One page stays for the candidates.
                if *budget <= 1 {
                    return Ok(found);
                }
                *budget -= 1;
                let (ids, next) = self
                    .list_page(&request.query, &labels, GMAIL_PAGE_MAX, page.as_deref())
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
        let mut page = None;
        while *budget > 0 {
            *budget -= 1;
            let (ids, next) = self
                .list_page(&request.query, &required, limit, page.as_deref())
                .await?;
            found
                .ids
                .extend(ids.into_iter().filter(|id| !excluded.contains(id)));
            if found.ids.len() >= SEARCH_LIMIT || next.is_none() {
                found.complete = true;
                break;
            }
            page = next;
        }
        found.ids.truncate(SEARCH_LIMIT);
        Ok(found)
    }

    /// The hits, and the operators of alternatives left to the local search.
    pub(crate) async fn run(
        &self,
        requests: &[RemoteRequest],
    ) -> Result<(Vec<ServerSearchHit>, Vec<String>), String> {
        let label_ids = self.label_ids(requests).await?;
        // Exclusions can use up the budget, so they go last.
        let mut ordered: Vec<&RemoteRequest> = requests.iter().collect();
        ordered.sort_by_key(|request| !request.excluded_labels.is_empty());
        let mut budget = GMAIL_LIST_BUDGET;
        let mut lists = Vec::with_capacity(requests.len());
        let mut left_local: Vec<String> = Vec::new();
        for request in ordered {
            let found = self.request_ids(request, &label_ids, &mut budget).await?;
            if !found.complete {
                for operator in label_operators(request) {
                    if !left_local.contains(&operator) {
                        left_local.push(operator);
                    }
                }
            }
            lists.push(found.ids);
        }
        // One limit for the account, taken in turns so no alternative crowds
        // out the others.
        let mut seen = HashSet::new();
        let ids: Vec<&String> = (0..SEARCH_LIMIT)
            .flat_map(|rank| lists.iter().filter_map(move |list| list.get(rank)))
            .filter(|id| seen.insert(*id))
            .take(SEARCH_LIMIT)
            .collect();
        let client = satchel_core::utils::http::client();
        let mut hits = Vec::with_capacity(ids.len());
        for id in ids {
            let url = format!("{}/messages/{id}", self.api_base);
            let detail = self
                .get(SearchRead::Message, || {
                    client.get(&url).query(&[
                        ("format", "metadata"),
                        ("metadataHeaders", "From"),
                        ("metadataHeaders", "Subject"),
                        ("metadataHeaders", "Date"),
                    ])
                })
                .await?;
            // Deleted since it was listed.
            if detail.status() == StatusCode::NOT_FOUND {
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
        Ok((hits, left_local))
    }
}

async fn outlook_search(token: &str, query: &str) -> Result<Vec<ServerSearchHit>, String> {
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
        .bearer_auth(token)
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
