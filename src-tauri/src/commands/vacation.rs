use chrono::{DateTime, Utc};
use reqwest::{Response, StatusCode};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::future::Future;

use crate::commands::error::{CommandError, CommandResult};
use crate::utils::oauth::{
    access_token_from_account_config, fresh_account_config_for_provider, google_scope_granted,
    outlook_scope_granted, OAuthProvider, GOOGLE_SETTINGS_SCOPE, OUTLOOK_RULES_SCOPE,
};
use satchel_core::accounts::AccountConfig;
use satchel_core::db::accounts::AccountRepository;
use satchel_core::db::vacation::{
    VacationError, VacationRepository, VacationSettingsRecord, VacationSettingsUpdate,
};
use satchel_core::server_rules::remote::{failure, SCOPE_MISSING};
use satchel_core::sync::errors::SyncError;

// Keep a provider response and its cache update ordered with other saves.
static SAVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Debug, Clone, Deserialize, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/vacation/")
)]
pub struct VacationInput {
    pub account_id: String,
    pub enabled: bool,
    #[serde(default)]
    pub subject: Option<String>,
    pub body: String,
    /// RFC3339; vacation reply only fires while now() is in [starts_at, ends_at).
    #[serde(default)]
    pub starts_at: Option<String>,
    #[serde(default)]
    pub ends_at: Option<String>,
    /// Restrict replies to known contacts (external recipients on Outlook).
    #[serde(default)]
    pub only_contacts: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/vacation/")
)]
pub struct VacationDto {
    pub account_id: String,
    pub enabled: i64,
    pub subject: Option<String>,
    pub body: String,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub only_contacts: i64,
    pub updated_at: String,
    pub remote_confirmed: bool,
}

impl From<VacationSettingsRecord> for VacationDto {
    fn from(record: VacationSettingsRecord) -> Self {
        Self {
            account_id: record.account_id,
            enabled: record.enabled,
            subject: record.subject,
            body: record.body,
            starts_at: record.starts_at,
            ends_at: record.ends_at,
            only_contacts: record.only_contacts,
            updated_at: record.updated_at,
            remote_confirmed: record.remote_confirmed,
        }
    }
}

#[tauri::command]
pub async fn get_vacation(
    pool: tauri::State<'_, crate::db::ReadPool>,
    account_id: String,
) -> CommandResult<Option<VacationDto>> {
    VacationRepository::new(pool.inner().as_ref())
        .get(&account_id)
        .await
        .map(|record| record.map(Into::into))
        .map_err(CommandError::from)
}

#[tauri::command]
pub async fn set_vacation(
    pool: tauri::State<'_, SqlitePool>,
    input: VacationInput,
) -> CommandResult<VacationDto> {
    let _guard = SAVE_LOCK.lock().await;
    let pool = pool.inner();
    let repo = VacationRepository::new(pool);
    let account = AccountRepository::new(pool)
        .load_provider_config(&input.account_id)
        .await
        .map_err(CommandError::from)?
        .ok_or_else(|| CommandError::new("backend.errors.accountNotFound"))?;
    let window = VacationWindow::parse(&input, &account.provider)?;
    let update = VacationSettingsUpdate {
        account_id: input.account_id.clone(),
        enabled: input.enabled,
        subject: input.subject.clone(),
        body: input.body.clone(),
        starts_at: window.start.map(|value| value.to_rfc3339()),
        ends_at: window.end.map(|value| value.to_rfc3339()),
        only_contacts: input.only_contacts,
    };

    if account.provider == "imap" {
        // The Sieve compiler reads the saved settings and can retry the script.
        let saved = repo.save(update).await?;
        crate::commands::server_rules::push_vacation(pool, &input.account_id, input.enabled)
            .await?;
        let confirmed = repo
            .get(&input.account_id)
            .await?
            .filter(|row| row.remote_confirmed && row.updated_at == saved.updated_at)
            .ok_or_else(|| CommandError::new("backend.errors.serverRules.vacationUnsupported"))?;
        return Ok(confirmed.into());
    }

    let provider = OAuthProvider::parse(&account.provider)
        .map_err(|_| CommandError::new("backend.errors.vacationUnsupportedProvider"))?;
    let record = save_provider_vacation(&repo, update, provider, &account.config, async {
        let config = fresh_account_config_for_provider(pool, &input.account_id, provider)
            .await
            .map_err(|error| map_remote_update_error(error.encoded()))?;
        require_vacation_scope(provider, &config)?;
        let token = access_token_from_account_config(provider, &config)
            .await
            .map_err(|error| map_remote_update_error(error.encoded()))?;
        match provider {
            OAuthProvider::Gmail => push_gmail_vacation(&token, &input, &window).await,
            OAuthProvider::Outlook => push_outlook_vacation(&token, &input, &window).await,
        }
    })
    .await?;
    Ok(record.into())
}

