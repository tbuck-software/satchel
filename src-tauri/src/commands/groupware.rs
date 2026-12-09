use serde::Deserialize;
use sqlx::{FromRow, SqlitePool};

use crate::commands::error::{CommandError, CommandResult};
use crate::providers::dav::{self, GroupwareSyncSummary};

const GROUPWARE_SYNC_ERROR_KEY: &str = "backend.errors.groupwareSyncFailed";

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/groupware/", optional_fields = nullable))]
pub struct ConfigureGroupwareInput {
    pub account_id: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub caldav_server: Option<String>,
    #[serde(default)]
    pub carddav_server: Option<String>,
}
satchel_core::impl_redacted_debug!(ConfigureGroupwareInput { account_id, username, caldav_server, carddav_server; secret: password });

#[derive(Debug, FromRow)]
struct GroupwareAccountRow {
    id: String,
    email: String,
    config: String,
}

#[tauri::command]
pub async fn configure_groupware(
    app: tauri::AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    input: ConfigureGroupwareInput,
) -> CommandResult<GroupwareSyncSummary> {
    let username = input.username.trim();
    if username.is_empty() {
        return Err("GroupWise username is required".into());
    }
    if input.password.is_empty() {
        return Err("GroupWise password is required".into());
    }

    let caldav =
        dav::optional_dav_config(input.caldav_server.as_deref(), username, &input.password)?;
    let carddav =
        dav::optional_dav_config(input.carddav_server.as_deref(), username, &input.password)?;
    if caldav.is_none() && carddav.is_none() {
        return Err("at least one CalDAV or CardDAV server is required".into());
    }

    if let Some(config) = caldav.as_ref() {
        dav::probe_dav_config(config, true).await?;
    }
    if let Some(config) = carddav.as_ref() {
        dav::probe_dav_config(config, false).await?;
    }

    let config = crate::db::accounts::AccountRepository::new(pool.inner())
        .update_dav_config(&input.account_id, caldav, carddav, true)
        .await?;

    let synced = dav::sync_groupware_account(pool.inner(), &input.account_id, &config).await;
    // Also after a failure: part of the calendar may have been written.
    crate::sync::calendar_reminders::reconcile(pool.inner(), &app).await;
    let summary = synced?;
    crate::commands::tasks::announce(&app, &summary.task_summary);
    Ok(summary)
}

#[tauri::command]
pub async fn sync_groupware(
    app: tauri::AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    account_id: Option<String>,
) -> CommandResult<GroupwareSyncSummary> {
    let accounts = match account_id {
        Some(account_id) => sqlx::query_as::<_, GroupwareAccountRow>(
            "SELECT id, email, config FROM accounts WHERE id = ? AND is_active = 1",
        )
        .bind(account_id)
        .fetch_all(pool.inner())
        .await
        .map_err(|err| err.to_string())?,
        None => sqlx::query_as::<_, GroupwareAccountRow>(
            "SELECT id, email, config FROM accounts WHERE is_active = 1",
        )
        .fetch_all(pool.inner())
        .await
        .map_err(|err| err.to_string())?,
    };

    let total = crate::sync::calendar_reminders::reconciled(
        pool.inner(),
        &app,
        sync_accounts(pool.inner(), accounts),
    )
    .await?;
    crate::commands::tasks::announce(&app, &total.task_summary);
    Ok(total)
}

/// Sync each configured account; one that fails is reported, not fatal.
async fn sync_accounts(
    pool: &SqlitePool,
    accounts: Vec<GroupwareAccountRow>,
) -> CommandResult<GroupwareSyncSummary> {
    let mut total = GroupwareSyncSummary::default();
    for account in accounts {
        let config =
            crate::commands::accounts::decrypt_account_config(&account.id, &account.config)?;
        if !dav::has_configured_service(&config) {
            continue;
        }
        total.accounts_checked += 1;
        match dav::sync_groupware_account(pool, &account.id, &config).await {
            Ok(summary) => total.merge(summary),
            Err(error) => {
                tracing::warn!(
                    error = %error,
                    account_id = %account.id,
                    "groupware synchronization failed"
                );
                total.errors.push(
                    CommandError::new(GROUPWARE_SYNC_ERROR_KEY)
                        .with_param("account", account.email.as_str())
                        .encoded(),
                );
            }
        }
    }
    Ok(total)
}

#[cfg(test)]
mod secret_debug_tests {
    use serde_json::json;

    /// Inputs that carry a password or passphrase must not print it, e.g. in
    /// a `tracing` field or a panic message.
    #[test]
    fn inputs_with_secrets_print_redacted() {
        fn printed<T: std::fmt::Debug + serde::de::DeserializeOwned>(
            value: serde_json::Value,
        ) -> String {
            format!(
                "{:?}",
                serde_json::from_value::<T>(value).expect("valid input")
            )
        }
        let secret = "s3cr3t-value";
        let outputs = [
            printed::<super::ConfigureGroupwareInput>(
                json!({"account_id": "a", "username": "u", "password": secret}),
            ),
            printed::<crate::commands::onboarding::DiscoverAccountInput>(
                json!({"email": "a@b.test", "password": secret}),
            ),
            printed::<crate::commands::pgp::ImportPgpKeysInput>(
                json!({"armored_bundle": secret, "passphrase": secret}),
            ),
            printed::<crate::commands::pgp::ValidatePgpBundlePassphraseInput>(
                json!({"armored_bundle": secret, "passphrase": secret}),
            ),
            printed::<crate::commands::smime::ImportSmimePkcs12Input>(
                json!({"p12_base64": secret, "passphrase": secret}),
            ),
            printed::<crate::commands::smime::AddSmimeCertificateInput>(json!({"pem": secret})),
            printed::<crate::commands::accounts::NewAccount>(
                json!({"display_name": "n", "email": "a@b.test", "provider": "imap",
                       "config": {"password": secret}}),
            ),
            printed::<crate::commands::sync::TestImapConnectionInput>(
                json!({"email": "a@b.test", "config": {"password": secret}}),
            ),
        ];
        for output in outputs {
            assert!(!output.contains(secret), "{output}");
            assert!(output.contains("[redacted]"), "{output}");
        }
    }
}
