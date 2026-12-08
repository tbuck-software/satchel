//! One parser for "which mailbox is this?", used wherever a key's identity is
//! bound to a sender: it reads RFC 5322 comments, quoted display names and
//! angle-addrs, and returns the mailbox in a single normal form.

use std::fmt;

/// A mailbox in normal form: the local part exactly as written (RFC 5321 leaves
/// its case to the receiving host), the domain folded to lowercase ASCII
/// (IDN labels as punycode), so `BÜCHER.example` and `bücher.example` agree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Mailbox {
    local: String,
    domain: String,
}

impl Mailbox {
    /// The mailbox a header value or user ID names, or `None` when it names no
    /// single mailbox (none found, or two angle-addrs).
    pub fn parse(raw: &str) -> Option<Self> {
        let spec = addr_spec(raw)?;
        let at = spec.rfind('@')?;
        let local = unquote(spec[..at].trim());
        let domain = normalize_domain(spec[at + 1..].trim())?;
        (!local.is_empty()).then_some(Self { local, domain })
    }

    pub fn local(&self) -> &str {
        &self.local
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }
}

impl fmt::Display for Mailbox {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}@{}", self.local, self.domain)
    }
}

/// [`Mailbox::parse`] rendered in normal form.
pub fn normalized_mailbox(raw: &str) -> Option<String> {
    Mailbox::parse(raw).map(|mailbox| mailbox.to_string())
}

/// Whether two values name the same mailbox. Unparseable values match nothing.
pub fn same_mailbox(left: &str, right: &str) -> bool {
    match (Mailbox::parse(left), Mailbox::parse(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn normalize_domain(domain: &str) -> Option<String> {
    if domain.is_empty()
        || domain
            .chars()
            .any(|c| c.is_whitespace() || "<>()\"\\,;".contains(c))
    {
        return None;
    }
    // A domain literal such as `[192.0.2.1]` has no IDN form.
    if domain.starts_with('[') {
        return domain.ends_with(']').then(|| domain.to_ascii_lowercase());
    }
    let ascii = idna::domain_to_ascii(domain).ok()?;
    (!ascii.is_empty()).then_some(ascii)
}

fn unquote(local: &str) -> String {
    let Some(inner) = local
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return local.to_string();
    };
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for character in inner.chars() {
        if escaped || character != '\\' {
            out.push(character);
            escaped = false;
        } else {
            escaped = true;
        }
    }
    out
}

/// The addr-spec of the one angle-addr outside comments and quotes, else the
/// first bare token holding an `@`. Comments (nested) and quoted display names
/// contribute nothing.
fn addr_spec(raw: &str) -> Option<String> {
    let mut angle: Option<String> = None;
    let mut angles = 0;
    let mut bare: Option<String> = None;
    let mut token = String::new();
    let mut in_angle = false;
    let mut comment_depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;

    fn finish_token(token: &mut String, bare: &mut Option<String>) {
        let candidate = std::mem::take(token);
        if bare.is_none() && candidate.contains('@') {
            *bare = Some(candidate);
        }
    }

    for character in raw.chars() {
        if escaped {
            escaped = false;
            if comment_depth == 0 {
                token.push(character);
            }
            continue;
        }
        match character {
            '\\' if quoted || comment_depth > 0 => {
                escaped = true;
                if quoted {
                    token.push(character);
                }
            }
            '"' if comment_depth == 0 => {
                quoted = !quoted;
                token.push(character);
            }
            _ if quoted => token.push(character),
            '(' => comment_depth += 1,
            ')' if comment_depth > 0 => comment_depth -= 1,
            _ if comment_depth > 0 => {}
            '<' if !in_angle => {
                finish_token(&mut token, &mut bare);
                in_angle = true;
                angles += 1;
            }
            '>' if in_angle => {
                in_angle = false;
                if angle.is_none() {
                    angle = Some(std::mem::take(&mut token));
                } else {
                    token.clear();
                }
            }
            c if c.is_whitespace() || (!in_angle && matches!(c, ',' | ';')) => {
                if !in_angle {
                    finish_token(&mut token, &mut bare);
                }
            }
            c => token.push(c),
        }
    }
    if in_angle || quoted || comment_depth > 0 {
        return None;
    }
    finish_token(&mut token, &mut bare);
    match angles {
        0 => bare,
        1 => angle,
        _ => None,
    }
    .filter(|spec| !spec.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn norm(raw: &str) -> Option<String> {
        normalized_mailbox(raw)
    }

    #[test]
    fn a_bare_address_and_an_angle_addr_agree() {
        assert_eq!(
            norm("alice@example.org").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(
            norm("Alice <alice@example.org>").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(
            norm("  <alice@example.org>  ").as_deref(),
            Some("alice@example.org")
        );
    }

    #[test]
    fn a_trailing_comment_does_not_change_the_mailbox() {
        assert_eq!(
            norm("alice@example.org (work)").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(
            norm("Alice <alice@example.org> (work)").as_deref(),
            Some("alice@example.org")
        );
    }

    #[test]
    fn an_address_inside_a_comment_never_counts() {
        assert_eq!(
            norm("Alice (previous <old@example.org>) <alice@example.org>").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(
            norm("Alice (team (ops <ops@example.org>)) <alice@example.org>").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(
            norm("Alice (team <ops>) <alice@example.org>").as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(norm("(old@example.org)"), None);
    }

    #[test]
    fn a_quoted_display_name_never_counts() {
        assert_eq!(
            norm(r#""Old <old@example.org>" <new@example.org>"#).as_deref(),
            Some("new@example.org")
        );
        assert_eq!(
            norm(r#""a \" <x@y.z>" <b@example.org>"#).as_deref(),
            Some("b@example.org")
        );
        assert_eq!(
            norm(r#"Alice (a \) <old@example.org>) <alice@example.org>"#).as_deref(),
            Some("alice@example.org")
        );
    }

    #[test]
    fn the_local_part_keeps_its_case_and_the_domain_loses_it() {
        assert_eq!(
            norm("Anna@EXAMPLE.org").as_deref(),
            Some("Anna@example.org")
        );
        assert!(!same_mailbox("Anna@example.org", "anna@example.org"));
        assert!(same_mailbox("Anna@EXAMPLE.org", "Anna <Anna@example.ORG>"));
    }

    #[test]
    fn idn_domains_compare_equal_in_any_spelling() {
        assert!(same_mailbox("alice@bücher.example", "alice@BÜCHER.example"));
        assert!(same_mailbox(
            "alice@bücher.example",
            "alice@xn--bcher-kva.example"
        ));
        assert_eq!(
            norm("alice@BÜCHER.example").as_deref(),
            Some("alice@xn--bcher-kva.example")
        );
    }

    #[test]
    fn a_quoted_local_part_is_unquoted() {
        assert_eq!(
            norm(r#""alice"@example.org"#).as_deref(),
            Some("alice@example.org")
        );
    }

    #[test]
    fn ambiguous_or_broken_values_name_no_mailbox() {
        assert_eq!(norm("A <a@example.org> <b@example.org>"), None);
        assert_eq!(norm("Alice <alice@example.org"), None);
        assert_eq!(norm("Alice (unterminated <alice@example.org>"), None);
        assert_eq!(norm("no address here"), None);
        assert_eq!(norm(""), None);
        assert_eq!(norm("@example.org"), None);
        assert_eq!(norm("alice@"), None);
        assert!(!same_mailbox("", ""));
    }

    #[test]
    fn domain_literals_keep_their_brackets() {
        assert_eq!(norm("a@[192.0.2.1]").as_deref(), Some("a@[192.0.2.1]"));
    }
}
