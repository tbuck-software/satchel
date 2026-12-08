//! How a mail connection becomes encrypted. Plaintext is not an option: both
//! modes end in TLS before any credential is sent.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "core/providers/security/")
)]
#[serde(rename_all = "lowercase")]
pub enum MailSecurity {
    /// TLS from the first byte.
    Implicit,
    /// Plaintext greeting, then the protocol's upgrade command.
    Starttls,
}

impl MailSecurity {
    /// What an account stored without `security` has always done.
    pub fn imap_default(port: u16) -> Self {
        if port == 143 {
            Self::Starttls
        } else {
            Self::Implicit
        }
    }

    pub fn smtp_default(port: u16) -> Self {
        if port == 465 {
            Self::Implicit
        } else {
            Self::Starttls
        }
    }

    pub fn pop3_default(_port: u16) -> Self {
        Self::Implicit
    }
}

/// What a stored legacy `tls: false` does until a security is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ipc-types", derive(ts_rs::TS))]
#[cfg_attr(
    feature = "ipc-types",
    ts(export, export_to = "core/providers/security/")
)]
#[serde(rename_all = "camelCase")]
pub enum StoredPlaintext {
    /// No connection is made.
    Refused,
    /// Still connects unencrypted, because the server is on this machine.
    LocalOnly,
}

impl StoredPlaintext {
    /// For the transports that allow plaintext to loopback (SMTP, POP3).
    pub fn to_host(host: &str) -> Self {
        if is_loopback_host(host) {
            Self::LocalOnly
        } else {
            Self::Refused
        }
    }
}

/// Message keys for a config that can never connect safely. Permanent: a
/// queued send must fail at once, not retry until the settings are edited.
pub const PLAINTEXT_REFUSED_KEY: &str = "backend.errors.mailPlaintextRefused";
pub const CONTRADICTION_KEY: &str = "backend.errors.mailSecurityContradiction";

/// Plaintext is acceptable only to this machine: nothing leaves the host.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_matches(['[', ']']);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

/// `tls: false` next to a `security` value says two things at once; refuse it
/// at parse time rather than guess which one was meant.
pub fn reject_contradiction(
    what: &str,
    tls: Option<bool>,
    security: Option<MailSecurity>,
) -> Result<(), String> {
    if tls == Some(false) && security.is_some() {
        tracing::warn!(what, "tls=false next to a connection security");
        return Err(CONTRADICTION_KEY.to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::MailSecurity::{self, *};

    #[test]
    fn absent_security_keeps_the_port_heuristic() {
        assert_eq!(MailSecurity::imap_default(143), Starttls);
        assert_eq!(MailSecurity::imap_default(1143), Implicit);
        assert_eq!(MailSecurity::imap_default(993), Implicit);
        assert_eq!(MailSecurity::smtp_default(465), Implicit);
        assert_eq!(MailSecurity::smtp_default(1025), Starttls);
        assert_eq!(MailSecurity::smtp_default(587), Starttls);
    }

    #[test]
    fn only_loopback_hosts_may_skip_tls() {
        use super::is_loopback_host;
        for host in ["localhost", "127.0.0.1", "127.9.9.9", "::1", "[::1]"] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "mail.example.test",
            "192.0.2.1",
            "127.0.0.1.example.test",
            "",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    fn tls_false_with_a_stated_security_is_contradictory() {
        use super::reject_contradiction;
        assert!(reject_contradiction("x", Some(false), Some(Starttls)).is_err());
        assert!(reject_contradiction("x", Some(true), Some(Starttls)).is_ok());
        assert!(reject_contradiction("x", Some(false), None).is_ok());
    }

    #[test]
    fn parses_the_stored_spelling() {
        let parsed: MailSecurity = serde_json::from_str("\"starttls\"").unwrap();
        assert_eq!(parsed, Starttls);
        assert!(serde_json::from_str::<MailSecurity>("\"none\"").is_err());
    }
}
