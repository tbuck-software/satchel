use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::commands::error::{CommandError, CommandResult};
use satchel_core::db::webhooks::{
    WebhookDeliveryRecord, WebhookError, WebhookFilter, WebhookRecord, WebhookRepository,
    WebhookUpsertRequest, WEBHOOK_EVENTS,
};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/webhooks/")
)]
pub struct WebhookDto {
    pub id: String,
    pub name: String,
    pub url: String,
    pub events_json: String,
    pub enabled: i64,
    /// The stored filter, already parsed; `None` when `filter_unreadable`.
    pub filter: Option<WebhookFilter>,
    /// The stored filter cannot be read. It is treated as blocking, never as
    /// "no filter"; the editor must offer a repair before it saves.
    pub filter_unreadable: bool,
    pub include_preview: i64,
    /// Whether a signing secret is stored. The secret itself never leaves the backend.
    pub has_secret: bool,
    pub last_delivery_at: Option<String>,
    /// `delivered` or `failed`; `None` before the first attempt.
    pub last_delivery_status: Option<String>,
    /// A code: `http <status>`, `timeout`, `connect` or `request`.
    pub last_error: Option<String>,
    pub failed_count: i64,
    pub pending_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

impl From<WebhookRecord> for WebhookDto {
    fn from(record: WebhookRecord) -> Self {
        Self {
            id: record.id,
            name: record.name,
            url: record.url,
            events_json: record.events_json,
            enabled: record.enabled,
            filter_unreadable: record.filter.is_none(),
            filter: record.filter,
            include_preview: record.include_preview,
            has_secret: record.has_secret != 0,
            last_delivery_at: record.last_delivery_at,
            last_delivery_status: record.last_delivery_status,
            last_error: record.last_error,
            failed_count: record.failed_count,
            pending_count: record.pending_count,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/webhooks/")
)]
pub struct WebhookDeliveryDto {
    pub id: String,
    pub event_name: String,
    pub status: String,
    pub attempt_count: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

impl From<WebhookDeliveryRecord> for WebhookDeliveryDto {
    fn from(record: WebhookDeliveryRecord) -> Self {
        Self {
            id: record.id,
            event_name: record.event_name,
            status: record.status,
            attempt_count: record.attempt_count,
            last_error: record.last_error,
            created_at: record.created_at,
            updated_at: record.updated_at,
        }
    }
}

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/webhooks/", optional_fields = nullable))]
pub struct WebhookInput {
    pub id: Option<String>,
    /// Without one the stored name stays.
    #[serde(default)]
    pub name: Option<String>,
    pub url: String,
    pub events: Vec<String>,
    pub enabled: bool,
    /// Without one the stored secret stays.
    pub secret: Option<String>,
    #[serde(default)]
    pub clear_secret: bool,
    /// Without one the stored filter stays.
    #[serde(default)]
    pub filter: Option<WebhookFilter>,
    /// Without one the stored choice stays (off for a new webhook).
    #[serde(default)]
    pub include_preview: Option<bool>,
}

pub(crate) fn validate_webhook_url(url: &str) -> CommandResult<()> {
    let valid = reqwest::Url::parse(url).is_ok_and(|url| match url.scheme() {
        "https" => true,
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1")),
        _ => false,
    });
    if !valid {
        return Err(CommandError::new("backend.errors.webhookUrlInvalid"));
    }
    Ok(())
}

pub(crate) fn webhook_error_key(error: WebhookError) -> String {
    match error {
        WebhookError::PayloadSerialization(error) => {
            tracing::error!(error = ?error, "webhook payload serialization failed");
        }
        WebhookError::Persistence(error) => {
            tracing::error!(error = ?error, "webhook persistence failed");
        }
    }
    "backend.errors.webhookPersistenceFailed".to_owned()
}

impl From<WebhookError> for CommandError {
    fn from(error: WebhookError) -> Self {
        Self::new(webhook_error_key(error))
    }
}

#[tauri::command]
pub async fn list_webhooks(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<WebhookDto>> {
    WebhookRepository::new(pool.inner().as_ref())
        .list()
        .await
        .map(|rows| rows.into_iter().map(Into::into).collect())
        .map_err(Into::into)
}

#[tauri::command]
pub async fn upsert_webhook(
    pool: tauri::State<'_, SqlitePool>,
    input: WebhookInput,
) -> CommandResult<WebhookDto> {
    validate_webhook_url(&input.url)?;
    if input
        .events
        .iter()
        .any(|event| !WEBHOOK_EVENTS.contains(&event.as_str()))
    {
        return Err(CommandError::new("backend.errors.webhookEventInvalid"));
    }
    let invalid_name = input
        .name
        .as_deref()
        .is_some_and(|name| name.chars().count() > 80 || name.chars().any(char::is_control));
    if invalid_name {
        return Err(CommandError::new("backend.errors.webhookNameInvalid"));
    }

    let filter = match input.filter {
        Some(filter) if !filter.is_valid() => {
            return Err(CommandError::new("backend.errors.webhookFilterInvalid"));
        }
        Some(filter) => Some(filter.normalized()),
        None => None,
    };

    WebhookRepository::new(pool.inner())
        .upsert(WebhookUpsertRequest {
            id: input.id,
            name: input.name,
            url: input.url,
            events: input.events,
            enabled: input.enabled,
            secret: input.secret,
            clear_secret: input.clear_secret,
            filter,
            include_preview: input.include_preview,
        })
        .await
        .map(Into::into)
        .map_err(Into::into)
}

#[tauri::command]
pub async fn list_webhook_deliveries(
    pool: tauri::State<'_, crate::db::ReadPool>,
    id: String,
    limit: Option<i64>,
) -> CommandResult<Vec<WebhookDeliveryDto>> {
    WebhookRepository::new(pool.inner().as_ref())
        .deliveries(&id, limit.unwrap_or(20))
        .await
        .map(|rows| rows.into_iter().map(Into::into).collect())
        .map_err(Into::into)
}

/// Sends one signed test request and reports whether the endpoint accepted it.
#[tauri::command]
pub async fn test_webhook(pool: tauri::State<'_, SqlitePool>, id: String) -> CommandResult<()> {
    crate::sync::maintenance::send_test_webhook(pool.inner(), &id)
        .await
        .map_err(|code| CommandError::new(webhook_test_error_key(&code)))
}

fn webhook_test_error_key(code: &str) -> &'static str {
    match code {
        "timeout" => "backend.errors.webhookTestTimeout",
        "connect" => "backend.errors.webhookTestConnect",
        c if c.starts_with("http ") => "backend.errors.webhookTestRejected",
        _ => "backend.errors.webhookTestFailed",
    }
}

#[tauri::command]
pub async fn delete_webhook(pool: tauri::State<'_, SqlitePool>, id: String) -> CommandResult<()> {
    WebhookRepository::new(pool.inner())
        .delete(&id)
        .await
        .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistence_errors_use_a_stable_key_without_sql_details() {
        let detail = "near SELECT: secret webhook SQL";
        let error = CommandError::from(WebhookError::Persistence(sqlx::Error::Protocol(
            detail.into(),
        )));
        let serialized = serde_json::to_value(error).expect("command error JSON");

        assert_eq!(
            serialized,
            serde_json::json!({ "key": "backend.errors.webhookPersistenceFailed" })
        );
        assert!(!serialized.to_string().contains(detail));
    }

    #[test]
    fn serializable_webhook_dto_does_not_contain_a_secret() {
        let serialized = serde_json::to_value(WebhookDto {
            id: "wh-1".into(),
            name: "hook".into(),
            url: "https://example.test/hook".into(),
            events_json: "[\"message.received\"]".into(),
            enabled: 1,
            filter: Some(WebhookFilter::default()),
            filter_unreadable: false,
            include_preview: 0,
            has_secret: true,
            last_delivery_at: None,
            last_delivery_status: None,
            last_error: None,
            failed_count: 0,
            pending_count: 0,
            created_at: "2026-01-01".into(),
            updated_at: "2026-01-01".into(),
        })
        .expect("webhook DTO JSON");

        assert!(!serialized.to_string().contains("\"secret\""));
    }

    #[test]
    fn invalid_url_uses_a_stable_key() {
        let error = validate_webhook_url("ftp://example.test").expect_err("invalid URL");
        assert_eq!(error.key, "backend.errors.webhookUrlInvalid");
    }

    #[test]
    fn accepts_https_and_exact_loopback_http_hosts() {
        assert!(validate_webhook_url("https://hooks.example.test/events").is_ok());
        assert!(validate_webhook_url("http://localhost:8799/events").is_ok());
        assert!(validate_webhook_url("http://127.0.0.1:8799/events").is_ok());
    }

    #[test]
    fn rejects_http_host_prefix_confusion() {
        for url in [
            "http://localhost.attacker.example/events",
            "http://127.0.0.1.evil/events",
            "http://localhost@attacker.example/events",
        ] {
            let error = validate_webhook_url(url).expect_err("remote HTTP URL");
            assert_eq!(error.key, "backend.errors.webhookUrlInvalid");
        }
    }
}
