use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::providers::{imap::ImapProvider, pop3::Pop3Provider, traits::MailProvider};
use crate::sync::idle::IdleControl;
use crate::sync::queue::SyncQueue;
use satchel_core::db::accounts::{
    AccountError, AccountRepository, AccountSummary, ConnectionSecurity, CreateEmailAccount,
    PasswordChange, PinAdoption, SecurityChange,
};
use satchel_core::providers::security::{securities_to_try, MailSecurity};

use super::error::{CommandError, CommandResult};
use super::onboarding::{first_working_security, local_certificate};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/accounts/")
)]
pub struct AccountDto {
    pub id: String,
    /// The name on outgoing mail.
    pub display_name: String,
    /// The account's name in Satchel's lists; `null` shows `display_name`.
    pub label: Option<String>,
    pub email: String,
    pub provider: String,
    pub kind: String,
    pub color: Option<String>,
    pub last_oauth_error: Option<String>,
    pub last_oauth_error_at: Option<String>,
    pub last_sync_at: Option<String>,
    pub sync_status: Option<String>,
    pub last_sync_error: Option<String>,
    pub last_sync_error_at: Option<String>,
    pub sync_progress_json: Option<String>,
    /// A `data:` URL the user chose for the account, at most 128px.
    pub avatar: Option<String>,
    /// OAuth scopes the provider granted; `null` until a sign-in or token refresh.
    pub oauth_scopes: Option<Vec<String>>,
    /// Optional permissions whose hint was dismissed.
    pub dismissed_permissions: Vec<String>,
}

impl From<AccountSummary> for AccountDto {
    fn from(account: AccountSummary) -> Self {
        Self {
            id: account.id,
            display_name: account.display_name,
            label: account.label,
            email: account.email,
            provider: account.provider,
            kind: account.kind,
            color: account.color,
            last_oauth_error: account.last_oauth_error,
            last_oauth_error_at: account.last_oauth_error_at,
            last_sync_at: account.last_sync_at,
            sync_status: account.sync_status,
            last_sync_error: account.last_sync_error,
            last_sync_error_at: account.last_sync_error_at,
            sync_progress_json: account.sync_progress_json,
            avatar: account.avatar,
            oauth_scopes: crate::utils::oauth::granted_scopes(
                account.oauth_granted_scopes.as_deref(),
            ),
            dismissed_permissions: account
                .permission_hint_dismissed
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
        }
    }
}

#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(feature = "ipc-types", ts(export, export_to = "app/commands/accounts/", optional_fields = nullable))]
pub struct NewAccount {
    /// The sender name on outgoing mail.
    pub display_name: String,
    /// Satchel's own name for the account, never sent.
    #[serde(default)]
    pub label: Option<String>,
    pub email: String,
    pub provider: String,
    pub config: Option<serde_json::Value>,
    /// The setup whose pinned certificates move to the new account.
    #[serde(default)]
    pub setup_id: Option<String>,
}
satchel_core::impl_redacted_debug!(NewAccount { display_name, label, email, provider, setup_id; secret: config });

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/accounts/")
)]
pub struct ImapAccountConnectionDto {
    pub account_id: String,
    pub ok: bool,
    pub folders: usize,
    pub folder_sample: Vec<String>,
}

