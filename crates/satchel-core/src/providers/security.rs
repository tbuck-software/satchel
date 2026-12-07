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
    fn parses_the_stored_spelling() {
        let parsed: MailSecurity = serde_json::from_str("\"starttls\"").unwrap();
        assert_eq!(parsed, Starttls);
        assert!(serde_json::from_str::<MailSecurity>("\"none\"").is_err());
    }
}