#[derive(Debug)]
struct VacationWindow {
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
}

impl VacationWindow {
    fn parse(input: &VacationInput, provider: &str) -> CommandResult<Self> {
        let start = Self::parse_bound(input.starts_at.as_deref())?;
        let end = Self::parse_bound(input.ends_at.as_deref())?;
        if provider == "outlook" && start.is_some() != end.is_some() {
            return Err(CommandError::new(
                "backend.errors.vacationOutlookWindowRequired",
            ));
        }
        if start.zip(end).is_some_and(|(start, end)| start >= end) {
            return Err(CommandError::new(
                "backend.errors.vacationInvalidWindowOrder",
            ));
        }
        Ok(Self { start, end })
    }

    fn parse_bound(value: Option<&str>) -> CommandResult<Option<DateTime<Utc>>> {
        value
            .map(|value| {
                DateTime::parse_from_rfc3339(value)
                    .map(|parsed| parsed.with_timezone(&Utc))
                    .map_err(|_| CommandError::new("backend.errors.vacationInvalidDateTime"))
            })
            .transpose()
    }
}

const PERMISSION_REQUIRED: &str = "backend.errors.vacationPermissionRequired";

fn require_vacation_scope(provider: OAuthProvider, config: &AccountConfig) -> CommandResult<()> {
    let granted = match provider {
        OAuthProvider::Gmail => {
            google_scope_granted(config.as_str(), GOOGLE_SETTINGS_SCOPE) == Some(true)
        }
        OAuthProvider::Outlook => outlook_scope_granted(config.as_str(), OUTLOOK_RULES_SCOPE),
    };
    if granted {
        Ok(())
    } else {
        Err(CommandError::new(PERMISSION_REQUIRED))
    }
}

async fn save_provider_vacation(
    repo: &VacationRepository<'_>,
    update: VacationSettingsUpdate,
    provider: OAuthProvider,
    config: &AccountConfig,
    push: impl Future<Output = CommandResult<()>>,
) -> CommandResult<VacationSettingsRecord> {
    require_vacation_scope(provider, config)?;
    repo.mark_remote_unconfirmed(&update.account_id).await?;
    push.await?;
    Ok(repo.save_remote_confirmed(update).await?)
}

fn map_remote_update_error(error: impl ToString) -> CommandError {
    let detail = error.to_string();
    tracing::error!(%detail, "vacation remote update failed");
    CommandError::new("backend.errors.vacationRemoteUpdateFailed")
}

async fn push_gmail_vacation(
    token: &str,
    input: &VacationInput,
    window: &VacationWindow,
) -> CommandResult<()> {
    let mut payload = serde_json::json!({
        "enableAutoReply": input.enabled,
        "responseSubject": input.subject.clone().unwrap_or_else(|| "Out of Office".into()),
        "responseBodyPlainText": input.body,
        "restrictToContacts": input.only_contacts,
    });
    if let Some(start) = window.start {
        payload["startTime"] = start.timestamp_millis().to_string().into();
    }
    if let Some(end) = window.end {
        payload["endTime"] = end.timestamp_millis().to_string().into();
    }
    let client = satchel_core::utils::http::client();
    let response = client
        .put("https://gmail.googleapis.com/gmail/v1/users/me/settings/vacation")
        .bearer_auth(token)
        .json(&payload)
        .send()
        .await
        .map_err(map_remote_update_error)?;
    check_provider_response(OAuthProvider::Gmail, response).await
}

impl From<VacationError> for CommandError {
    fn from(error: VacationError) -> Self {
        tracing::error!(error = ?error, "vacation settings persistence failed");
        Self::new("backend.errors.vacationPersistenceFailed")
    }
}