#[tauri::command]
pub async fn list_accounts(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<AccountDto>> {
    AccountRepository::new(pool.inner().as_ref())
        .list_active()
        .await
        .map(|accounts| accounts.into_iter().map(Into::into).collect())
        .map_err(Into::into)
}

#[tauri::command]
pub async fn clear_account_oauth_error(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<()> {
    AccountRepository::new(pool.inner())
        .clear_oauth_error(&account_id)
        .await
        .map_err(Into::into)
}

/// "Not now" on the hint that offers optional permissions.
#[tauri::command]
pub async fn dismiss_permission_hint(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    purposes: Vec<String>,
) -> CommandResult<()> {
    let purposes = purposes
        .iter()
        .map(|value| crate::utils::oauth::OAuthPurpose::parse(Some(value)))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| CommandError::new("backend.errors.oauthConfigurationInvalid"))?;
    AccountRepository::new(pool.inner())
        .dismiss_permission_hint(&account_id, &purposes)
        .await
        .map_err(Into::into)
}

#[tauri::command]
pub async fn set_account_color(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    color: String,
) -> CommandResult<()> {
    AccountRepository::new(pool.inner())
        .set_color(&account_id, &color)
        .await
        .map_err(Into::into)
}

/// `label` is the name in Satchel's lists, `sender_name` the one on outgoing mail.
#[tauri::command]
pub async fn set_account_names(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    label: Option<String>,
    sender_name: String,
) -> CommandResult<()> {
    AccountRepository::new(pool.inner())
        .set_names(&account_id, label.as_deref(), &sender_name)
        .await
        .map_err(Into::into)
}

/// `None` clears the picture and the account falls back to its initials.
#[tauri::command]
pub async fn set_account_avatar(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    avatar: Option<String>,
) -> CommandResult<()> {
    AccountRepository::new(pool.inner())
        .set_avatar(&account_id, avatar.as_deref())
        .await
        .map_err(Into::into)
}

#[tauri::command]
pub async fn add_account(
    pool: tauri::State<'_, SqlitePool>,
    idle: tauri::State<'_, IdleControl>,
    input: NewAccount,
) -> CommandResult<AccountDto> {
    let setup_id = input.setup_id.clone();
    let endpoints = crate::commands::tls_exceptions::adoption_endpoints(
        &input.provider,
        &input
            .config
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
        &input.email,
    );
    // A certificate confirmed during setup is stored with the account, in one
    // transaction: if it cannot be, nothing changes and the confirmation is
    // still pending, so adding the account again works.
    let account = AccountRepository::new(pool.inner())
        .create_email_adopting_pins(
            CreateEmailAccount {
                display_name: input.display_name,
                label: input.label,
                email: input.email,
                provider: input.provider,
                config: input.config,
            },
            setup_id.as_deref().map(|setup_id| PinAdoption {
                setup_id,
                endpoints: &endpoints,
            }),
        )
        .await
        .map_err(CommandError::from)?;
    idle.add_account(&account.id);
    Ok(account.into())
}

#[tauri::command]
pub async fn deactivate_account(
    pool: tauri::State<'_, SqlitePool>,
    idle: tauri::State<'_, IdleControl>,
    account_id: String,
) -> CommandResult<()> {
    AccountRepository::new(pool.inner())
        .deactivate(&account_id)
        .await
        .map_err(CommandError::from)?;

    idle.remove_account(&account_id);

    Ok(())
}

/// Delete an account and everything belonging to it, for good.
///
/// Separate from [`deactivate_account`] on purpose: deactivating keeps the mail
/// and the credentials in the file and only hides them, which is the right
/// answer for "pause this account" and the wrong one for "remove it".
#[tauri::command]
pub async fn delete_account(
    pool: tauri::State<'_, SqlitePool>,
    idle: tauri::State<'_, IdleControl>,
    account_id: String,
) -> CommandResult<()> {
    // Before the rows go: the supervisor must not reconnect to an account that
    // is about to stop existing, and a queued action for it can never run.
    idle.remove_account(&account_id);
    if let Err(error) = SyncQueue::new()
        .purge_account(pool.inner(), &account_id)
        .await
    {
        tracing::error!(%account_id, %error, "could not purge queue for deleted account");
    }

    AccountRepository::new(pool.inner())
        .delete(&account_id)
        .await
        .map_err(CommandError::from)?;

    // Deleting frees no disk on its own. Clearing the stamp makes the next
    // maintenance pass compact instead of waiting out its interval; doing it
    // here would hold the UI for minutes on a large mailbox.
    let _ = sqlx::query("DELETE FROM app_settings WHERE key = 'maintenance.last_vacuum_at'")
        .execute(pool.inner())
        .await;

    Ok(())
}

#[tauri::command]
pub async fn test_imap_account_connection(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<ImapAccountConnectionDto> {
    let account = AccountRepository::new(pool.inner())
        .load_active_imap_connection(&account_id)
        .await
        .map_err(CommandError::from)?;

    let provider =
        ImapProvider::from_account_config(&account.config, &account.email).map_err(|error| {
            tracing::warn!(account_id = %account.id, %error, "invalid IMAP account configuration");
            CommandError::new("backend.errors.accountConfigurationInvalid")
        })?;
    let folders = provider.sync_folders().await.map_err(|error| {
        let reason = error.to_string();
        tracing::warn!(account_id = %account.id, %reason, "IMAP connection test failed");
        CommandError::new("backend.errors.imapConnectionFailed").with_param("reason", reason)
    })?;
    let folder_sample = folders
        .iter()
        .take(5)
        .map(|folder| folder.name.clone())
        .collect::<Vec<_>>();

    Ok(ImapAccountConnectionDto {
        account_id: account.id,
        ok: true,
        folders: folders.len(),
        folder_sample,
    })
}

/// Replace the password of an IMAP or POP3 account once the server accepts it.
///
/// Checked first, so a typo is answered here rather than by the next sync.
#[tauri::command]
pub async fn update_account_password(
    pool: tauri::State<'_, SqlitePool>,
    idle: tauri::State<'_, IdleControl>,
    account_id: String,
    password: String,
) -> CommandResult<()> {
    let repository = AccountRepository::new(pool.inner());
    let change = repository
        .prepare_password_change(&account_id, &password)
        .await
        .map_err(CommandError::from)?;
    verify_mail_login(&change).await.map_err(|reason| {
        tracing::warn!(%account_id, %reason, "new account password was not accepted");
        CommandError::new("backend.errors.passwordCheckFailed").with_param("reason", reason)
    })?;
    repository
        .store_password_change(&change)
        .await
        .map_err(CommandError::from)?;
    // Restarts the IDLE or poll task, which still holds the old password.
    idle.add_account(&account_id);
    Ok(())
}

async fn verify_mail_login(change: &PasswordChange) -> Result<(), String> {
    verify_incoming(&change.provider, &change.config, &change.email).await
}

async fn verify_incoming(
    provider: &str,
    config: &AccountConfig,
    email: &str,
) -> Result<(), String> {
    if provider == "pop3" {
        return Pop3Provider::from_account_config(config, email)?
            .verify_credentials()
            .await;
    }
    ImapProvider::from_account_config(config, email)?
        .sync_folders()
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// What an IMAP or POP3 account states about connection security. `null`
/// leaves the choice to the port.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/accounts/")
)]
pub struct AccountConnectionSecurityDto {
    pub incoming: Option<MailSecurity>,
    pub smtp: Option<MailSecurity>,
    /// Set while the server is still stored with `tls: false`.
    pub incoming_plaintext: bool,
    pub smtp_plaintext: bool,
}

#[tauri::command]
pub async fn get_account_connection_security(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<AccountConnectionSecurityDto> {
    let (security, plaintext) = AccountRepository::new(pool.inner())
        .connection_security(&account_id)
        .await
        .map_err(CommandError::from)?;
    Ok(AccountConnectionSecurityDto {
        incoming: security.incoming,
        smtp: security.smtp,
        incoming_plaintext: plaintext.incoming,
        smtp_plaintext: plaintext.smtp,
    })
}

/// Change the connection security of an IMAP or POP3 account once the server
/// accepts it: the combined config must be consistent, the incoming server
/// must log in with it and the outgoing one must answer. Nothing is stored
/// before both checks pass.
#[tauri::command]
pub async fn update_account_connection_security(
    pool: tauri::State<'_, SqlitePool>,
    idle: tauri::State<'_, IdleControl>,
    account_id: String,
    incoming: Option<MailSecurity>,
    smtp: Option<MailSecurity>,
) -> CommandResult<()> {
    let repository = AccountRepository::new(pool.inner());
    let mut security = ConnectionSecurity { incoming, smtp };
    let draft = repository
        .prepare_security_change(&account_id, security)
        .await
        .map_err(CommandError::from)?;
    // "Automatic" for a server on this machine is whatever answers there.
    security.incoming = local_security(&repository, &draft, security, Side::Incoming).await?;
    security.smtp = local_security(&repository, &draft, security, Side::Smtp).await?;
    let change = repository
        .prepare_security_change(&account_id, security)
        .await
        .map_err(CommandError::from)?;
    check_connection(&change).await?;
    repository
        .store_security_change(&change)
        .await
        .map_err(CommandError::from)?;
    // Restarts the IDLE or poll task, which still holds the old settings.
    idle.add_account(&account_id);
    Ok(())
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Incoming,
    Smtp,
}

/// The security to store for one server: the person's choice, or, for an
/// unstated one on this machine, the one the local probe finds working.
async fn local_security(
    repository: &AccountRepository<'_>,
    draft: &SecurityChange,
    chosen: ConnectionSecurity,
    side: Side,
) -> CommandResult<Option<MailSecurity>> {
    let current = match side {
        Side::Incoming => chosen.incoming,
        Side::Smtp => chosen.smtp,
    };
    let Some((host, port)) = server_of(draft, side) else {
        return Ok(current);
    };
    let securities = securities_to_try(&host, port, current);
    if securities.len() < 2 {
        return Ok(current);
    }
    let account_id = draft.account_id.as_str();
    let found = first_working_security(securities, |security| async move {
        let mut attempt = chosen;
        match side {
            Side::Incoming => attempt.incoming = security,
            Side::Smtp => attempt.smtp = security,
        }
        let change = repository
            .prepare_security_change(account_id, attempt)
            .await
            .map_err(|error| CommandError::from(error).encoded())?;
        match side {
            Side::Incoming => {
                verify_incoming(&change.provider, &change.config, &change.email).await
            }
            Side::Smtp => test_smtp(&change.provider, &change.config, &change.email).await,
        }
    })
    .await;
    settled_security(found, current)
}

/// What the local probe found for one server. A certificate to confirm is the
/// answer itself: falling back to the port's default would only hide it behind
/// a vaguer failure. Any other failure leaves the choice as it was, and the
/// check that follows says why.
fn settled_security(
    found: Result<(Option<MailSecurity>, ()), String>,
    current: Option<MailSecurity>,
) -> CommandResult<Option<MailSecurity>> {
    match found {
        Ok((security, ())) => Ok(security),
        Err(error) => local_certificate(&error).map_or(Ok(current), Err),
    }
}

fn server_of(change: &SecurityChange, side: Side) -> Option<(String, u16)> {
    if change.provider == "pop3" {
        let cfg = Pop3Provider::from_account_config(&change.config, &change.email)
            .ok()?
            .config?;
        Some(match side {
            Side::Incoming => (cfg.host, cfg.port),
            Side::Smtp => (cfg.smtp.host, cfg.smtp.port),
        })
    } else {
        let cfg = ImapProvider::from_account_config(&change.config, &change.email)
            .ok()?
            .config?;
        Some(match side {
            Side::Incoming => (cfg.host, cfg.port),
            Side::Smtp => (cfg.smtp.host, cfg.smtp.port),
        })
    }
}

async fn test_smtp(provider: &str, config: &AccountConfig, email: &str) -> Result<(), String> {
    if provider == "pop3" {
        Pop3Provider::from_account_config(config, email)?
            .test_smtp_connection()
            .await
    } else {
        ImapProvider::from_account_config(config, email)?
            .test_smtp_connection()
            .await
    }
}

async fn check_connection(change: &SecurityChange) -> CommandResult<()> {
    let refused = |reason: String| {
        tracing::warn!(account_id = %change.account_id, %reason, "connection security was not accepted");
        CommandError::new("backend.errors.connectionSecurityCheckFailed")
            .with_param("reason", reason)
    };
    // The same consistency rules as a stored config: a key from there names
    // its own message.
    let outgoing = if change.provider == "pop3" {
        Pop3Provider::from_account_config(&change.config, &change.email)
            .map(|provider| (None, Some(provider)))
    } else {
        ImapProvider::from_account_config(&change.config, &change.email)
            .map(|provider| (Some(provider), None))
    };
    let (imap, pop3) = outgoing.map_err(|error| {
        if error.starts_with("backend.errors.") {
            CommandError::new(error)
        } else {
            CommandError::new("backend.errors.accountConfigurationInvalid")
        }
    })?;
    verify_incoming(&change.provider, &change.config, &change.email)
        .await
        .map_err(|reason| {
            if reason.starts_with("backend.errors.") {
                CommandError::new(reason)
            } else {
                refused(reason)
            }
        })?;
    let smtp_result = match (imap, pop3) {
        (Some(imap), _) => imap.test_smtp_connection().await,
        (_, Some(pop3)) => pop3.test_smtp_connection().await,
        _ => Ok(()),
    };
    smtp_result.map_err(|reason| {
        if reason.starts_with("backend.errors.") {
            CommandError::new(reason)
        } else {
            refused(reason)
        }
    })
}

impl From<AccountError> for CommandError {
    fn from(error: AccountError) -> Self {
        match error {
            AccountError::NotFound => Self::new("backend.errors.accountNotFound"),
            AccountError::NotImap => Self::new("backend.errors.accountNotImap"),
            AccountError::NoPassword => Self::new("backend.errors.accountHasNoPassword"),
            AccountError::ConfigurationInvalid => {
                Self::new("backend.errors.accountConfigurationInvalid")
            }
            AccountError::CredentialAccess { detail } => {
                tracing::error!(%detail, "account credentials could not be accessed");
                Self::new("backend.errors.accountCredentialAccessFailed")
            }
            AccountError::OAuthIdentityMissing => Self::new("backend.errors.oauthIdentityMissing"),
            AccountError::OAuthRefreshTokenMissing => {
                Self::new("backend.errors.oauthRefreshTokenMissing")
            }
            AccountError::OAuthFlowSuperseded => Self::new("backend.errors.oauthFlowSuperseded"),
            AccountError::OAuthIdentityMismatch => {
                Self::new("backend.errors.oauthIdentityMismatch")
            }
            AccountError::OAuthImapConflict => Self::new("backend.errors.oauthAccountConflict"),
            AccountError::OAuthConfiguration { detail } => {
                tracing::error!(%detail, "OAuth account configuration is invalid");
                Self::new("backend.errors.oauthConfigurationInvalid")
            }
            AccountError::ColorInvalid => Self::new("backend.errors.accountColorInvalid"),
            AccountError::AvatarInvalid => Self::new("backend.errors.accountAvatarInvalid"),
            AccountError::NameInvalid => Self::new("backend.errors.accountNameInvalid"),
            AccountError::Persistence(error) => {
                tracing::error!(error = ?error, "account persistence failed");
                Self::new("backend.errors.accountPersistenceFailed")
            }
            AccountError::PinsNotStored { detail } => {
                tracing::error!(%detail, "could not store the pinned certificates");
                Self::new("backend.errors.tlsExceptionPersistenceFailed")
            }
        }
    }
}

// `accounts.config` holds IMAP/SMTP passwords and OAuth refresh tokens and is
// encrypted at rest. The accessor moved to `satchel_core::accounts` when the
// sync and provider paths stopped being able to reach into this crate; the
// choke point is unchanged, only its address.
pub use satchel_core::accounts::{
    count_account_config_encryption, decrypt_account_config, encrypt_account_config,
    report_plaintext_account_configs, AccountConfig,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_local_certificate_to_confirm_is_not_hidden_by_the_port_default() {
        let refusal = CommandError::new(satchel_core::providers::tls_trust::REJECTION_KEY)
            .with_param("pinAllowed", true);
        let found = settled_security(Err(refusal.encoded()), None);
        assert_eq!(found.unwrap_err().key, refusal.key);
        // Anything else leaves the choice for the check that follows.
        assert_eq!(
            settled_security(Err("timed out".into()), Some(MailSecurity::Starttls)).unwrap(),
            Some(MailSecurity::Starttls)
        );
        assert_eq!(
            settled_security(Ok((Some(MailSecurity::Implicit), ())), None).unwrap(),
            Some(MailSecurity::Implicit)
        );
    }

    #[test]
    fn repository_errors_use_stable_keys_without_sql_details() {
        assert_eq!(
            CommandError::from(AccountError::NotFound).key,
            "backend.errors.accountNotFound"
        );

        let detail = "near SELECT: secret account SQL";
        let error = CommandError::from(AccountError::Persistence(sqlx::Error::Protocol(
            detail.into(),
        )));
        let serialized = serde_json::to_value(error).expect("command error JSON");
        assert_eq!(
            serialized,
            serde_json::json!({ "key": "backend.errors.accountPersistenceFailed" })
        );
        assert!(!serialized.to_string().contains(detail));

        let detail = "secret keychain implementation detail";
        let error = CommandError::from(AccountError::CredentialAccess {
            detail: detail.to_string(),
        });
        let serialized = serde_json::to_value(error).expect("command error JSON");
        assert_eq!(
            serialized,
            serde_json::json!({ "key": "backend.errors.accountCredentialAccessFailed" })
        );
        assert!(!serialized.to_string().contains(detail));
    }

    #[test]
    fn non_imap_accounts_use_a_specific_stable_key() {
        let error = CommandError::from(AccountError::NotImap);
        assert_eq!(
            serde_json::to_value(error).expect("command error JSON"),
            serde_json::json!({ "key": "backend.errors.accountNotImap" })
        );
    }

    #[test]
    fn oauth_account_errors_use_specific_stable_keys() {
        for (error, key) in [
            (
                AccountError::OAuthIdentityMissing,
                "backend.errors.oauthIdentityMissing",
            ),
            (
                AccountError::OAuthIdentityMismatch,
                "backend.errors.oauthIdentityMismatch",
            ),
            (
                AccountError::OAuthImapConflict,
                "backend.errors.oauthAccountConflict",
            ),
        ] {
            assert_eq!(CommandError::from(error).key, key);
        }
        let detail = "plaintext refresh token";
        let error = CommandError::from(AccountError::OAuthConfiguration {
            detail: detail.into(),
        });
        assert_eq!(error.key, "backend.errors.oauthConfigurationInvalid");
        assert!(!serde_json::to_string(&error).unwrap().contains(detail));
    }
}

/// The last quota an account's server reported. Storage is in bytes; a pair
/// is `None` when the server sets no such limit. Only accounts with at least
/// one limit are listed.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/accounts/")
)]
pub struct AccountQuotaDto {
    pub account_id: String,
    pub storage_used_bytes: Option<i64>,
    pub storage_limit_bytes: Option<i64>,
    pub messages_used: Option<i64>,
    pub messages_limit: Option<i64>,
    /// RFC 3339; when the numbers were read.
    pub fetched_at: Option<String>,
}

