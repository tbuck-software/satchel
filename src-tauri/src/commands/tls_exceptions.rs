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
    /// The refusal that was shown. A confirmation spends it.
    pub refusal_id: String,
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
///
/// It never connects: what was confirmed has to be a refusal this process still
/// has on record, so a confirmation cannot come back after it was taken back.
/// Without one (a restart, an undone pin) the caller connects again and shows
/// the person what that refusal says.
#[tauri::command]
pub async fn trust_local_certificate(
    pool: tauri::State<'_, SqlitePool>,
    input: LocalCertificateInput,
) -> CommandResult<CertificatePinDto> {
    confirm_local_certificate(pool.inner(), &input).await
}

async fn confirm_local_certificate(
    pool: &SqlitePool,
    input: &LocalCertificateInput,
) -> CommandResult<CertificatePinDto> {
    let endpoint = input.endpoint()?;
    if let Some(account_id) = input.account_id.as_deref() {
        let not_allowed = || CommandError::new("backend.errors.tlsExceptionNotAllowed");
        let endpoints = account_endpoints(pool, account_id)
            .await
            .ok_or_else(not_allowed)?;
        if !endpoints.contains(&endpoint) {
            return Err(not_allowed());
        }
    }
    Ok(
        tls_trust::pin(pool, &endpoint, &input.fingerprint, &input.refusal_id)
            .await?
            .into(),
    )
}

/// Takes back a confirmation: the certificate it replaced is pinned again.
#[tauri::command]
pub async fn undo_certificate_pin(
    pool: tauri::State<'_, SqlitePool>,
    input: LocalCertificateInput,
) -> CommandResult<bool> {
    undo_local_certificate(pool.inner(), &input).await
}

async fn undo_local_certificate(
    pool: &SqlitePool,
    input: &LocalCertificateInput,
) -> CommandResult<bool> {
    Ok(tls_trust::undo_pin(pool, &input.endpoint()?, &input.fingerprint).await?)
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

/// The servers of a new account, for the pins its setup confirmed.
pub fn adoption_endpoints(
    provider: &str,
    config: &str,
    email: &str,
) -> Vec<(MailProtocol, String, u16)> {
    mail_endpoints(provider, config, email)
        .into_iter()
        .map(|endpoint| (endpoint.protocol, endpoint.host, endpoint.port))
        .collect()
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

/// The servers an active IMAP or POP3 account connects to.
async fn account_endpoints(pool: &SqlitePool, account_id: &str) -> Option<Vec<Endpoint>> {
    let (provider, email, encrypted) = sqlx::query_as::<_, (String, String, String)>(
        "SELECT provider, email, config FROM accounts
         WHERE id = ? AND provider IN ('imap', 'pop3') AND is_active = 1",
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .ok()??;
    let config = crate::commands::accounts::decrypt_account_config(account_id, &encrypted).ok()?;
    Some(mail_endpoints(&provider, &config, &email))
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

#[cfg(test)]
mod tests {
    use super::*;
    use satchel_core::db::accounts::{AccountRepository, CreateEmailAccount};
    use satchel_core::providers::tls_trust::record_refusal_for_tests;

    static TURN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn account_on_loopback() -> (SqlitePool, String) {
        satchel_core::utils::crypto::seed_master_key_for_tests();
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        satchel_core::db::init(&pool).await.unwrap();
        let account = AccountRepository::new(&pool)
            .create_email(CreateEmailAccount {
                display_name: "Bridge".into(),
                label: None,
                email: "bridge@example.test".into(),
                provider: "imap".into(),
                config: Some(serde_json::json!({
                    "imap": {"host": "127.0.0.1", "port": 1143, "password": "pw"},
                })),
            })
            .await
            .unwrap();
        tls_trust::refresh(&pool).await.unwrap();
        (pool, account.id)
    }

    fn input(account_id: &str, fingerprint: &str, refusal_id: &str) -> LocalCertificateInput {
        LocalCertificateInput {
            account_id: Some(account_id.into()),
            setup_id: None,
            protocol: MailProtocol::Imap,
            host: "127.0.0.1".into(),
            port: 1143,
            fingerprint: fingerprint.into(),
            refusal_id: refusal_id.into(),
        }
    }

    #[tokio::test]
    async fn a_confirmation_taken_back_cannot_be_replayed() {
        let _turn = TURN.lock().await;
        let (pool, id) = account_on_loopback().await;
        let endpoint = Endpoint::new(
            Some(PinOwner::Account(id.clone())),
            MailProtocol::Imap,
            "127.0.0.1",
            1143,
        );
        let refusal = record_refusal_for_tests(endpoint, "AB:CD");
        let confirmation = input(&id, "AB:CD", &refusal);

        confirm_local_certificate(&pool, &confirmation)
            .await
            .unwrap();
        assert!(undo_local_certificate(&pool, &confirmation).await.unwrap());
        // The same call again must neither connect nor grant.
        let replay = confirm_local_certificate(&pool, &confirmation)
            .await
            .unwrap_err();
        assert_eq!(replay.key, "backend.errors.tlsExceptionNoRejection");
        assert!(satchel_core::providers::tls_trust::active_pins().is_empty());
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tls_certificate_pins")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored, 0);
    }

    #[tokio::test]
    async fn a_confirmation_needs_the_refusal_it_answers() {
        let _turn = TURN.lock().await;
        let (pool, id) = account_on_loopback().await;
        let endpoint = Endpoint::new(
            Some(PinOwner::Account(id.clone())),
            MailProtocol::Imap,
            "127.0.0.1",
            1143,
        );
        record_refusal_for_tests(endpoint, "AB:CD");
        let error = confirm_local_certificate(&pool, &input(&id, "AB:CD", "guessed"))
            .await
            .unwrap_err();
        assert_eq!(error.key, "backend.errors.tlsExceptionNoRejection");
    }
}
