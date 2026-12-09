//! POP3 provider (RFC 1939).
//!
//! POP3 is a download protocol, not a mailbox protocol: it has no folders, no
//! server-side flags, and no search. Everything Satchel shows beyond "this
//! message exists" — read state, stars, archive — is therefore local only, and
//! `SourceCapabilities` says so rather than leaving the buttons looking broken.
//!
//! Messages are tracked by UIDL, the one stable identifier POP3 offers. Message
//! *numbers* are not usable as identity: they are renumbered whenever anything
//! is deleted, so a number-based cursor would re-download or skip mail.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::{timeout, timeout_at, Duration, Instant};
use tokio_rustls::TlsConnector;

use crate::accounts::ProviderConfig;

use super::imap::{
    build_snippet, mail_tls_client_config, parse_from_address, parse_from_name,
    parse_header_address_list, parse_header_value, parse_message_body, parse_message_date,
    split_references,
};
use super::security::MailSecurity;
use super::smtp::{send_via_smtp, SmtpRuntimeConfig};
use super::tls_trust::{Endpoint, MailProtocol, PinOwner, TlsTarget};
use super::traits::{
    FlagUpdate, MailProvider, MessageEnvelope, MessageRef, OutgoingMessage, RemoteFolder,
    SyncBatch, SyncCheckpoint,
};

/// POP3 exposes exactly one mailbox and has no name for it.
pub const POP3_FOLDER: &str = "INBOX";

#[derive(Clone)]
pub struct Pop3RuntimeConfig {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    /// Implicit TLS, or plaintext greeting then `STLS`.
    pub security: MailSecurity,
    /// The stored config named `security`; without it port 110 keeps its
    /// legacy refusal.
    pub security_stated: bool,
    pub username: String,
    pub password: String,
    pub smtp: SmtpRuntimeConfig,
    pub pin_owner: Option<PinOwner>,
    /// Set by tests only: speak plaintext to a fake server on this machine.
    pub plaintext_test_server: bool,
}
crate::impl_redacted_debug!(Pop3RuntimeConfig { host, port, tls, security, security_stated, username, smtp, pin_owner, plaintext_test_server; secret: password });

#[derive(Debug, Clone, Default)]
pub struct Pop3Provider {
    pub config: Option<Pop3RuntimeConfig>,
    rejection: super::traits::CredentialRejection,
}

/// Whether this account wants its mail removed from the server once it is
/// stored locally.
///
/// Read from the stored account config rather than from a live provider: the
/// removal is queued by the sync run per UIDL it committed, not by the fetch.
pub fn deletes_after_fetch(
    account_config_json: &crate::accounts::AccountConfig,
) -> Result<bool, String> {
    let nested = serde_json::from_str::<NestedPop3Config>(account_config_json).unwrap_or_default();
    Ok(!nested
        .pop3
        .unwrap_or_default()
        .leave_on_server
        .unwrap_or(true))
}

/// Which UIDLs were downloaded or rejected by a previous sync.
///
/// Stored rather than recomputed because POP3 offers no "since" query: the only
/// way to tell new mail from old is to compare the server's UIDL list against
/// what we have seen.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Pop3CursorState {
    #[serde(default)]
    seen_uidls: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    rejected_uidls: Vec<String>,
}

impl Pop3CursorState {
    fn from_checkpoint(since: &SyncCheckpoint) -> Self {
        since
            .cursor
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default()
    }

    fn to_cursor(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }
}

#[derive(Deserialize, Clone, Default)]
struct FlatPop3Config {
    host: Option<String>,
    port: Option<u16>,
    tls: Option<bool>,
    security: Option<MailSecurity>,
    username: Option<String>,
    password: Option<String>,
    leave_on_server: Option<bool>,
    plaintext_test_server: Option<bool>,
}
crate::impl_redacted_debug!(FlatPop3Config { host, port, tls, security, username, leave_on_server, plaintext_test_server; secret: password });

#[derive(Deserialize, Clone, Default)]
struct FlatSmtpConfig {
    host: Option<String>,
    port: Option<u16>,
    tls: Option<bool>,
    security: Option<MailSecurity>,
    username: Option<String>,
    password: Option<String>,
    from: Option<String>,
    from_address: Option<String>,
    plaintext_test_server: Option<bool>,
}
crate::impl_redacted_debug!(FlatSmtpConfig { host, port, tls, security, username, from, from_address, plaintext_test_server; secret: password });

#[derive(Debug, Deserialize, Default)]
struct NestedPop3Config {
    pop3: Option<FlatPop3Config>,
    smtp: Option<FlatSmtpConfig>,
}

/// Refusing plaintext needs a key of its own: the caller has to be able to say
/// *why* the account will not connect.
const PLAINTEXT_REJECTED_KEY: &str = "backend.errors.pop3PlaintextRejected";

/// Port 110 carries `USER`/`PASS` in the clear unless the session is upgraded
/// with `STLS`. A config that names its `security` has made the choice and is
/// taken at its word; without one, port 110 with TLS is refused rather than
/// guessed. A stored `tls: false` never signs in: the person picks a security.
fn rejects_plaintext(cfg: &Pop3RuntimeConfig) -> bool {
    if cfg.tls {
        return cfg.port == 110 && !cfg.security_stated;
    }
    !cfg.plaintext_test_server
}

impl Pop3Provider {
    pub fn from_account_config<C: ProviderConfig + ?Sized>(
        config: &C,
        fallback_username: &str,
    ) -> Result<Self, String> {
        let (config_json, pin_owner) = (config.json(), config.pin_owner());
        let nested = serde_json::from_str::<NestedPop3Config>(config_json).unwrap_or_default();
        let pop3 = nested.pop3.unwrap_or_default();

        let host = pop3
            .host
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| "missing POP3 host in account config".to_string())?
            .to_string();

        // 995 is implicit TLS; 110 needs `security: "starttls"` (STLS).
        super::security::reject_contradiction("pop3", pop3.tls, pop3.security)?;
        let tls = pop3.tls.unwrap_or(true);
        let port = pop3
            .port
            .unwrap_or(if !tls || pop3.security == Some(MailSecurity::Starttls) {
                110
            } else {
                995
            });
        let security = pop3
            .security
            .unwrap_or_else(|| MailSecurity::pop3_default(port));

        let username = pop3
            .username
            .as_deref()
            // Preserve command delimiters so validation can reject them.
            .map(|username| {
                if contains_command_control(username) {
                    username
                } else {
                    username.trim()
                }
            })
            .filter(|value| !value.is_empty())
            .unwrap_or(fallback_username)
            .to_string();

