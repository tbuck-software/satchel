//! Tauri-free persistence for local webhooks and their delivery queue.

use futures::TryStreamExt;
use sqlx::{FromRow, SqlitePool};
use thiserror::Error;

/// Events a webhook can subscribe to; the names are the wire contract.
pub const WEBHOOK_EVENTS: [&str; 2] = ["message.received", "thread.updated"];

/// Narrows what a webhook receives. Empty lists match everything. A filter
/// with a field this version does not know is unreadable, not unrestricted:
/// `deny_unknown_fields` makes it fail closed.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "core/db/webhooks/"))]
pub struct WebhookFilter {
    #[serde(default)]
    pub account_ids: Vec<String>,
    /// Address or `@domain` fragments, matched case-insensitively against the
    /// sender of a new message, or of any message in a changed thread.
    #[serde(default)]
    pub senders: Vec<String>,
    /// Folder ids; a message or thread passes when it sits in one of them.
    #[serde(default)]
    pub folders: Vec<String>,
}

/// What one sender entry stands for: a full address or everything at a domain.
enum SenderRule {
    Address(String),
    Domain(String),
}

fn parse_sender_rule(raw: &str) -> Option<SenderRule> {
    let value = raw.trim().to_lowercase();
    // Stray delimiters (`@example.org,`) make a rule unreadable, not a domain.
    let usable = |part: &str| {
        !part.is_empty()
            && !part.contains(char::is_whitespace)
            && !part.contains(['@', ',', ';', '<', '>', '"'])
    };
    if let Some(domain) = value.strip_prefix('@') {
        return usable(domain).then(|| SenderRule::Domain(domain.to_owned()));
    }
    let (local, domain) = value.split_once('@')?;
    (usable(local) && usable(domain)).then_some(SenderRule::Address(value))
}

/// The sender entries of one filter, parsed once; `None` when it lists none.
struct SenderRules(Option<Vec<SenderRule>>);

impl SenderRules {
    fn of(filter: &WebhookFilter) -> Self {
        Self((!filter.senders.is_empty()).then(|| {
            filter
                .senders
                .iter()
                .filter_map(|entry| parse_sender_rule(entry))
                .collect()
        }))
    }

    /// Exact address or exact domain; never a substring (`@example.org` does
    /// not match `@example.org.uk`). An entry that is neither never matches.
    fn permit(&self, from_address: Option<&str>) -> bool {
        let Some(rules) = &self.0 else {
            return true;
        };
        let Some(from) = from_address.map(|value| value.trim().to_lowercase()) else {
            return false;
        };
        let domain = from.rsplit_once('@').map(|(_, domain)| domain);
        rules.iter().any(|rule| match rule {
            SenderRule::Address(address) => *address == from,
            SenderRule::Domain(allowed) => domain == Some(allowed.as_str()),
        })
    }
}

impl WebhookFilter {
    /// Whether every sender entry is an address or an `@domain` and no id is blank.
    pub fn is_valid(&self) -> bool {
        self.senders
            .iter()
            .all(|entry| parse_sender_rule(entry).is_some())
            && self
                .account_ids
                .iter()
                .chain(&self.folders)
                .all(|id| !id.trim().is_empty())
    }

    /// The one way to read a stored or imported filter: strict JSON, then
    /// validated. `None` means unreadable and must never be treated as "no filter".
    pub fn parse(json: &str) -> Option<Self> {
        serde_json::from_str::<Self>(json)
            .ok()
            .filter(Self::is_valid)
    }

    /// Trimmed, lower-cased and de-duplicated, as stored.
    pub fn normalized(&self) -> Self {
        let mut senders: Vec<String> = Vec::new();
        for entry in &self.senders {
            let entry = entry.trim().to_lowercase();
            if !entry.is_empty() && !senders.contains(&entry) {
                senders.push(entry);
            }
        }
        let mut account_ids: Vec<String> = Vec::new();
        for id in &self.account_ids {
            if !account_ids.contains(id) {
                account_ids.push(id.clone());
            }
        }
        let mut folders: Vec<String> = Vec::new();
        for id in &self.folders {
            if !folders.contains(id) {
                folders.push(id.clone());
            }
        }
        Self {
            account_ids,
            senders,
            folders,
        }
    }

    fn permits_account(&self, account_id: &str) -> bool {
        self.account_ids.is_empty() || self.account_ids.iter().any(|allowed| allowed == account_id)
    }
}

/// URL, secret, filter, preview choice and events of a webhook.
pub type DeliveryShape = (String, Option<String>, String, i64, String);

