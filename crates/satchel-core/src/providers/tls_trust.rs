//! What a mail server's certificate said when the handshake failed, and the
//! two things a person may grant: an expired certificate that is otherwise
//! valid, accepted for at most [`EXCEPTION_DAYS`] days, and, only for a server
//! on this machine, a pinned certificate (Proton Mail Bridge, DavMail).
//!
//! [`MailCertVerifier`] wraps the platform verifier (bundled roots on desktop,
//! the OS trust store on mobile). It never relaxes anything on its own:
//!
//! - A rejection is recorded per host, so the handshake error can name the
//!   reason, the certificate and its dates instead of a rustls error chain.
//! - An expired certificate passes only when an exception pins its exact
//!   SHA-256 fingerprint for that host and that login (the account that
//!   granted it), and only when the chain and the host name verify at a
//!   moment inside the certificate's validity window. A wrong name, an
//!   unknown issuer or a certificate that is not yet valid always fails.
//! - Once the host presents a valid certificate again and the pinned one has
//!   not been needed for [`QUIET_HOURS`] hours, its exceptions end
//!   ([`settle`]). Behind a load balancer one node can be renewed while
//!   another still serves the expired certificate; ending at the first valid
//!   handshake would take the exception away while it is still needed. They
//!   also end on their expiry date or when revoked.
//!
//! A pin covers one account, loopback host and port. While it exists exactly
//! that certificate is accepted there, whatever its faults, and any other one
//! is refused until the person pins it instead.
//!
//! Exceptions and pins live in the database and are mirrored into process
//! memory, because a verifier runs synchronously inside the handshake.
//! See `docs/adr/0014-abgelaufene-zertifikate.md` and
//! `docs/adr/0032-lokale-zertifikate-pinnen.md`.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, SignatureScheme};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use super::security::is_loopback_host;
use crate::db::tls_exceptions::{TlsExceptionRecord, TlsExceptionRepository, TlsPinRecord};

/// How long an exception lasts at most.
pub const EXCEPTION_DAYS: i64 = 7;

/// How long a host has to do without its pinned certificate, while presenting
/// valid ones, before the exception ends early.
pub const QUIET_HOURS: i64 = 24;

/// The key a rejected certificate travels under, inside the account's sync error.
pub const REJECTION_KEY: &str = "backend.errors.tlsCertificateRejected";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionReason {
    Expired,
    NotYetValid,
    NameMismatch,
    UnknownIssuer,
    /// Not the certificate pinned for this local server.
    PinChanged,
    Other,
}

impl RejectionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::NotYetValid => "notYetValid",
            Self::NameMismatch => "nameMismatch",
            Self::UnknownIssuer => "unknownIssuer",
            Self::PinChanged => "pinChanged",
            Self::Other => "other",
        }
    }

    fn of(error: &rustls::Error) -> Option<Self> {
        let rustls::Error::InvalidCertificate(error) = error else {
            return None;
        };
        Some(match error {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => Self::Expired,
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                Self::NotYetValid
            }
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                Self::NameMismatch
            }
            CertificateError::UnknownIssuer => Self::UnknownIssuer,
            _ => Self::Other,
        })
    }
}

/// What the server presented when its certificate was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateRejection {
    pub host: String,
    pub port: u16,
    /// The login of the refused connection; a pin is granted for it.
    pub login: String,
    pub reason: RejectionReason,
    /// Common name of the certificate's subject.
    pub subject: Option<String>,
    /// Common name (or organisation) of the issuer.
    pub issuer: Option<String>,
    /// Unix seconds.
    pub not_before: Option<i64>,
    /// Unix seconds.
    pub not_after: Option<i64>,
    pub fingerprint: String,
    /// Expiry is the only fault: chain and name verify inside the validity window.
    pub exception_allowed: bool,
    /// The server is on this machine, so the certificate may be pinned.
    pub pin_allowed: bool,
}

