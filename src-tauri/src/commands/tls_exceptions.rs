//! Expired-certificate exceptions and pinned local certificates, as the UI
//! grants, lists and ends them.
//!
//! The policy (what may be excepted, for how long, when it ends) lives in
//! `satchel_core::providers::tls_trust`; this module only exposes it.

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::commands::error::{CommandError, CommandResult};
use satchel_core::accounts::ProviderConfig;
use satchel_core::providers::imap::ImapProvider;
use satchel_core::providers::pop3::Pop3Provider;
use satchel_core::providers::tls_trust::{
    self, CertificateException, CertificatePin, Endpoint, GrantError, MailProtocol, PinOwner,
};

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/tls_exceptions/")
)]
pub struct CertificateExceptionDto {
    pub account_id: String,
    pub host: String,
    pub fingerprint: String,
    /// RFC 3339.
    pub expires_at: String,
    /// RFC 3339.
    pub created_at: String,
}

impl From<CertificateException> for CertificateExceptionDto {
    fn from(exception: CertificateException) -> Self {
        Self {
            account_id: exception.account_id,
            host: exception.host,
            fingerprint: exception.fingerprint,
            expires_at: tls_trust::timestamp(exception.expires_at),
            created_at: tls_trust::timestamp(exception.created_at),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/tls_exceptions/")
)]
pub struct TrustExpiredCertificateInput {
    pub account_id: String,
    pub host: String,
    /// The fingerprint the person saw and confirmed.
    pub fingerprint: String,
}

fn persistence_failed(error: impl std::fmt::Display) -> CommandError {
    tracing::error!(error = %error, "certificate exception persistence failed");
    CommandError::new("backend.errors.tlsExceptionPersistenceFailed")
}

impl From<GrantError> for CommandError {
    fn from(error: GrantError) -> Self {
        match error {
            GrantError::NoRejection => CommandError::new("backend.errors.tlsExceptionNoRejection"),
            GrantError::CertificateChanged => {
                CommandError::new("backend.errors.tlsExceptionCertificateChanged")
            }
            GrantError::NotAllowed => CommandError::new("backend.errors.tlsExceptionNotAllowed"),
            GrantError::Persistence(error) => persistence_failed(error),
        }
    }
}

#[tauri::command]
pub async fn list_certificate_exceptions(
    pool: tauri::State<'_, SqlitePool>,
) -> CommandResult<Vec<CertificateExceptionDto>> {
    // The database is the record; reading it also drops the ones that ran out.
    tls_trust::refresh(pool.inner())
        .await
        .map_err(persistence_failed)?;
    Ok(tls_trust::active_exceptions()
        .into_iter()
        .map(Into::into)
        .collect())
}

#[tauri::command]
pub async fn trust_expired_certificate(
    pool: tauri::State<'_, SqlitePool>,
    input: TrustExpiredCertificateInput,
) -> CommandResult<CertificateExceptionDto> {
    let pool = pool.inner();
    // Host and login come from the account itself; the UI only names the
    // certificate it showed. An exception for a server the account does not
    // use would never apply, and one for another account's login must not.
    let connection = account_connection(pool, &input.account_id)
        .await
        .ok_or_else(|| CommandError::new("backend.errors.tlsExceptionNotAllowed"))?;
    if !same_host(&connection.host, &input.host) {
        return Err(CommandError::new("backend.errors.tlsExceptionNotAllowed"));
    }
    let grant = || {
        tls_trust::grant(
            pool,
            &input.account_id,
            &connection.host,
            &connection.login,
            &input.fingerprint,
        )
    };
    match grant().await {
        // The rejection lives in memory. After a restart the person may confirm
        // what the stored error showed before a sync has met the server again;
        // one connection attempt puts the rejection back on record.
        Err(GrantError::NoRejection) => {
            probe(&connection).await;
            grant().await.map(Into::into).map_err(Into::into)
        }
        result => result.map(Into::into).map_err(Into::into),
    }
}

#[tauri::command]
pub async fn revoke_certificate_exception(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    host: String,
) -> CommandResult<bool> {
    tls_trust::revoke(pool.inner(), &account_id, &host)
        .await
        .map_err(persistence_failed)
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/tls_exceptions/")
)]
pub struct CertificatePinDto {
    /// `null` while the account is still being set up.
    pub account_id: Option<String>,
    pub protocol: MailProtocol,
    pub host: String,
    pub port: u16,
    pub fingerprint: String,
    /// RFC 3339.
    pub created_at: String,
}

impl From<CertificatePin> for CertificatePinDto {
    fn from(pin: CertificatePin) -> Self {
        Self {
            account_id: pin.account_id().map(str::to_string),
            protocol: pin.endpoint.protocol,
            host: pin.endpoint.host,
            port: pin.endpoint.port,
            fingerprint: pin.fingerprint,
            created_at: tls_trust::timestamp(pin.created_at),
        }
    }
}