async fn push_outlook_vacation(
    token: &str,
    input: &VacationInput,
    window: &VacationWindow,
) -> CommandResult<()> {
    let payload = outlook_payload(input, window);
    let client = satchel_core::utils::http::client();
    let response = client
        .patch("https://graph.microsoft.com/v1.0/me/mailboxSettings")
        .bearer_auth(token)
        .json(&payload)
        .send()
        .await
        .map_err(map_remote_update_error)?;
    check_provider_response(OAuthProvider::Outlook, response).await
}

fn outlook_payload(input: &VacationInput, window: &VacationWindow) -> serde_json::Value {
    let schedule = window.start.zip(window.end).filter(|_| input.enabled);
    let status = match (input.enabled, schedule) {
        (false, _) => "disabled",
        (true, Some(_)) => "scheduled",
        (true, None) => "alwaysEnabled",
    };
    let mut auto_reply = serde_json::json!({
        "status": status,
        "internalReplyMessage": input.body,
        "externalReplyMessage": input.body,
        "externalAudience": if input.only_contacts { "contactsOnly" } else { "all" },
    });
    if let Some((start, end)) = schedule {
        let graph_time = |time: DateTime<Utc>| {
            serde_json::json!({
                "dateTime": time.naive_utc().format("%Y-%m-%dT%H:%M:%S%.f").to_string(),
                "timeZone": "UTC",
            })
        };
        auto_reply["scheduledStartDateTime"] = graph_time(start);
        auto_reply["scheduledEndDateTime"] = graph_time(end);
    }
    serde_json::json!({ "automaticRepliesSetting": auto_reply })
}

async fn check_provider_response(provider: OAuthProvider, response: Response) -> CommandResult<()> {
    let status = response.status();
    let detail = if status == StatusCode::FORBIDDEN {
        response.text().await.unwrap_or_default()
    } else {
        String::new()
    };
    check_provider_status(provider, status, &detail)
}

