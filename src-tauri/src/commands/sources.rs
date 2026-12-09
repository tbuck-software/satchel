use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{FromRow, SqlitePool};
use std::sync::OnceLock;

use crate::{
    commands::error::CommandResult,
    events::bus::{AppEvent, EventBus},
    AppState,
};
use satchel_core::utils::public_http::{self, FeedGuard, PublicTargetError};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/"))]
pub struct SourceCapabilities {
    pub can_reply: bool,
    pub can_forward: bool,
    pub can_compose: bool,
    pub has_folders: bool,
    pub remote_flags: bool,
    pub remote_archive: bool,
    pub remote_delete: bool,
    pub has_recipients: bool,
    pub default_notify: bool,
}

/// Capability profile for a source kind — or, for `"pop3"`, a protocol.
///
/// POP3 accounts are `kind = "email"` but the protocol has no folders, no
/// server-side flags and no remote delete semantics worth exposing. Without a
/// separate profile the UI would offer archive and star buttons that quietly
/// do nothing on the server.
pub fn capabilities_for(kind: &str) -> SourceCapabilities {
    if kind == "pop3" {
        return SourceCapabilities {
            can_reply: true,
            can_forward: true,
            can_compose: true,
            // Everything below is what POP3 structurally cannot do.
            has_folders: false,
            remote_flags: false,
            remote_archive: false,
            remote_delete: false,
            has_recipients: true,
            default_notify: true,
        };
    }

    let email = kind == "email";
    SourceCapabilities {
        can_reply: email,
        can_forward: email,
        can_compose: email,
        has_folders: email,
        remote_flags: email,
        remote_archive: email,
        remote_delete: email,
        has_recipients: email,
        default_notify: matches!(kind, "email" | "webhook"),
    }
}