/// One refused or pinned certificate: a stored account's server, or a server
/// met while an account is being set up.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "app/commands/tls_exceptions/", optional_fields = nullable)
)]
pub struct LocalCertificateInput {
    #[serde(default)]
    pub account_id: Option<String>,
    /// Instead of `account_id` while the account does not exist yet.
    #[serde(default)]
    pub setup_id: Option<String>,
    pub protocol: MailProtocol,
    pub host: String,
    pub port: u16,
    /// The fingerprint the person saw and confirmed.
    pub fingerprint: String,
}

impl LocalCertificateInput {
    fn endpoint(&self) -> CommandResult<Endpoint> {
        let owner = match (&self.account_id, &self.setup_id) {
            (Some(account), None) => PinOwner::Account(account.clone()),
            (None, Some(setup)) => PinOwner::Setup(setup.clone()),
            _ => return Err(CommandError::new("backend.errors.tlsExceptionNotAllowed")),
        };
        Ok(Endpoint::new(
            Some(owner),
            self.protocol,
            &self.host,
            self.port,
        ))
    }
}

/// Pins the certificate of one server on this machine, answering its refusal.
#[tauri::command]
pub async fn trust_local_certificate(
    pool: tauri::State<'_, SqlitePool>,
    input: LocalCertificateInput,
) -> CommandResult<CertificatePinDto> {
    let pool = pool.inner();
    let endpoint = input.endpoint()?;
    let Some(account_id) = input.account_id.as_deref() else {
        return Ok(tls_trust::pin(pool, &endpoint, &input.fingerprint)
            .await?
            .into());
    };
    let not_allowed = || CommandError::new("backend.errors.tlsExceptionNotAllowed");
    let account = MailAccount::load(pool, account_id)
        .await
        .ok_or_else(not_allowed)?;
    if !account.endpoints.contains(&endpoint) {
        return Err(not_allowed());
    }
    match tls_trust::pin(pool, &endpoint, &input.fingerprint).await {
        // After a restart the rejection has to be put on record again.
        Err(GrantError::NoRejection) => {
            account.probe(&endpoint).await;
            Ok(tls_trust::pin(pool, &endpoint, &input.fingerprint)
                .await?
                .into())
        }
        result => Ok(result?.into()),
    }
}

/// Takes back a confirmation: the certificate it replaced is pinned again.
#[tauri::command]
pub async fn undo_certificate_pin(
    pool: tauri::State<'_, SqlitePool>,
    input: LocalCertificateInput,
) -> CommandResult<bool> {
    Ok(tls_trust::undo_pin(pool.inner(), &input.endpoint()?, &input.fingerprint).await?)
}

/// An account setup ended without an account: forget what it confirmed.
#[tauri::command]
pub fn discard_certificate_setup(setup_id: String) -> CommandResult<()> {
    tls_trust::discard_setup(&setup_id);
    Ok(())
}

#[tauri::command]
pub async fn list_certificate_pins(
    pool: tauri::State<'_, SqlitePool>,
) -> CommandResult<Vec<CertificatePinDto>> {
    tls_trust::refresh(pool.inner())
        .await
        .map_err(persistence_failed)?;
    Ok(tls_trust::active_pins()
        .into_iter()
        .map(Into::into)
        .collect())
}

#[tauri::command]
pub async fn remove_certificate_pin(
    pool: tauri::State<'_, SqlitePool>,
    account_id: String,
    protocol: MailProtocol,
    host: String,
    port: u16,
) -> CommandResult<bool> {
    let endpoint = Endpoint::new(Some(PinOwner::Account(account_id)), protocol, &host, port);
    tls_trust::unpin(pool.inner(), &endpoint)
        .await
        .map_err(persistence_failed)
}

/// Stores the pins confirmed while this new account was being set up.
pub async fn adopt_local_pins(
    pool: &SqlitePool,
    setup_id: &str,
    account_id: &str,
    provider: &str,
    config: &str,
    email: &str,
) -> CommandResult<()> {
    let endpoints: Vec<_> = mail_endpoints(provider, config, email)
        .into_iter()
        .map(|endpoint| (endpoint.protocol, endpoint.host, endpoint.port))
        .collect();
    Ok(tls_trust::adopt_pins(pool, setup_id, account_id, &endpoints).await?)
}