/// A pinned local certificate. `account_id` is `None` while the account it was
/// confirmed for is still being set up; such a pin lives in memory only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificatePin {
    pub account_id: Option<String>,
    pub host: String,
    pub port: u16,
    pub login: String,
    pub fingerprint: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateException {
    pub account_id: String,
    pub host: String,
    /// The login of the account that granted it; only its connections may use it.
    pub login: String,
    pub fingerprint: String,
    pub expires_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    /// When the pinned certificate was last accepted, as last persisted.
    pub last_used_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
struct TrustState {
    exceptions: Vec<CertificateException>,
    /// Pins of stored accounts, as in the database.
    pins: Vec<CertificatePin>,
    /// Pins confirmed during account setup, until [`adopt_pins`] stores them.
    pending_pins: Vec<CertificatePin>,
    /// The last rejection per host and port.
    rejections: HashMap<(String, u16), CertificateRejection>,
    /// Hosts with an exception that presented a valid certificate since the last [`settle`].
    valid_again: HashSet<String>,
    /// Hosts whose pinned certificate was accepted since the last [`settle`], and when.
    used_since_settle: HashMap<String, DateTime<Utc>>,
    /// When an exception was last reported as used, per host, to keep the log readable.
    last_use_logged: HashMap<String, DateTime<Utc>>,
}

static STATE: LazyLock<Mutex<TrustState>> = LazyLock::new(Mutex::default);

fn state() -> MutexGuard<'static, TrustState> {
    STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn host_key(host: &str) -> String {
    host.trim_end_matches('.').to_ascii_lowercase()
}

/// RFC 3339 in UTC with whole seconds, so stored values sort as text.
pub fn timestamp(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn unix_to_rfc3339(seconds: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp(seconds, 0).map(timestamp)
}

/// SHA-256 of the DER bytes, as upper-case hex pairs joined by `:`.
pub fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der)
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// A rejection recorded for a host in this process, on any port.
pub fn last_rejection(host: &str) -> Option<CertificateRejection> {
    let host = host_key(host);
    let state = state();
    state
        .rejections
        .values()
        .find(|rejection| rejection.host == host)
        .cloned()
}

/// The last rejection recorded for this endpoint.
pub fn rejection_at(host: &str, port: u16) -> Option<CertificateRejection> {
    state().rejections.get(&(host_key(host), port)).cloned()
}

/// The exceptions currently in force (as last loaded from the database).
pub fn active_exceptions() -> Vec<CertificateException> {
    state().exceptions.clone()
}

/// Turns a failed handshake into the error string the sync path carries.
///
/// A rejected certificate becomes an encoded [`REJECTION_KEY`] with the facts
/// the UI shows. Anything else keeps the wording it always had.
pub fn handshake_error(protocol: &str, host: &str, port: u16, error: &std::io::Error) -> String {
    rejection_error(protocol, host, port, error)
        .unwrap_or_else(|| format!("{protocol} tls handshake failed: {error}"))
}

/// The encoded rejection behind `error`, if its chain holds a refused
/// certificate for this endpoint.
pub fn rejection_error(
    protocol: &str,
    host: &str,
    port: u16,
    error: &(dyn std::error::Error + 'static),
) -> Option<String> {
    let rejected = std::iter::successors(Some(error), |error| error.source()).any(|error| {
        // `io::Error` hides what it wraps from `source()`.
        error
            .downcast_ref::<rustls::Error>()
            .or_else(|| {
                error
                    .downcast_ref::<std::io::Error>()?
                    .get_ref()?
                    .downcast_ref::<rustls::Error>()
            })
            .and_then(RejectionReason::of)
            .is_some()
    });
    rejected
        .then(|| rejection_at(host, port))
        .flatten()
        .map(|rejection| encode_rejection(protocol, &rejection))
}

fn encode_rejection(protocol: &str, rejection: &CertificateRejection) -> String {
    serde_json::json!({
        "key": REJECTION_KEY,
        "params": {
            "protocol": protocol,
            "host": rejection.host,
            "port": rejection.port.to_string(),
            "login": rejection.login,
            "reason": rejection.reason.as_str(),
            "subject": rejection.subject,
            "issuer": rejection.issuer,
            "notBefore": rejection.not_before.and_then(unix_to_rfc3339),
            "notAfter": rejection.not_after.and_then(unix_to_rfc3339),
            "fingerprint": rejection.fingerprint,
            "exceptionAllowed": rejection.exception_allowed,
            "pinAllowed": rejection.pin_allowed,
        }
    })
    .to_string()
}

/// Loads the exceptions in force into memory and drops the ones that ran out.
///
/// Cheap (a handful of rows at most), so every sync run calls it: a mobile
/// background worker runs in its own process and has no other way to learn
/// about an exception granted in the app.
pub async fn refresh(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let repository = TlsExceptionRepository::new(pool);
    for ended in repository.delete_expired(&timestamp(Utc::now())).await? {
        tracing::info!(account_id = %ended.account_id, host = %ended.host,
            "certificate exception expired");
    }
    let exceptions = repository
        .list()
        .await?
        .into_iter()
        .filter_map(|record| exception_from_record(&record))
        .collect();
    let pins = repository
        .list_pins()
        .await?
        .into_iter()
        .filter_map(pin_from_record)
        .collect();
    let mut state = state();
    state.exceptions = exceptions;
    state.pins = pins;
    Ok(())
}

/// Records when pinned certificates were used, then ends the exceptions of
/// hosts that presented a valid certificate since the last call and have not
/// needed the pinned one for [`QUIET_HOURS`] hours. Returns the ones it ended.
pub async fn settle(pool: &SqlitePool) -> Result<Vec<CertificateException>, sqlx::Error> {
    let (used, hosts) = {
        let mut state = state();
        let used: Vec<(String, DateTime<Utc>)> = state.used_since_settle.drain().collect();
        let hosts: Vec<String> = state.valid_again.drain().collect();
        (used, hosts)
    };
    if used.is_empty() && hosts.is_empty() {
        return Ok(Vec::new());
    }
    let result = settle_rows(pool, &used, &hosts).await;
    if result.is_err() {
        // Nothing is lost on a database hiccup: the next run tries again.
        let mut state = state();
        for (host, at) in used {
            state.used_since_settle.entry(host).or_insert(at);
        }
        state.valid_again.extend(hosts);
    }
    result
}

async fn settle_rows(
    pool: &SqlitePool,
    used: &[(String, DateTime<Utc>)],
    hosts: &[String],
) -> Result<Vec<CertificateException>, sqlx::Error> {
    let repository = TlsExceptionRepository::new(pool);
    for (host, at) in used {
        repository.mark_used(host, &timestamp(*at)).await?;
    }
    let quiet_since = timestamp(Utc::now() - chrono::Duration::hours(QUIET_HOURS));
    let mut ended = Vec::new();
    for host in hosts {
        for record in repository.delete_quiet_host(host, &quiet_since).await? {
            tracing::info!(account_id = %record.account_id, host = %record.host,
                "server presents a valid certificate again, certificate exception ended");
            if let Some(exception) = exception_from_record(&record) {
                ended.push(exception);
            }
        }
    }
    refresh(pool).await?;
    Ok(ended)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GrantError {
    /// No rejection of this host is on record in this process.
    NoRejection,
    /// The server now presents a different certificate than the one confirmed.
    CertificateChanged,
    /// The certificate has a fault besides its expiry.
    NotAllowed,
    Persistence(String),
}

/// Accepts the expired certificate the host presented last, for this account
/// (identified on the wire by its `login`), for [`EXCEPTION_DAYS`] days.
/// `fingerprint` is the one the person confirmed; it has to be the one on
/// record. The caller checks that `host` and `login` are the account's own.
pub async fn grant(
    pool: &SqlitePool,
    account_id: &str,
    host: &str,
    login: &str,
    fingerprint: &str,
) -> Result<CertificateException, GrantError> {
    let seen: Vec<CertificateRejection> = {
        let host = host_key(host);
        let state = state();
        state
            .rejections
            .values()
            .filter(|rejection| rejection.host == host)
            .cloned()
            .collect()
    };
    if seen.is_empty() {
        return Err(GrantError::NoRejection);
    }
    let rejection = seen
        .into_iter()
        .filter(|rejection| rejection.fingerprint.eq_ignore_ascii_case(fingerprint))
        .max_by_key(|rejection| rejection.exception_allowed)
        .ok_or(GrantError::CertificateChanged)?;
    if !rejection.exception_allowed {
        return Err(GrantError::NotAllowed);
    }
    let now = Utc::now();
    let record = TlsExceptionRecord {
        account_id: account_id.to_string(),
        host: host_key(host),
        login: login.to_string(),
        fingerprint: rejection.fingerprint.clone(),
        expires_at: timestamp(now + chrono::Duration::days(EXCEPTION_DAYS)),
        created_at: timestamp(now),
        last_used_at: None,
    };
    let repository = TlsExceptionRepository::new(pool);
    repository
        .upsert(&record)
        .await
        .map_err(|error| GrantError::Persistence(error.to_string()))?;
    refresh(pool)
        .await
        .map_err(|error| GrantError::Persistence(error.to_string()))?;
    tracing::info!(account_id, host = %record.host, fingerprint = %record.fingerprint,
        expires_at = %record.expires_at, "certificate exception granted");
    exception_from_record(&record)
        .ok_or_else(|| GrantError::Persistence("stored exception is unreadable".to_string()))
}

/// Ends an exception before its time. Returns whether there was one.
pub async fn revoke(pool: &SqlitePool, account_id: &str, host: &str) -> Result<bool, sqlx::Error> {
    let removed = TlsExceptionRepository::new(pool)
        .delete(account_id, &host_key(host))
        .await?;
    refresh(pool).await?;
    if removed > 0 {
        tracing::info!(account_id, host = %host_key(host), "certificate exception revoked");
    }
    Ok(removed > 0)
}

/// Pins the certificate this local endpoint presented last. `fingerprint` is
/// the one the person confirmed. Without an `account_id` the account is still
/// being set up, and the pin waits in memory for [`adopt_pins`].
pub async fn pin(
    pool: &SqlitePool,
    account_id: Option<&str>,
    host: &str,
    port: u16,
    login: &str,
    fingerprint: &str,
) -> Result<CertificatePin, GrantError> {
    if !is_loopback_host(host) {
        return Err(GrantError::NotAllowed);
    }
    let rejection = rejection_at(host, port).ok_or(GrantError::NoRejection)?;
    if !rejection.fingerprint.eq_ignore_ascii_case(fingerprint) {
        return Err(GrantError::CertificateChanged);
    }
    let pin = CertificatePin {
        account_id: account_id.map(str::to_string),
        host: host_key(host),
        port,
        login: login.to_string(),
        fingerprint: rejection.fingerprint,
        created_at: Utc::now(),
    };
    state()
        .pending_pins
        .retain(|pending| !pending.same_endpoint(&pin.host, port, login));
    match account_id {
        Some(account_id) => store_pin(pool, account_id, &pin).await?,
        None => state().pending_pins.push(pin.clone()),
    }
    state().rejections.remove(&(pin.host.clone(), port));
    tracing::info!(account_id, host = %pin.host, port, fingerprint = %pin.fingerprint,
        "local certificate pinned");
    Ok(pin)
}

async fn store_pin(
    pool: &SqlitePool,
    account_id: &str,
    pin: &CertificatePin,
) -> Result<(), GrantError> {
    let persistence = |error: sqlx::Error| GrantError::Persistence(error.to_string());
    TlsExceptionRepository::new(pool)
        .upsert_pin(&TlsPinRecord {
            account_id: account_id.to_string(),
            host: pin.host.clone(),
            port: pin.port,
            login: pin.login.clone(),
            fingerprint: pin.fingerprint.clone(),
            created_at: timestamp(pin.created_at),
        })
        .await
        .map_err(persistence)?;
    refresh(pool).await.map_err(persistence)
}

/// Stores the pins confirmed during setup under the account that now exists.
/// `endpoints` are the account's own `(host, port, login)`.
pub async fn adopt_pins(
    pool: &SqlitePool,
    account_id: &str,
    endpoints: &[(String, u16, String)],
) -> Result<(), GrantError> {
    let matching: Vec<CertificatePin> = state()
        .pending_pins
        .iter()
        .filter(|pin| {
            endpoints
                .iter()
                .any(|(host, port, login)| pin.same_endpoint(&host_key(host), *port, login))
        })
        .cloned()
        .collect();
    for pin in matching {
        store_pin(pool, account_id, &pin).await?;
        state().pending_pins.retain(|pending| *pending != pin);
    }
    Ok(())
}

/// Removes a pin. Returns whether there was one.
pub async fn unpin(
    pool: &SqlitePool,
    account_id: &str,
    host: &str,
    port: u16,
) -> Result<bool, sqlx::Error> {
    let removed = TlsExceptionRepository::new(pool)
        .delete_pin(account_id, &host_key(host), port)
        .await?;
    refresh(pool).await?;
    if removed > 0 {
        tracing::info!(account_id, host = %host_key(host), port, "local certificate unpinned");
    }
    Ok(removed > 0)
}

/// The stored pins (as last loaded from the database).
pub fn active_pins() -> Vec<CertificatePin> {
    state().pins.clone()
}

impl CertificatePin {
    fn same_endpoint(&self, host: &str, port: u16, login: &str) -> bool {
        self.host == host && self.port == port && self.login.eq_ignore_ascii_case(login)
    }
}

fn pin_from_record(record: TlsPinRecord) -> Option<CertificatePin> {
    Some(CertificatePin {
        created_at: DateTime::parse_from_rfc3339(&record.created_at)
            .ok()?
            .with_timezone(&Utc),
        account_id: Some(record.account_id),
        host: host_key(&record.host),
        port: record.port,
        login: record.login,
        fingerprint: record.fingerprint,
    })
}

/// Whether pins exist for this endpoint, and if so whether one is this certificate.
fn pinned(host: &str, port: u16, login: &str, fingerprint: &str) -> Option<bool> {
    let state = state();
    let mut pins = state
        .pins
        .iter()
        .chain(&state.pending_pins)
        .filter(|pin| pin.same_endpoint(host, port, login))
        .peekable();
    pins.peek()?;
    Some(pins.any(|pin| pin.fingerprint.eq_ignore_ascii_case(fingerprint)))
}

fn exception_from_record(record: &TlsExceptionRecord) -> Option<CertificateException> {
    let parse = |value: &str| {
        DateTime::parse_from_rfc3339(value)
            .ok()
            .map(|time| time.with_timezone(&Utc))
    };
    Some(CertificateException {
        account_id: record.account_id.clone(),
        host: host_key(&record.host),
        login: record.login.clone(),
        fingerprint: record.fingerprint.clone(),
        expires_at: parse(&record.expires_at)?,
        created_at: parse(&record.created_at)?,
        last_used_at: record.last_used_at.as_deref().and_then(parse),
    })
}

/// Whether an exception in force pins this certificate for this host and login.
fn exception_covers(host: &str, login: &str, fingerprint: &str, now: DateTime<Utc>) -> bool {
    state().exceptions.iter().any(|exception| {
        exception.host == host
            && exception.login.eq_ignore_ascii_case(login)
            && exception.fingerprint.eq_ignore_ascii_case(fingerprint)
            && exception.expires_at > now
    })
}

fn note_valid_certificate(host: &str, port: u16) {
    let mut state = state();
    if state
        .exceptions
        .iter()
        .any(|exception| exception.host == host)
    {
        state.valid_again.insert(host.to_string());
    }
    state.rejections.remove(&(host.to_string(), port));
}

fn note_exception_used(host: &str, now: DateTime<Utc>) {
    let mut state = state();
    state.used_since_settle.insert(host.to_string(), now);
    let due = state
        .last_use_logged
        .get(host)
        .is_none_or(|last| now - *last >= chrono::Duration::hours(1));
    if due {
        state.last_use_logged.insert(host.to_string(), now);
        drop(state);
        tracing::info!(
            host,
            "accepted an expired certificate under a certificate exception"
        );
    }
}

fn record_rejection(rejection: CertificateRejection) {
    let mut state = state();
    // Every handshake meets the same certificate again; the log hears about it
    // once per certificate and reason.
    let endpoint = (rejection.host.clone(), rejection.port);
    let repeated = state.rejections.get(&endpoint).is_some_and(|previous| {
        previous.fingerprint == rejection.fingerprint && previous.reason == rejection.reason
    });
    if repeated {
        tracing::debug!(host = %rejection.host, "mail server certificate rejected again");
    } else {
        tracing::warn!(
            host = %rejection.host,
            reason = rejection.reason.as_str(),
            subject = rejection.subject.as_deref().unwrap_or(""),
            not_after = rejection.not_after.and_then(unix_to_rfc3339).as_deref().unwrap_or(""),
            fingerprint = %rejection.fingerprint,
            exception_allowed = rejection.exception_allowed,
            "mail server certificate rejected"
        );
    }
    state.rejections.insert(endpoint, rejection);
}

/// Subject, issuer and validity, read with the OpenSSL that S/MIME already ships.
#[derive(Debug, Default)]
struct CertificateFacts {
    subject: Option<String>,
    issuer: Option<String>,
    not_before: Option<i64>,
    not_after: Option<i64>,
}

impl CertificateFacts {
    fn parse(der: &[u8]) -> Self {
        use openssl::asn1::{Asn1Time, Asn1TimeRef};
        use openssl::nid::Nid;
        use openssl::x509::{X509NameRef, X509};

        let Ok(certificate) = X509::from_der(der) else {
            return Self::default();
        };
        let name = |name: &X509NameRef| {
            [Nid::COMMONNAME, Nid::ORGANIZATIONNAME]
                .into_iter()
                .find_map(|nid| name.entries_by_nid(nid).next())
                .and_then(|entry| entry.data().to_string().ok())
        };
        let epoch = Asn1Time::from_unix(0).ok();
        let unix = |time: &Asn1TimeRef| {
            let diff = epoch.as_ref()?.diff(time).ok()?;
            Some(i64::from(diff.days) * 86_400 + i64::from(diff.secs))
        };
        Self {
            subject: name(certificate.subject_name()),
            issuer: name(certificate.issuer_name()),
            not_before: unix(certificate.not_before()),
            not_after: unix(certificate.not_after()),
        }
    }
}

/// The verifier of every IMAP, POP3 and ManageSieve connection, and of SMTP
/// to a server on this machine.
#[derive(Debug)]
pub struct MailCertVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    /// The login this connection signs in with: an exception only covers the
    /// account that granted it, not every account on the same server.
    login: String,
    port: u16,
}

impl MailCertVerifier {
    pub fn new(inner: Arc<dyn ServerCertVerifier>, login: impl Into<String>, port: u16) -> Self {
        Self {
            inner,
            login: login.into(),
            port,
        }
    }

    /// What this connection was refused for.
    fn refuse(
        &self,
        host: String,
        reason: RejectionReason,
        end_entity: &CertificateDer<'_>,
        exception_allowed: bool,
    ) {
        let facts = CertificateFacts::parse(end_entity.as_ref());
        record_rejection(CertificateRejection {
            pin_allowed: is_loopback_host(&host),
            host,
            port: self.port,
            login: self.login.clone(),
            reason,
            subject: facts.subject,
            issuer: facts.issuer,
            not_before: facts.not_before,
            not_after: facts.not_after,
            fingerprint: fingerprint(end_entity.as_ref()),
            exception_allowed,
        });
    }

    /// Whether the chain and the name verify at a moment the certificate was
    /// still valid. That separates "someone forgot to renew it" from "this is
    /// not the server's certificate".
    fn only_expired(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        not_after: Option<i64>,
    ) -> bool {
        let Some(moment) = not_after
            .and_then(|seconds| u64::try_from(seconds - 1).ok())
            .map(|seconds| UnixTime::since_unix_epoch(Duration::from_secs(seconds)))
        else {
            return false;
        };
        self.inner
            .verify_server_cert(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                moment,
            )
            .is_ok()
    }
}

impl ServerCertVerifier for MailCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let host = host_key(&server_name.to_str());
        // A pin decides alone: exactly that certificate, nothing else.
        if is_loopback_host(&host) {
            let presented = fingerprint(end_entity.as_ref());
            match pinned(&host, self.port, &self.login, &presented) {
                Some(true) => return Ok(ServerCertVerified::assertion()),
                Some(false) => {
                    self.refuse(host, RejectionReason::PinChanged, end_entity, false);
                    return Err(rustls::Error::InvalidCertificate(
                        CertificateError::ApplicationVerificationFailure,
                    ));
                }
                None => {}
            }
        }
        let error = match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(verified) => {
                note_valid_certificate(&host, self.port);
                return Ok(verified);
            }
            Err(error) => error,
        };
        let Some(reason) = RejectionReason::of(&error) else {
            return Err(error);
        };
        let facts = CertificateFacts::parse(end_entity.as_ref());
        let fingerprint = fingerprint(end_entity.as_ref());
        // Apple's verifier reports an expired certificate as an untyped
        // "other" error. The dates say what it was; the second verification
        // below still decides whether an exception may be offered.
        let checked_at = now.as_secs() as i64;
        let reason = match reason {
            RejectionReason::Other if facts.not_after.is_some_and(|end| end < checked_at) => {
                RejectionReason::Expired
            }
            RejectionReason::Other if facts.not_before.is_some_and(|start| start > checked_at) => {
                RejectionReason::NotYetValid
            }
            reason => reason,
        };
        let exception_allowed = reason == RejectionReason::Expired
            && self.only_expired(
                end_entity,
                intermediates,
                server_name,
                ocsp_response,
                facts.not_after,
            );
        let wall_clock = DateTime::<Utc>::from_timestamp(checked_at, 0).unwrap_or_else(Utc::now);
        if exception_allowed && exception_covers(&host, &self.login, &fingerprint, wall_clock) {
            note_exception_used(&host, wall_clock);
            return Ok(ServerCertVerified::assertion());
        }
        self.refuse(host, reason, end_entity, exception_allowed);
        Err(error)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.inner.requires_raw_public_keys()
    }

    fn root_hint_subjects(&self) -> Option<&[DistinguishedName]> {
        self.inner.root_hint_subjects()
    }
}

#[cfg(test)]
#[path = "tls_trust/pin_tests.rs"]
mod pin_tests;
#[cfg(test)]
#[path = "tls_trust/trust_tests.rs"]
mod tests;