#[tauri::command]
pub fn get_source_capabilities() -> std::collections::HashMap<String, SourceCapabilities> {
    ["email", "pop3", "webhook", "script", "rss"]
        .into_iter()
        .map(|kind| (kind.to_string(), capabilities_for(kind)))
        .collect()
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/"))]
pub struct SourceDto {
    pub id: String,
    pub display_name: String,
    pub identity: String,
    pub kind: String,
    pub provider: String,
    pub color: Option<String>,
    pub poll_minutes: i64,
    pub notify: bool,
    /// Whether new items also land in the Inbox, not only in Feeds.
    pub deliver_to_inbox: bool,
    pub paused: bool,
    /// Whether the feed may be read from the local network.
    pub allow_local_network: bool,
    pub last_sync_at: Option<String>,
    /// A message key (encoded with its parameters when it has any).
    pub last_sync_error: Option<String>,
    pub last_sync_error_at: Option<String>,
    /// Items still waiting in Inbox or To do with something unread.
    pub unread_count: i64,
    pub item_count: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/", optional_fields = nullable))]
pub struct UpdateSourceInput {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub poll_minutes: Option<i64>,
    #[serde(default)]
    pub notify: Option<bool>,
    #[serde(default)]
    pub deliver_to_inbox: Option<bool>,
    #[serde(default)]
    pub paused: Option<bool>,
    /// Allows the feed to be read from the local network, or takes it back.
    #[serde(default)]
    pub allow_local_network: Option<bool>,
    /// With `true`: the origin the person confirmed. It has to be the origin
    /// of the feed's address as stored now.
    #[serde(default)]
    pub local_network_origin: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/"))]
pub struct FeedPreviewItem {
    pub title: String,
    pub url: Option<String>,
    pub published: Option<String>,
}

/// What a feed address turns out to be, before anything is subscribed.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/"))]
pub struct FeedPreview {
    /// The feed itself; differs from the input when a page linked to it.
    pub feed_url: String,
    pub title: Option<String>,
    pub items: Vec<FeedPreviewItem>,
    /// Set when `feed_url` is only readable with this local-network permission;
    /// subscribing passes it on.
    pub local_network_origin: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/", optional_fields = nullable))]
pub struct CreateSourceInput {
    pub name: String,
    pub kind: String,
    pub identity: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub config: serde_json::Value,
    /// The local-network origin the person confirmed for this address.
    #[serde(default)]
    pub local_network_origin: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/", optional_fields = nullable))]
pub struct ImportOpmlInput {
    pub opml: String,
    #[serde(default = "default_poll_minutes")]
    pub poll_minutes: i64,
    #[serde(default)]
    pub notify: bool,
    #[serde(default)]
    pub deliver_to_inbox: bool,
}

fn default_poll_minutes() -> i64 {
    30
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/"))]
pub struct OpmlImportSummary {
    pub created: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/"))]
pub struct IngestItem {
    #[serde(default)]
    pub external_id: Option<String>,
    #[serde(default)]
    pub thread_key: Option<String>,
    pub title: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub body_html: Option<String>,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub data: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/sources/"))]
pub struct IngestResult {
    pub thread_id: String,
    pub message_id: String,
    pub created: bool,
}

static SOURCE_INGEST_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

#[tauri::command]
pub async fn list_sources(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<SourceDto>> {
    Ok(list_sources_inner(pool.inner().as_ref()).await?)
}

pub async fn list_sources_inner(pool: &SqlitePool) -> Result<Vec<SourceDto>, String> {
    let rows = sqlx::query_as::<_, SourceRow>(&format!(
        "{SOURCE_SELECT} WHERE a.kind <> 'email' AND a.is_active=1 ORDER BY a.created_at"
    ))
    .fetch_all(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(rows.into_iter().map(source_dto).collect())
}

async fn load_source(pool: &SqlitePool, id: &str) -> Result<SourceDto, String> {
    sqlx::query_as::<_, SourceRow>(&format!(
        "{SOURCE_SELECT} WHERE a.id = ? AND a.kind <> 'email' AND a.is_active=1"
    ))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| e.to_string())?
    .map(source_dto)
    .ok_or_else(|| "source not found".to_string())
}

const SOURCE_SELECT: &str = "SELECT a.id, a.display_name, a.email AS identity, a.kind, a.provider,
    a.color, a.config, a.feed_local_origin, a.last_sync_at, a.last_sync_error, a.last_sync_error_at,
    (SELECT COUNT(*) FROM threads t WHERE t.account_id = a.id
       AND t.workflow_state IN ('inbox', 'todo') AND t.unread_count > 0) AS unread_count,
    (SELECT COUNT(*) FROM threads t WHERE t.account_id = a.id) AS item_count
    FROM accounts a";

#[derive(FromRow)]
struct SourceRow {
    id: String,
    display_name: String,
    identity: String,
    kind: String,
    provider: String,
    color: Option<String>,
    config: String,
    feed_local_origin: Option<String>,
    last_sync_at: Option<String>,
    last_sync_error: Option<String>,
    last_sync_error_at: Option<String>,
    unread_count: i64,
    item_count: i64,
}

fn source_dto(row: SourceRow) -> SourceDto {
    // The column is ciphertext; the webview gets the settings, not the blob.
    let settings = crate::commands::accounts::decrypt_account_config(&row.id, &row.config)
        .map(|config| feed_settings(&config))
        .unwrap_or_else(|_| feed_settings("{}"));
    let allow_local_network = row
        .feed_local_origin
        .is_some_and(|origin| Some(origin) == feed_origin_of(&row.identity));
    SourceDto {
        allow_local_network,
        id: row.id,
        display_name: row.display_name,
        identity: row.identity,
        kind: row.kind,
        provider: row.provider,
        color: row.color,
        poll_minutes: settings.poll_minutes,
        notify: settings.notify,
        deliver_to_inbox: settings.deliver_to_inbox,
        paused: settings.paused,
        last_sync_at: row.last_sync_at,
        last_sync_error: row.last_sync_error,
        last_sync_error_at: row.last_sync_error_at,
        unread_count: row.unread_count,
        item_count: row.item_count,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FeedSettings {
    poll_minutes: i64,
    notify: bool,
    deliver_to_inbox: bool,
    paused: bool,
}

/// Reads a decrypted source config. A feed from before the Feeds view has no
/// `deliver_to_inbox` and keeps landing in the Inbox, as it always did.
fn feed_settings(config: &str) -> FeedSettings {
    let value = serde_json::from_str::<serde_json::Value>(config).unwrap_or_default();
    let flag = |name: &str, default: bool| {
        value
            .get(name)
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(default)
    };
    FeedSettings {
        poll_minutes: configured_poll_minutes(config),
        notify: flag("notify", false),
        deliver_to_inbox: flag("deliver_to_inbox", true),
        paused: flag("paused", false),
    }
}

/// Name of a feed's one synthetic folder. Not "Inbox": which list shows the
/// feed is decided by the folder type.
const FEED_FOLDER_NAME: &str = "Feed";

/// Stable id of the synthetic folder; the only row a delivery switch may touch.
fn feed_folder_id(account_id: &str) -> String {
    format!("fld-{account_id}")
}

/// Folder type of a feed's one synthetic folder. Only `inbox` shows up in the
/// Inbox list, so this is what "also deliver to the Inbox" switches.
fn feed_folder_type(deliver_to_inbox: bool) -> &'static str {
    if deliver_to_inbox {
        "inbox"
    } else {
        "feed"
    }
}

#[tauri::command]
pub async fn create_source(
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, AppState>,
    input: CreateSourceInput,
) -> CommandResult<SourceDto> {
    Ok(create_source_inner(pool.inner(), Some(state.events.as_ref()), input).await?)
}

/// Scheme and literal host of a feed URL. Names are checked again, after
/// resolution, whenever the feed is fetched.
pub(crate) fn validate_feed_url(url: &str, local_origin: Option<&str>) -> Result<(), String> {
    let url = reqwest::Url::parse(url).map_err(|_| FEED_TARGET_REJECTED.to_string())?;
    match public_http::check_feed_address(&url) {
        Err(PublicTargetError::LocalNetwork)
            if local_origin.is_some()
                && local_origin == public_http::feed_origin(&url).as_deref() =>
        {
            Ok(())
        }
        result => result.map_err(feed_target_error),
    }
}

/// Public or local-network address: what a settings import may bring.
pub(crate) fn is_importable_feed_url(url: &str) -> bool {
    validate_feed_url(url, feed_origin_of(url).as_deref()).is_ok()
}

fn feed_target_error(error: PublicTargetError) -> String {
    match error {
        PublicTargetError::Rejected => FEED_TARGET_REJECTED,
        PublicTargetError::LocalNetwork => FEED_LOCAL_NETWORK,
        PublicTargetError::LookupFailed => FEED_LOOKUP_FAILED,
    }
    .to_string()
}

fn feed_origin_of(url: &str) -> Option<String> {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| public_http::feed_origin(&url))
}

/// The permission a confirmation gives for `url`: none unless it names its origin.
fn confirmed_origin(url: &str, confirmed: Option<&str>) -> Option<String> {
    feed_origin_of(url).filter(|origin| Some(origin.as_str()) == confirmed)
}

pub async fn create_source_inner(
    pool: &SqlitePool,
    events: Option<&EventBus>,
    input: CreateSourceInput,
) -> Result<SourceDto, String> {
    let name = clean(&input.name, 160, "name")?;
    let identity = clean(&input.identity, 2048, "identity")?;
    if !matches!(input.kind.as_str(), "webhook" | "script" | "rss") {
        return Err("unsupported source kind".into());
    }
    let id = format!("src-{}", uuid::Uuid::new_v4());
    let folder_id = feed_folder_id(&id);
    let now = chrono::Utc::now().to_rfc3339();
    let mut config = input.config;
    if !config.is_object() {
        config = serde_json::json!({});
    }
    let local_origin = confirmed_origin(&identity, input.local_network_origin.as_deref())
        .filter(|_| input.kind == "rss");
    if input.kind == "rss" {
        validate_feed_url(&identity, local_origin.as_deref())?;
        // New feeds stay out of the Inbox unless asked.
        if let Some(object) = config.as_object_mut() {
            object
                .entry("deliver_to_inbox")
                .or_insert(serde_json::json!(false));
        }
    }
    let folder_type = if input.kind == "rss" {
        feed_folder_type(feed_settings(&config.to_string()).deliver_to_inbox)
    } else {
        "inbox"
    };
    let folder_name = FEED_FOLDER_NAME;
    let mut tx = pool.begin().await.map_err(|e| e.to_string())?;
    sqlx::query("INSERT INTO accounts (id,display_name,email,provider,kind,config,credentials_ref,sync_state,color,is_active,created_at,updated_at,feed_local_origin) VALUES (?,?,?,?,?,?,?,'{}',?,1,?,?,?)")
        .bind(&id).bind(&name).bind(&identity).bind(&input.kind).bind(&input.kind).bind(crate::commands::accounts::encrypt_account_config(&id, &config.to_string())?)
        .bind(format!("source://{id}")).bind(input.color.as_deref().unwrap_or("#4cd68a")).bind(&now).bind(&now).bind(local_origin)
        .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    sqlx::query("INSERT INTO folders (id,account_id,name,full_path,folder_type,remote_id,message_count,unread_count,sync_enabled,sort_order,created_at,updated_at) VALUES (?,?,?,?,?,?,0,0,1,0,?,?)")
        .bind(&folder_id).bind(&id).bind(folder_name).bind(folder_name).bind(folder_type).bind(&id).bind(&now).bind(&now)
        .execute(&mut *tx).await.map_err(|e| e.to_string())?;
    tx.commit().await.map_err(|e| e.to_string())?;
    // Sources keep their own status columns; `sync_failing_since` belongs to
    // mail accounts (see mailbox_sync) and stays untouched here.
    if input.kind == "rss" {
        if let Err(error) = poll_rss_with_events(pool, &id, true, events).await {
            record_poll_error(pool, &id, &error).await;
        }
    }
    load_source(pool, &id).await
}

#[tauri::command]
pub async fn delete_source(
    pool: tauri::State<'_, SqlitePool>,
    source_id: String,
) -> CommandResult<()> {
    sqlx::query("UPDATE accounts SET is_active=0,updated_at=? WHERE id=? AND kind<>'email'")
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(source_id)
        .execute(pool.inner())
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[tauri::command]
pub async fn import_opml(
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, AppState>,
    input: ImportOpmlInput,
) -> CommandResult<OpmlImportSummary> {
    if input.opml.len() > 2 * 1024 * 1024 {
        return Err("OPML exceeds 2 MiB".into());
    }
    let feeds = parse_opml(&input.opml);
    if feeds.is_empty() {
        return Err("OPML contains no feed outlines".into());
    }
    if feeds.len() > 500 {
        return Err("OPML contains more than 500 feeds".into());
    }
    let mut summary = OpmlImportSummary {
        created: 0,
        skipped: 0,
        errors: Vec::new(),
    };
    for (name, url) in feeds {
        let exists = sqlx::query_scalar::<_, i64>(
            "SELECT 1 FROM accounts WHERE kind='rss' AND is_active=1 AND LOWER(email)=LOWER(?)",
        )
        .bind(&url)
        .fetch_optional(pool.inner())
        .await
        .map_err(|error| error.to_string())?
        .is_some();
        if exists {
            summary.skipped += 1;
            continue;
        }
        let created = create_source_inner(
            pool.inner(),
            Some(state.events.as_ref()),
            CreateSourceInput {
                name: name.clone(),
                kind: "rss".into(),
                identity: url.clone(),
                color: None,
                config: serde_json::json!({
                    "poll_minutes": input.poll_minutes.clamp(5, 24 * 60),
                    "notify": input.notify,
                    "deliver_to_inbox": input.deliver_to_inbox,
                }),
                // A file is not the person confirming a local address.
                local_network_origin: None,
            },
        )
        .await;
        match created {
            Ok(_) => summary.created += 1,
            Err(error) => summary.errors.push(format!("{name}: {error}")),
        }
    }
    Ok(summary)
}

#[tauri::command]
pub async fn update_source(
    pool: tauri::State<'_, SqlitePool>,
    input: UpdateSourceInput,
) -> CommandResult<SourceDto> {
    Ok(update_source_inner(pool.inner(), input).await?)
}

pub async fn update_source_inner(
    pool: &SqlitePool,
    input: UpdateSourceInput,
) -> Result<SourceDto, String> {
    let name = input
        .name
        .as_deref()
        .map(|value| clean(value, 160, "name"))
        .transpose()?;
    let now = chrono::Utc::now().to_rfc3339();
    // Read, merge and write under one write lock: two edits of different
    // fields must not overwrite each other with a stale config.
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|e| e.to_string())?;
    let (kind, raw, identity): (String, String, String) = sqlx::query_as(
        "SELECT kind, config, email FROM accounts WHERE id = ? AND kind <> 'email' AND is_active = 1",
    )
    .bind(&input.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|_| "source not found".to_string())?;
    // A confirmation for an address the feed no longer has is not one.
    let grant = match input.allow_local_network {
        Some(true) if kind == "rss" => Some(Some(
            confirmed_origin(&identity, input.local_network_origin.as_deref())
                .ok_or_else(|| FEED_LOCAL_NETWORK.to_string())?,
        )),
        Some(false) => Some(None),
        _ => None,
    };
    let config = crate::commands::accounts::decrypt_account_config(&input.id, &raw)?;
    let mut value = serde_json::from_str::<serde_json::Value>(&config).unwrap_or_default();
    if !value.is_object() {
        value = serde_json::json!({});
    }
    let object = value.as_object_mut().expect("object");
    if let Some(minutes) = input.poll_minutes {
        object.insert(
            "poll_minutes".into(),
            serde_json::json!(minutes.clamp(5, 24 * 60)),
        );
    }
    if let Some(notify) = input.notify {
        object.insert("notify".into(), serde_json::json!(notify));
    }
    if let Some(paused) = input.paused {
        object.insert("paused".into(), serde_json::json!(paused));
    }
    if let Some(deliver) = input.deliver_to_inbox {
        object.insert("deliver_to_inbox".into(), serde_json::json!(deliver));
    }
    sqlx::query("UPDATE accounts SET config = ?, display_name = COALESCE(?, display_name), color = COALESCE(?, color), updated_at = ? WHERE id = ?")
        .bind(crate::commands::accounts::encrypt_account_config(&input.id, &value.to_string())?)
        .bind(name)
        .bind(input.color.as_deref())
        .bind(&now)
        .bind(&input.id)
        .execute(&mut *tx)
        .await
        .map_err(|e| e.to_string())?;
    if kind == "rss" {
        if let Some(origin) = grant {
            sqlx::query("UPDATE accounts SET feed_local_origin = ? WHERE id = ?")
                .bind(origin)
                .bind(&input.id)
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
        if let Some(deliver) = input.deliver_to_inbox {
            // Only the synthetic folder: a trashed or archived article lives in
            // its own folder of the same account and keeps its name.
            sqlx::query("UPDATE folders SET folder_type = ?, name = ?, full_path = ?, updated_at = ? WHERE id = ?")
                .bind(feed_folder_type(deliver))
                .bind(FEED_FOLDER_NAME)
                .bind(FEED_FOLDER_NAME)
                .bind(&now)
                .bind(feed_folder_id(&input.id))
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
            // The first-paint cache would keep showing the old Inbox.
            sqlx::query(
                "INSERT INTO app_settings(key, value, updated_at)
                 VALUES('thread_list_snapshot_epoch', '1', '')
                 ON CONFLICT(key) DO UPDATE SET value = CAST(value AS INTEGER) + 1",
            )
            .execute(&mut *tx)
            .await
            .map_err(|e| e.to_string())?;
            sqlx::query("DELETE FROM thread_list_snapshots")
                .execute(&mut *tx)
                .await
                .map_err(|e| e.to_string())?;
        }
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    load_source(pool, &input.id).await
}

/// Fetches an address and says what it is, so the form can show the feed it
/// would subscribe to. Nothing is stored.
#[tauri::command]
pub async fn preview_feed(
    url: String,
    local_network_origin: Option<String>,
) -> CommandResult<FeedPreview> {
    let url = url.trim();
    let origin = confirmed_origin(url, local_network_origin.as_deref());
    validate_feed_url(url, origin.as_deref())?;
    let guard = FeedGuard::new(origin);
    let guard = &guard;
    Ok(preview_with_guard(url, guard, &move |target| {
        guarded_feed_client(guard, target)
    })
    .await?)
}

async fn preview_with_guard<F, Fut>(
    url: &str,
    guard: &FeedGuard,
    client_for: &F,
) -> Result<FeedPreview, String>
where
    F: Fn(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Client, String>>,
{
    let mut preview = preview_feed_with(url, client_for).await?;
    // The saved address is `feed_url`. It needs the permission if reading it
    // did, even when a redirect then led to a public server.
    preview.local_network_origin =
        confirmed_origin(&preview.feed_url, feed_origin_of(url).as_deref())
            .filter(|_| guard.used_local());
    Ok(preview)
}

async fn preview_feed_with<F, Fut>(url: &str, client_for: &F) -> Result<FeedPreview, String>
where
    F: Fn(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Client, String>>,
{
    let mut feed_url = url.to_string();
    let mut document = fetch_feed_document_with(url, None, None, FEED_DEADLINE, client_for)
        .await?
        .ok_or_else(|| FEED_NOT_A_FEED.to_string())?;
    let mut entries = parse_feed(&document.body);
    if entries.is_empty() && !is_feed_document(&document.body) {
        let discovered = discover_feed_url(document.url.as_str(), &document.body)
            .ok_or_else(|| FEED_NOT_A_FEED.to_string())?;
        document = fetch_feed_document_with(&discovered, None, None, FEED_DEADLINE, client_for)
            .await?
            .ok_or_else(|| FEED_NOT_A_FEED.to_string())?;
        entries = parse_feed(&document.body);
        if entries.is_empty() && !is_feed_document(&document.body) {
            return Err(FEED_NOT_A_FEED.into());
        }
        feed_url = discovered;
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry_timestamp(entry)));
    Ok(FeedPreview {
        local_network_origin: None,
        feed_url,
        title: feed_title(&document.body),
        items: entries
            .into_iter()
            .take(5)
            .map(|entry| FeedPreviewItem {
                title: entry.title,
                url: entry.url,
                published: entry.timestamp,
            })
            .collect(),
    })
}

/// Whether the document's root element is RSS, Atom or RDF, whatever its entry
/// count: a feed that has not published yet is still a feed. Comments and
/// markup further down never count.
fn is_feed_document(xml: &str) -> bool {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element)) => {
                let name = element.local_name().into_inner();
                return ["rss", "feed", "rdf"]
                    .iter()
                    .any(|root| name.eq_ignore_ascii_case(root));
            }
            Ok(Event::Eof) | Err(_) => return false,
            Ok(_) => {}
        }
    }
}

/// The feed's own title: the first `<title>` before the first item.
fn feed_title(xml: &str) -> Option<String> {
    let head_end = ["<item", "<entry"]
        .iter()
        .filter_map(|tag| xml.find(tag))
        .min()
        .unwrap_or(xml.len());
    let title = xml_value(&xml[..head_end], "title")?;
    let title = normalize_text(&crate::utils::mime::decode_html_entities(&strip_tags(
        &title,
    )));
    (!title.is_empty()).then_some(title)
}

#[tauri::command]
pub async fn export_opml(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    pool: tauri::State<'_, crate::db::ReadPool>,
    path: String,
) -> CommandResult<usize> {
    let destination = state.write_grants.take_export(&app, &path)?;
    let feeds = list_sources_inner(pool.inner().as_ref()).await?;
    let opml = build_opml(&feeds);
    tokio::fs::write(destination.path(), opml)
        .await
        .map_err(|error| format!("write {path}: {error}"))?;
    destination.publish(&app).await?;
    Ok(feeds.iter().filter(|feed| feed.kind == "rss").count())
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn build_opml(feeds: &[SourceDto]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<opml version=\"2.0\">\n  <head><title>Satchel feeds</title></head>\n  <body>\n",
    );
    for feed in feeds.iter().filter(|feed| feed.kind == "rss") {
        let name = xml_escape(&feed.display_name);
        out.push_str(&format!(
            "    <outline type=\"rss\" text=\"{name}\" title=\"{name}\" xmlUrl=\"{}\"/>\n",
            xml_escape(&feed.identity)
        ));
    }
    out.push_str("  </body>\n</opml>\n");
    out
}

pub async fn publish_source_event(
    pool: &SqlitePool,
    events: &EventBus,
    source_id: &str,
    item: &IngestItem,
    result: &IngestResult,
) {
    if !result.created {
        return;
    }
    // The article is committed: the list and webhook subscribers hear of it
    // before the notification lookup, which can fail, and independent of the
    // notification preference.
    events.publish(AppEvent::ThreadsUpdated(vec![result.thread_id.clone()]));
    let source = sqlx::query_as::<_, (String, String, String)>(
        "SELECT kind,display_name,config FROM accounts WHERE id=? AND is_active=1",
    )
    .bind(source_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some((kind, display_name, config)) = source else {
        return;
    };
    // Webhooks and plugins hear every article. The feed's own toggle and the
    // global preferences only decide whether a banner is wanted.
    let wanted = crate::commands::accounts::decrypt_account_config(source_id, &config)
        .is_ok_and(|config| source_should_notify(&kind, &config, item.level.as_deref()));
    let (sound, declined) = if wanted {
        crate::commands::notifications::banner_verdict(
            pool,
            source_id,
            &format!("{kind}:{source_id}"),
        )
        .await
    } else {
        (
            false,
            Some(crate::commands::notifications::reason_note(
                crate::commands::notifications::reason::SETTING_DISABLED,
                "source.notify",
            )),
        )
    };
    events.publish(AppEvent::NewMail {
        event_id: result.message_id.clone(),
        account_id: source_id.to_string(),
        from_name: item.author.clone().or(Some(display_name)),
        from_address: format!("{kind}:{source_id}"),
        subject: item.title.clone(),
        preview: snippet_of(item.body.as_deref().unwrap_or_default()),
        thread_id: result.thread_id.clone(),
        sound,
        declined,
    });
}

/// Length of the list snippet and of the preview sent to notifications and
/// webhooks, the same order as a mail preview. The reader has the full body.
const SNIPPET_CHARS: usize = 200;

fn snippet_of(body: &str) -> String {
    let flat = body.split_whitespace().collect::<Vec<_>>().join(" ");
    match flat.char_indices().nth(SNIPPET_CHARS) {
        Some((end, _)) => format!("{}…", flat[..end].trim_end()),
        None => flat,
    }
}

fn source_should_notify(kind: &str, config: &str, level: Option<&str>) -> bool {
    let configured = serde_json::from_str::<serde_json::Value>(config)
        .ok()
        .and_then(|value| value.get("notify").and_then(serde_json::Value::as_bool));
    configured.unwrap_or(match kind {
        "webhook" => true,
        "script" => matches!(level, Some("warn" | "error")),
        _ => false,
    })
}

pub async fn ingest_source_inner(
    pool: &SqlitePool,
    source_id: &str,
    item: IngestItem,
) -> Result<IngestResult, String> {
    ingest_source_checked(pool, source_id, item)
        .await
        .map_err(|error| match error {
            IngestError::Invalid(message) | IngestError::Storage(message) => message,
        })
}

/// Why an item was not stored. A bad item will never get better; a storage
/// failure is worth another poll.
#[derive(Debug)]
enum IngestError {
    Invalid(String),
    Storage(String),
}

impl From<String> for IngestError {
    fn from(message: String) -> Self {
        Self::Invalid(message)
    }
}

async fn ingest_source_checked(
    pool: &SqlitePool,
    source_id: &str,
    item: IngestItem,
) -> Result<IngestResult, IngestError> {
    let payload_size = serde_json::to_vec(&item)
        .map_err(|e| IngestError::Storage(e.to_string()))?
        .len();
    if payload_size > 256 * 1024 {
        return Err("payload exceeds 256 KiB".to_string().into());
    }
    // Only a missing row is a permanent answer; a busy or broken database is
    // worth another poll.
    let (kind, name): (String, String) = sqlx::query_as(
        "SELECT kind,display_name FROM accounts WHERE id=? AND kind<>'email' AND is_active=1",
    )
    .bind(source_id)
    .fetch_one(pool)
    .await
    .map_err(|error| match error {
        sqlx::Error::RowNotFound => IngestError::Invalid("source not found".to_string()),
        other => IngestError::Storage(other.to_string()),
    })?;
    // An untitled article is shown with a translated placeholder by the list.
    let title = if kind == "rss" && item.title.trim().is_empty() {
        String::new()
    } else {
        clean(&item.title, 500, "title")?
    };
    let _ingest_guard = SOURCE_INGEST_LOCK
        .get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await;
    let external = item
        .external_id
        .as_deref()
        .map(|value| clean(value, 500, "external_id"))
        .transpose()?
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    if let Some((mid, tid)) = sqlx::query_as::<_, (String, String)>(
        "SELECT id,thread_id FROM messages WHERE account_id=? AND remote_id=? LIMIT 1",
    )
    .bind(source_id)
    .bind(&external)
    .fetch_optional(pool)
    .await
    .map_err(|e| IngestError::Storage(e.to_string()))?
    {
        return Ok(IngestResult {
            thread_id: tid,
            message_id: mid,
            created: false,
        });
    }
    let thread_key = item
        .thread_key
        .as_deref()
        .map(|value| clean(value, 500, "thread_key"))
        .transpose()?
        .unwrap_or_else(|| external.clone());
    let thread_id = format!("th-{}-{}", slug(source_id), stable_key(&thread_key));
    let message_id = format!("m-{}-{}", slug(source_id), stable_key(&external));
    let now = match item.timestamp.as_deref() {
        Some(value) => chrono::DateTime::parse_from_rfc3339(value)
            .map_err(|_| "timestamp must be RFC3339".to_string())?
            .to_rfc3339(),
        None => chrono::Utc::now().to_rfc3339(),
    };
    let level = item.level.as_deref().unwrap_or("info");
    if !matches!(level, "info" | "warn" | "error") {
        return Err("level must be info, warn or error".to_string().into());
    }
    let priority = match level {
        "error" => 3,
        "warn" => 2,
        _ => 1,
    };
    let body = item.body.unwrap_or_default();
    let author = item
        .author
        .as_deref()
        .map(|value| clean(value, 320, "author"))
        .transpose()?
        .unwrap_or_else(|| name.clone());
    if let Some(url) = item.url.as_deref() {
        let parsed = reqwest::Url::parse(url).map_err(|_| "invalid item url".to_string())?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("item url must use http or https".to_string().into());
        }
    }
    let sanitized_html =
        crate::email::sanitizer::sanitize_optional_email_html(item.body_html.clone())
            .await
            .map_err(|error| IngestError::Storage(error.to_string()))?;
    let payload = serde_json::json!({"kind":kind,"level":level,"url":item.url,"data":item.data});
    let snippet = snippet_of(&body);
    let folder_id = feed_folder_id(source_id);
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| IngestError::Storage(e.to_string()))?;
    sqlx::query("INSERT INTO threads (id,account_id,subject,last_message_date,message_count,unread_count,has_attachments,participants,snippet,workflow_state,workflow_changed_at,priority,board_column,category,created_at,updated_at) VALUES (?,?,?,?,1,1,0,?,?,'inbox',?,?,'inbox','updates',?,?) ON CONFLICT(id) DO UPDATE SET subject=excluded.subject,last_message_date=excluded.last_message_date,message_count=threads.message_count+1,unread_count=threads.unread_count+1,snippet=excluded.snippet,priority=MAX(threads.priority,excluded.priority),updated_at=excluded.updated_at")
        .bind(&thread_id).bind(source_id).bind(&title).bind(&now).bind(serde_json::json!([author]).to_string()).bind(&snippet).bind(&now).bind(priority).bind(&now).bind(&now)
        .execute(&mut *tx).await.map_err(|e| IngestError::Storage(e.to_string()))?;
    sqlx::query("INSERT INTO messages (id,account_id,folder_id,thread_id,message_id_header,from_address,from_name,to_addresses,cc_addresses,subject,date,body_text,body_html,original_body_html,snippet,is_read,is_sent,has_attachments,remote_id,source_payload,created_at,updated_at) VALUES (?,?,?,?,?,?,?,'[]','[]',?,?,?,?,?,?,0,0,0,?,?,?,?)")
        .bind(&message_id).bind(source_id).bind(folder_id).bind(&thread_id).bind(format!("<{message_id}@satchel.source>")).bind(format!("{kind}:{source_id}")).bind(&author).bind(&title).bind(&now).bind(&body).bind(sanitized_html).bind(item.body_html).bind(&snippet).bind(&external).bind(payload.to_string()).bind(&now).bind(&now)
        .execute(&mut *tx).await.map_err(|e| IngestError::Storage(e.to_string()))?;
    tx.commit()
        .await
        .map_err(|e| IngestError::Storage(e.to_string()))?;
    let _ = crate::commands::rules::run_rules_for_thread_inner(pool, &thread_id).await;
    Ok(IngestResult {
        thread_id,
        message_id,
        created: true,
    })
}

#[tauri::command]
pub async fn poll_source(
    pool: tauri::State<'_, SqlitePool>,
    state: tauri::State<'_, AppState>,
    source_id: String,
) -> CommandResult<usize> {
    Ok(poll_source_inner(pool.inner(), &source_id, Some(state.events.as_ref())).await?)
}

/// A manual poll leaves the same trace on failure as a scheduled one.
pub async fn poll_source_inner(
    pool: &SqlitePool,
    source_id: &str,
    events: Option<&EventBus>,
) -> Result<usize, String> {
    match poll_rss_with_events(pool, source_id, false, events).await {
        Ok(created) => Ok(created),
        Err(error) => {
            record_poll_error(pool, source_id, &error).await;
            Err(error)
        }
    }
}

async fn record_poll_error(pool: &SqlitePool, source_id: &str, error: &str) {
    let at = chrono::Utc::now().to_rfc3339();
    let _ = sqlx::query("UPDATE accounts SET sync_status='error',last_sync_error=?,last_sync_error_at=?,updated_at=? WHERE id=?")
        .bind(error)
        .bind(&at)
        .bind(&at)
        .bind(source_id)
        .execute(pool)
        .await;
}
pub fn spawn_rss_worker(pool: SqlitePool, events: std::sync::Arc<EventBus>) {
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            let sources = sqlx::query_as::<_, (String, String, Option<String>, Option<String>)>(
                "SELECT id,config,last_sync_at,last_sync_error_at FROM accounts WHERE kind='rss' AND is_active=1",
            )
            .fetch_all(&pool)
            .await
            .unwrap_or_default();
            let now = chrono::Utc::now();
            for (id, config, last_sync_at, last_error_at) in sources {
                // The column is ciphertext; reading the interval off it
                // silently pinned every feed to the 30 minute default.
                let Ok(config) = crate::commands::accounts::decrypt_account_config(&id, &config)
                else {
                    continue;
                };
                if feed_settings(&config).paused {
                    continue;
                }
                if !feed_poll_due(
                    &config,
                    last_sync_at.as_deref(),
                    last_error_at.as_deref(),
                    now,
                ) {
                    continue;
                }
                if let Err(error) =
                    poll_rss_with_events(&pool, &id, false, Some(events.as_ref())).await
                {
                    record_poll_error(&pool, &id, &error).await;
                    tracing::warn!(source_id = id, "rss poll failed: {error}")
                }
            }
        }
    });
}

fn configured_poll_minutes(config: &str) -> i64 {
    serde_json::from_str::<serde_json::Value>(config)
        .ok()
        .and_then(|value| {
            value
                .get("poll_minutes")
                .and_then(serde_json::Value::as_i64)
        })
        .unwrap_or(30)
        .clamp(5, 24 * 60)
}

fn feed_poll_is_initial(state: &serde_json::Value, requested_initial: bool) -> bool {
    requested_initial || (state.get("rss_initialized").is_none() && state.get("rss_seen").is_none())
}

fn feed_poll_due(
    config: &str,
    last_sync_at: Option<&str>,
    last_error_at: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let last_attempt = [last_sync_at, last_error_at]
        .into_iter()
        .flatten()
        .filter_map(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&chrono::Utc))
        .max();
    last_attempt.is_none_or(|last| {
        now.signed_duration_since(last)
            >= chrono::Duration::minutes(configured_poll_minutes(config))
    })
}

pub async fn poll_rss_inner(
    pool: &SqlitePool,
    source_id: &str,
    initial: bool,
) -> Result<usize, String> {
    poll_rss_with_events(pool, source_id, initial, None).await
}

async fn poll_rss_with_events(
    pool: &SqlitePool,
    source_id: &str,
    initial: bool,
    events: Option<&EventBus>,
) -> Result<usize, String> {
    let feed = load_feed_row(pool, source_id).await?;
    let guard = FeedGuard::new(feed.local_origin.clone());
    let guard = &guard;
    poll_rss_core(pool, source_id, feed, initial, events, &move |target| {
        guarded_feed_client(guard, target)
    })
    .await
}

/// What a poll acts on, from one read: an import may replace the address and
/// the permission at any time, and one must never be paired with a stale other.
#[derive(FromRow)]
struct FeedRow {
    email: String,
    sync_state: Option<String>,
    local_origin: Option<String>,
}

async fn load_feed_row(pool: &SqlitePool, source_id: &str) -> Result<FeedRow, String> {
    sqlx::query_as(
        "SELECT email,sync_state,feed_local_origin AS local_origin
         FROM accounts WHERE id=? AND kind='rss' AND is_active=1",
    )
    .bind(source_id)
    .fetch_one(pool)
    .await
    .map_err(|error| match error {
        sqlx::Error::RowNotFound => "rss source not found".to_string(),
        other => {
            tracing::warn!(source_id, "could not read the feed source: {other}");
            FEED_STORAGE_FAILED.to_string()
        }
    })
}

/// Polls with a caller-supplied client per hop: the seam tests use to reach a
/// local server. Production always goes through [`guarded_feed_client`].
#[doc(hidden)]
pub async fn poll_rss_with_client<F, Fut>(
    pool: &SqlitePool,
    source_id: &str,
    initial: bool,
    client_for: &F,
) -> Result<usize, String>
where
    F: Fn(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Client, String>>,
{
    let feed = load_feed_row(pool, source_id).await?;
    poll_rss_core(pool, source_id, feed, initial, None, client_for).await
}

/// [`poll_rss_with_client`] with the event bus a real poll publishes to.
#[doc(hidden)]
pub async fn poll_rss_with_client_and_events<F, Fut>(
    pool: &SqlitePool,
    source_id: &str,
    initial: bool,
    events: &EventBus,
    client_for: &F,
) -> Result<usize, String>
where
    F: Fn(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Client, String>>,
{
    let feed = load_feed_row(pool, source_id).await?;
    poll_rss_core(pool, source_id, feed, initial, Some(events), client_for).await
}

async fn poll_rss_core<F, Fut>(
    pool: &SqlitePool,
    source_id: &str,
    feed: FeedRow,
    initial: bool,
    events: Option<&EventBus>,
    client_for: &F,
) -> Result<usize, String>
where
    F: Fn(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Client, String>>,
{
    let FeedRow {
        email: url,
        sync_state: state,
        ..
    } = feed;
    let mut state_value = state
        .as_deref()
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    let initial = feed_poll_is_initial(&state_value, initial);
    let current_etag = state_value
        .get("rss_etag")
        .and_then(serde_json::Value::as_str);
    let current_modified = state_value
        .get("rss_last_modified")
        .and_then(serde_json::Value::as_str);
    let Some(mut document) = fetch_feed_document_with(
        &url,
        current_etag,
        current_modified,
        FEED_DEADLINE,
        client_for,
    )
    .await?
    else {
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query("UPDATE accounts SET sync_status='idle',last_sync_error=NULL,last_sync_error_at=NULL,last_sync_at=?,updated_at=? WHERE id=?")
            .bind(&now)
            .bind(&now)
            .bind(source_id)
            .execute(pool)
            .await
            .map_err(|error| error.to_string())?;
        return Ok(0);
    };
    let mut effective_url = url.clone();
    let mut entries = parse_feed(&document.body);
    if entries.is_empty() && !is_feed_document(&document.body) {
        let discovered = discover_feed_url(document.url.as_str(), &document.body)
            .ok_or_else(|| FEED_NOT_A_FEED.to_string())?;
        document = fetch_feed_document_with(&discovered, None, None, FEED_DEADLINE, client_for)
            .await?
            .ok_or_else(|| FEED_NOT_A_FEED.to_string())?;
        entries = parse_feed(&document.body);
        if entries.is_empty() && !is_feed_document(&document.body) {
            return Err(FEED_NOT_A_FEED.into());
        }
        effective_url = discovered;
        // A permission for another origin does not move with the address, and
        // an address changed during the fetch is not overwritten.
        sqlx::query("UPDATE accounts SET email=?,feed_local_origin=CASE WHEN feed_local_origin=? THEN feed_local_origin END,updated_at=? WHERE id=? AND email=?")
            .bind(&effective_url)
            .bind(feed_origin_of(&effective_url))
            .bind(chrono::Utc::now().to_rfc3339())
            .bind(source_id)
            .bind(&url)
            .execute(pool)
            .await
            .map_err(|error| error.to_string())?;
    }
    entries.sort_by_key(|entry| std::cmp::Reverse(entry_timestamp(entry)));
    let mut seen = state_value
        .get("rss_seen")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect::<Vec<_>>();
    let watermark = state_value
        .get("rss_watermark")
        .and_then(serde_json::Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&chrono::Utc));
    let mut created = 0;
    let candidates = feed_candidates(&entries, &seen, initial, watermark);
    for item in candidates.into_iter().rev() {
        // One malformed entry must not stop the ones behind it, or the feed
        // would fail the same way on every poll.
        let result = match ingest_source_checked(pool, source_id, item.clone()).await {
            Ok(result) => result,
            Err(IngestError::Invalid(error)) => {
                tracing::warn!(source_id, "skipping a feed item: {error}");
                continue;
            }
            // Keep the checkpoint (seen ids, watermark, validators): the next
            // poll fetches the document again and retries this item.
            Err(IngestError::Storage(error)) => {
                tracing::warn!(source_id, "could not store a feed item: {error}");
                return Err(FEED_STORAGE_FAILED.into());
            }
        };
        if result.created {
            created += 1
        }
        if let Some(events) = events {
            publish_source_event(pool, events, source_id, item, &result).await;
        }
    }
    for item in &entries {
        if let Some(id) = &item.external_id {
            if !seen.contains(id) {
                seen.push(id.clone())
            }
        }
    }
    if seen.len() > 500 {
        seen = seen.split_off(seen.len() - 500)
    }
    state_value["rss_seen"] = serde_json::json!(seen);
    state_value["rss_initialized"] = serde_json::json!(true);
    if let Some(latest) = entries.iter().filter_map(entry_timestamp).max() {
        let watermark = match watermark {
            Some(current) => current.max(latest),
            None => latest,
        };
        state_value["rss_watermark"] = serde_json::json!(watermark.to_rfc3339());
    }
    if let Some(etag) = document.etag {
        state_value["rss_etag"] = serde_json::json!(etag);
    }
    if let Some(last_modified) = document.last_modified {
        state_value["rss_last_modified"] = serde_json::json!(last_modified);
    }
    state_value["rss_url"] = serde_json::json!(effective_url);
    sqlx::query("UPDATE accounts SET sync_state=?,sync_status='idle',last_sync_error=NULL,last_sync_error_at=NULL,last_sync_at=?,updated_at=? WHERE id=?")
        .bind(state_value.to_string())
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(chrono::Utc::now().to_rfc3339())
        .bind(source_id)
        .execute(pool)
        .await
        .map_err(|e| e.to_string())?;
    Ok(created)
}

struct FeedDocument {
    /// Where it was served from, after redirects: what relative links mean.
    url: reqwest::Url,
    body: String,
    etag: Option<String>,
    last_modified: Option<String>,
}

const FEED_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const FEED_MAX_REDIRECTS: usize = 5;
/// For the whole fetch, redirects and body included; the worker polls feeds one by one.
const FEED_DEADLINE: std::time::Duration = std::time::Duration::from_secs(45);

const FEED_TARGET_REJECTED: &str = "backend.errors.feedTargetRejected";
const FEED_LOCAL_NETWORK: &str = "backend.errors.feedLocalNetworkRequired";
const FEED_LOOKUP_FAILED: &str = "backend.errors.feedLookupFailed";
const FEED_REDIRECT_REJECTED: &str = "backend.errors.feedRedirectRejected";
const FEED_TIMED_OUT: &str = "backend.errors.feedTimedOut";
const FEED_NOT_A_FEED: &str = "backend.errors.feedNotAFeed";
const FEED_FETCH_FAILED: &str = "backend.errors.feedFetchFailed";
const FEED_STORAGE_FAILED: &str = "backend.errors.feedStorageFailed";
const FEED_TOO_LARGE: &str = "backend.errors.feedTooLarge";

async fn guarded_feed_client(
    guard: &FeedGuard,
    target: reqwest::Url,
) -> Result<reqwest::Client, String> {
    guard
        .client(&target, FEED_TIMEOUT)
        .await
        .map_err(feed_target_error)
}

/// Fetches a feed, following redirects by hand: `client_for` yields a client
/// for each hop and is where a target gets checked and pinned.
async fn fetch_feed_document_with<F, Fut>(
    url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    deadline: std::time::Duration,
    client_for: &F,
) -> Result<Option<FeedDocument>, String>
where
    F: Fn(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Client, String>>,
{
    tokio::time::timeout(deadline, fetch_hops(url, etag, last_modified, client_for))
        .await
        .map_err(|_| FEED_TIMED_OUT.to_string())?
}

async fn fetch_hops<F, Fut>(
    url: &str,
    etag: Option<&str>,
    last_modified: Option<&str>,
    client_for: &F,
) -> Result<Option<FeedDocument>, String>
where
    F: Fn(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<reqwest::Client, String>>,
{
    let mut target = reqwest::Url::parse(url).map_err(|_| FEED_TARGET_REJECTED.to_string())?;
    let mut hops = 0;
    let response = loop {
        let client = client_for(target.clone()).await?;
        let mut request = client
            .get(target.clone())
            .header(reqwest::header::USER_AGENT, "Satchel/0.1 feed reader");
        if let Some(etag) = etag {
            request = request.header(reqwest::header::IF_NONE_MATCH, etag);
        }
        if let Some(modified) = last_modified {
            request = request.header(reqwest::header::IF_MODIFIED_SINCE, modified);
        }
        let response = request.send().await.map_err(|error| {
            tracing::debug!("feed request failed: {error}");
            FEED_FETCH_FAILED.to_string()
        })?;
        if !response.status().is_redirection()
            || response.status() == reqwest::StatusCode::NOT_MODIFIED
        {
            break response;
        }
        hops += 1;
        let next = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| target.join(location).ok())
            .filter(|next| hops <= FEED_MAX_REDIRECTS && matches!(next.scheme(), "http" | "https"));
        target = next.ok_or_else(|| FEED_REDIRECT_REJECTED.to_string())?;
    };
    if response.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    let status = response.status();
    if !status.is_success() {
        return Err(
            crate::commands::error::CommandError::new("backend.errors.feedHttpStatus")
                .with_param("status", status.as_u16())
                .encoded(),
        );
    }
    let mut response = response;
    let etag = response
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string);
    let last_modified = response
        .headers()
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|value| value.to_str().ok())
        .map(ToString::to_string);
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        tracing::debug!("feed body failed: {error}");
        FEED_FETCH_FAILED.to_string()
    })? {
        if body.len() + chunk.len() > 2 * 1024 * 1024 {
            return Err(FEED_TOO_LARGE.into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(FeedDocument {
        url: target,
        // Feeds in other encodings still read well enough; refusing them would not.
        body: String::from_utf8_lossy(&body).into_owned(),
        etag,
        last_modified,
    }))
}

fn discover_feed_url(base_url: &str, html: &str) -> Option<String> {
    let base = reqwest::Url::parse(base_url).ok()?;
    let lower = html.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(relative_start) = lower[offset..].find("<link") {
        let start = offset + relative_start;
        let end = html[start..].find('>')? + start + 1;
        let tag = &html[start..end];
        let rel = markup_attr(tag, "rel").unwrap_or_default();
        let content_type = markup_attr(tag, "type").unwrap_or_default();
        let href = markup_attr(tag, "href");
        let alternate = rel
            .split_whitespace()
            .any(|value| value.eq_ignore_ascii_case("alternate"));
        let feed_type = matches!(
            content_type.to_ascii_lowercase().as_str(),
            "application/rss+xml" | "application/atom+xml" | "application/feed+json"
        );
        if alternate && feed_type {
            let resolved = base.join(&href?).ok()?;
            if matches!(resolved.scheme(), "http" | "https") {
                return Some(resolved.to_string());
            }
        }
        offset = end;
    }
    None
}

fn markup_attr(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let lower = tag.to_ascii_lowercase();
    let name = name.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(position) = lower[offset..].find(&name) {
        let start = offset + position;
        let before_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let mut cursor = start + name.len();
        while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor += 1;
        }
        if !before_ok || bytes.get(cursor) != Some(&b'=') {
            offset = start + name.len();
            continue;
        }
        cursor += 1;
        while bytes.get(cursor).is_some_and(u8::is_ascii_whitespace) {
            cursor += 1;
        }
        let quote = *bytes.get(cursor)?;
        if quote != b'\'' && quote != b'"' {
            return None;
        }
        cursor += 1;
        let end = tag[cursor..].find(char::from(quote))? + cursor;
        return Some(tag[cursor..end].to_string());
    }
    None
}

/// Feeds of an OPML document as (name, url). A real XML reader decodes the
/// predefined entities and numeric references; a DTD is refused outright, so
/// there is nothing to expand.
fn parse_opml(opml: &str) -> Vec<(String, String)> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_str(opml);
    let mut feeds: Vec<(String, String)> = Vec::new();
    loop {
        let event = match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::DocType(_)) => return Vec::new(),
            Ok(event) => event,
        };
        let (Event::Start(tag) | Event::Empty(tag)) = event else {
            continue;
        };
        if !tag.local_name().as_ref().eq_ignore_ascii_case("outline") {
            continue;
        }
        let (mut url, mut title, mut text) = (None, None, None);
        for attribute in tag.attributes().flatten() {
            let Ok(value) = attribute.normalized_value(quick_xml::XmlVersion::Implicit1_0) else {
                continue;
            };
            let key = attribute.key.as_ref();
            if key.eq_ignore_ascii_case("xmlurl") {
                url = Some(value.trim().to_string());
            } else if key.eq_ignore_ascii_case("title") {
                title = Some(value.into_owned());
            } else if key.eq_ignore_ascii_case("text") {
                text = Some(value.into_owned());
            }
        }
        let Some(url) = url else { continue };
        if !reqwest::Url::parse(&url).is_ok_and(|value| matches!(value.scheme(), "http" | "https"))
        {
            continue;
        }
        let name = title
            .filter(|value| !value.trim().is_empty())
            .or(text.filter(|value| !value.trim().is_empty()))
            .unwrap_or_else(|| url.clone());
        if !feeds.iter().any(|(_, existing)| existing == &url) {
            feeds.push((name, url));
        }
    }
    feeds
}