fn check_provider_status(
    provider: OAuthProvider,
    status: StatusCode,
    detail: &str,
) -> CommandResult<()> {
    match status {
        StatusCode::UNAUTHORIZED => Err(CommandError::new(PERMISSION_REQUIRED)),
        StatusCode::FORBIDDEN
            if matches!(
                failure(provider.as_str(), "vacation", status.as_u16(), detail),
                SyncError::Permanent(key) if key == SCOPE_MISSING
            ) =>
        {
            Err(CommandError::new(PERMISSION_REQUIRED))
        }
        status if status.is_success() => Ok(()),
        status => Err(map_remote_update_error(status)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(enabled: bool) -> VacationInput {
        VacationInput {
            account_id: "account".into(),
            enabled,
            subject: Some("Away".into()),
            body: "Vacation reply".into(),
            starts_at: None,
            ends_at: None,
            only_contacts: false,
        }
    }

    fn update(enabled: bool) -> VacationSettingsUpdate {
        let input = input(enabled);
        VacationSettingsUpdate {
            account_id: input.account_id,
            enabled: input.enabled,
            subject: input.subject,
            body: input.body,
            starts_at: input.starts_at,
            ends_at: input.ends_at,
            only_contacts: input.only_contacts,
        }
    }

    async fn database() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("../crates/satchel-core/src/db/migrations")
            .run(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO accounts
                (id, display_name, email, provider, config, credentials_ref,
                 sync_state, color, is_active, created_at, updated_at)
             VALUES ('account', 'Account', 'me@example.test', 'gmail', '{}',
                 'encrypted-in-config', '{}', '#123456', 1, '2026-01-01', '2026-01-01')",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    fn config(scopes: &str) -> AccountConfig {
        AccountConfig::from_plaintext(
            serde_json::json!({ "oauth": { "scope": scopes } }).to_string(),
        )
    }

    #[tokio::test]
    async fn settings_scopes_are_required_for_enabling_and_disabling_on_both_providers() {
        let pool = database().await;
        let repo = VacationRepository::new(&pool);
        for provider in [OAuthProvider::Gmail, OAuthProvider::Outlook] {
            for enabled in [true, false] {
                let result = save_provider_vacation(
                    &repo,
                    update(enabled),
                    provider,
                    &config("Mail.ReadWrite https://mail.google.com/"),
                    async { panic!("must not attempt a remote update without the required grant") },
                )
                .await;
                assert_eq!(result.unwrap_err().key, PERMISSION_REQUIRED);
                assert_eq!(repo.get("account").await.unwrap(), None);
            }
        }
    }

    #[tokio::test]
    async fn rejected_updates_leave_the_saved_reply_uncertain_in_both_directions() {
        let pool = database().await;
        let repo = VacationRepository::new(&pool);
        let provider = OAuthProvider::Gmail;
        let config = config(GOOGLE_SETTINGS_SCOPE);
        // A failed first write still leaves a durable indication.
        let result = save_provider_vacation(&repo, update(true), provider, &config, async {
            check_provider_status(provider, StatusCode::FORBIDDEN, "Insufficient Permission")
        })
        .await;
        assert_eq!(result.unwrap_err().key, PERMISSION_REQUIRED);
        let first = repo.get("account").await.unwrap().unwrap();
        assert_eq!(first.enabled, 0);
        assert!(first.body.is_empty());
        assert!(!first.remote_confirmed);

        for enabled in [true, false] {
            let previous =
                save_provider_vacation(&repo, update(!enabled), provider, &config, async {
                    Ok(())
                })
                .await
                .unwrap();
            assert!(previous.remote_confirmed);
            let mut attempted = update(enabled);
            attempted.body = "Unsent reply".into();
            let result = save_provider_vacation(&repo, attempted, provider, &config, async {
                check_provider_status(provider, StatusCode::SERVICE_UNAVAILABLE, "")
            })
            .await;
            assert_eq!(
                result.unwrap_err().key,
                "backend.errors.vacationRemoteUpdateFailed"
            );
            let reloaded = repo.get("account").await.unwrap().unwrap();
            assert_eq!(
                reloaded,
                VacationSettingsRecord {
                    remote_confirmed: false,
                    ..previous
                }
            );
        }
    }

    #[test]
    fn a_quota_refusal_does_not_prompt_for_a_new_grant() {
        let error = check_provider_status(
            OAuthProvider::Gmail,
            StatusCode::FORBIDDEN,
            "userRateLimitExceeded",
        )
        .unwrap_err();
        assert_eq!(error.key, "backend.errors.vacationRemoteUpdateFailed");
    }

    #[test]
    fn parses_utc_instants_and_rejects_malformed_and_reversed_windows() {
        let mut input = input(true);
        input.starts_at = Some("2026-07-10T09:30:00+02:00".into());
        assert!(VacationWindow::parse(&input, "imap").is_ok());
        assert_eq!(
            VacationWindow::parse(&input, "outlook").unwrap_err().key,
            "backend.errors.vacationOutlookWindowRequired"
        );
        input.ends_at = Some("2026-07-10T07:30:00Z".into());
        assert_eq!(
            VacationWindow::parse(&input, "gmail").unwrap_err().key,
            "backend.errors.vacationInvalidWindowOrder"
        );
        input.ends_at = Some("2026-07-10T08:30:00".into());
        assert_eq!(
            VacationWindow::parse(&input, "gmail").unwrap_err().key,
            "backend.errors.vacationInvalidDateTime"
        );
        input.ends_at = Some("2026-07-10T08:30:00Z".into());
        let window = VacationWindow::parse(&input, "outlook").unwrap();
        let payload = outlook_payload(&input, &window);
        let replies = &payload["automaticRepliesSetting"];
        assert_eq!(replies["status"], "scheduled");
        assert_eq!(
            replies["scheduledStartDateTime"],
            serde_json::json!({ "dateTime": "2026-07-10T07:30:00", "timeZone": "UTC" })
        );
        assert_eq!(
            replies["scheduledEndDateTime"],
            serde_json::json!({ "dateTime": "2026-07-10T08:30:00", "timeZone": "UTC" })
        );
    }

    #[test]
    fn persistence_errors_use_a_stable_redacted_key() {
        let detail = "near SELECT: secret vacation SQL";
        let error = CommandError::from(VacationError::Persistence(sqlx::Error::Protocol(
            detail.into(),
        )));
        let serialized = serde_json::to_value(error).expect("command error JSON");
        assert_eq!(
            serialized,
            serde_json::json!({ "key": "backend.errors.vacationPersistenceFailed" })
        );
        assert!(!serialized.to_string().contains(detail));
    }

    #[test]
    fn remote_errors_use_a_stable_redacted_key() {
        let detail = "provider returned secret response details";
        let error = map_remote_update_error(detail);
        let serialized = serde_json::to_value(error).expect("command error JSON");
        assert_eq!(
            serialized,
            serde_json::json!({ "key": "backend.errors.vacationRemoteUpdateFailed" })
        );
        assert!(!serialized.to_string().contains(detail));
    }
}