        let password = pop3
            .password
            .clone()
            .or_else(|| crate::utils::environment::debug_env("SATCHEL_POP3_PASSWORD"))
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                "missing POP3 password in account config and SATCHEL_POP3_PASSWORD env".to_string()
            })?;

        let smtp = nested.smtp.unwrap_or_default();
        super::security::reject_contradiction("smtp", smtp.tls, smtp.security)?;
        let smtp_port = smtp.port.unwrap_or(match smtp.security {
            Some(MailSecurity::Implicit) => 465,
            _ => 587,
        });
        let smtp_host = smtp
            .host
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(&host)
            .to_string();
        let smtp_username = smtp
            .username
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| username.clone());
        let smtp_password = smtp
            .password
            .clone()
            .or_else(|| crate::utils::environment::debug_env("SATCHEL_SMTP_PASSWORD"))
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| password.clone());
        let from_address = smtp
            .from_address
            .clone()
            .or_else(|| smtp.from.clone())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| fallback_username.to_string());

        Ok(Self {
            config: Some(Pop3RuntimeConfig {
                host,
                port,
                tls,
                security,
                security_stated: pop3.security.is_some(),
                username,
                password,
                smtp: SmtpRuntimeConfig {
                    host: smtp_host,
                    port: smtp_port,
                    tls: smtp.tls.unwrap_or(true),
                    security: smtp
                        .security
                        .unwrap_or_else(|| MailSecurity::smtp_default(smtp_port)),
                    username: smtp_username,
                    password: smtp_password,
                    from_address,
                    pin_owner: pin_owner.clone(),
                    plaintext_test_server: super::security::plaintext_test_server(
                        smtp.plaintext_test_server,
                    ),
                },
                pin_owner,
                plaintext_test_server: super::security::plaintext_test_server(
                    pop3.plaintext_test_server,
                ),
            }),
            rejection: Default::default(),
        })
    }

    fn op_timeout() -> Duration {
        Duration::from_secs(
            std::env::var("SATCHEL_POP3_TIMEOUT_SECS")
                .ok()
                .and_then(|raw| raw.parse().ok())
                .unwrap_or(30),
        )
    }

    /// Retrieve an existing message by its stable UIDL without deleting it.
    pub async fn fetch_raw_message(&self, uidl: &str) -> Result<Vec<u8>, String> {
        let (mut session, listing) = self.connect_with_uidls().await?;
        let number = listing
            .iter()
            .find(|(_, listed)| listed == uidl)
            .map(|(number, _)| *number)
            .ok_or_else(|| "backend.errors.exportOriginalUnavailable".to_string())?;
        let result = match session.retr(number).await.map_err(|err| err.to_string())? {
            Retrieved::Body(raw) => Ok(raw),
            Retrieved::Refused => Err(Pop3Error::Refused.to_string()),
            // The response is still coming in. Close without sending QUIT.
            Retrieved::Oversized(err) => return Err(err.to_string()),
        };
        let _ = session.quit().await;
        result
    }

    fn cfg(&self) -> Result<&Pop3RuntimeConfig, String> {
        self.config
            .as_ref()
            .ok_or_else(|| "POP3 provider config missing".to_string())
    }

    async fn connect_with_uidls(&self) -> Result<(Pop3Session, Vec<(u32, String)>), String> {
        let mut session = self.connect().await?;
        let listing = session.uidls().await?;
        Ok((session, listing))
    }

    /// Ask the outgoing server whether it accepts these settings.
    pub async fn test_smtp_connection(&self) -> Result<(), String> {
        super::smtp::test_connection(&self.cfg()?.smtp, Self::op_timeout()).await
    }

    /// Connect and authenticate, then hang up. Used by account discovery to
    /// test a host/username combination without ingesting anything.
    pub async fn verify_credentials(&self) -> Result<(), String> {
        let mut session = self.connect().await?;
        // STAT proves the mailbox is actually readable, not just that the
        // login was accepted.
        session
            .command("STAT")
            .await
            .map_err(|err| err.to_string())?;
        let _ = session.quit().await;
        Ok(())
    }

    /// The server said the credentials are wrong: remember it for this run.
    fn rejected(&self, error: &Pop3Error) -> String {
        let message = format!("pop3 authentication failed: {error}");
        self.rejection.record(&message);
        message
    }

    async fn connect(&self) -> Result<Pop3Session, String> {
        // A rejected login is not repeated within the run.
        if let Some(message) = self.rejection.get() {
            return Err(message);
        }
        let cfg = self.cfg()?;
        if rejects_plaintext(cfg) {
            return Err(PLAINTEXT_REJECTED_KEY.to_string());
        }
        if contains_command_control(&cfg.username) {
            return Err(
                "pop3 authentication failed: username contains a forbidden control byte".into(),
            );
        }
        if contains_command_control(&cfg.password) {
            return Err(
                "pop3 authentication failed: password contains a forbidden control byte".into(),
            );
        }

        let tcp = timeout(
            Self::op_timeout(),
            TcpStream::connect((cfg.host.as_str(), cfg.port)),
        )
        .await
        .map_err(|_| "pop3 tcp connect timed out".to_string())?
        .map_err(|err| format!("pop3 tcp connect failed: {err}"))?;

        crate::utils::network::enable_mail_keepalive(&tcp)
            .map_err(|error| format!("pop3 keepalive setup failed: {error}"))?;
        let peer = tcp.peer_addr().ok().map(|address| address.ip());

        let mut greeted = false;
        let mut session = if cfg.tls {
            let tcp = if cfg.security == MailSecurity::Starttls {
                let tcp = timeout(Self::op_timeout(), stls_upgrade_prelude(tcp))
                    .await
                    .map_err(|_| "pop3 STLS timed out".to_string())??;
                greeted = true;
                tcp
            } else {
                tcp
            };
            let target = TlsTarget {
                protocol: MailProtocol::Pop3,
                port: cfg.port,
                login: cfg.username.clone(),
                owner: cfg.pin_owner.clone(),
            };
            let endpoint =
                Endpoint::new(target.owner.clone(), target.protocol, &cfg.host, cfg.port);
            let connector = TlsConnector::from(Arc::new(mail_tls_client_config(&target, peer)?));
            let server_name = rustls_pki_types::ServerName::try_from(cfg.host.clone())
                .map_err(|err| format!("invalid POP3 TLS server name: {err}"))?;
            let stream = timeout(Self::op_timeout(), connector.connect(server_name, tcp))
                .await
                .map_err(|_| "pop3 tls handshake timed out".to_string())?
                .map_err(|err| super::tls_trust::handshake_error(&endpoint, &err))?;
            Pop3Session::new(Box::new(stream))
        } else {
            Pop3Session::new(Box::new(tcp))
        };

        // Greeting first (a STLS upgrade consumed it already), then credentials.
        if !greeted {
            let deadline = Instant::now() + session.op_timeout;
            session
                .read_status(deadline)
                .await
                .map_err(|err| err.to_string())?;
        }
        session
            .command(&format!("USER {}", cfg.username))
            .await
            .map_err(|err| match err {
                Pop3Error::AuthRejected => self.rejected(&err),
                _ => format!("pop3 USER failed: {err}"),
            })?;
        session
            .command(&format!("PASS {}", cfg.password))
            .await
            .map_err(|err| match err {
                Pop3Error::AuthRejected => self.rejected(&err),
                _ => format!("pop3 authentication failed: {err}"),
            })?;
        Ok(session)
    }
}