#[derive(Clone)]
pub struct WebhookUpsertRequest {
    pub id: Option<String>,
    /// `None` keeps the stored name (empty for a new webhook).
    pub name: Option<String>,
    pub url: String,
    pub events: Vec<String>,
    pub enabled: bool,
    pub secret: Option<String>,
    /// Drops the stored secret; wins over `secret`.
    pub clear_secret: bool,
    /// `None` keeps the stored filter (empty for a new webhook).
    pub filter: Option<WebhookFilter>,
    /// `None` keeps the stored choice, and means "off" for a new webhook.
    pub include_preview: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebhookRecord {
    pub id: String,
    pub name: String,
    pub url: String,
    pub events_json: String,
    pub enabled: i64,
    pub filter_json: String,
    /// The stored filter, read strictly; `None` when it is unreadable.
    pub filter: Option<WebhookFilter>,
    pub include_preview: i64,
    pub has_secret: i64,
    pub last_delivery_at: Option<String>,
    pub last_delivery_status: Option<String>,
    pub last_error: Option<String>,
    pub failed_count: i64,
    pub pending_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

/// One row of a webhook's delivery history.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct WebhookDeliveryRecord {
    pub id: String,
    pub event_name: String,
    pub status: String,
    pub attempt_count: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Data needed by the app-owned HTTP worker. This type deliberately does not
/// implement `Serialize`: the secret must never cross an IPC boundary.
#[derive(Clone, PartialEq, Eq)]
pub struct DueWebhookDelivery {
    pub id: String,
    pub event_name: String,
    pub idempotency_key: String,
    pub payload_json: String,
    pub attempt_count: i64,
    pub url: String,
    pub secret: Option<String>,
}

#[derive(Debug, Error)]
pub enum WebhookError {
    #[error("webhook payload serialization failed: {0}")]
    PayloadSerialization(#[source] serde_json::Error),
    #[error("webhook persistence failed: {0}")]
    Persistence(#[source] sqlx::Error),
}

impl From<sqlx::Error> for WebhookError {
    fn from(error: sqlx::Error) -> Self {
        Self::Persistence(error)
    }
}

impl From<serde_json::Error> for WebhookError {
    fn from(error: serde_json::Error) -> Self {
        Self::PayloadSerialization(error)
    }
}

#[derive(Debug, FromRow)]
struct StoredWebhook {
    id: String,
    name: String,
    url: String,
    events_json: String,
    enabled: i64,
    filter_json: String,
    include_preview: i64,
    has_secret: i64,
    last_delivery_at: Option<String>,
    last_delivery_status: Option<String>,
    last_error: Option<String>,
    failed_count: i64,
    pending_count: i64,
    created_at: String,
    updated_at: String,
}

impl From<StoredWebhook> for WebhookRecord {
    fn from(row: StoredWebhook) -> Self {
        Self {
            id: row.id,
            name: row.name,
            url: row.url,
            events_json: row.events_json,
            enabled: row.enabled,
            filter: WebhookFilter::parse(&row.filter_json),
            filter_json: row.filter_json,
            include_preview: row.include_preview,
            has_secret: row.has_secret,
            last_delivery_at: row.last_delivery_at,
            last_delivery_status: row.last_delivery_status,
            last_error: row.last_error,
            failed_count: row.failed_count,
            pending_count: row.pending_count,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

/// The columns of [`StoredWebhook`], with the delivery summary of the row `w`.
const WEBHOOK_SELECT: &str = "w.id, w.name, w.url, w.events_json, w.enabled, w.filter_json,
    w.include_preview, (w.secret IS NOT NULL AND w.secret <> '') AS has_secret,
    (SELECT d.updated_at FROM webhook_deliveries d WHERE d.webhook_id = w.id
       AND d.status IN ('delivered', 'failed') ORDER BY d.updated_at DESC LIMIT 1) AS last_delivery_at,
    (SELECT d.status FROM webhook_deliveries d WHERE d.webhook_id = w.id
       AND d.status IN ('delivered', 'failed') ORDER BY d.updated_at DESC LIMIT 1) AS last_delivery_status,
    (SELECT d.last_error FROM webhook_deliveries d WHERE d.webhook_id = w.id
       AND d.status IN ('delivered', 'failed') ORDER BY d.updated_at DESC LIMIT 1) AS last_error,
    (SELECT COUNT(*) FROM webhook_deliveries d WHERE d.webhook_id = w.id AND d.status = 'failed') AS failed_count,
    (SELECT COUNT(*) FROM webhook_deliveries d WHERE d.webhook_id = w.id AND d.status IN ('pending', 'sending')) AS pending_count,
    w.created_at, w.updated_at";

/// Owns the local webhook definitions and delivery queue while leaving URL
/// validation, HTTP, secret/header behavior, and worker scheduling to the app.
pub struct WebhookRepository<'a> {
    pool: &'a SqlitePool,
}

impl<'a> WebhookRepository<'a> {
    pub fn new(pool: &'a SqlitePool) -> Self {
        Self { pool }
    }

    pub async fn list(&self) -> Result<Vec<WebhookRecord>, WebhookError> {
        sqlx::query_as::<_, StoredWebhook>(&format!(
            "SELECT {WEBHOOK_SELECT} FROM local_webhooks w ORDER BY w.created_at DESC"
        ))
        .fetch_all(self.pool)
        .await
        .map(|rows| rows.into_iter().map(Into::into).collect())
        .map_err(Into::into)
    }

    /// A request without a secret keeps the stored one: toggling a webhook
    /// must not erase its signing key. Dropping it takes `clear_secret`.
    pub async fn upsert(&self, input: WebhookUpsertRequest) -> Result<WebhookRecord, WebhookError> {
        let id = input
            .id
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("wh-{}", uuid::Uuid::new_v4()));
        let now = chrono::Utc::now().to_rfc3339();
        let events_json = serde_json::to_string(&input.events)?;
        let filter_json = input
            .filter
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let name = input.name.as_deref().map(str::trim);
        let secret = input.secret.filter(|value| !value.trim().is_empty());

        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let before = Self::delivery_shape(&mut transaction, &id).await?;
        sqlx::query(
            "INSERT INTO local_webhooks
                (id, name, url, events_json, enabled, secret, filter_json, include_preview,
                 created_at, updated_at)
             VALUES (?, COALESCE(?, ''), ?, ?, ?, ?, COALESCE(?, '{}'), COALESCE(?, 0), ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                name = COALESCE(?, local_webhooks.name),
                url = excluded.url,
                events_json = excluded.events_json,
                enabled = excluded.enabled,
                filter_json = COALESCE(?, local_webhooks.filter_json),
                include_preview = COALESCE(?, local_webhooks.include_preview),
                secret = CASE WHEN ? THEN NULL
                              ELSE COALESCE(excluded.secret, local_webhooks.secret) END,
                updated_at = excluded.updated_at",
        )
        .bind(&id)
        .bind(name)
        .bind(&input.url)
        .bind(&events_json)
        .bind(if input.enabled { 1 } else { 0 })
        .bind(if input.clear_secret {
            None
        } else {
            secret.as_deref()
        })
        .bind(&filter_json)
        .bind(input.include_preview.map(i64::from))
        .bind(&now)
        .bind(&now)
        .bind(name)
        .bind(&filter_json)
        .bind(input.include_preview.map(i64::from))
        .bind(input.clear_secret)
        .execute(&mut *transaction)
        .await?;

        Self::drop_pending_if_changed(&mut transaction, &id, before).await?;
        transaction.commit().await?;

        sqlx::query_as::<_, StoredWebhook>(&format!(
            "SELECT {WEBHOOK_SELECT} FROM local_webhooks w WHERE w.id = ?"
        ))
        .bind(&id)
        .fetch_one(self.pool)
        .await
        .map(Into::into)
        .map_err(Into::into)
    }

    /// Queued deliveries were built for the old endpoint, secret, filter and
    /// preview choice; sending them to the new one would leak or mislead. Call
    /// it in the transaction that wrote the webhook, with the shape from before.
    pub async fn drop_pending_if_changed(
        transaction: &mut sqlx::SqliteConnection,
        id: &str,
        before: Option<DeliveryShape>,
    ) -> Result<(), WebhookError> {
        let after = Self::delivery_shape(transaction, id).await?;
        if before.is_some_and(|before| Some(before) != after) {
            // A delivery already `sending` keeps its old revision: a failed
            // attempt is superseded instead of retried against the new settings.
            sqlx::query(
                "UPDATE local_webhooks SET config_revision = config_revision + 1 WHERE id = ?",
            )
            .bind(id)
            .execute(&mut *transaction)
            .await?;
            sqlx::query(
                "DELETE FROM webhook_deliveries WHERE webhook_id = ? AND status = 'pending'",
            )
            .bind(id)
            .execute(&mut *transaction)
            .await?;
        }
        Ok(())
    }

    /// What a queued delivery depends on: where it goes, how it is signed and what it may carry.
    pub async fn delivery_shape(
        transaction: &mut sqlx::SqliteConnection,
        id: &str,
    ) -> Result<Option<DeliveryShape>, WebhookError> {
        sqlx::query_as(
            "SELECT url, secret, filter_json, include_preview, events_json
             FROM local_webhooks WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(transaction)
        .await
        .map_err(Into::into)
    }

    /// Newest first. `limit` is clamped to 1..=100.
    pub async fn deliveries(
        &self,
        webhook_id: &str,
        limit: i64,
    ) -> Result<Vec<WebhookDeliveryRecord>, WebhookError> {
        sqlx::query_as::<_, WebhookDeliveryRecord>(
            "SELECT id, event_name, status, attempt_count, last_error, created_at, updated_at
             FROM webhook_deliveries WHERE webhook_id = ?
             ORDER BY created_at DESC, id DESC LIMIT ?",
        )
        .bind(webhook_id)
        .bind(limit.clamp(1, 100))
        .fetch_all(self.pool)
        .await
        .map_err(Into::into)
    }

    /// The outcome of a "send test" request: kept in the history, never retried.
    pub async fn record_test(
        &self,
        webhook_id: &str,
        error: Option<&str>,
    ) -> Result<(), WebhookError> {
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "INSERT INTO webhook_deliveries
                (id, webhook_id, event_name, idempotency_key, payload_json, status,
                 attempt_count, next_attempt_at, last_error, created_at, updated_at)
             VALUES (?, ?, 'webhook.test', ?, '{}', ?, 1, ?, ?, ?, ?)",
        )
        .bind(format!("wd-{}", uuid::Uuid::new_v4()))
        .bind(webhook_id)
        .bind(format!("webhook.test:{}", uuid::Uuid::new_v4()))
        .bind(if error.is_some() {
            "failed"
        } else {
            "delivered"
        })
        .bind(&now)
        .bind(error)
        .bind(&now)
        .bind(&now)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    /// Drops delivered history after a week, failed and restore-held history after a month.
    pub async fn prune(&self) -> Result<u64, WebhookError> {
        let now = chrono::Utc::now();
        let result = sqlx::query(
            "DELETE FROM webhook_deliveries
             WHERE (status IN ('delivered', 'superseded') AND updated_at < ?)
                OR (status IN ('failed', 'held_after_restore') AND updated_at < ?)",
        )
        .bind((now - chrono::Duration::days(7)).to_rfc3339())
        .bind((now - chrono::Duration::days(30)).to_rfc3339())
        .execute(self.pool)
        .await?;
        Ok(result.rows_affected())
    }

    /// Whether the stored webhook exists, with its URL and secret, for a test send.
    pub async fn target(&self, id: &str) -> Result<Option<(String, Option<String>)>, WebhookError> {
        sqlx::query_as("SELECT url, secret FROM local_webhooks WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool)
            .await
            .map_err(Into::into)
    }

    pub async fn delete(&self, id: &str) -> Result<(), WebhookError> {
        sqlx::query("DELETE FROM local_webhooks WHERE id = ?")
            .bind(id)
            .execute(self.pool)
            .await?;
        Ok(())
    }

    /// Enqueue all enabled webhooks subscribed to `event_name` atomically.
    /// Invalid event lists are treated as empty, matching the old worker
    /// behavior. A failure in one insert rolls back every delivery in this
    /// fan-out, so a partial event cannot be observed by the worker.
    ///
    /// Each webhook gets a payload built for it: a filtered webhook never
    /// sees the ids of threads it is not allowed to know about, and the
    /// idempotency key of a `thread.updated` is made from the ids it does get.
    pub async fn enqueue_deliveries(
        &self,
        event_name: &str,
        idempotency_key: &str,
        payload: &serde_json::Value,
    ) -> Result<(), WebhookError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let rows: Vec<(String, String, String, i64, i64)> = sqlx::query_as(
            "SELECT id, events_json, filter_json, include_preview, config_revision
             FROM local_webhooks WHERE enabled = 1",
        )
        .fetch_all(&mut *transaction)
        .await?;
        let now = chrono::Utc::now().to_rfc3339();
        let threads: Vec<ThreadState> = if event_name == "thread.updated" && !rows.is_empty() {
            let ids = payload
                .get("thread_ids")
                .cloned()
                .unwrap_or_else(|| serde_json::json!([]));
            let mut found = sqlx::query_as::<_, ThreadState>(
                "SELECT id, account_id, workflow_state, snooze_until FROM threads
                 WHERE id IN (SELECT value FROM json_each(?))",
            )
            .bind(ids.to_string())
            .fetch_all(&mut *transaction)
            .await?;
            // The order of the event, not of the table.
            let order: Vec<String> = payload
                .get("thread_ids")
                .and_then(serde_json::Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| id.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            found.sort_by_key(|thread| order.iter().position(|id| id == &thread.id));
            // A state the event itself carries is the one that was committed;
            // the row may have moved on since.
            if let Some(carried) = payload.get("threads").and_then(serde_json::Value::as_array) {
                for thread in &mut found {
                    if let Some(entry) = carried.iter().find(|entry| {
                        entry.get("id").and_then(serde_json::Value::as_str) == Some(&thread.id)
                    }) {
                        let text = |key: &str| {
                            entry
                                .get(key)
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        };
                        thread.workflow_state = text("workflow_state");
                        thread.snooze_until = text("snooze_until");
                    }
                }
            }
            found
        } else {
            Vec::new()
        };

        for (webhook_id, events_json, filter_json, include_preview, revision) in rows {
            let events: Vec<String> = serde_json::from_str(&events_json).unwrap_or_default();
            if !events.iter().any(|event| event == event_name) {
                continue;
            }
            // A filter that cannot be read is no reason to send everything.
            let Some(filter) = WebhookFilter::parse(&filter_json) else {
                continue;
            };
            let senders = SenderRules::of(&filter);
            let (key, body) = match event_name {
                "thread.updated" => {
                    let mut permitted: Vec<&ThreadState> = Vec::new();
                    for thread in &threads {
                        if filter.permits_account(&thread.account_id)
                            && Self::thread_permitted(
                                &mut transaction,
                                &thread.id,
                                &filter,
                                &senders,
                            )
                            .await?
                        {
                            permitted.push(thread);
                        }
                    }
                    if permitted.is_empty() {
                        continue;
                    }
                    let ids: Vec<&str> =
                        permitted.iter().map(|thread| thread.id.as_str()).collect();
                    let key = format!(
                        "thread.updated:{}:{}",
                        ids.join(","),
                        chrono::Utc::now().timestamp_micros()
                    );
                    let body = serde_json::json!({
                        "thread_ids": ids,
                        "thread_id": if ids.len() == 1 { Some(ids[0]) } else { None },
                        "threads": permitted.iter().map(|thread| serde_json::json!({
                            "id": thread.id,
                            "workflow_state": thread.workflow_state,
                            "snooze_until": thread.snooze_until,
                        })).collect::<Vec<_>>(),
                    });
                    (key, body)
                }
                _ => {
                    let account_ok = filter.account_ids.is_empty()
                        || payload
                            .get("account_id")
                            .and_then(serde_json::Value::as_str)
                            .is_some_and(|id| filter.permits_account(id));
                    let sender_ok = senders.permit(
                        payload
                            .get("from_address")
                            .and_then(serde_json::Value::as_str),
                    );
                    // The folder of this message, not of its thread: an old
                    // message in a watched folder must not admit a new one
                    // elsewhere. Unresolvable fails closed.
                    let folder_ok = if filter.folders.is_empty() {
                        true
                    } else {
                        match payload.get("event_id").and_then(serde_json::Value::as_str) {
                            Some(message_id) => {
                                Self::message_in_folders(&mut transaction, message_id, &filter)
                                    .await?
                            }
                            None => false,
                        }
                    };
                    if !account_ok || !sender_ok || !folder_ok {
                        continue;
                    }
                    let mut body = payload.clone();
                    // The preview is message content; only webhooks that opted in get it.
                    if include_preview == 0 {
                        if let Some(object) = body.as_object_mut() {
                            object.remove("preview");
                        }
                    }
                    (idempotency_key.to_owned(), body)
                }
            };
            sqlx::query(
                "INSERT INTO webhook_deliveries
                    (id, webhook_id, event_name, idempotency_key, payload_json,
                     status, attempt_count, next_attempt_at, created_at, updated_at,
                     config_revision)
                 VALUES (?, ?, ?, ?, ?, 'pending', 0, ?, ?, ?, ?)",
            )
            .bind(format!("wd-{}", uuid::Uuid::new_v4()))
            .bind(&webhook_id)
            .bind(event_name)
            .bind(&key)
            .bind(serde_json::to_string(&body)?)
            .bind(&now)
            .bind(&now)
            .bind(&now)
            .bind(revision)
            .execute(&mut *transaction)
            .await?;
        }

        transaction.commit().await?;
        Ok(())
    }

    /// Whether this one message sits in one of the filter's folders.
    async fn message_in_folders(
        transaction: &mut sqlx::SqliteConnection,
        message_id: &str,
        filter: &WebhookFilter,
    ) -> Result<bool, WebhookError> {
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM messages
             WHERE id = ?
               AND COALESCE(pending_folder_id, folder_id) IN (SELECT value FROM json_each(?))",
        )
        .bind(message_id)
        .bind(serde_json::to_string(&filter.folders)?)
        .fetch_optional(transaction)
        .await?;
        Ok(found.is_some())
    }

    /// Whether one message of the thread satisfies the folder and sender
    /// filters together, as a new message has to. Without either, every thread
    /// passes. A draft has no sender yet.
    async fn thread_permitted(
        transaction: &mut sqlx::SqliteConnection,
        thread_id: &str,
        filter: &WebhookFilter,
        senders: &SenderRules,
    ) -> Result<bool, WebhookError> {
        if senders.0.is_none() {
            if filter.folders.is_empty() {
                return Ok(true);
            }
            // No sender to read: do not load them inside the write transaction.
            let found: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM messages
                 WHERE thread_id = ?
                   AND COALESCE(pending_folder_id, folder_id) IN (SELECT value FROM json_each(?))
                 LIMIT 1",
            )
            .bind(thread_id)
            .bind(serde_json::to_string(&filter.folders)?)
            .fetch_optional(transaction)
            .await?;
            return Ok(found.is_some());
        }
        // Matched in Rust: SQLite lower-cases ASCII only. Row by row and
        // without DISTINCT, so that the first match ends the read.
        let mut candidates = sqlx::query_scalar::<_, String>(
            "SELECT from_address FROM messages
             WHERE thread_id = ?1
               AND (?2 OR COALESCE(pending_folder_id, folder_id) IN (SELECT value FROM json_each(?3)))
               AND COALESCE(is_draft, 0) = 0",
        )
        .bind(thread_id)
        .bind(filter.folders.is_empty())
        .bind(serde_json::to_string(&filter.folders)?)
        .fetch(transaction);
        while let Some(from) = candidates.try_next().await? {
            if senders.permit(Some(&from)) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Load due deliveries in creation order. The worker only uses them as a
    /// list of ids: each one is claimed right before its request, so a row
    /// deleted or rewritten meanwhile is never sent from this batch.
    pub async fn load_due(&self) -> Result<Vec<DueWebhookDelivery>, WebhookError> {
        let now = chrono::Utc::now();
        // A claim left behind by a crash mid-request is retried, unless the
        // webhook's settings moved on meanwhile: then it is superseded, not
        // left pending where nothing would ever take it.
        let stale = (now - chrono::Duration::minutes(10)).to_rfc3339();
        for (status, matches) in [("pending", "="), ("superseded", "<>")] {
            sqlx::query(&format!(
                "UPDATE webhook_deliveries SET status = '{status}', updated_at = ?
                 WHERE status = 'sending' AND updated_at < ?
                   AND config_revision {matches} (SELECT config_revision FROM local_webhooks
                                                   WHERE id = webhook_id)"
            ))
            .bind(now.to_rfc3339())
            .bind(&stale)
            .execute(self.pool)
            .await?;
        }
        sqlx::query(
            "UPDATE webhook_deliveries SET status = 'superseded', updated_at = ?
             WHERE status = 'pending'
               AND config_revision <> (SELECT config_revision FROM local_webhooks
                                       WHERE id = webhook_id)",
        )
        .bind(now.to_rfc3339())
        .execute(self.pool)
        .await?;
        sqlx::query_as::<_, DueWebhookDeliveryRow>(
            "SELECT d.id, d.event_name, d.idempotency_key, d.payload_json,
                    d.attempt_count, w.url, w.secret
             FROM webhook_deliveries d
             JOIN local_webhooks w ON w.id = d.webhook_id
             WHERE d.status = 'pending' AND d.next_attempt_at <= ? AND w.enabled = 1
               AND d.config_revision = w.config_revision
             ORDER BY d.created_at ASC
             LIMIT 25",
        )
        .bind(now.to_rfc3339())
        .fetch_all(self.pool)
        .await
        .map(|rows| rows.into_iter().map(Into::into).collect())
        .map_err(Into::into)
    }

    /// Takes one delivery for sending, atomically, with the webhook's current
    /// URL and secret. `None` when it is gone, already taken, no longer due or
    /// its webhook is off.
    pub async fn claim(
        &self,
        delivery_id: &str,
    ) -> Result<Option<DueWebhookDelivery>, WebhookError> {
        let now = chrono::Utc::now().to_rfc3339();
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Built for settings the webhook no longer has.
        sqlx::query(
            "UPDATE webhook_deliveries SET status = 'superseded', updated_at = ?
             WHERE id = ? AND status = 'pending'
               AND config_revision <> (SELECT config_revision FROM local_webhooks
                                       WHERE id = webhook_id)",
        )
        .bind(&now)
        .bind(delivery_id)
        .execute(&mut *transaction)
        .await?;
        let row = sqlx::query_as::<_, DueWebhookDeliveryRow>(
            "SELECT d.id, d.event_name, d.idempotency_key, d.payload_json,
                    d.attempt_count, w.url, w.secret
             FROM webhook_deliveries d
             JOIN local_webhooks w ON w.id = d.webhook_id
             WHERE d.id = ? AND d.status = 'pending' AND d.next_attempt_at <= ? AND w.enabled = 1
               AND d.config_revision = w.config_revision",
        )
        .bind(delivery_id)
        .bind(&now)
        .fetch_optional(&mut *transaction)
        .await?;
        if row.is_some() {
            sqlx::query(
                "UPDATE webhook_deliveries SET status = 'sending', updated_at = ? WHERE id = ?",
            )
            .bind(&now)
            .bind(delivery_id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(row.map(Into::into))
    }

    pub async fn mark_delivered(&self, delivery_id: &str) -> Result<(), WebhookError> {
        let now = chrono::Utc::now().to_rfc3339();
        sqlx::query(
            "UPDATE webhook_deliveries
             SET status = 'delivered', attempt_count = attempt_count + 1, updated_at = ?
             WHERE id = ? AND status = 'sending'",
        )
        .bind(now)
        .bind(delivery_id)
        .execute(self.pool)
        .await?;
        Ok(())
    }

    pub async fn schedule_retry(
        &self,
        delivery_id: &str,
        attempts: i64,
        error: &str,
    ) -> Result<(), WebhookError> {
        let next_attempt = attempts + 1;
        let status = if next_attempt >= 5 {
            "failed"
        } else {
            "pending"
        };
        // The settings changed while this attempt was in flight: the retry
        // would go out under settings it was not built for.
        let delay_seconds = 2_i64.pow(next_attempt.clamp(1, 5) as u32) * 30;
        let now = chrono::Utc::now();
        let next_at = (now + chrono::Duration::seconds(delay_seconds)).to_rfc3339();
        let now = now.to_rfc3339();
        sqlx::query(
            "UPDATE webhook_deliveries
             SET status = CASE WHEN config_revision <> (SELECT config_revision FROM local_webhooks
                                                         WHERE id = webhook_id)
                               THEN 'superseded' ELSE ? END,
                 attempt_count = ?, next_attempt_at = ?, last_error = ?, updated_at = ?
             WHERE id = ? AND status = 'sending'",
        )
        .bind(status)
        .bind(next_attempt)
        .bind(next_at)
        .bind(error)
        .bind(now)
        .bind(delivery_id)
        .execute(self.pool)
        .await?;
        Ok(())
    }
}

#[derive(FromRow)]
struct ThreadState {
    id: String,
    account_id: String,
    workflow_state: Option<String>,
    snooze_until: Option<String>,
}

#[derive(FromRow)]
struct DueWebhookDeliveryRow {
    id: String,
    event_name: String,
    idempotency_key: String,
    payload_json: String,
    attempt_count: i64,
    url: String,
    secret: Option<String>,
}

impl From<DueWebhookDeliveryRow> for DueWebhookDelivery {
    fn from(row: DueWebhookDeliveryRow) -> Self {
        Self {
            id: row.id,
            event_name: row.event_name,
            idempotency_key: row.idempotency_key,
            payload_json: row.payload_json,
            attempt_count: row.attempt_count,
            url: row.url,
            secret: row.secret,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::sqlite::SqlitePoolOptions;

    #[test]
    fn sender_rules_that_cannot_be_read_permit_nobody() {
        let unreadable = WebhookFilter {
            senders: vec!["not an address".into()],
            ..WebhookFilter::default()
        };
        assert!(!SenderRules::of(&unreadable).permit(Some("a@example.org")));
        assert!(SenderRules::of(&WebhookFilter::default()).permit(None));
    }

    async fn pool() -> SqlitePool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        crate::db::init(&pool).await.unwrap();
        pool
    }

    fn request(events: &[&str]) -> WebhookUpsertRequest {
        WebhookUpsertRequest {
            id: None,
            name: Some("Hook".into()),
            url: "https://example.test/hook".into(),
            events: events.iter().map(|event| event.to_string()).collect(),
            enabled: true,
            secret: Some("s3cret".into()),
            clear_secret: false,
            filter: None,
            include_preview: None,
        }
    }

    fn message(account: &str, from: &str) -> serde_json::Value {
        serde_json::json!({
            "account_id": account, "from_address": from,
            "subject": "Hi", "preview": "private body text",
        })
    }

    async fn queued(pool: &SqlitePool) -> Vec<String> {
        sqlx::query_scalar("SELECT payload_json FROM webhook_deliveries")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_new_webhook_gets_no_preview_and_the_secret_can_be_dropped() {
        let pool = pool().await;
        let repo = WebhookRepository::new(&pool);
        let saved = repo.upsert(request(&["message.received"])).await.unwrap();
        assert_eq!((saved.include_preview, saved.has_secret), (0, 1));

        repo.enqueue_deliveries("message.received", "k", &message("a1", "x@y.test"))
            .await
            .unwrap();
        let bodies = queued(&pool).await;
        assert_eq!(bodies.len(), 1);
        assert!(!bodies[0].contains("private body text"));
        assert!(bodies[0].contains("\"subject\""));

        // No secret in the request keeps it; clear_secret drops it.
        let mut keep = request(&["message.received"]);
        keep.id = Some(saved.id.clone());
        keep.secret = None;
        assert_eq!(repo.upsert(keep.clone()).await.unwrap().has_secret, 1);
        // A bare toggle keeps name, filter and preview choice too.
        assert_eq!(repo.upsert(keep.clone()).await.unwrap().name, "Hook");
        keep.clear_secret = true;
        assert_eq!(repo.upsert(keep).await.unwrap().has_secret, 0);
    }

    #[tokio::test]
    async fn the_preview_goes_only_to_webhooks_that_opted_in() {
        let pool = pool().await;
        let repo = WebhookRepository::new(&pool);
        let mut with_preview = request(&["message.received"]);
        with_preview.include_preview = Some(true);
        repo.upsert(with_preview).await.unwrap();
        repo.enqueue_deliveries("message.received", "k", &message("a1", "x@y.test"))
            .await
            .unwrap();
        assert!(queued(&pool).await[0].contains("private body text"));
    }

    #[tokio::test]
    async fn filters_narrow_by_account_and_sender() {
        let pool = pool().await;
        let repo = WebhookRepository::new(&pool);
        let mut hook = request(&["message.received", "thread.updated"]);
        hook.filter = Some(WebhookFilter {
            account_ids: vec!["a1".into()],
            senders: vec!["@Boss.test".into()],
            folders: vec![],
        });
        repo.upsert(hook).await.unwrap();

        for (account, from) in [("a2", "me@boss.test"), ("a1", "me@else.test")] {
            repo.enqueue_deliveries("message.received", "k", &message(account, from))
                .await
                .unwrap();
        }
        // A thread nothing is known about has no sender to match.
        repo.enqueue_deliveries(
            "thread.updated",
            "k",
            &serde_json::json!({"thread_ids": ["t"]}),
        )
        .await
        .unwrap();
        assert!(queued(&pool).await.is_empty());

        repo.enqueue_deliveries("message.received", "k", &message("a1", "Me@Boss.test"))
            .await
            .unwrap();
        assert_eq!(queued(&pool).await.len(), 1);
    }

    async fn seed_thread(pool: &SqlitePool, thread: &str, messages: &[(&str, &str, i64)]) {
        sqlx::query(
            "INSERT OR IGNORE INTO accounts (id, display_name, email, provider, config,
                 credentials_ref, created_at, updated_at)
             VALUES ('a1', 'A', 'me@mine.test', 'imap', '{}', '', '', '')",
        )
        .execute(pool)
        .await
        .unwrap();
        for folder in ["inbox", "spam"] {
            sqlx::query(
                "INSERT OR IGNORE INTO folders (id, account_id, name, full_path, folder_type,
                     remote_id, created_at, updated_at)
                 VALUES (?1, 'a1', ?1, ?1, ?1, ?1, '', '')",
            )
            .bind(folder)
            .execute(pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO threads (id, account_id, subject, last_message_date, created_at, updated_at)
             VALUES (?, 'a1', 'S', '', '', '')",
        )
        .bind(thread)
        .execute(pool)
        .await
        .unwrap();
        for (index, (from, folder, draft)) in messages.iter().enumerate() {
            sqlx::query(
                "INSERT INTO messages (id, account_id, folder_id, thread_id, from_address,
                     to_addresses, date, is_draft, created_at, updated_at)
                 VALUES (?, 'a1', ?, ?, ?, '[]', '', ?, '', '')",
            )
            .bind(format!("{thread}-{index}"))
            .bind(folder)
            .bind(thread)
            .bind(from)
            .bind(draft)
            .execute(pool)
            .await
            .unwrap();
        }
    }

    /// The thread ids each queued `thread.updated` carries.
    async fn queued_threads(pool: &SqlitePool) -> Vec<serde_json::Value> {
        queued(pool)
            .await
            .iter()
            .map(|body| {
                serde_json::from_str::<serde_json::Value>(body).unwrap()["thread_ids"].clone()
            })
            .collect()
    }

    #[tokio::test]
    async fn a_sender_filter_admits_the_threads_that_sender_wrote_in() {
        let pool = pool().await;
        let repo = WebhookRepository::new(&pool);
        let mut hook = request(&["thread.updated"]);
        hook.filter = Some(WebhookFilter {
            senders: vec!["@boss.test".into()],
            ..Default::default()
        });
        repo.upsert(hook).await.unwrap();
        seed_thread(
            &pool,
            "replied",
            &[("me@mine.test", "inbox", 0), ("Ann@BOSS.test", "inbox", 0)],
        )
        .await;
        seed_thread(&pool, "other", &[("x@boss.test.evil", "inbox", 0)]).await;
        seed_thread(&pool, "draft-only", &[("me@boss.test", "inbox", 1)]).await;

        repo.enqueue_deliveries(
            "thread.updated",
            "k",
            &serde_json::json!({"thread_ids": ["other", "replied", "draft-only"]}),
        )
        .await
        .unwrap();

        assert_eq!(
            queued_threads(&pool).await,
            [serde_json::json!(["replied"])]
        );
    }

    #[tokio::test]
    async fn sender_and_folder_must_match_the_same_message() {
        let pool = pool().await;
        let repo = WebhookRepository::new(&pool);
        let mut hook = request(&["thread.updated"]);
        hook.filter = Some(WebhookFilter {
            senders: vec!["ann@boss.test".into()],
            folders: vec!["inbox".into()],
            ..Default::default()
        });
        repo.upsert(hook).await.unwrap();
        seed_thread(
            &pool,
            "split",
            &[("ann@boss.test", "spam", 0), ("me@mine.test", "inbox", 0)],
        )
        .await;
        seed_thread(&pool, "both", &[("ann@boss.test", "inbox", 0)]).await;

        repo.enqueue_deliveries(
            "thread.updated",
            "k",
            &serde_json::json!({"thread_ids": ["split", "both"]}),
        )
        .await
        .unwrap();

        assert_eq!(queued_threads(&pool).await, [serde_json::json!(["both"])]);
    }

    #[tokio::test]
    async fn the_summary_follows_the_latest_delivery_and_history_is_pruned() {
        let pool = pool().await;
        let repo = WebhookRepository::new(&pool);
        let saved = repo.upsert(request(&["thread.updated"])).await.unwrap();
        assert_eq!(saved.last_delivery_status, None);

        repo.record_test(&saved.id, Some("http 500")).await.unwrap();
        let listed = &repo.list().await.unwrap()[0];
        assert_eq!(listed.last_delivery_status.as_deref(), Some("failed"));
        assert_eq!(listed.last_error.as_deref(), Some("http 500"));
        assert_eq!(listed.failed_count, 1);

        repo.record_test(&saved.id, None).await.unwrap();
        assert_eq!(repo.deliveries(&saved.id, 10).await.unwrap().len(), 2);

        sqlx::query("UPDATE webhook_deliveries SET updated_at = '2020-01-01T00:00:00Z'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(repo.prune().await.unwrap(), 2);
    }
}