fn feed_candidates<'a>(
    entries: &'a [IngestItem],
    seen: &[String],
    initial: bool,
    watermark: Option<chrono::DateTime<chrono::Utc>>,
) -> Vec<&'a IngestItem> {
    if initial {
        let newest_dated = entries
            .iter()
            .filter(|entry| entry_timestamp(entry).is_some())
            .max_by_key(|entry| entry_timestamp(entry))
            .or_else(|| entries.first());
        newest_dated.into_iter().collect()
    } else {
        entries
            .iter()
            .filter(|entry| !seen.contains(&entry.external_id.clone().unwrap_or_default()))
            .filter(|entry| {
                watermark.is_none_or(|watermark| {
                    entry_timestamp(entry).is_none_or(|timestamp| timestamp >= watermark)
                })
            })
            .collect()
    }
}

fn entry_timestamp(item: &IngestItem) -> Option<chrono::DateTime<chrono::Utc>> {
    item.timestamp
        .as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&chrono::Utc))
}
fn parse_feed(xml: &str) -> Vec<IngestItem> {
    let tag = if xml.contains("<entry") {
        "entry"
    } else {
        "item"
    };
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(&format!("<{tag}")) {
        rest = &rest[start..];
        let Some(open) = rest.find('>') else { break };
        let Some(end) = rest.find(&format!("</{tag}>")) else {
            break;
        };
        let block = &rest[open + 1..end];
        let title = xml_value(block, "title").unwrap_or_default();
        let link = xml_value(block, "link").or_else(|| xml_attr(block, "link", "href"));
        let id = xml_value(block, "guid")
            .or_else(|| xml_value(block, "id"))
            .or_else(|| link.clone())
            .unwrap_or_else(|| {
                satchel_core::utils::hex::lower_hex(&Sha256::digest(block.as_bytes()))
            });
        // `content:encoded` is the full article; `description` is often a teaser.
        let body = xml_value_raw(block, "content:encoded")
            .or_else(|| xml_value_raw(block, "description"))
            .or_else(|| xml_value_raw(block, "summary"))
            .or_else(|| xml_value_raw(block, "content"))
            .map(|(value, cdata)| feed_html(&value, cdata));
        let timestamp = xml_value(block, "pubDate")
            .and_then(|d| {
                chrono::DateTime::parse_from_rfc2822(&d)
                    .ok()
                    .map(|v| v.to_rfc3339())
            })
            .or_else(|| {
                xml_value(block, "updated").and_then(|value| {
                    chrono::DateTime::parse_from_rfc3339(&value)
                        .ok()
                        .map(|timestamp| timestamp.to_rfc3339())
                })
            });
        out.push(IngestItem {
            external_id: Some(id),
            thread_key: None,
            title: normalize_text(&crate::utils::mime::decode_html_entities(&strip_tags(
                &title,
            ))),
            author: xml_value(block, "author")
                .or_else(|| xml_value(block, "dc:creator"))
                .map(|author| {
                    normalize_text(&crate::utils::mime::decode_html_entities(&strip_tags(
                        &author,
                    )))
                })
                .filter(|author| !author.is_empty()),
            body: body.as_deref().map(|html| {
                crate::utils::mime::decode_html_entities(&strip_tags(html))
                    .trim()
                    .to_string()
            }),
            body_html: body,
            timestamp,
            level: Some("info".into()),
            url: link,
            data: None,
        });
        rest = &rest[end + tag.len() + 3..];
    }
    out
}
fn xml_value(block: &str, tag: &str) -> Option<String> {
    let start = block.find(&format!("<{tag}"))?;
    let tail = &block[start..];
    let open = tail.find('>')?;
    let end = tail.find(&format!("</{tag}>"))?;
    Some(
        tail[open + 1..end]
            .trim()
            .trim_start_matches("<![CDATA[")
            .trim_end_matches("]]>")
            .to_string(),
    )
}
/// Like [`xml_value`], and whether the value came wrapped in CDATA.
fn xml_value_raw(block: &str, tag: &str) -> Option<(String, bool)> {
    let start = block.find(&format!("<{tag}"))?;
    let tail = &block[start..];
    let open = tail.find('>')?;
    let end = tail.find(&format!("</{tag}>"))?;
    let inner = tail[open + 1..end].trim();
    Some(match inner.strip_prefix("<![CDATA[") {
        Some(rest) => (rest.trim_end_matches("]]>").to_string(), true),
        None => (inner.to_string(), false),
    })
}