/// An account that keeps Done and Snooze on this device, and why:
/// `no_custom_keywords` (the server keeps no keywords of its own),
/// `gmail_imap` (Gmail over IMAP) or `store_refused` (the server refused the
/// last write; tried again later).
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/accounts/")
)]
pub struct LocalOnlyWorkflowAccountDto {
    pub account_id: String,
    pub reason: String,
}

/// Accounts whose mail server does not hold Done and Snooze right now, so
/// they stay on this device. Shown as a note in the account's settings;
/// every other account syncs them through the server.
#[tauri::command]
pub async fn list_local_only_workflow_accounts(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<LocalOnlyWorkflowAccountDto>> {
    Ok(
        satchel_core::sync::workflow_markers::list_local_only_accounts(pool.inner().as_ref())
            .await
            .map_err(CommandError::unexpected)?
            .into_iter()
            .map(|account| LocalOnlyWorkflowAccountDto {
                account_id: account.account_id,
                reason: account.reason,
            })
            .collect(),
    )
}

#[tauri::command]
pub async fn list_account_quotas(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<AccountQuotaDto>> {
    let rows = satchel_core::db::account_quota::AccountQuotaRepository::new(pool.inner().as_ref())
        .list_known()
        .await
        .map_err(CommandError::unexpected)?;
    Ok(rows
        .into_iter()
        .map(|row| AccountQuotaDto {
            account_id: row.account_id,
            storage_used_bytes: row.storage_used_bytes,
            storage_limit_bytes: row.storage_limit_bytes,
            messages_used: row.messages_used,
            messages_limit: row.messages_limit,
            fetched_at: row.fetched_at,
        })
        .collect())
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/accounts/")
)]
pub struct AccountVisibilityStatus {
    pub account_id: String,
    pub policy: satchel_core::db::account_visibility::AccountVisibilityPolicy,
    pub visible: bool,
    pub local_date: String,
}

/// Who files the Sent copy of mail an IMAP account submits over SMTP.
#[tauri::command]
pub async fn get_account_sent_copy_mode(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
) -> CommandResult<satchel_core::providers::imap::SentCopyMode> {
    AccountRepository::new(pool.inner())
        .sent_copy_mode(&account_id)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
pub async fn set_account_sent_copy_mode(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    mode: satchel_core::providers::imap::SentCopyMode,
) -> CommandResult<()> {
    AccountRepository::new(pool.inner())
        .set_sent_copy_mode(&account_id, mode)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
pub async fn get_account_visibility(
    pool: tauri::State<'_, crate::db::ReadPool>,
) -> CommandResult<Vec<AccountVisibilityStatus>> {
    let rows = sqlx::query_as::<_, (String, Option<String>, bool, String)>(&format!(
        "SELECT a.id, s.value, {}, date('now', 'localtime') FROM accounts a
         LEFT JOIN app_settings s ON s.key = 'account.visibility.' || a.id
         WHERE a.is_active = 1",
        crate::db::account_visibility::visible_account_sql("a.id")
    ))
    .fetch_all(pool.inner().as_ref())
    .await
    .map_err(CommandError::unexpected)?;
    Ok(rows
        .into_iter()
        .map(
            |(account_id, raw, visible, local_date)| AccountVisibilityStatus {
                account_id,
                policy: raw
                    .and_then(|raw| serde_json::from_str(&raw).ok())
                    .unwrap_or_default(),
                visible,
                local_date,
            },
        )
        .collect())
}

#[tauri::command]
pub async fn set_account_visibility(
    app: tauri::AppHandle,
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    policy: satchel_core::db::account_visibility::AccountVisibilityPolicy,
) -> CommandResult<()> {
    if !policy.valid() {
        return Err(CommandError::new("backend.errors.accountVisibilityInvalid"));
    }
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM accounts WHERE id = ?)")
        .bind(&account_id)
        .fetch_one(pool.inner())
        .await
        .map_err(CommandError::unexpected)?;
    if !exists {
        return Err(CommandError::new("backend.errors.accountNotFound"));
    }
    sqlx::query("INSERT INTO app_settings (key, value, updated_at) VALUES (?, ?, datetime('now'))
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at")
        .bind(format!("{}{}", crate::db::account_visibility::KEY_PREFIX, account_id))
        .bind(serde_json::to_string(&policy).map_err(CommandError::unexpected)?)
        .execute(pool.inner()).await.map_err(CommandError::unexpected)?;
    crate::commands::tray::refresh_account_visibility(&app, pool.inner()).await;
    Ok(())
}