/// The incoming and the outgoing server of an IMAP or POP3 config.
fn mail_endpoints<C: ProviderConfig + ?Sized>(
    provider: &str,
    config: &C,
    email: &str,
) -> Vec<Endpoint> {
    let owner = config.pin_owner();
    let endpoint = |protocol, host: &str, port| Endpoint::new(owner.clone(), protocol, host, port);
    match provider {
        "pop3" => Pop3Provider::from_account_config(config, email)
            .ok()
            .and_then(|parsed| parsed.config)
            .map(|cfg| {
                vec![
                    endpoint(MailProtocol::Pop3, &cfg.host, cfg.port),
                    endpoint(MailProtocol::Smtp, &cfg.smtp.host, cfg.smtp.port),
                ]
            }),
        "imap" => ImapProvider::from_account_config(config, email)
            .ok()
            .and_then(|parsed| parsed.config)
            .map(|cfg| {
                vec![
                    endpoint(MailProtocol::Imap, &cfg.host, cfg.port),
                    endpoint(MailProtocol::Smtp, &cfg.smtp.host, cfg.smtp.port),
                ]
            }),
        _ => None,
    }
    .unwrap_or_default()
}

struct MailAccount {
    id: String,
    provider: String,
    email: String,
    config: satchel_core::accounts::AccountConfig,
    endpoints: Vec<Endpoint>,
}

impl MailAccount {
    async fn load(pool: &SqlitePool, account_id: &str) -> Option<Self> {
        let (provider, email, encrypted) = sqlx::query_as::<_, (String, String, String)>(
            "SELECT provider, email, config FROM accounts
             WHERE id = ? AND provider IN ('imap', 'pop3') AND is_active = 1",
        )
        .bind(account_id)
        .fetch_optional(pool)
        .await
        .ok()??;
        let config =
            crate::commands::accounts::decrypt_account_config(account_id, &encrypted).ok()?;
        Some(Self {
            endpoints: mail_endpoints(&provider, &config, &email),
            id: account_id.to_string(),
            provider,
            email,
            config,
        })
    }

    /// One connection attempt to this server, for its side effect: a refused
    /// certificate is then on record in `tls_trust`.
    async fn probe(&self, endpoint: &Endpoint) {
        let smtp = endpoint.protocol == MailProtocol::Smtp;
        let attempt = async {
            let (config, email) = (&self.config, self.email.as_str());
            if self.provider == "pop3" {
                let provider = Pop3Provider::from_account_config(config, email)?;
                if smtp {
                    provider.test_smtp_connection().await
                } else {
                    provider.verify_credentials().await
                }
            } else {
                let provider = ImapProvider::from_account_config(config, email)?;
                if smtp {
                    provider.test_smtp_connection().await
                } else {
                    use satchel_core::providers::traits::MailProvider;
                    provider
                        .sync_folders()
                        .await
                        .map(|_| ())
                        .map_err(|error| error.to_string())
                }
            }
        };
        match tokio::time::timeout(PROBE_TIMEOUT, attempt).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::debug!(account_id = %self.id, %error,
                "certificate probe connection failed"),
            Err(_) => tracing::debug!(account_id = %self.id,
                "certificate probe connection timed out"),
        }
    }
}

/// What a mail account connects to, read from its own configuration.
struct AccountConnection {
    account_id: String,
    host: String,
    login: String,
    provider: std::sync::Arc<dyn satchel_core::providers::traits::MailProvider>,
}

async fn account_connection(pool: &SqlitePool, account_id: &str) -> Option<AccountConnection> {
    let (kind, email, encrypted_config) = sqlx::query_as::<_, (String, String, String)>(
        "SELECT provider, email, config FROM accounts
         WHERE id = ? AND provider IN ('imap', 'pop3') AND is_active = 1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .ok()??;
    let config =
        crate::commands::accounts::decrypt_account_config(account_id, &encrypted_config).ok()?;
    let (host, login) = if kind == "pop3" {
        let cfg = satchel_core::providers::pop3::Pop3Provider::from_account_config(&config, &email)
            .ok()?
            .config?;
        (cfg.host, cfg.username)
    } else {
        let cfg = satchel_core::providers::imap::ImapProvider::from_account_config(&config, &email)
            .ok()?
            .config?;
        (cfg.host, cfg.username)
    };
    let provider = crate::providers::provider_for_account(&kind, &config, &email, None).ok()?;
    Some(AccountConnection {
        account_id: account_id.to_string(),
        host,
        login,
        provider,
    })
}

fn same_host(left: &str, right: &str) -> bool {
    left.trim_end_matches('.')
        .eq_ignore_ascii_case(right.trim_end_matches('.'))
}

/// How long the dialog waits for the check connection before giving up.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Opens one connection for the account so its certificate is checked again.
/// Only the side effect matters; the outcome is read from `tls_trust`.
async fn probe(connection: &AccountConnection) {
    match tokio::time::timeout(PROBE_TIMEOUT, connection.provider.sync_folders()).await {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => tracing::debug!(account_id = %connection.account_id, error = %error,
            "certificate probe connection failed"),
        Err(_) => tracing::debug!(account_id = %connection.account_id,
            "certificate probe connection timed out"),
    }
}