/// A feed's markup as HTML. Outside CDATA the markup is entity-escaped
/// (`&lt;p&gt;`); left as it is, readers show the tags as text.
fn feed_html(value: &str, cdata: bool) -> String {
    if cdata || value.contains('<') {
        value.to_string()
    } else {
        crate::utils::mime::decode_html_entities(value)
    }
}

/// One line: titles and names run across lines in the wild, and the item
/// validator refuses control characters.
fn normalize_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn xml_attr(block: &str, tag: &str, attr: &str) -> Option<String> {
    let start = block.find(&format!("<{tag}"))?;
    let tail = &block[start..block[start..].find('>')? + start];
    let key = format!("{attr}=\"");
    let p = tail.find(&key)? + key.len();
    Some(tail[p..].split('"').next()?.to_string())
}
fn strip_tags(v: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for c in v.chars() {
        if c == '<' {
            inside = true
        } else if c == '>' {
            inside = false
        } else if !inside {
            out.push(c)
        }
    }
    out
}

fn clean(value: &str, max: usize, field: &str) -> Result<String, String> {
    let v = value.trim();
    if v.is_empty() || v.chars().count() > max || v.chars().any(char::is_control) {
        return Err(format!("invalid {field}"));
    }
    Ok(v.to_string())
}
fn slug(v: &str) -> String {
    v.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .chars()
        .take(120)
        .collect()
}