/// Read the plaintext greeting and negotiate `STLS`; the stream is then ready
/// for the TLS handshake. Byte-wise reads: nothing past the `+OK` line may be
/// consumed before the handshake.
async fn stls_upgrade_prelude(mut tcp: TcpStream) -> Result<TcpStream, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    async fn line(tcp: &mut TcpStream) -> Result<String, String> {
        let mut bytes = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            if bytes.len() >= PROTOCOL_LINE_BYTES {
                return Err("pop3 STLS reply line is not terminated".into());
            }
            tcp.read_exact(&mut byte)
                .await
                .map_err(|err| format!("pop3 STLS read failed: {err}"))?;
            bytes.push(byte[0]);
            if bytes.ends_with(b"\r\n") {
                return Ok(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    if !line(&mut tcp).await?.starts_with("+OK") {
        return Err("pop3 greeting refused".into());
    }
    tcp.write_all(b"STLS\r\n")
        .await
        .map_err(|err| format!("pop3 STLS write failed: {err}"))?;
    if !line(&mut tcp).await?.starts_with("+OK") {
        return Err("pop3 server refused STLS".into());
    }
    Ok(tcp)
}

// RFC 1939 allows 512 bytes for protocol response lines, including CRLF.
// Mail content gets a more generous line limit for long lines in real mail.
const PROTOCOL_LINE_BYTES: usize = 512;
const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_BATCH_BYTES: usize = 64 * 1024 * 1024;
// Bound work on maildrops with many failures. The cursor lets each new run
// skip the permanent failures from earlier passes.
const MAX_REJECTED_PER_BATCH: usize = 200;
const MAX_OVERSIZED_PER_BATCH: usize = 4;

struct MultilineLimits {
    line_bytes: usize,
    body_bytes: usize,
    timeout_multiplier: u32,
}

const UIDL_LIMITS: MultilineLimits = MultilineLimits {
    line_bytes: PROTOCOL_LINE_BYTES,
    body_bytes: 16 * 1024 * 1024,
    timeout_multiplier: 1,
};
const RETR_LIMITS: MultilineLimits = MultilineLimits {
    line_bytes: 1024 * 1024,
    body_bytes: MAX_MESSAGE_BYTES,
    timeout_multiplier: 4,
};

#[derive(Debug, thiserror::Error)]
enum Pop3Error {
    #[error("pop3 command contains a forbidden control byte")]
    InvalidCommand,
    #[error("pop3 server refused the command")]
    Refused,
    /// RFC 3206 `-ERR [AUTH]`: the credentials are wrong. A bare `-ERR` is
    /// ambiguous (a locked maildrop says the same) and stays `Refused`.
    #[error("pop3 server rejected the credentials")]
    AuthRejected,
    #[error("pop3 server temporarily refused the command")]
    TemporarilyRefused,
    #[error("pop3 server sent an unexpected status")]
    UnexpectedStatus,
    #[error("pop3 response line size limit exceeded")]
    LineTooLong,
    #[error("pop3 multiline response size limit exceeded")]
    BodyTooLarge,
    #[error("pop3 connection closed before the end of a response line")]
    Closed,
    #[error("pop3 read timed out")]
    ReadTimeout,
    #[error("pop3 read failed: {0}")]
    Read(std::io::Error),
    #[error("pop3 write timed out")]
    WriteTimeout,
    #[error("pop3 write failed: {0}")]
    Write(std::io::Error),
}

fn contains_command_control(line: &str) -> bool {
    line.bytes()
        .any(|byte| matches!(byte, b'\r' | b'\n' | b'\0'))
}

/// One POP3 connection. Boxed so plain and TLS streams share a type.
struct Pop3Session {
    stream: BufReader<Box<dyn Pop3Stream>>,
    op_timeout: Duration,
}

trait Pop3Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Pop3Stream for T {}

impl Pop3Session {
    fn new(stream: Box<dyn Pop3Stream>) -> Self {
        Self {
            stream: BufReader::new(stream),
            op_timeout: Pop3Provider::op_timeout(),
        }
    }

    /// Read bytes up to and including LF, checking the budget before copying
    /// from the fixed-size socket buffer. A partial line is never successful.
    async fn read_response_line(
        &mut self,
        line: &mut Vec<u8>,
        limit: usize,
        response_deadline: Instant,
    ) -> Result<(), Pop3Error> {
        line.clear();
        let deadline = response_deadline.min(Instant::now() + self.op_timeout);
        loop {
            if Instant::now() >= deadline {
                return Err(Pop3Error::ReadTimeout);
            }
            let available = timeout_at(deadline, self.stream.fill_buf())
                .await
                .map_err(|_| Pop3Error::ReadTimeout)?
                .map_err(Pop3Error::Read)?;
            if available.is_empty() {
                return Err(Pop3Error::Closed);
            }
            let newline = available.iter().position(|&byte| byte == b'\n');
            let count = newline.map_or(available.len(), |index| index + 1);
            let remaining = limit - line.len();
            if count > remaining || (count == remaining && newline.is_none()) {
                return Err(Pop3Error::LineTooLong);
            }
            line.extend_from_slice(&available[..count]);
            self.stream.consume(count);
            if newline.is_some() {
                return Ok(());
            }
        }
    }

    async fn read_status(&mut self, deadline: Instant) -> Result<(), Pop3Error> {
        let mut line = Vec::new();
        self.read_response_line(&mut line, PROTOCOL_LINE_BYTES, deadline)
            .await?;
        // Avoid relaying server-supplied status text, including any credentials
        // it may echo. RFC 3206 marks a temporary system failure as [SYS/TEMP].
        let mut words = line
            .split(|byte| byte.is_ascii_whitespace())
            .filter(|word| !word.is_empty());
        match words.next() {
            Some(b"+OK") => Ok(()),
            Some(b"-ERR") => match words.next() {
                Some(code) if code.eq_ignore_ascii_case(b"[SYS/TEMP]") => {
                    Err(Pop3Error::TemporarilyRefused)
                }
                Some(code) if code.eq_ignore_ascii_case(b"[AUTH]") => Err(Pop3Error::AuthRejected),
                _ => Err(Pop3Error::Refused),
            },
            _ => Err(Pop3Error::UnexpectedStatus),
        }
    }

    async fn write_line(&mut self, line: &str) -> Result<(), Pop3Error> {
        if contains_command_control(line) {
            return Err(Pop3Error::InvalidCommand);
        }
        let payload = format!("{line}\r\n");
        timeout(
            self.op_timeout,
            self.stream.get_mut().write_all(payload.as_bytes()),
        )
        .await
        .map_err(|_| Pop3Error::WriteTimeout)?
        .map_err(Pop3Error::Write)
    }

    async fn command(&mut self, line: &str) -> Result<(), Pop3Error> {
        self.write_line(line).await?;
        self.read_status(Instant::now() + self.op_timeout).await
    }

    async fn multiline_command(
        &mut self,
        command: &str,
        limits: MultilineLimits,
    ) -> Result<Vec<u8>, Pop3Error> {
        self.write_line(command).await?;
        let deadline = Instant::now() + self.op_timeout.saturating_mul(limits.timeout_multiplier);
        self.read_status(deadline).await?;

        let mut body = Vec::new();
        let mut line = Vec::new();
        loop {
            let remaining = limits.body_bytes - body.len();
            // Leave room for the terminator or one stuffed dot, and normalize
            // LF-only responses to CRLF for compatibility.
            let line_limit = limits.line_bytes.min(remaining + b".\r\n".len());
            match self
                .read_response_line(&mut line, line_limit, deadline)
                .await
            {
                Err(Pop3Error::LineTooLong) if line_limit < limits.line_bytes => {
                    return Err(Pop3Error::BodyTooLarge);
                }
                result => result?,
            }
            let content = line
                .strip_suffix(b"\r\n")
                .unwrap_or(&line[..line.len() - 1]);
            if content == b"." {
                return Ok(body);
            }
            // RFC 1939 §3 removes one leading dot from each stuffed line.
            let content = content.strip_prefix(b".").unwrap_or(content);
            if content.len() + 2 > remaining {
                return Err(Pop3Error::BodyTooLarge);
            }
            body.extend_from_slice(content);
            body.extend_from_slice(b"\r\n");
        }
    }

    async fn uidls(&mut self) -> Result<Vec<(u32, String)>, String> {
        let listing = self
            .multiline_command("UIDL", UIDL_LIMITS)
            .await
            .map_err(|err| format!("pop3 UIDL failed: {err}"))?;
        Ok(parse_uidl_listing(&listing))
    }

    async fn retr(&mut self, number: u32) -> Result<Retrieved, Pop3Error> {
        match self
            .multiline_command(&format!("RETR {number}"), RETR_LIMITS)
            .await
        {
            Ok(raw) => Ok(Retrieved::Body(raw)),
            Err(Pop3Error::Refused) => Ok(Retrieved::Refused),
            Err(err @ (Pop3Error::LineTooLong | Pop3Error::BodyTooLarge)) => {
                Ok(Retrieved::Oversized(err))
            }
            Err(err) => Err(err),
        }
    }

    async fn quit(mut self) -> Result<(), Pop3Error> {
        self.command("QUIT").await
    }
}

/// A refused message leaves the session usable. An oversized response must
/// be abandoned with its connection before issuing another command.
enum Retrieved {
    Body(Vec<u8>),
    Refused,
    Oversized(Pop3Error),
}

/// UIDL returns one "<number> <unique-id>" pair per line.
fn parse_uidl_listing(listing: &[u8]) -> Vec<(u32, String)> {
    listing
        .split(|&byte| byte == b'\n')
        .filter_map(|line| {
            let line = String::from_utf8_lossy(line);
            let mut parts = line.split_whitespace();
            let number = parts.next()?.parse::<u32>().ok()?;
            let uidl = parts.next()?.to_string();
            Some((number, uidl))
        })
        .collect()
}

/// Split a raw message into its header block and the body offset.
///
/// Headers are read lossily; the body stays bytes so its part charset decides.
fn split_headers(raw: &[u8]) -> (String, usize) {
    for separator in [b"\r\n\r\n".as_slice(), b"\n\n".as_slice()] {
        if let Some(index) = raw
            .windows(separator.len())
            .position(|window| window == separator)
        {
            return (
                String::from_utf8_lossy(&raw[..index]).into_owned(),
                index + separator.len(),
            );
        }
    }
    (String::from_utf8_lossy(raw).into_owned(), raw.len())
}

fn envelope_from_raw(uidl: &str, raw: Vec<u8>, receiver: &str) -> MessageEnvelope {
    let message_len = raw.len();
    let (header, body_offset) = split_headers(&raw);
    let parsed_body = parse_message_body(&header, Some(&raw[body_offset..]));
    let subject = parse_header_value(&header, "Subject").unwrap_or_else(|| "(no subject)".into());
    let snippet = build_snippet(
        &subject,
        parsed_body.text.as_deref(),
        parsed_body.html.as_deref(),
    );

    let auth_results = parse_header_value(&header, "Authentication-Results")
        .map(|value| crate::providers::traits::trusted_authentication_results(&value, receiver));

    MessageEnvelope {
        remote_id: uidl.to_string(),
        remote_uidvalidity: None,
        remote_thread_id: None,
        original_source: Some(raw),
        mailbox_ids: vec![POP3_FOLDER.to_string()],
        message_id_header: parse_header_value(&header, "Message-ID"),
        in_reply_to: parse_header_value(&header, "In-Reply-To"),
        references: parse_header_value(&header, "References")
            .map(|raw| split_references(&raw))
            .unwrap_or_default(),
        subject,
        snippet,
        from_address: parse_from_address(&header).unwrap_or_else(|| "unknown@pop3.local".into()),
        from_name: parse_from_name(&header),
        to_addresses: parse_header_address_list(&header, "To"),
        cc_addresses: parse_header_address_list(&header, "Cc"),
        bcc_addresses: Vec::new(),
        reply_to: parse_header_value(&header, "Reply-To"),
        remote_draft_id: None,
        remote_draft_version: None,
        // POP3 has no server-side receive time to fall back on.
        received_at_rfc3339: None,
        date_rfc3339: parse_message_date(&header, None, chrono::Utc::now()),
        body_text: parsed_body.text,
        body_html: parsed_body.html,
        // POP3 has no server-side flags. Everything arrives unread, and read
        // state lives only in the local database from then on.
        is_read: false,
        is_starred: false,
        workflow_marker: None,
        body_calendar: parsed_body.calendar,
        smime_encrypted: parsed_body.smime_encrypted,
        smime_signed: parsed_body.smime_signed,
        pgp_signed: parsed_body.pgp_signed,
        trust: super::traits::MessageTrust {
            auth_verified: auth_results.as_ref().is_some_and(|(spf, dkim, dmarc)| {
                spf.is_some() || dkim.is_some() || dmarc.is_some()
            }),
            ..parsed_body.trust
        },
        list_unsubscribe: parse_header_value(&header, "List-Unsubscribe"),
        list_unsubscribe_post: parse_header_value(&header, "List-Unsubscribe-Post"),
        list_id: parse_header_value(&header, "List-Id")
            .as_deref()
            .and_then(crate::providers::traits::normalize_list_id),
        provider_size: i64::try_from(message_len).ok(),
        from_mailbox_count: parse_header_value(&header, "From")
            .as_deref()
            .and_then(crate::providers::traits::from_mailbox_count),
        auth_spf: auth_results.as_ref().and_then(|results| results.0.clone()),
        auth_dkim: auth_results.as_ref().and_then(|results| results.1.clone()),
        auth_dmarc: auth_results.as_ref().and_then(|results| results.2.clone()),
        spam_hint_headers: crate::spam::tokenizer::extract_hint_headers(&header),
        headers_complete: false,
        satchel_marks: Vec::new(),
        chat: crate::chat::parse_chat_headers(&header),
        autocrypt_headers: crate::chat::header_values(&header, "Autocrypt"),
        autocrypt_eligible: crate::chat::autocrypt_eligible_block(&header),
        attachments: parsed_body.attachments,
    }
}

/// Cap per sync run so a first connection to a large mailbox does not block
/// the UI for minutes; the rest follows on the next pass.
fn fetch_limit() -> usize {
    std::env::var("SATCHEL_POP3_FETCH_LIMIT")
        .ok()
        .and_then(|raw| raw.parse().ok())
        .filter(|value| *value > 0)
        .unwrap_or(200)
}

impl Pop3Provider {
    /// Download what the cursor has not seen yet. Never deletes: the sync run
    /// queues the removal of the UIDLs it managed to commit, so nothing leaves
    /// the server that is not stored locally.
    async fn sync_batch(
        &self,
        since: SyncCheckpoint,
        limit: usize,
    ) -> crate::sync::errors::SyncResult<SyncBatch> {
        let mut state = Pop3CursorState::from_checkpoint(&since);
        let mut handled: HashSet<String> = state
            .seen_uidls
            .iter()
            .chain(&state.rejected_uidls)
            .cloned()
            .collect();

        let (mut session, mut listing) = self.connect_with_uidls().await?;
        let receiver = self.cfg()?.host.as_str();
        let mut messages = Vec::new();
        let mut source_bytes = 0;
        let mut rejected = 0;
        let mut oversized = 0;
        let mut interruption = None;

        'sessions: loop {
            for (number, uidl) in &listing {
                if handled.contains(uidl) {
                    continue;
                }
                let outcome = session.retr(*number).await;
                match outcome {
                    Ok(Retrieved::Body(raw)) => {
                        if source_bytes + raw.len() > MAX_BATCH_BYTES {
                            break;
                        }
                        source_bytes += raw.len();
                        handled.insert(uidl.clone());
                        state.seen_uidls.push(uidl.clone());
                        messages.push(envelope_from_raw(uidl, raw, receiver));
                        if messages.len() >= limit || source_bytes == MAX_BATCH_BYTES {
                            break;
                        }
                    }
                    Ok(Retrieved::Refused) | Err(Pop3Error::TemporarilyRefused) => {
                        handled.insert(uidl.clone());
                        if matches!(outcome, Ok(Retrieved::Refused)) {
                            tracing::warn!(%uidl, "pop3 server refused RETR, skipping message");
                            state.rejected_uidls.push(uidl.clone());
                        } else {
                            interruption =
                                Some(format!("pop3 RETR temporarily refused for {uidl}"));
                        }
                        rejected += 1;
                        if rejected >= MAX_REJECTED_PER_BATCH {
                            break;
                        }
                    }
                    Ok(Retrieved::Oversized(err)) => {
                        tracing::warn!(%uidl, %err, "pop3 RETR exceeded the response budget, skipping message");
                        handled.insert(uidl.clone());
                        state.rejected_uidls.push(uidl.clone());
                        rejected += 1;
                        oversized += 1;
                        // A partial RETR cannot be followed by another command.
                        // New sessions must resolve message numbers again by UIDL.
                        drop(session);
                        if oversized >= MAX_OVERSIZED_PER_BATCH
                            || rejected >= MAX_REJECTED_PER_BATCH
                        {
                            break 'sessions;
                        }
                        match self.connect_with_uidls().await {
                            Ok((next_session, next_listing)) => {
                                session = next_session;
                                listing = next_listing;
                                continue 'sessions;
                            }
                            Err(err) => {
                                interruption = Some(err);
                                break 'sessions;
                            }
                        }
                    }
                    Err(err) => {
                        drop(session);
                        let error = format!("pop3 RETR failed for {uidl}: {err}");
                        if messages.is_empty() && rejected == 0 {
                            return Err(error.into());
                        }
                        interruption = Some(error);
                        break 'sessions;
                    }
                }
            }
            let _ = session.quit().await;
            break;
        }

        // A UIDL that remains on the server must remain in the cursor. Evicting
        // old entries redownloads them before newer mail on every sync run.
        let listed: HashSet<&str> = listing.iter().map(|(_, uidl)| uidl.as_str()).collect();
        state
            .seen_uidls
            .retain(|uidl| listed.contains(uidl.as_str()));
        state
            .rejected_uidls
            .retain(|uidl| listed.contains(uidl.as_str()));

        Ok(SyncBatch {
            flag_updates: Vec::new(),
            messages,
            // Deletions on the server are not observable in a way we can map to
            // local messages: a UIDL simply stops being listed, which also
            // happens with leave-on-server mailboxes pruned by the provider.
            removals: Vec::new(),
            remote_uidvalidity: None,
            reset_folder: false,
            snapshot_required: false,
            interruption,
            next: SyncCheckpoint {
                cursor: state.to_cursor(),
            },
        })
    }
}

#[async_trait]
impl MailProvider for Pop3Provider {
    fn credential_rejection(&self) -> Option<super::traits::CredentialRejection> {
        Some(self.rejection.clone())
    }

    async fn sync_folders(&self) -> crate::sync::errors::SyncResult<Vec<RemoteFolder>> {
        // POP3 has exactly one mailbox and no way to name it.
        Ok(vec![RemoteFolder {
            id: POP3_FOLDER.to_string(),
            name: POP3_FOLDER.to_string(),
            kind: Some("inbox".to_string()),
        }])
    }

    async fn sync_messages(
        &self,
        _folder: &str,
        since: SyncCheckpoint,
    ) -> crate::sync::errors::SyncResult<SyncBatch> {
        self.sync_batch(since, fetch_limit()).await
    }

    async fn send(&self, message: OutgoingMessage) -> crate::sync::errors::SyncResult<()> {
        // POP3 cannot send; a POP3 account is paired with an SMTP server.
        Ok(send_via_smtp(&self.cfg()?.smtp, message).await?)
    }

    async fn set_flags(
        &self,
        _messages: &[MessageRef],
        _flags: FlagUpdate,
    ) -> crate::sync::errors::SyncResult<()> {
        // Not an error: read state and stars are local by design for POP3, and
        // failing here would surface a red sync error for a normal action.
        Ok(())
    }

    async fn move_messages(
        &self,
        _messages: &[MessageRef],
        _target: &str,
    ) -> crate::sync::errors::SyncResult<()> {
        Err("POP3 has no folders; moving messages is not supported".into())
    }

    async fn delete_messages(
        &self,
        messages: &[MessageRef],
    ) -> crate::sync::errors::SyncResult<()> {
        if messages.is_empty() {
            return Ok(());
        }

        // DELE addresses messages by their per-session number, which is not
        // stable, so map UIDLs to numbers within this connection.
        let (mut session, listing) = self.connect_with_uidls().await?;
        let wanted: HashSet<&str> = messages
            .iter()
            .map(|message| message.remote_id.as_str())
            .collect();

        for (number, uidl) in listing {
            if wanted.contains(uidl.as_str()) {
                session
                    .command(&format!("DELE {number}"))
                    .await
                    .map_err(|err| err.to_string())?;
            }
        }

        // QUIT commits DELE. A refusal or dropped connection stays retryable.
        session
            .quit()
            .await
            .map_err(|err| crate::sync::errors::SyncError::Transient(err.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"{"pop3":{"host":"pop.example.test","username":"me@example.test","password":"secret"},"smtp":{"host":"smtp.example.test","port":587,"from_address":"me@example.test"}}"#;

    #[tokio::test]
    async fn deletions_require_a_successful_quit() {
        for reply in [
            Some("+OK committed\r\n"),
            Some("-ERR update failed\r\n"),
            Some("+OKAY invalid status\r\n"),
            None,
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(async move {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                socket.get_mut().write_all(b"+OK ready\r\n").await.unwrap();
                loop {
                    let mut line = String::new();
                    if socket.read_line(&mut line).await.unwrap() == 0 {
                        break;
                    }
                    let response = match line.trim() {
                        "UIDL" => "+OK listing\r\n1 uidl\r\n.\r\n",
                        "QUIT" => {
                            if let Some(reply) = reply {
                                socket.get_mut().write_all(reply.as_bytes()).await.unwrap();
                            }
                            break;
                        }
                        _ => "+OK\r\n",
                    };
                    socket
                        .get_mut()
                        .write_all(response.as_bytes())
                        .await
                        .unwrap();
                }
            });
            let result = provider_on(port)
                .delete_messages(&[MessageRef {
                    remote_id: "uidl".into(),
                    source_folder: None,
                    source_uidvalidity: None,
                }])
                .await;
            assert_eq!(result.is_ok(), reply == Some("+OK committed\r\n"));
            if let Err(error) = result {
                assert!(!error.is_permanent());
            }
            server.await.unwrap();
        }
    }

    /// POP3 has no second parser to fall back on: a signed structure that is
    /// refused as signed must still arrive as readable, unsigned mail.
    #[test]
    fn a_refused_signed_structure_arrives_unsigned_not_blank() {
        let raw = include_bytes!("../../tests/corpus/pgp-mime/forged-quoted-boundary.eml");
        let envelope = super::envelope_from_raw("x", raw.to_vec(), "unknown");
        assert!(envelope.pgp_signed.is_none());
        assert!(!envelope.trust.root_crypto);
        assert!(
            envelope
                .body_text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            "{:?}",
            envelope.body_text
        );
    }

    #[test]
    fn rejects_markup_in_attachment_mime_types() {
        let raw = b"Content-Type: multipart/related; boundary=x\r\n\r\n--x\r\nContent-Type: image/png\"><link rel=preconnect href=https://u1.t.example>\r\nContent-ID: <x>\r\nContent-Disposition: inline; filename=logo.png\r\n\r\nAAAA\r\n--x--\r\n";
        let envelope = super::envelope_from_raw("x", raw.to_vec(), "unknown");
        assert_eq!(
            envelope.attachments[0].content_type,
            "application/octet-stream"
        );
    }

    #[test]
    fn defaults_to_implicit_tls_on_995() {
        let provider = Pop3Provider::from_account_config(CONFIG, "me@example.test").unwrap();
        let cfg = provider.config.unwrap();
        assert!(cfg.tls);
        assert_eq!(cfg.port, 995);
    }

    #[test]
    fn starttls_on_110_is_encrypted_and_accepted() {
        let json = CONFIG.replace(
            r#""host":"pop.example.test""#,
            r#""host":"pop.example.test","security":"starttls""#,
        );
        let cfg = Pop3Provider::from_account_config(&json, "me@example.test")
            .unwrap()
            .config
            .unwrap();
        assert!(cfg.tls);
        assert_eq!((cfg.port, cfg.security), (110, MailSecurity::Starttls));
        assert!(!super::rejects_plaintext(&cfg));
    }

    #[tokio::test]
    async fn stls_prelude_reads_the_greeting_and_stops_before_the_handshake() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            socket.write_all(b"+OK hello\r\n").await.unwrap();
            let mut buf = [0u8; 6];
            socket.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"STLS\r\n");
            socket.write_all(b"+OK go ahead\r\nTLS").await.unwrap();
        });
        let tcp = TcpStream::connect(addr).await.unwrap();
        let mut tcp = super::stls_upgrade_prelude(tcp).await.unwrap();
        let mut rest = [0u8; 3];
        tcp.read_exact(&mut rest).await.unwrap();
        assert_eq!(&rest, b"TLS", "no byte past the +OK line is consumed");
        server.await.unwrap();
    }

    #[test]
    fn plain_configuration_uses_110() {
        let json = CONFIG.replace(
            r#""host":"pop.example.test""#,
            r#""host":"pop.example.test","tls":false"#,
        );
        let cfg = Pop3Provider::from_account_config(&json, "me@example.test")
            .unwrap()
            .config
            .unwrap();
        assert!(!cfg.tls);
        assert_eq!(cfg.port, 110);
    }

    fn runtime_config(port: u16, tls: bool) -> Pop3RuntimeConfig {
        Pop3RuntimeConfig {
            // TEST-NET-1: routable nowhere, so a socket attempt cannot succeed
            // by accident and the assertion stays about the refusal itself.
            host: "192.0.2.1".to_owned(),
            port,
            tls,
            security: MailSecurity::Implicit,
            security_stated: false,
            username: "me@example.test".to_owned(),
            password: "secret".to_owned(),
            smtp: SmtpRuntimeConfig {
                host: "192.0.2.1".to_owned(),
                port: 587,
                tls: true,
                security: MailSecurity::Starttls,
                username: "me@example.test".to_owned(),
                password: "secret".to_owned(),
                from_address: "me@example.test".to_owned(),
                pin_owner: None,
                plaintext_test_server: false,
            },
            pin_owner: None,
            plaintext_test_server: false,
        }
    }

    /// Only the RFC 3206 `[AUTH]` code says the password is wrong; a locked
    /// maildrop or a bare `-ERR` must stay retryable.
    #[tokio::test]
    async fn only_an_auth_code_reads_as_a_credential_rejection() {
        for (reply, expected) in [
            ("-ERR [AUTH] invalid password", "AuthRejected"),
            ("-ERR [IN-USE] mailbox locked", "Refused"),
            ("-ERR bad login", "Refused"),
            ("-ERR [SYS/TEMP] try later", "TemporarilyRefused"),
        ] {
            let (client, mut server) = tokio::io::duplex(256);
            server
                .write_all(format!("{reply}\r\n").as_bytes())
                .await
                .unwrap();
            let mut session = Pop3Session::new(Box::new(client));
            let error = session
                .read_status(Instant::now() + Duration::from_secs(2))
                .await
                .unwrap_err();
            assert_eq!(format!("{error:?}"), expected, "{reply}");
        }
        let provider = Pop3Provider::default();
        assert!(provider.rejection.get().is_none());
        provider.rejected(&Pop3Error::AuthRejected);
        assert!(provider.rejection.get().is_some());
    }

    /// The password would otherwise go out as `PASS hunter2` on a port that
    /// has no way to upgrade the session.
    #[tokio::test]
    async fn port_110_without_explicit_plaintext_opt_in_is_rejected() {
        let provider = Pop3Provider {
            config: Some(runtime_config(110, true)),
            ..Pop3Provider::default()
        };

        let error = match provider.connect().await {
            Err(error) => error,
            Ok(_) => panic!("port 110 must not be connected to with TLS requested"),
        };

        // The refusal, not a connect timeout: no socket was opened.
        assert_eq!(error, "backend.errors.pop3PlaintextRejected");
    }

    /// A stored `tls: false` never signs in, on this machine either, and is
    /// never combined with a stated security.
    #[test]
    fn a_stored_tls_false_never_signs_in_and_is_never_combined_with_a_security() {
        let plain = |host: &str| {
            Pop3Provider::from_account_config(
                &CONFIG.replace(
                    r#""host":"pop.example.test""#,
                    &format!(r#""host":"{host}","tls":false,"port":110"#),
                ),
                "me@example.test",
            )
            .expect("plaintext config")
            .config
            .expect("runtime config")
        };
        assert!(super::rejects_plaintext(&plain("pop.example.test")));
        assert!(super::rejects_plaintext(&plain("127.0.0.1")));
        assert!(super::rejects_plaintext(&runtime_config(110, true)));
        assert!(!super::rejects_plaintext(&runtime_config(995, true)));

        let contradictory = CONFIG.replace(
            r#""host":"pop.example.test""#,
            r#""host":"127.0.0.1","tls":false,"security":"starttls""#,
        );
        assert!(Pop3Provider::from_account_config(&contradictory, "me@example.test").is_err());
    }

    #[test]
    fn explicit_implicit_tls_on_port_110_is_not_refused_up_front() {
        let mut cfg = runtime_config(110, true);
        cfg.security_stated = true;
        assert!(!super::rejects_plaintext(&cfg));
    }

    #[tokio::test]
    async fn an_unterminated_stls_reply_is_refused_at_the_line_limit() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut line = b"+OK".to_vec();
            line.resize(super::PROTOCOL_LINE_BYTES + 8, b'x');
            let _ = socket.write_all(&line).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
        });
        let tcp = TcpStream::connect(addr).await.unwrap();
        let error = super::stls_upgrade_prelude(tcp).await.unwrap_err();
        assert!(error.contains("not terminated"), "{error}");
        server.await.unwrap();
    }

    /// Deleting the user's only copy of their mail must never be the default.
    #[test]
    fn leaves_mail_on_the_server_unless_asked_otherwise() {
        use crate::accounts::AccountConfig;
        assert!(!super::deletes_after_fetch(&AccountConfig::from_plaintext(CONFIG)).unwrap());

        let opt_in = CONFIG.replace(
            r#""password":"secret""#,
            r#""password":"secret","leave_on_server":false"#,
        );
        assert!(super::deletes_after_fetch(&AccountConfig::from_plaintext(opt_in)).unwrap());
    }

    #[test]
    fn smtp_falls_back_to_the_pop3_credentials() {
        let minimal = r#"{"pop3":{"host":"mail.example.test","username":"me@example.test","password":"secret"}}"#;
        let cfg = Pop3Provider::from_account_config(minimal, "me@example.test")
            .unwrap()
            .config
            .unwrap();
        assert_eq!(cfg.smtp.host, "mail.example.test");
        assert_eq!(cfg.smtp.username, "me@example.test");
        assert_eq!(cfg.smtp.password, "secret");
    }

    #[test]
    fn a_missing_host_is_an_error_rather_than_a_silent_default() {
        assert!(Pop3Provider::from_account_config(r#"{"pop3":{}}"#, "me@example.test").is_err());
    }

    #[test]
    fn parses_uidl_listings_and_ignores_malformed_lines() {
        let listing = b"1 abc123\r\n2 def456\r\ngarbage\r\n3\r\n4 ghi789 extra\r\n";
        assert_eq!(
            parse_uidl_listing(listing),
            vec![
                (1, "abc123".to_string()),
                (2, "def456".to_string()),
                (4, "ghi789".to_string()),
            ]
        );
    }

    #[test]
    fn a_cursor_round_trips_through_the_checkpoint() {
        let state = Pop3CursorState {
            seen_uidls: vec!["a".into(), "b".into()],
            rejected_uidls: vec!["c".into()],
        };
        let restored = Pop3CursorState::from_checkpoint(&SyncCheckpoint {
            cursor: state.to_cursor(),
        });
        assert_eq!(restored.seen_uidls, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(restored.rejected_uidls, vec!["c"]);
        let older = Pop3CursorState::from_checkpoint(&SyncCheckpoint {
            cursor: Some(r#"{"seen_uidls":["a"]}"#.into()),
        });
        assert_eq!(older.seen_uidls, vec!["a"]);
        assert!(older.rejected_uidls.is_empty());
    }

    #[tokio::test]
    async fn a_large_leave_on_server_mailbox_keeps_old_uidls_seen() {
        let messages = (1..=50_001).map(plain_message).collect();
        let port = spawn_fake_server(messages, None, None).await;
        let previous = Pop3CursorState {
            seen_uidls: (1..=50_000).map(|n| format!("UIDL-{n}")).collect(),
            rejected_uidls: Vec::new(),
        };
        let batch = provider_on(port)
            .sync_messages(
                POP3_FOLDER,
                SyncCheckpoint {
                    cursor: previous.to_cursor(),
                },
            )
            .await
            .expect("sync newest message");

        assert_eq!(batch.messages.len(), 1);
        assert_eq!(batch.messages[0].remote_id, "UIDL-50001");
        let remembered = Pop3CursorState::from_checkpoint(&batch.next);
        assert!(remembered.seen_uidls.contains(&"UIDL-1".to_string()));
        assert!(remembered.seen_uidls.contains(&"UIDL-50001".to_string()));

        let port = spawn_fake_server((1..=50_001).map(plain_message).collect(), None, None).await;
        let next = provider_on(port)
            .sync_messages(POP3_FOLDER, batch.next)
            .await
            .expect("next sync");
        assert!(
            next.messages.is_empty(),
            "seen mail must not be fetched again"
        );
    }

    #[test]
    fn an_absent_or_broken_cursor_starts_from_scratch() {
        for cursor in [None, Some("not json".to_string())] {
            let state = Pop3CursorState::from_checkpoint(&SyncCheckpoint { cursor });
            assert!(state.seen_uidls.is_empty());
        }
    }

    #[test]
    fn builds_an_envelope_from_a_raw_message() {
        let raw = "From: Alice <alice@example.test>\r\nTo: me@example.test\r\nSubject: Angebot\r\nMessage-ID: <m1@example.test>\r\nDate: Wed, 15 Jul 2026 10:00:00 +0000\r\n\r\nHallo Welt\r\n";
        let envelope = envelope_from_raw("uidl-1", raw.as_bytes().to_vec(), "unknown");

        assert_eq!(envelope.remote_id, "uidl-1");
        assert_eq!(envelope.original_source.as_deref(), Some(raw.as_bytes()));
        assert_eq!(envelope.subject, "Angebot");
        assert_eq!(envelope.from_address, "alice@example.test");
        assert_eq!(envelope.from_name.as_deref(), Some("Alice"));
        assert_eq!(
            envelope.message_id_header.as_deref(),
            Some("<m1@example.test>")
        );
        // POP3 reports no flags, so everything starts unread.
        assert!(!envelope.is_read);
        assert!(!envelope.is_starred);
    }

    #[test]
    fn carries_rfc3156_signed_mime_into_the_envelope() {
        let raw = "From: Alice <alice@example.test>\r\n\
Subject: Signed\r\n\
Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=\"pgp\"\r\n\
\r\n\
--pgp\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
Signed body\r\n\
--pgp\r\n\
Content-Type: application/pgp-signature\r\n\
\r\n\
-----BEGIN PGP SIGNATURE-----\r\n\
-----END PGP SIGNATURE-----\r\n\
--pgp--\r\n";

        let envelope = envelope_from_raw("uidl-pgp", raw.as_bytes().to_vec(), "unknown");
        let signed = String::from_utf8(envelope.pgp_signed.expect("PGP signed MIME"))
            .expect("ASCII fixture");

        assert!(signed.starts_with(
            "Content-Type: multipart/signed; protocol=\"application/pgp-signature\"; boundary=\"pgp\"\r\n\r\n--pgp\r\n"
        ));
        assert!(signed.ends_with("--pgp--\r\n"));
    }

    #[test]
    fn splits_headers_from_body_for_both_line_endings() {
        let (header, offset) = split_headers(b"A: 1\r\nB: 2\r\n\r\nbody");
        assert_eq!(header, "A: 1\r\nB: 2");
        assert_eq!(&"A: 1\r\nB: 2\r\n\r\nbody"[offset..], "body");

        let (header, _) = split_headers(b"A: 1\nB: 2\n\nbody");
        assert_eq!(header, "A: 1\nB: 2");
    }

    #[test]
    fn a_message_without_a_body_still_parses() {
        let envelope = envelope_from_raw("uidl-2", b"Subject: Nur Kopf\r\n".to_vec(), "unknown");
        assert_eq!(envelope.subject, "Nur Kopf");
    }

    fn plain_message(index: usize) -> Vec<u8> {
        format!(
            "From: Alice <alice@example.test>\r\n\
Subject: msg-{index}\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
\r\n\
BODY-OF-MSG-{index}"
        )
        .into_bytes()
    }

    /// A body byte that is not valid UTF-8 — the case that used to abort RETR.
    fn latin1_message(index: usize) -> Vec<u8> {
        let mut raw = format!(
            "From: Alice <alice@example.test>\r\n\
Subject: msg-{index}\r\n\
Content-Type: text/plain; charset=iso-8859-1\r\n\
Content-Transfer-Encoding: 8bit\r\n\
\r\n\
BODY-OF-MSG-{index} Gr"
        )
        .into_bytes();
        raw.push(0xE4);
        raw.extend_from_slice(b"sse");
        raw
    }

    /// Minimal POP3 server over a loopback socket. `refuse_retr` answers that
    /// message with `-ERR` on an intact stream; `cut_off_retr` makes it hang
    /// up in the middle of that message's response.
    async fn spawn_fake_server(
        messages: Vec<Vec<u8>>,
        cut_off_retr: Option<usize>,
        refuse_retr: Option<usize>,
    ) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let port = listener.local_addr().expect("local addr").port();

        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            let mut reader = BufReader::new(stream);
            if reader
                .get_mut()
                .write_all(b"+OK fake pop3 ready\r\n")
                .await
                .is_err()
            {
                return;
            }

            loop {
                let mut request = Vec::new();
                if reader.read_until(b'\n', &mut request).await.unwrap_or(0) == 0 {
                    return;
                }
                let request = String::from_utf8_lossy(&request).trim_end().to_string();
                let (verb, argument) = match request.split_once(' ') {
                    Some((verb, argument)) => {
                        (verb.to_ascii_uppercase(), argument.trim().to_string())
                    }
                    None => (request.to_ascii_uppercase(), String::new()),
                };

                let mut response = Vec::new();
                match verb.as_str() {
                    "UIDL" => {
                        response.extend_from_slice(b"+OK listing follows\r\n");
                        for number in 1..=messages.len() {
                            response.extend_from_slice(
                                format!("{number} UIDL-{number}\r\n").as_bytes(),
                            );
                        }
                        response.extend_from_slice(b".\r\n");
                    }
                    "RETR" => {
                        let number: usize = argument.parse().unwrap_or(0);
                        if refuse_retr == Some(number) {
                            response.extend_from_slice(b"-ERR message is corrupt\r\n");
                            if reader.get_mut().write_all(&response).await.is_err() {
                                return;
                            }
                            continue;
                        }
                        if cut_off_retr == Some(number) {
                            let _ = reader
                                .get_mut()
                                .write_all(b"+OK message follows\r\nSubject: cut off\r\n")
                                .await;
                            let _ = reader.get_mut().shutdown().await;
                            return;
                        }
                        match number.checked_sub(1).and_then(|index| messages.get(index)) {
                            Some(message) => {
                                response.extend_from_slice(b"+OK message follows\r\n");
                                for line in message.split_inclusive(|&byte| byte == b'\n') {
                                    if line.starts_with(b".") {
                                        response.push(b'.');
                                    }
                                    response.extend_from_slice(line);
                                }
                                response.extend_from_slice(b"\r\n.\r\n");
                            }
                            None => response.extend_from_slice(b"-ERR no such message\r\n"),
                        }
                    }
                    "QUIT" => {
                        let _ = reader.get_mut().write_all(b"+OK bye\r\n").await;
                        return;
                    }
                    _ => response.extend_from_slice(b"+OK\r\n"),
                }

                if reader.get_mut().write_all(&response).await.is_err() {
                    return;
                }
            }
        });

        port
    }

    fn provider_on(port: u16) -> Pop3Provider {
        let json = format!(
            r#"{{"pop3":{{"host":"127.0.0.1","port":{port},"tls":false,"plaintext_test_server":true,"username":"me@example.test","password":"secret"}}}}"#
        );
        Pop3Provider::from_account_config(&json, "me@example.test").expect("provider config")
    }

    fn seen_uidls(batch: &SyncBatch) -> Vec<String> {
        Pop3CursorState::from_checkpoint(&batch.next).seen_uidls
    }

    #[tokio::test]
    async fn rejects_control_bytes_before_writing_a_command() {
        let (client, mut server) = tokio::io::duplex(64);
        let mut session = Pop3Session::new(Box::new(client));
        for line in ["NOOP\r", "NOOP\n", "NOOP\0"] {
            assert!(session.write_line(line).await.is_err());
        }
        drop(session);

        use tokio::io::AsyncReadExt;
        let mut sent = Vec::new();
        server.read_to_end(&mut sent).await.unwrap();
        assert!(sent.is_empty());
    }

    #[tokio::test]
    async fn invalid_credentials_are_rejected_before_connecting() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        for field in ["username", "password"] {
            for value in ["test-value\r", "test-value\n", "test-value\0"] {
                let mut config = serde_json::json!({
                    "pop3": {
                        "host": "127.0.0.1",
                        "port": port,
                        "tls": false,
                        "plaintext_test_server": true,
                        "username": "me@example.test",
                        "password": "secret",
                    }
                });
                config["pop3"][field] = value.into();
                let provider =
                    Pop3Provider::from_account_config(&config.to_string(), "me@example.test")
                        .unwrap();
                let error = timeout(Duration::from_secs(1), provider.verify_credentials())
                    .await
                    .expect("validation must return without waiting for the greeting")
                    .unwrap_err();
                assert!(error.contains(field));
                assert!(!error.contains("test-value"));
                assert_eq!(
                    listener.accept().unwrap_err().kind(),
                    std::io::ErrorKind::WouldBlock
                );
            }
        }
    }

    #[tokio::test]
    async fn oversized_status_is_rejected_without_waiting_for_the_line_ending() {
        let (client, mut server) = tokio::io::duplex(PROTOCOL_LINE_BYTES);
        let mut session = Pop3Session::new(Box::new(client));
        server
            .write_all(&[b'x'; PROTOCOL_LINE_BYTES])
            .await
            .unwrap();
        assert!(matches!(
            session
                .read_status(Instant::now() + Duration::from_secs(1))
                .await,
            Err(Pop3Error::LineTooLong)
        ));
    }

    #[tokio::test]
    async fn multiline_limits_allow_an_exact_fit_and_reject_an_unfinished_overflow() {
        for (command, limits) in [("UIDL", UIDL_LIMITS), ("RETR 1", RETR_LIMITS)] {
            for (tail, fits) in [(b".\r\n".as_slice(), true), (b"xxxx".as_slice(), false)] {
                let (client, mut server) = tokio::io::duplex(128);
                let mut session = Pop3Session::new(Box::new(client));
                // Two complete lines fit exactly after undoing byte-stuffing.
                server.write_all(b"+OK\r\n1 a\r\n..b\r\n").await.unwrap();
                server.write_all(tail).await.unwrap();
                let result = timeout(
                    Duration::from_secs(1),
                    session.multiline_command(
                        command,
                        MultilineLimits {
                            body_bytes: 9,
                            line_bytes: limits.line_bytes,
                            timeout_multiplier: limits.timeout_multiplier,
                        },
                    ),
                )
                .await
                .expect("response must finish at the byte limit");
                if fits {
                    assert_eq!(result.unwrap(), b"1 a\r\n.b\r\n");
                } else {
                    assert!(matches!(result, Err(Pop3Error::BodyTooLarge)));
                }
            }
        }
    }

    #[tokio::test]
    async fn uidl_and_retr_stop_at_their_production_body_budgets() {
        for (is_uidl, limits) in [(true, UIDL_LIMITS), (false, RETR_LIMITS)] {
            let (client, mut server) = tokio::io::duplex(8192);
            let mut session = Pop3Session::new(Box::new(client));
            let writer = tokio::spawn(async move {
                let line_bytes = limits.line_bytes.min(8192);
                let mut line = vec![b'x'; line_bytes - 2];
                line.extend_from_slice(b"\r\n");
                let chunk = line.repeat(64 * 1024 / line_bytes);
                server.write_all(b"+OK\r\n").await.unwrap();
                for _ in 0..limits.body_bytes / chunk.len() {
                    server.write_all(&chunk).await.unwrap();
                }
                server.write_all(b"xxxx").await.unwrap();
                // Keep the stream open with no line ending or terminator.
                std::future::pending::<()>().await;
            });
            timeout(Duration::from_secs(10), async {
                if is_uidl {
                    assert!(session
                        .uidls()
                        .await
                        .unwrap_err()
                        .contains("response size limit"));
                } else {
                    assert!(matches!(
                        session.retr(1).await,
                        Ok(Retrieved::Oversized(Pop3Error::BodyTooLarge))
                    ));
                }
            })
            .await
            .expect("must reject the over-budget response before EOF");
            writer.abort();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn multiline_deadline_includes_status_and_every_body_line() {
        for (command, limits) in [("UIDL", UIDL_LIMITS), ("RETR 1", RETR_LIMITS)] {
            let (client, mut server) = tokio::io::duplex(128);
            let mut session = Pop3Session::new(Box::new(client));
            session.op_timeout = Duration::from_secs(3);
            let response_budget = session.op_timeout * limits.timeout_multiplier;
            let writer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                server.write_all(b"+OK\r\n").await.unwrap();
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if server.write_all(b"1 uidl\r\n").await.is_err() {
                        break;
                    }
                }
            });
            let start = Instant::now();
            assert!(matches!(
                session.multiline_command(command, limits).await,
                Err(Pop3Error::ReadTimeout)
            ));
            assert_eq!(Instant::now() - start, response_budget);
            writer.abort();
        }
    }

    #[tokio::test]
    async fn retrieves_original_bytes_by_uidl_instead_of_sequence_position() {
        let mut expected = latin1_message(2);
        expected.extend_from_slice(b"\r\n.\r\n..two dots\r\n.\xe4\r\r\nlast");
        let port = spawn_fake_server(vec![plain_message(1), expected.clone()], None, None).await;
        let raw = provider_on(port).fetch_raw_message("UIDL-2").await.unwrap();
        assert_eq!(raw, [expected.as_slice(), b"\r\n"].concat());
    }

    /// The regression: an 8-bit body used to abort RETR after its bytes were
    /// already consumed, so every following message was stored under the
    /// previous one's UIDL.
    #[tokio::test]
    async fn retr_with_an_eight_bit_body_keeps_the_stream_aligned() {
        let messages = vec![
            plain_message(1),
            plain_message(2),
            latin1_message(3),
            plain_message(4),
        ];
        let port = spawn_fake_server(messages, None, None).await;
        let batch = provider_on(port)
            .sync_messages(POP3_FOLDER, SyncCheckpoint { cursor: None })
            .await
            .expect("sync succeeds despite the 8-bit body");

        assert_eq!(batch.messages.len(), 4);
        for (index, envelope) in batch.messages.iter().enumerate() {
            let number = index + 1;
            assert_eq!(envelope.remote_id, format!("UIDL-{number}"));
            assert_eq!(envelope.subject, format!("msg-{number}"));
            let body = envelope.body_text.clone().unwrap_or_default();
            assert!(
                body.contains(&format!("BODY-OF-MSG-{number}")),
                "UIDL-{number} carries foreign content: {body:?}"
            );
        }

        let latin1_body = batch.messages[2].body_text.clone().unwrap_or_default();
        assert!(
            latin1_body.contains('ä'),
            "expected decoded ä, got {latin1_body:?}"
        );
        assert!(!latin1_body.contains('\u{fffd}'));

        assert_eq!(
            seen_uidls(&batch),
            vec!["UIDL-1", "UIDL-2", "UIDL-3", "UIDL-4"]
        );
    }

    #[tokio::test]
    async fn a_truncated_retr_preserves_the_batch_and_leaves_the_uidl_retryable() {
        let messages = vec![
            plain_message(1),
            plain_message(2),
            plain_message(3),
            plain_message(4),
        ];
        let port = spawn_fake_server(messages, Some(2), None).await;
        let batch = provider_on(port)
            .sync_messages(POP3_FOLDER, SyncCheckpoint { cursor: None })
            .await
            .expect("the message fetched before the disconnect must survive");
        assert_eq!(batch.messages.len(), 1);
        assert_eq!(batch.messages[0].remote_id, "UIDL-1");
        assert_eq!(seen_uidls(&batch), vec!["UIDL-1"]);
        assert!(Pop3CursorState::from_checkpoint(&batch.next)
            .rejected_uidls
            .is_empty());
        assert!(batch.interruption.as_deref().unwrap().contains("UIDL-2"));
    }

    /// `-ERR` is answered on a stream that is still in step. One message the
    /// server will never hand over must not stall the mailbox for good.
    #[tokio::test]
    async fn a_refused_retr_skips_that_message_and_keeps_going() {
        let messages = vec![
            plain_message(1),
            plain_message(2),
            plain_message(3),
            plain_message(4),
        ];
        let port = spawn_fake_server(messages, None, Some(2)).await;
        let batch = provider_on(port)
            .sync_batch(SyncCheckpoint { cursor: None }, 3)
            .await
            .expect("a refused RETR must not fail the run");

        let fetched: Vec<&str> = batch
            .messages
            .iter()
            .map(|envelope| envelope.remote_id.as_str())
            .collect();
        assert_eq!(fetched, vec!["UIDL-1", "UIDL-3", "UIDL-4"]);
        for envelope in &batch.messages {
            let number = envelope.remote_id.trim_start_matches("UIDL-");
            let body = envelope.body_text.clone().unwrap_or_default();
            assert!(
                body.contains(&format!("BODY-OF-MSG-{number}")),
                "{} carries foreign content: {body:?}",
                envelope.remote_id
            );
        }

        let state = Pop3CursorState::from_checkpoint(&batch.next);
        assert_eq!(state.seen_uidls, fetched);
        assert_eq!(state.rejected_uidls, vec!["UIDL-2"]);
        assert!(batch.interruption.is_none());
    }
}
