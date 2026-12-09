//! One parser for "which mailbox is this?", used wherever a key's identity is
//! bound to a sender: it reads RFC 5322 comments, quoted display names and
//! angle-addrs, and returns the mailbox in a single normal form.

use std::fmt;

/// A mailbox identity: the addr-spec with quotes removed and the local part
/// lowercased (ASCII), and the domain in lowercase ASCII (IDN labels as
/// punycode), so `Alice@BÜCHER.example` and `alice@xn--bcher-kva.example`
/// agree. Case-sensitive local parts are deliberately not supported.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Mailbox {
    local: String,
    domain: String,
}

impl Mailbox {
    /// The mailbox a header value or user ID names, or `None` unless the whole
    /// value is exactly one mailbox (a list, or a bare address next to an
    /// angle-addr, is none).
    pub fn parse(raw: &str) -> Option<Self> {
        let spec = addr_spec(raw)?;
        let at = spec.rfind('@')?;
        let local = unquote(spec[..at].trim()).to_ascii_lowercase();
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

/// [`normalized_mailbox`] for a value that has to be one addr-spec and nothing
/// else, such as a certificate's rfc822Name: the header grammar would read an
/// address out of the words around it.
pub fn bare_mailbox(raw: &str) -> Option<String> {
    let domain = match raw.strip_prefix('"') {
        Some(quoted) => after_quoted_string(quoted)?.strip_prefix('@')?,
        None => {
            let (local, domain) = raw.split_once('@')?;
            if !is_plain(local) {
                return None;
            }
            domain
        }
    };
    if !is_plain(domain) {
        return None;
    }
    normalized_mailbox(raw)
}

/// No character that could end an address or start words around one.
fn is_plain(part: &str) -> bool {
    !part
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "<>()[]\\,;:\"@".contains(c))
}

/// What follows the closing quote of a quoted-string.
fn after_quoted_string(inner: &str) -> Option<&str> {
    let mut characters = inner.char_indices();
    while let Some((index, character)) = characters.next() {
        match character {
            '"' => return Some(&inner[index + 1..]),
            '\\' if characters.next()?.1.is_control() => return None,
            c if c.is_control() => return None,
            _ => {}
        }
    }
    None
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

/// True when an `@` sits outside quotes, so a quoted display name is not an address.
fn has_unquoted_at(token: &str) -> bool {
    let (mut quoted, mut escaped) = (false, false);
    for c in token.chars() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '@' if !quoted => return true,
            _ => {}
        }
    }
    false
}

/// The addr-spec of the value's only mailbox: the one angle-addr, or the one
/// bare token holding an `@`. Comments (nested) and quoted display names
/// contribute nothing. A top-level `,` or `;`, two angle-addrs, or a bare
/// address next to an angle-addr make the value a list, not a mailbox.
fn addr_spec(raw: &str) -> Option<String> {
    let mut angle: Option<String> = None;
    let mut angles = 0;
    let mut bare: Vec<String> = Vec::new();
    let mut token = String::new();
    let mut in_angle = false;
    let mut comment_depth = 0usize;
    let mut quoted = false;
    let mut escaped = false;

    fn finish_token(token: &mut String, bare: &mut Vec<String>) {
        let candidate = std::mem::take(token);
        if has_unquoted_at(&candidate) {
            bare.push(candidate);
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
            ',' | ';' if !in_angle => return None,
            c if c.is_whitespace() => {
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
    match (angles, bare.len()) {
        (0, 1) => bare.pop(),
        (1, 0) => angle,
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
    fn the_whole_identity_is_lowercase() {
        assert_eq!(
            norm("Anna@EXAMPLE.org").as_deref(),
            Some("anna@example.org")
        );
        assert!(same_mailbox("Anna@example.org", "anna@example.org"));
        assert!(same_mailbox("Anna@EXAMPLE.org", "Anna <Anna@example.ORG>"));
        // ASCII only: `Ä` is not folded in a local part.
        assert!(!same_mailbox("Älice@example.org", "älice@example.org"));
    }

    #[test]
    fn a_list_is_not_a_mailbox() {
        assert_eq!(norm("a@example.org, b@example.org"), None);
        assert_eq!(norm("a@example.org; b@example.org"), None);
        assert_eq!(norm("A <a@example.org>, B <b@example.org>"), None);
        assert_eq!(norm("a@example.org, b@example.org (c)"), None);
        assert_eq!(norm("A <a@example.org>,"), None);
    }

    #[test]
    fn a_bare_address_next_to_an_angle_addr_is_not_a_mailbox() {
        assert_eq!(norm("a@example.org <b@example.org>"), None);
        assert_eq!(norm("<b@example.org> a@example.org"), None);
        assert_eq!(norm("a@example.org b@example.org"), None);
    }

    #[test]
    fn an_ip_like_domain_stays_as_written() {
        assert_eq!(norm("alice@127.1").as_deref(), Some("alice@127.1"));
        assert_eq!(
            norm("Alice <alice@127.0.0.1>").as_deref(),
            Some("alice@127.0.0.1")
        );
    }

    #[test]
    fn a_quoted_local_part_is_unquoted_and_lowercased() {
        assert_eq!(
            norm(r#""Alice Smith"@Example.org"#).as_deref(),
            Some("alice smith@example.org")
        );
        assert_eq!(
            norm(r#"X <"Alice"@example.org>"#).as_deref(),
            Some("alice@example.org")
        );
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
    fn a_bare_mailbox_may_quote_its_local_part() {
        assert_eq!(
            bare_mailbox(r#""Alice"@Example.org"#).as_deref(),
            Some("alice@example.org")
        );
        assert_eq!(
            bare_mailbox(r#""a b\"c"@example.org"#).as_deref(),
            Some(r#"a b"c@example.org"#)
        );
        for around in [
            r#""Alice" <alice@example.org>"#,
            r#""Alice" alice@example.org"#,
            r#""a@example.org" b@example.org"#,
            r#""alice"@example.org, b@example.org"#,
            r#""alice"@example.org (work)"#,
            r#""alice"@example.org@example.net"#,
            r#""alice@example.org"#,
            "a@example.org,b@example.org",
            "<alice@example.org>",
        ] {
            assert_eq!(bare_mailbox(around), None, "{around}");
        }
    }

    #[test]
    fn domain_literals_keep_their_brackets() {
        assert_eq!(norm("a@[192.0.2.1]").as_deref(), Some("a@[192.0.2.1]"));
    }
}