fn stable_key(value: &str) -> String {
    satchel_core::utils::hex::lower_hex(&Sha256::digest(value.as_bytes()))
        .chars()
        .take(24)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_feed_root_makes_a_document_a_feed() {
        assert!(is_feed_document(
            r#"<?xml version="1.0"?><rss version="2.0"><channel/></rss>"#
        ));
        assert!(is_feed_document(
            "<!-- hi --><feed xmlns=\"http://www.w3.org/2005/Atom\"/>"
        ));
        assert!(is_feed_document("<rdf:RDF xmlns:rdf=\"x\"></rdf:RDF>"));
        // An HTML page that quotes a feed in a comment or a code sample is not one.
        assert!(!is_feed_document(
            "<!doctype html><html><body><!-- <rss version=\"2.0\"> --><pre>&lt;feed&gt;</pre></body></html>"
        ));
        assert!(!is_feed_document(
            "<html><head><link rel=\"alternate\"></head></html>"
        ));
        assert!(!is_feed_document("not xml at all"));
    }

    #[tokio::test]
    async fn source_ingest_sanitizes_html_and_keeps_original() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, kind, config, credentials_ref, created_at, updated_at) VALUES ('source', 'Feed', 'https://example.test/feed', 'rss', 'rss', '{}', '', '', '')").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO folders (id, account_id, name, full_path, folder_type, remote_id, created_at, updated_at) VALUES ('fld-source', 'source', 'Feed', 'Feed', 'inbox', 'source', '', '')").execute(&pool).await.unwrap();
        let item: super::IngestItem = serde_json::from_value(serde_json::json!({"title":"Item", "body_html":"<p onclick=bad()>Hi<script>bad()</script></p>"})).unwrap();
        let result = super::ingest_source_inner(&pool, "source", item)
            .await
            .unwrap();
        let (cleaned, original): (String, String) =
            sqlx::query_as("SELECT body_html, original_body_html FROM messages WHERE id = ?")
                .bind(&result.message_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(cleaned, "<p>Hi</p>");
        assert!(original.contains("<script>"));
    }

    /// Serves `body` for every request and returns a client resolving
    /// `feed.test` to it.
    async fn serve(
        body: &'static str,
    ) -> (
        String,
        impl Fn(reqwest::Url) -> std::future::Ready<Result<reqwest::Client, String>>,
    ) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut request = vec![0u8; 4096];
                let _ = socket.read(&mut request).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        let client_for = move |_target: reqwest::Url| {
            std::future::ready(
                reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .resolve("feed.test", address)
                    .build()
                    .map_err(|error| error.to_string()),
            )
        };
        (
            format!("http://feed.test:{}/feed", address.port()),
            client_for,
        )
    }

    #[tokio::test]
    async fn a_valid_feed_without_entries_can_be_previewed() {
        for body in [
            "<rss version=\"2.0\"><channel><title>Quiet</title></channel></rss>",
            "<feed xmlns=\"http://www.w3.org/2005/Atom\"><title>Quiet</title></feed>",
        ] {
            let (url, client_for) = serve(body).await;
            let preview = preview_feed_with(&url, &client_for).await.unwrap();
            assert!(preview.items.is_empty());
            assert_eq!(preview.title.as_deref(), Some("Quiet"));
        }
        let (url, client_for) = serve("<html><body>not a feed</body></html>").await;
        assert_eq!(
            preview_feed_with(&url, &client_for).await.unwrap_err(),
            FEED_NOT_A_FEED
        );
    }

    #[tokio::test]
    async fn polling_an_empty_feed_is_not_an_error() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, kind, config, credentials_ref, created_at, updated_at) VALUES ('source', 'Feed', 'http://feed.test/feed', 'rss', 'rss', '{}', '', '', '')").execute(&pool).await.unwrap();
        let (_, client_for) = serve("<rss><channel><title>Quiet</title></channel></rss>").await;
        assert_eq!(
            poll_rss_with_client(&pool, "source", true, &client_for).await,
            Ok(0)
        );
    }

    #[tokio::test]
    async fn only_a_missing_source_is_permanent() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        let item = || -> IngestItem {
            serde_json::from_value(serde_json::json!({"title": "Item"})).unwrap()
        };
        assert!(matches!(
            ingest_source_checked(&pool, "gone", item()).await,
            Err(IngestError::Invalid(_))
        ));
        sqlx::query("ALTER TABLE accounts RENAME TO accounts_away")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            ingest_source_checked(&pool, "gone", item()).await,
            Err(IngestError::Storage(_))
        ));
    }

    #[test]
    fn capability_boundary() {
        assert!(capabilities_for("email").can_reply);
        assert!(!capabilities_for("rss").can_reply);
        assert!(!capabilities_for("rss").default_notify)
    }
    #[test]
    fn external_ids_that_slug_equally_stay_distinct() {
        assert_ne!(stable_key("build/a"), stable_key("build-a"));
    }
    #[test]
    fn notification_defaults_are_source_appropriate_and_overridable() {
        assert!(source_should_notify("webhook", "{}", Some("info")));
        assert!(!source_should_notify("rss", "{}", Some("error")));
        assert!(source_should_notify("script", "{}", Some("error")));
        assert!(!source_should_notify("script", "{}", Some("info")));
        assert!(!source_should_notify(
            "webhook",
            r#"{"notify":false}"#,
            Some("error")
        ));
        assert!(source_should_notify(
            "rss",
            r#"{"notify":true}"#,
            Some("info")
        ));
    }
    #[test]
    fn parses_rss_and_atom() {
        assert_eq!(parse_feed("<rss><item><title>Neu</title><guid>1</guid><description>Text</description></item></rss>").len(),1);
        assert_eq!(
            parse_feed(
                "<feed><entry><title>A</title><id>x</id><summary>B</summary></entry></feed>"
            )
            .len(),
            1
        )
    }

    #[test]
    fn initial_feed_import_only_takes_newest_then_all_unseen() {
        let entries = vec![
            IngestItem {
                external_id: Some("new".into()),
                thread_key: None,
                title: "New".into(),
                author: None,
                body: None,
                body_html: None,
                timestamp: Some("2026-07-16T12:00:00Z".into()),
                level: None,
                url: None,
                data: None,
            },
            IngestItem {
                external_id: Some("old".into()),
                thread_key: None,
                title: "Old".into(),
                author: None,
                body: None,
                body_html: None,
                timestamp: Some("2026-07-15T12:00:00Z".into()),
                level: None,
                url: None,
                data: None,
            },
        ];
        assert_eq!(feed_candidates(&entries, &[], true, None).len(), 1);
        assert_eq!(
            feed_candidates(&entries, &["old".into()], false, None)[0]
                .external_id
                .as_deref(),
            Some("new")
        );
    }

    #[test]
    fn feed_watermark_uses_actual_instants_and_ignores_late_backfill() {
        let entries = vec![
            IngestItem {
                external_id: Some("lexically-later".into()),
                thread_key: None,
                title: "Older instant".into(),
                author: None,
                body: None,
                body_html: None,
                timestamp: Some("2026-07-16T01:00:00+14:00".into()),
                level: None,
                url: None,
                data: None,
            },
            IngestItem {
                external_id: Some("actually-newer".into()),
                thread_key: None,
                title: "Newer instant".into(),
                author: None,
                body: None,
                body_html: None,
                timestamp: Some("2026-07-15T23:00:00Z".into()),
                level: None,
                url: None,
                data: None,
            },
        ];
        let initial = feed_candidates(&entries, &[], true, None);
        assert_eq!(initial[0].external_id.as_deref(), Some("actually-newer"));

        let watermark = chrono::DateTime::parse_from_rfc3339("2026-07-15T22:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let later = feed_candidates(&entries, &["actually-newer".into()], false, Some(watermark));
        assert!(later.is_empty());
    }
    #[test]
    fn feed_poll_interval_is_configurable_and_uses_last_attempt() {
        let now = chrono::Utc::now();
        let recent = (now - chrono::Duration::minutes(10)).to_rfc3339();
        let old = (now - chrono::Duration::minutes(31)).to_rfc3339();
        assert!(!feed_poll_due(
            r#"{"poll_minutes":30}"#,
            Some(&recent),
            None,
            now
        ));
        assert!(feed_poll_due(
            r#"{"poll_minutes":30}"#,
            Some(&old),
            None,
            now
        ));
        assert!(!feed_poll_due(
            r#"{"poll_minutes":30}"#,
            None,
            Some(&recent),
            now
        ));
        assert_eq!(configured_poll_minutes(r#"{"poll_minutes":1}"#), 5);
    }
    #[test]
    fn a_failed_initial_feed_poll_remains_initial_on_retry() {
        assert!(feed_poll_is_initial(&serde_json::json!({}), false));
        assert!(!feed_poll_is_initial(
            &serde_json::json!({"rss_initialized":true,"rss_seen":[]}),
            false
        ));
        assert!(!feed_poll_is_initial(
            &serde_json::json!({"rss_seen":["legacy-id"]}),
            false
        ));
    }
    /// Serves `replies` in order, one connection each, and counts requests.
    async fn feed_server(
        replies: Vec<&'static str>,
    ) -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = count.clone();
        tokio::spawn(async move {
            for reply in replies {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut buffer = [0; 2048];
                let _ = stream.read(&mut buffer).await;
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        (port, count)
    }

    /// Lets `feed.test` through to the local server and sends every other
    /// target through the real guard.
    fn feed_test_client(
        port: u16,
    ) -> impl Fn(
        reqwest::Url,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<reqwest::Client, String>>>,
    > {
        move |target| {
            Box::pin(async move {
                if target.host_str() == Some("feed.test") {
                    return reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .resolve("feed.test", ([127, 0, 0, 1], port).into())
                        .build()
                        .map_err(|error| error.to_string());
                }
                FeedGuard::default()
                    .client(&target, FEED_TIMEOUT)
                    .await
                    .map_err(|_| FEED_TARGET_REJECTED.to_string())
            })
        }
    }

    #[tokio::test]
    async fn feed_fetch_refuses_private_and_loopback_targets() {
        let (port, count) = feed_server(vec!["HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"]).await;
        for target in [
            format!("http://127.0.0.1:{port}/feed"),
            format!("http://localhost:{port}/feed"),
            "http://169.254.169.254/latest/meta-data/".to_string(),
            "http://192.168.1.1/feed".to_string(),
        ] {
            let guard = &FeedGuard::default();
            assert!(
                fetch_feed_document_with(&target, None, None, FEED_DEADLINE, &move |target| {
                    guarded_feed_client(guard, target)
                })
                .await
                .is_err(),
                "{target}"
            );
        }
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn feed_redirect_to_a_private_address_is_not_followed() {
        let (port, count) = feed_server(vec![
            "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/secret\r\nContent-Length: 0\r\n\r\n",
            "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/\r\nContent-Length: 0\r\n\r\n",
        ])
        .await;
        let url = format!("http://feed.test:{port}/feed");
        let error =
            fetch_feed_document_with(&url, None, None, FEED_DEADLINE, &feed_test_client(port))
                .await
                .err()
                .expect("redirect to loopback is refused");
        assert_eq!(error, FEED_TARGET_REJECTED);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn feed_redirects_are_followed_within_a_hop_limit() {
        let ok = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nbody";
        let (port, _) = feed_server(vec![
            "HTTP/1.1 301 Moved\r\nLocation: /next\r\nContent-Length: 0\r\n\r\n",
            ok,
        ])
        .await;
        let url = format!("http://feed.test:{port}/feed");
        let document =
            fetch_feed_document_with(&url, None, None, FEED_DEADLINE, &feed_test_client(port))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(document.body, "body");

        let loop_reply = "HTTP/1.1 302 Found\r\nLocation: /again\r\nContent-Length: 0\r\n\r\n";
        let (port, _) = feed_server(vec![loop_reply; FEED_MAX_REDIRECTS + 2]).await;
        let url = format!("http://feed.test:{port}/feed");
        let error =
            fetch_feed_document_with(&url, None, None, FEED_DEADLINE, &feed_test_client(port))
                .await
                .err()
                .expect("hop limit");
        assert_eq!(error, FEED_REDIRECT_REJECTED);
    }

    #[tokio::test]
    async fn the_whole_fetch_has_one_deadline() {
        // Accepts and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _held = listener.accept().await;
            std::future::pending::<()>().await;
        });
        let url = format!("http://feed.test:{port}/feed");
        let error = fetch_feed_document_with(
            &url,
            None,
            None,
            std::time::Duration::from_millis(200),
            &feed_test_client(port),
        )
        .await
        .err()
        .expect("deadline");
        assert_eq!(error, FEED_TIMED_OUT);
    }

    const EMPTY_RSS: &str = "<rss version=\"2.0\"><channel><title>Public</title></channel></rss>";

    type Requests = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    fn reply(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn redirect_to(location: &str) -> String {
        format!(
            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\
             Connection: close\r\n\r\n"
        )
    }

    /// Serves `replies` in order on loopback and notes the requested paths.
    async fn serve_replies(replies: Vec<String>) -> (std::net::SocketAddr, Requests) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Requests::default();
        let seen = requests.clone();
        tokio::spawn(async move {
            for reply in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 2048];
                let read = stream.read(&mut buffer).await.unwrap();
                let head = String::from_utf8_lossy(&buffer[..read]);
                let path = head.split_whitespace().nth(1).unwrap_or_default();
                seen.lock().unwrap().push(path.to_string());
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        (address, requests)
    }

    /// `blog.example.test` does not resolve: admit a public answer for it,
    /// then serve it from the test listener. Everything else is the real guard.
    async fn test_client(
        guard: &FeedGuard,
        server: std::net::SocketAddr,
        target: reqwest::Url,
    ) -> Result<reqwest::Client, String> {
        if target.host_str() != Some("blog.example.test") {
            return guarded_feed_client(guard, target).await;
        }
        guard
            .admit(&target, &["93.184.215.14:80".parse().unwrap()])
            .map_err(feed_target_error)?;
        Ok(reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve("blog.example.test", server)
            .build()
            .unwrap())
    }

    /// One connection, so statements run in the order they were asked for.
    async fn pool_with_local_feed(address: std::net::SocketAddr) -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        sqlx::query("INSERT INTO accounts (id, display_name, email, provider, kind, config, credentials_ref, created_at, updated_at, feed_local_origin) VALUES ('source', 'Feed', ?, 'rss', 'rss', '{}', '', '', '', ?)")
            .bind(format!("http://{address}/feed"))
            .bind(format!("http://{address}"))
            .execute(&pool)
            .await
            .unwrap();
        pool
    }

    async fn stored_address(pool: &SqlitePool) -> (String, Option<String>) {
        sqlx::query_as("SELECT email, feed_local_origin FROM accounts WHERE id = 'source'")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_poll_takes_the_address_and_its_permission_from_one_read() {
        let (address, requests) = serve_replies(vec![reply(EMPTY_RSS), reply(EMPTY_RSS)]).await;
        let pool = pool_with_local_feed(address).await;
        // Queue the poll, then an import of another path, behind a held
        // connection: the import commits right after the poll's first read.
        let held = pool.acquire().await.unwrap();
        let poll = tokio::spawn({
            let pool = pool.clone();
            async move { poll_rss_inner(&pool, "source", false).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let import = tokio::spawn({
            let pool = pool.clone();
            async move {
                sqlx::query("UPDATE accounts SET email = ?, feed_local_origin = NULL")
                    .bind(format!("http://{address}/admin/delete"))
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        drop(held);
        import.await.unwrap();
        poll.await.unwrap().unwrap();
        assert_eq!(*requests.lock().unwrap(), ["/feed"]);

        // The imported row has no permission: nothing is requested for it.
        assert_eq!(
            poll_rss_inner(&pool, "source", false).await,
            Err(FEED_LOCAL_NETWORK.to_string())
        );
        assert_eq!(*requests.lock().unwrap(), ["/feed"]);
    }

    #[tokio::test]
    async fn a_local_feed_that_redirects_to_a_public_one_keeps_its_permission() {
        let (address, _) = serve_replies(vec![
            redirect_to("http://blog.example.test/rss"),
            reply(EMPTY_RSS),
        ])
        .await;
        let url = format!("http://{address}/feed");
        let origin = format!("http://{address}");
        let guard = FeedGuard::new(Some(origin.clone()));
        let guard = &guard;
        let preview = preview_with_guard(&url, guard, &move |target| {
            test_client(guard, address, target)
        })
        .await
        .unwrap();
        assert_eq!(preview.feed_url, url);
        assert_eq!(
            preview.local_network_origin.as_deref(),
            Some(origin.as_str())
        );
        assert_eq!(
            confirmed_origin(&preview.feed_url, preview.local_network_origin.as_deref()),
            Some(origin)
        );
    }

    #[tokio::test]
    async fn a_relative_feed_link_resolves_against_the_page_that_was_served() {
        let page = r#"<html><head><link rel="alternate" type="application/rss+xml" href="feed.xml"></head></html>"#;
        let replies = || {
            vec![
                redirect_to("http://blog.example.test/posts/"),
                reply(page),
                reply(EMPTY_RSS),
            ]
        };
        let expected = ["/feed", "/posts/", "/posts/feed.xml"];
        let discovered = "http://blog.example.test/posts/feed.xml";

        let (address, requests) = serve_replies(replies()).await;
        let guard = FeedGuard::new(Some(format!("http://{address}")));
        let guard = &guard;
        let preview =
            preview_with_guard(&format!("http://{address}/feed"), guard, &move |target| {
                test_client(guard, address, target)
            })
            .await
            .unwrap();
        assert_eq!(preview.feed_url, discovered);
        // The public feed needs no permission.
        assert_eq!(preview.local_network_origin, None);
        assert_eq!(*requests.lock().unwrap(), expected);

        // Polling stores the same address; an address imported while the feed
        // was being fetched stays.
        for imported in [None, Some("https://other.example.test/feed")] {
            let (address, requests) = serve_replies(replies()).await;
            let pool = pool_with_local_feed(address).await;
            let guard = FeedGuard::new(Some(format!("http://{address}")));
            let guard = &guard;
            let writer = &pool;
            poll_rss_with_client(
                &pool,
                "source",
                false,
                &move |target: reqwest::Url| async move {
                    if let Some(imported) = imported.filter(|_| target.path() == "/posts/feed.xml")
                    {
                        sqlx::query("UPDATE accounts SET email = ?, feed_local_origin = NULL")
                            .bind(imported)
                            .execute(writer)
                            .await
                            .unwrap();
                    }
                    test_client(guard, address, target).await
                },
            )
            .await
            .unwrap();
            assert_eq!(*requests.lock().unwrap(), expected);
            assert_eq!(
                stored_address(&pool).await,
                (imported.unwrap_or(discovered).to_string(), None)
            );
        }
    }

    #[test]
    fn discovers_relative_rss_and_atom_links_from_html() {
        assert_eq!(
            discover_feed_url(
                "https://example.com/blog/",
                r#"<html><head><link rel="alternate" type="application/rss+xml" href="../feed.xml"></head></html>"#,
            )
            .as_deref(),
            Some("https://example.com/feed.xml")
        );
        assert_eq!(
            discover_feed_url(
                "https://example.com/",
                r#"<LINK HREF='/atom' TYPE='application/atom+xml' REL='alternate'>"#,
            )
            .as_deref(),
            Some("https://example.com/atom")
        );
        assert!(discover_feed_url(
            "https://example.com/",
            r#"<link rel="stylesheet" href="style.css">"#
        )
        .is_none());
    }
    #[test]
    fn parses_and_deduplicates_opml_feed_outlines() {
        let feeds = parse_opml(
            r#"<opml><body>
              <outline text="Example" xmlUrl="https://example.com/feed.xml" />
              <outline title='Atom' xmlUrl='https://example.com/atom' />
              <outline text="Duplicate" xmlUrl="https://example.com/feed.xml" />
              <outline text="Unsafe" xmlUrl="file:///tmp/feed" />
            </body></opml>"#,
        );
        assert_eq!(feeds.len(), 2);
        assert_eq!(feeds[0].0, "Example");
        assert_eq!(feeds[1].1, "https://example.com/atom");
    }

    #[test]
    fn settings_default_to_the_behaviour_feeds_had_before_the_feeds_list() {
        let legacy = feed_settings(r#"{"notify":true}"#);
        assert!(legacy.deliver_to_inbox && legacy.notify && !legacy.paused);
        assert_eq!(legacy.poll_minutes, 30);
        assert!(!feed_settings("not json").notify);
    }

    #[test]
    fn opml_export_escapes_and_round_trips_through_the_importer() {
        let feed = |name: &str, url: &str| SourceDto {
            id: "x".into(),
            display_name: name.into(),
            identity: url.into(),
            kind: "rss".into(),
            provider: "rss".into(),
            color: None,
            poll_minutes: 30,
            notify: false,
            deliver_to_inbox: false,
            paused: false,
            allow_local_network: false,
            last_sync_at: None,
            last_sync_error: None,
            last_sync_error_at: None,
            unread_count: 0,
            item_count: 0,
        };
        let opml = build_opml(&[feed("A & \"B\"", "https://a.test/feed?x=1&y=2")]);
        assert!(opml.contains("A &amp; &quot;B&quot;"));
        assert!(opml.contains("x=1&amp;y=2"));
        assert_eq!(
            parse_opml(&opml),
            vec![(
                "A & \"B\"".to_string(),
                "https://a.test/feed?x=1&y=2".to_string()
            )]
        );
    }

    #[test]
    fn opml_entities_are_decoded_and_a_dtd_is_refused() {
        let feeds = parse_opml(
            r#"<opml><body><outline text="Q &amp; A &#38; &lt;b&gt;" xmlUrl="https://a.test/f?a=1&amp;b=2"/></body></opml>"#,
        );
        assert_eq!(feeds[0].0, "Q & A & <b>");
        assert_eq!(feeds[0].1, "https://a.test/f?a=1&b=2");
        let hostile = r#"<?xml version="1.0"?><!DOCTYPE opml [<!ENTITY x SYSTEM "file:///etc/passwd">]>
            <opml><body><outline text="&x;" xmlUrl="https://a.test/f"/></body></opml>"#;
        assert!(parse_opml(hostile).is_empty());
    }

    #[test]
    fn titles_run_on_one_line_and_escaped_markup_becomes_markup() {
        let items = parse_feed(
            "<rss><item><title> Two\n  lines </title><guid>1</guid>\
             <description>&lt;p&gt;Hi&lt;/p&gt;</description></item></rss>",
        );
        assert_eq!(items[0].title, "Two lines");
        assert_eq!(items[0].body_html.as_deref(), Some("<p>Hi</p>"));
        assert_eq!(items[0].body.as_deref(), Some("Hi"));
        assert_eq!(
            parse_feed("<rss><item><guid>1</guid></item></rss>")[0].title,
            ""
        );
    }

    #[test]
    fn the_feed_title_is_the_one_before_the_first_item() {
        assert_eq!(
            feed_title("<rss><channel><title>Blog</title><item><title>Post</title></item>")
                .as_deref(),
            Some("Blog")
        );
        assert_eq!(feed_title("<feed><entry><title>Post</title></entry>"), None);
    }
}
