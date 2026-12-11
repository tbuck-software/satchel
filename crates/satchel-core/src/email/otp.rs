//! Local extraction of one-time passcodes (OTPs) from incoming emails.
//!
//! Conservative by design: a false positive (an order number, postal code,
//! coupon, or commit hash) is worse than missing an unusual template. A code
//! is only returned when the subject or nearby body text carries an explicit
//! verification/login/one-time cue and the candidate is not in a URL, date,
//! currency amount, address, or footer.

use serde::{Deserialize, Serialize};

use crate::utils::mime::decode_html_entities;

/// A one-time passcode extracted from an email.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OtpCode {
    /// Paste-ready code without grouping spaces or hyphens (e.g. `"482910"`).
    pub code: String,
    /// Grouped display form for quick scanning (e.g. `"482 910"`).
    pub display: String,
}

impl OtpCode {
    pub fn from_raw(code: String) -> Self {
        let display = format_display(&code);
        Self { code, display }
    }
}

/// Format an extracted code for easy visual scanning while keeping `code`
/// compact for pasting into OTP inputs.
pub fn format_display(code: &str) -> String {
    if code.bytes().all(|b| b.is_ascii_digit()) {
        match code.len() {
            6 => return format!("{} {}", &code[..3], &code[3..]),
            8 => return format!("{} {}", &code[..4], &code[4..]),
            _ => {}
        }
    }
    code.to_string()
}

/// Extract a one-time passcode from an email's subject and bodies.
///
/// Inspects both `body_text` and `body_html` when available: HTML preserves
/// block boundaries and digit-box layouts (`<td>4</td><td>8</td>...` or
/// `<div>4</div><div>8</div>...`) that plain-text converters sometimes strip
/// or glue onto adjacent words.
pub fn extract_otp(
    subject: &str,
    body_text: Option<&str>,
    body_html: Option<&str>,
) -> Option<OtpCode> {
    let subject_norm = normalize_inline(&decode_html_entities(subject));
    let subject_lower = subject_norm.to_lowercase();

    if is_disqualified_subject(&subject_lower) {
        return None;
    }

    let subject_has_cue = has_strong_otp_cue(&subject_lower);

    // 1. Subject itself contains both an explicit cue and the code.
    if subject_has_cue {
        if let Some(candidate) = extract_from_subject(&subject_norm, &subject_lower) {
            return Some(OtpCode::from_raw(candidate));
        }
    }

    let plain_raw = body_text.map(str::trim).filter(|s| !s.is_empty());
    let html_raw = body_html.map(str::trim).filter(|s| !s.is_empty());

    // Fast path: skip HTML parsing for ordinary emails that contain neither a
    // subject cue nor any OTP-related word anywhere in the raw body.
    if !subject_has_cue {
        let has_hint = plain_raw.is_some_and(contains_quick_otp_hint)
            || html_raw.is_some_and(contains_quick_otp_hint);
        if !has_hint {
            return None;
        }
    }

    let mut best: Option<ScoredCandidate> = None;

    if let Some(html) = html_raw {
        let lines = html_to_otp_lines(html);
        if let Some(cand) = extract_from_lines(&lines, subject_has_cue, &subject_lower) {
            best = pick_better(best, cand);
        }
    }

    if let Some(plain) = plain_raw {
        let lines = plain_to_otp_lines(plain);
        if let Some(cand) = extract_from_lines(&lines, subject_has_cue, &subject_lower) {
            best = pick_better(best, cand);
        }
    }

    best.map(|c| OtpCode::from_raw(c.code))
}

#[derive(Debug, Clone)]
struct ScoredCandidate {
    code: String,
    score: i32,
}

fn pick_better(current: Option<ScoredCandidate>, next: ScoredCandidate) -> Option<ScoredCandidate> {
    match current {
        Some(cur) if cur.score >= next.score => Some(cur),
        _ => Some(next),
    }
}

/// Cheap case-insensitive prefilter before parsing HTML.
/// Every cue in `has_strong_otp_cue` contains at least one of these needles.
fn contains_quick_otp_hint(raw: &str) -> bool {
    // Only scan the leading window where an OTP cue could realistically appear
    // (capped at 64 KiB for huge newsletters).
    let slice = truncate_utf8(raw, 65_536);
    let lower = slice.to_lowercase();
    [
        "code",
        "passcode",
        "otp",
        "einmal",
        "2fa",
        "one-time",
        "one time",
        "verify your",
        "mobiletan",
        "sms-tan",
        "photo-tan",
        "tan-nummer",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn truncate_utf8(input: &str, max_bytes: usize) -> &str {
    if input.len() <= max_bytes {
        return input;
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    &input[..end]
}

fn is_invisible_padding(ch: char) -> bool {
    matches!(
        ch,
        '\u{00ad}' // soft hyphen
            | '\u{034f}' // combining grapheme joiner (used heavily in email preheaders)
            | '\u{200b}'..='\u{200f}' // zero-width space/joiners/marks
            | '\u{202a}'..='\u{202e}' // bidi formatting
            | '\u{2060}'..='\u{2064}' // word joiner / invisible operators
            | '\u{feff}' // BOM / ZWNBSP
    )
}

fn normalize_inline(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut prev_space = true;
    for ch in input.chars() {
        if is_invisible_padding(ch) {
            continue;
        }
        if ch.is_whitespace() || ch == '\u{00a0}' {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Convert plain text into clean, trimmed, non-empty lines (capped to the
/// leading portion of the email).
fn plain_to_otp_lines(plain: &str) -> Vec<String> {
    let mut lines = Vec::new();
    for raw_line in truncate_utf8(plain, 24_000).lines() {
        let cleaned = normalize_inline(raw_line);
        if !cleaned.is_empty() {
            lines.push(cleaned);
            if lines.len() >= 120 {
                break;
            }
        }
    }
    lines
}

#[derive(Debug)]
enum HtmlPiece {
    Text(String),
    BlockBreak,
}

impl HtmlPiece {
    fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(s) => Some(s.as_str()),
            Self::BlockBreak => None,
        }
    }
}

/// Convert HTML into logical lines while collapsing split-digit boxes like
/// `<td>4</td><td>8</td><td>2</td><td>9</td><td>1</td><td>0</td>` or
/// `<div>4</div><div>8</div>...` into a single standalone token.
pub(crate) fn html_to_otp_lines(html: &str) -> Vec<String> {
    let bytes = truncate_utf8(html, 128_000);
    let mut pieces: Vec<HtmlPiece> = Vec::new();
    let mut pos = 0;
    let raw_bytes = bytes.as_bytes();
    let mut skip_until_tag: Option<&'static str> = None;

    while pos < bytes.len() {
        if let Some(end_tag) = skip_until_tag {
            if let Some(rel) = find_ascii_ci(&bytes[pos..], end_tag) {
                pos += rel + end_tag.len();
                // Advance past the closing '>'
                if let Some(gt) = bytes[pos..].find('>') {
                    pos += gt + 1;
                }
                skip_until_tag = None;
            } else {
                break;
            }
            continue;
        }

        if raw_bytes[pos] == b'<' {
            // HTML comment <!-- ... -->
            if bytes[pos..].starts_with("<!--") {
                if let Some(end) = bytes[pos + 4..].find("-->") {
                    pos += 4 + end + 3;
                } else {
                    break;
                }
                continue;
            }

            let Some(gt_rel) = bytes[pos + 1..].find('>') else {
                break;
            };
            let tag_content = &bytes[pos + 1..pos + 1 + gt_rel];
            pos += gt_rel + 2;

            let trimmed = tag_content.trim_start();
            let is_closing = trimmed.starts_with('/');
            let name_start = trimmed.trim_start_matches('/').trim_start();
            let name_end = name_start
                .find(|c: char| c.is_ascii_whitespace() || c == '/')
                .unwrap_or(name_start.len());
            let tag_name = &name_start[..name_end];

            if !is_closing {
                if tag_name.eq_ignore_ascii_case("style") {
                    skip_until_tag = Some("</style");
                    continue;
                }
                if tag_name.eq_ignore_ascii_case("script") {
                    skip_until_tag = Some("</script");
                    continue;
                }
                if tag_name.eq_ignore_ascii_case("head") {
                    skip_until_tag = Some("</head");
                    continue;
                }
                if tag_name.eq_ignore_ascii_case("title") {
                    skip_until_tag = Some("</title");
                    continue;
                }
                if tag_name.eq_ignore_ascii_case("noscript") {
                    skip_until_tag = Some("</noscript");
                    continue;
                }
            }

            if is_block_tag(tag_name) && !matches!(pieces.last(), Some(HtmlPiece::BlockBreak)) {
                pieces.push(HtmlPiece::BlockBreak);
            }
            continue;
        }

        let next_lt = bytes[pos..]
            .find('<')
            .map(|r| pos + r)
            .unwrap_or(bytes.len());
        let text_raw = &bytes[pos..next_lt];
        pos = next_lt;

        let decoded = decode_html_entities(text_raw);
        let cleaned = normalize_inline(&decoded);
        if !cleaned.is_empty() {
            pieces.push(HtmlPiece::Text(cleaned));
        }
    }

    // Pass 1: detect and merge sequences of single-character digit/alphanumeric
    // boxes separated by tags (including `<td>`, `<div>`, `<span>`, `<p>`).
    // Collect indices of all Text pieces so we can inspect consecutive text runs
    // regardless of whether `<div>` / `<td>` emitted BlockBreak between them.
    let text_indices: Vec<usize> = pieces
        .iter()
        .enumerate()
        .filter_map(|(idx, p)| matches!(p, HtmlPiece::Text(_)).then_some(idx))
        .collect();

    let mut merged_box_lines: Vec<(usize, usize, String)> = Vec::new();
    let mut ti = 0;
    while ti < text_indices.len() {
        if let Some((end_ti, merged)) = try_match_split_box(&pieces, &text_indices, ti) {
            merged_box_lines.push((text_indices[ti], text_indices[end_ti - 1], merged));
            ti = end_ti;
        } else {
            ti += 1;
        }
    }

    // Rebuild into logical lines, replacing merged box ranges with standalone lines.
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut next_box = 0;
    let mut idx = 0;

    while idx < pieces.len() {
        if next_box < merged_box_lines.len() && idx == merged_box_lines[next_box].0 {
            if !current.trim().is_empty() {
                lines.push(current.trim().to_string());
                current.clear();
            }
            lines.push(merged_box_lines[next_box].2.clone());
            idx = merged_box_lines[next_box].1 + 1;
            next_box += 1;
            continue;
        }

        match &pieces[idx] {
            HtmlPiece::BlockBreak => {
                if !current.trim().is_empty() {
                    lines.push(current.trim().to_string());
                    current.clear();
                }
            }
            HtmlPiece::Text(t) => {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(t);
            }
        }
        idx += 1;
        if lines.len() >= 120 {
            break;
        }
    }
    if !current.trim().is_empty() && lines.len() < 120 {
        lines.push(current.trim().to_string());
    }

    lines
}

/// Try to match 4..=8 consecutive single-character cells (digits, or uppercase
/// alphanumeric with at least one digit), optionally with a single `-`/`–`
/// separator in the middle.
fn try_match_split_box(
    pieces: &[HtmlPiece],
    text_indices: &[usize],
    start: usize,
) -> Option<(usize, String)> {
    let mut chars = String::new();
    let mut sep_used = false;
    let mut i = start;

    while i < text_indices.len() && chars.len() < 9 {
        let Some(text) = pieces[text_indices[i]].as_text() else {
            break;
        };
        let mut iter = text.chars();
        let Some(ch) = iter.next() else {
            break;
        };
        if iter.next().is_some() {
            break;
        }
        if ch.is_ascii_digit() || ch.is_ascii_uppercase() {
            chars.push(ch);
            i += 1;
        } else if (ch == '-' || ch == '–' || ch == '—')
            && !sep_used
            && (2..=4).contains(&chars.len())
        {
            sep_used = true;
            i += 1;
        } else {
            break;
        }
    }

    // Must be 4..=8 chars, and either all digits or mixed uppercase+digits (len >= 5).
    if !(4..=8).contains(&chars.len()) {
        return None;
    }
    // Reject if the very next text piece is also a single char (meaning it's a
    // longer sequence like a 16-digit card number or spelled-out banner).
    if i < text_indices.len() {
        if let Some(next_text) = pieces[text_indices[i]].as_text() {
            if next_text.len() == 1
                && next_text
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric())
            {
                return None;
            }
        }
    }

    let all_digits = chars.bytes().all(|b| b.is_ascii_digit());
    let has_digit = chars.bytes().any(|b| b.is_ascii_digit());
    let has_alpha = chars.bytes().any(|b| b.is_ascii_uppercase());

    if all_digits {
        // Avoid merging monotonic calendar rows like 1 2 3 4 5 6 7.
        if is_monotonic_sequence(&chars) {
            return None;
        }
        Some((i, chars))
    } else if has_digit && has_alpha && chars.len() >= 5 {
        Some((i, chars))
    } else {
        None
    }
}

fn is_monotonic_sequence(digits: &str) -> bool {
    let b = digits.as_bytes();
    if b.len() < 5 {
        return false;
    }
    b.windows(2).all(|w| w[1] == w[0].wrapping_add(1))
        || b.windows(2).all(|w| w[0] == w[1].wrapping_add(1))
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "p" | "div"
            | "br"
            | "tr"
            | "td"
            | "th"
            | "li"
            | "ul"
            | "ol"
            | "table"
            | "tbody"
            | "thead"
            | "tfoot"
            | "section"
            | "article"
            | "header"
            | "footer"
            | "blockquote"
            | "pre"
            | "hr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
    )
}

fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

/// Strong subject disqualifiers: marketing coupons, git/CI alerts, failed
/// login notices, receipts/invoices, and dev "source code" subjects.
fn is_disqualified_subject(subject_lower: &str) -> bool {
    const ALWAYS_REJECT: &[&str] = &[
        "gutscheincode",
        "gutschein-code",
        "rabattcode",
        "rabatt-code",
        "aktionscode",
        "promocode",
        "promo code",
        "promo-code",
        "vorteilscode",
        "bonuscode",
        "empfehlungscode",
        "freundschaftscode",
        "freispiele",
        "coupon code",
        "discount code",
        "voucher code",
        "referral code",
        "gift card",
        "code wurde noch nicht eingelöst",
        "source code",
        "codebase",
        "code review",
        "code fix",
        "failed pipeline",
        "fixed pipeline",
        "pr run failed",
        "pull request",
        "merge request",
        "incorrect verification code",
        "invalid verification code",
        "falschen bestätigungscode",
        "ungültigen bestätigungscode",
        "sign-in from new location",
        "login mit neuem gerät",
        "passwort wurde aktualisiert",
        "password was changed",
        "password has been changed",
        "password updated",
        "kaufbestätigung",
        "bestellbestätigung",
        "zahlungsbeleg",
        "your receipt",
        "ihre rechnung",
        "canceled event:",
        "cancelled event:",
        "updated invitation:",
        "abgesagter termin:",
        "aktualisierte einladung:",
    ];
    ALWAYS_REJECT.iter().any(|p| subject_lower.contains(p))
}

/// Whether `text_lower` contains an unambiguous OTP / verification code cue.
fn has_strong_otp_cue(text_lower: &str) -> bool {
    const PHRASES: &[&str] = &[
        // English
        "verification code",
        "security code",
        "login code",
        "log-in code",
        "log in code",
        "sign-in code",
        "sign in code",
        "signin code",
        "one-time code",
        "one time code",
        "one-time passcode",
        "one time passcode",
        "one-time password",
        "one time password",
        "temporary access code",
        "access code",
        "confirmation code",
        "authentication code",
        "auth code",
        "verification passcode",
        "login passcode",
        "security passcode",
        "use this passcode",
        "your passcode is",
        "2fa code",
        "2fa-code",
        "mfa code",
        "mfa-code",
        "otp code",
        "your otp",
        "use otp",
        "your code is",
        "enter this code",
        "use this code",
        "following code",
        "code to log in",
        "code to sign in",
        "code to verify",
        "code to access",
        "single-use code",
        "verify your email",
        "verify your identity",
        // German
        "bestätigungscode",
        "bestätigungs-code",
        "sicherheitscode",
        "sicherheits-code",
        "verifizierungscode",
        "verifizierungs-code",
        "anmeldecode",
        "anmelde-code",
        "einmalcode",
        "einmal-code",
        "einmalpasswort",
        "einmal-passwort",
        "einmaliger passcode",
        "einmaligen passcode",
        "einmaliger code",
        "einmaligen code",
        "zugangscode",
        "authentifizierungscode",
        "prüfcode",
        "freischaltcode",
        "sicherheitstoken",
        "bestätigungs-code",
        "code zum anmelden",
        "code zur anmeldung",
        "code zur bestätigung",
        "code zur verifizierung",
        "dein code lautet",
        "ihr code lautet",
        "lautet ihr code",
        "lautet dein code",
        "dein code ist",
        "ihr code ist",
        "ist dein code",
        "ist ihr code",
        "folgenden code",
        "diesen code",
        "nachstehenden code",
        "mobiletan",
        "sms-tan",
        "photo-tan",
        "tan-nummer",
    ];
    if PHRASES.iter().any(|p| text_lower.contains(p)) {
        return true;
    }
    contains_whole_word(text_lower, "otp")
}

/// Whether `text_lower` has a strong promotional/coupon signal in the body.
fn has_body_promo_signal(text_lower: &str) -> bool {
    const PROMO: &[&str] = &[
        "gutscheincode",
        "rabattcode",
        "aktionscode",
        "promocode",
        "promo code",
        "coupon code",
        "discount code",
        "voucher code",
        "mindestbestellwert",
        "freispiele",
        "warenkorb",
        "black friday",
        "cyber monday",
        "referral code",
        "off your next order",
        "save on your",
    ];
    PROMO.iter().any(|p| text_lower.contains(p))
}

fn contains_whole_word(haystack: &str, word: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(word) {
        let idx = start + rel;
        let end = idx + word.len();
        let left_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let right_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if left_ok && right_ok {
            return true;
        }
        start = end;
    }
    false
}

/// Extract a code directly from a subject that already matched a strong OTP cue.
fn extract_from_subject(subject: &str, subject_lower: &str) -> Option<String> {
    let candidates = find_candidates_in_line(subject, subject_lower, true, true);
    candidates
        .into_iter()
        .max_by_key(|c| c.score)
        .filter(|c| c.score >= 40)
        .map(|c| c.code)
}

/// Scan normalized body lines for the best-scoring OTP candidate.
fn extract_from_lines(
    lines: &[String],
    subject_has_cue: bool,
    subject_lower: &str,
) -> Option<ScoredCandidate> {
    // Reject obvious marketing/promo bodies unless the subject explicitly names
    // a verification/security/one-time/login code.
    let body_joined_lower: String = lines
        .iter()
        .take(30)
        .map(|l| l.to_lowercase())
        .collect::<Vec<_>>()
        .join("\n");
    if has_body_promo_signal(&body_joined_lower)
        && !has_explicit_security_cue(subject_lower)
        && !has_explicit_security_cue(&body_joined_lower)
    {
        return None;
    }

    // Meeting invitations (Zoom/Teams/Webex/BBB) often carry a dial-in "Access code"
    // or "Zugangscode" right under a Meeting ID; ignore them unless the subject
    // explicitly asks for a login/verification OTP.
    if !subject_has_cue
        && is_meeting_invite_line(&body_joined_lower)
        && !has_explicit_security_cue(&body_joined_lower)
    {
        return None;
    }

    let cue_lines: Vec<bool> = lines
        .iter()
        .map(|line| {
            let masked = mask_urls_and_emails(line);
            let lower = masked.to_lowercase();
            !is_meeting_invite_line(&lower) && has_strong_otp_cue(&lower)
        })
        .collect();

    let any_body_cue = cue_lines.iter().any(|&v| v);
    if !subject_has_cue && !any_body_cue {
        return None;
    }

    let mut best: Option<ScoredCandidate> = None;
    let mut seen_footer = false;

    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_lowercase();

        // Once we enter a clear legal/unsubscribe footer (past the opening
        // lines), stop scanning so postal codes, HRB numbers, and copyright
        // years are never mistaken for a code.
        if idx >= 2 && is_footer_line(&lower) {
            seen_footer = true;
        }
        if seen_footer {
            break;
        }

        // Compute distance to nearest cue line.
        let cue_on_line = cue_lines[idx];
        let cue_before_dist = (0..idx)
            .rev()
            .take(8)
            .find(|&prev| cue_lines[prev])
            .map(|prev| idx - prev);
        let cue_after_dist = ((idx + 1)..lines.len())
            .take(3)
            .find(|&next| cue_lines[next])
            .map(|next| next - idx);

        let near_cue = cue_on_line
            || cue_before_dist.is_some()
            || cue_after_dist.is_some()
            || (subject_has_cue && idx <= 12);

        if !near_cue {
            continue;
        }

        let standalone_line = is_standalone_code_line(line);
        let allow_alnum = cue_on_line
            || cue_before_dist.is_some_and(|d| d <= 3)
            || (subject_has_cue && standalone_line && idx <= 8);

        let mut cands = find_candidates_in_line(line, &lower, cue_on_line, allow_alnum);
        for cand in &mut cands {
            if standalone_line {
                cand.score += 35;
            }
            if cue_on_line {
                cand.score += 30;
            } else if let Some(d) = cue_before_dist {
                cand.score += match d {
                    1 => 28,
                    2 => 22,
                    3..=4 => 14,
                    _ => 6,
                };
            } else if let Some(d) = cue_after_dist {
                cand.score += match d {
                    1 => 20,
                    _ => 10,
                };
            } else if subject_has_cue {
                cand.score += if standalone_line { 18 } else { 4 };
            }

            // Slight preference for codes appearing earlier in the email.
            cand.score -= (idx as i32).min(20);
        }

        for cand in cands {
            if cand.score >= 55 {
                best = pick_better(best, cand);
            }
        }
    }

    best
}

fn has_explicit_security_cue(text_lower: &str) -> bool {
    const EXPLICIT: &[&str] = &[
        "verification code",
        "security code",
        "login code",
        "sign-in code",
        "one-time",
        "one time",
        "passcode",
        "bestätigungscode",
        "sicherheitscode",
        "verifizierungscode",
        "anmeldecode",
        "einmalcode",
        "einmalpasswort",
        "einmal-passwort",
        "authentifizierungscode",
    ];
    EXPLICIT.iter().any(|p| text_lower.contains(p))
}

fn is_meeting_invite_line(lower: &str) -> bool {
    const MEETING: &[&str] = &[
        "meeting id",
        "meeting-id",
        "one tap mobile",
        "join zoom",
        "zoom meeting",
        "zoom-meeting",
        "über sip beitreten",
        "dial by your location",
    ];
    MEETING.iter().any(|p| lower.contains(p))
}

fn is_footer_line(lower: &str) -> bool {
    const FOOTER: &[&str] = &[
        "all rights reserved",
        "alle rechte vorbehalten",
        "amtsgericht ",
        "handelsregister",
        "umsatzsteuer-id",
        "ust-id",
        "datenschutzerklärung",
        "datenschutzrichtlinie",
        "privacy policy",
        "terms of service",
        "nutzungsbedingungen",
        "unsubscribe",
        "abmelden",
        "© 19",
        "© 20",
        "copyright 19",
        "copyright 20",
        "copyright ©",
    ];
    FOOTER.iter().any(|p| lower.contains(p))
}

/// True if the entire line is basically just the code (optionally wrapped in
/// brackets, hyphens, quotes, or markdown bold).
fn is_standalone_code_line(line: &str) -> bool {
    let trimmed = line
        .trim()
        .trim_matches(['[', ']', '(', ')', '-', '*', '"', '\'', ':', '.']);
    if trimmed.is_empty() || trimmed.len() > 13 {
        return false;
    }
    let compact: String = trimmed
        .chars()
        .filter(|c| !matches!(c, ' ' | '-' | '–'))
        .collect();
    (4..=8).contains(&compact.len()) && compact.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Strip URLs, email addresses, and template placeholders (`<%...%>`) while
/// keeping indices aligned with spaces so boundary checks stay accurate.
fn mask_urls_and_emails(line: &str) -> String {
    let mut chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let rest: String = chars[i..].iter().take(10).collect();
        let rest_lower = rest.to_ascii_lowercase();
        if rest_lower.starts_with("http://")
            || rest_lower.starts_with("https://")
            || rest_lower.starts_with("mailto:")
            || rest_lower.starts_with("www.")
            || rest_lower.starts_with("<%")
        {
            while i < chars.len() && !chars[i].is_whitespace() && chars[i] != ')' && chars[i] != ']'
            {
                chars[i] = ' ';
                i += 1;
            }
            continue;
        }
        i += 1;
    }
    // Mask email addresses (`foo123@example.com`).
    let mut masked: String = chars.into_iter().collect();
    let tokens: Vec<(usize, usize)> = word_spans(&masked)
        .into_iter()
        .filter(|&(s, e)| masked[s..e].contains('@'))
        .collect();
    for (s, e) in tokens {
        let len = e - s;
        masked.replace_range(s..e, &" ".repeat(len));
    }
    masked
}

fn word_spans(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = None;
    for (idx, ch) in s.char_indices() {
        if ch.is_whitespace() {
            if let Some(st) = start.take() {
                out.push((st, idx));
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(st) = start {
        out.push((st, s.len()));
    }
    out
}

/// Find and score OTP candidates inside a single normalized line.
fn find_candidates_in_line(
    raw_line: &str,
    _line_lower: &str,
    cue_on_line: bool,
    allow_alnum: bool,
) -> Vec<ScoredCandidate> {
    let masked = mask_urls_and_emails(raw_line);
    let bytes = masked.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        // Look for start of an ASCII alphanumeric token.
        if !bytes[i].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }
        // Must have a clean left boundary (not inside a larger word/number).
        if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
            i += 1;
            continue;
        }

        // First try grouped numeric codes like `123 456`, `123-456`, `1234 5678`, `12 34 56`.
        if bytes[i].is_ascii_digit() {
            if let Some((end, digits, grouped)) = match_numeric_token(&masked, i) {
                if let Some(score) =
                    score_candidate(&masked, i, end, &digits, true, grouped, cue_on_line)
                {
                    out.push(ScoredCandidate {
                        code: digits,
                        score,
                    });
                }
                i = end;
                continue;
            }
        }

        // Otherwise read a contiguous ASCII alphanumeric word.
        let mut end = i;
        while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            end += 1;
        }
        let token = &masked[i..end];
        if allow_alnum && is_plausible_alnum_otp(token) {
            if let Some(score) = score_candidate(&masked, i, end, token, false, false, cue_on_line)
            {
                out.push(ScoredCandidate {
                    code: token.to_string(),
                    score,
                });
            }
        }
        i = end;
    }

    out
}

/// Match a numeric candidate starting at byte index `start`:
/// - Contiguous 4..=8 digits (`095958`, `5077`, `31605805`)
/// - Or 2-part / 3-part grouped digits separated by a single space or hyphen
///   (`769 374`, `123-456`, `1234 5678`, `12 34 56`) totalling 4..=8 digits.
fn match_numeric_token(s: &str, start: usize) -> Option<(usize, String, bool)> {
    let b = s.as_bytes();
    let mut end = start;
    while end < b.len() && b[end].is_ascii_digit() {
        end += 1;
    }
    let first_len = end - start;

    // Check if followed by a single space or hyphen and another matching digit group
    // (e.g. 3+3, 4+4, 2+2+2, 3+3+2). Avoid dates like `09.12.2026` or `2026-12-10`
    // and phone numbers like `+49 123 4567`.
    if (2..=4).contains(&first_len) && end + 1 < b.len() {
        let sep = b[end];
        if (sep == b' ' || sep == b'-') && b[end + 1].is_ascii_digit() {
            let mut g_end = end + 1;
            while g_end < b.len() && b[g_end].is_ascii_digit() {
                g_end += 1;
            }
            let second_len = g_end - (end + 1);
            let combined_len = first_len + second_len;

            // Optional third pair for `12 34 56` / `12-34-56`.
            if first_len == 2
                && second_len == 2
                && g_end + 1 < b.len()
                && b[g_end] == sep
                && b[g_end + 1].is_ascii_digit()
            {
                let mut g3_end = g_end + 1;
                while g3_end < b.len() && b[g3_end].is_ascii_digit() {
                    g3_end += 1;
                }
                let third_len = g3_end - (g_end + 1);
                if third_len == 2 && clean_right_boundary(b, g3_end) {
                    let digits = format!(
                        "{}{}{}",
                        &s[start..end],
                        &s[end + 1..g_end],
                        &s[g_end + 1..g3_end]
                    );
                    return Some((g3_end, digits, true));
                }
            }

            // Two symmetric groups (`3+3`, `4+4`, `2+2`) or `3+4` / `4+3`, NOT `2026-12` (year-month!).
            let is_year_month = first_len == 4
                && second_len == 2
                && (1990..=2099).contains(&s[start..end].parse::<u32>().unwrap_or(0));
            let next_is_continuation_digit = g_end + 1 < b.len()
                && matches!(b[g_end], b' ' | b'-' | b'/')
                && b[g_end + 1].is_ascii_digit();

            if !is_year_month
                && !next_is_continuation_digit
                && (2..=4).contains(&second_len)
                && (4..=8).contains(&combined_len)
                && (first_len == second_len || (first_len == 3 && second_len == 4))
                && clean_right_boundary(b, g_end)
            {
                let digits = format!("{}{}", &s[start..end], &s[end + 1..g_end]);
                return Some((g_end, digits, true));
            }
        }
    }

    if !(4..=8).contains(&first_len) {
        return None;
    }
    if !clean_right_boundary(b, end) {
        return None;
    }
    Some((end, s[start..end].to_string(), false))
}

fn clean_right_boundary(b: &[u8], end: usize) -> bool {
    end >= b.len() || !b[end].is_ascii_alphanumeric()
}

/// Strict filter for alphanumeric OTPs (e.g. `TNXRR4`, `A7B9K2`):
/// 6..=8 uppercase ASCII alphanumeric characters with at least one digit AND
/// at least one uppercase letter, and never pure lowercase or mixed camelCase.
fn is_plausible_alnum_otp(token: &str) -> bool {
    if !(6..=8).contains(&token.len()) {
        return false;
    }
    if !token
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return false;
    }
    let digits = token.bytes().filter(|b| b.is_ascii_digit()).count();
    let letters = token.len() - digits;
    if digits == 0 || letters == 0 {
        return false;
    }
    // Reject common technical constants / brands / model identifiers.
    let lower = token.to_ascii_lowercase();
    if lower.starts_with("http")
        || lower.starts_with("utf")
        || lower.starts_with("sha")
        || lower.starts_with("tls")
        || lower.starts_with("ssl")
        || lower.starts_with("check")
        || lower.starts_with("iphone")
        || lower.starts_with("covid")
        || lower.starts_with("base")
        || lower.starts_with("oauth")
        || lower.starts_with("macos")
        || lower.starts_with("win")
    {
        return false;
    }
    true
}

/// Score a candidate in context, returning `None` if it is disqualified (e.g.
/// date, time, IP, currency, phone, order/invoice/HRB number, or postal code).
#[allow(clippy::too_many_arguments)]
fn score_candidate(
    line: &str,
    start: usize,
    end: usize,
    code: &str,
    is_numeric: bool,
    grouped: bool,
    cue_on_line: bool,
) -> Option<i32> {
    let before = &line[..start];
    let after = &line[end..];
    let before_lower = before.to_lowercase();
    let after_lower = after.to_lowercase();

    // Reject if embedded in a hyphenated compound word (e.g. `3RPMS-Bestätigungscode`
    // or `Order #D01-1234567-1234567`), while STILL allowing symmetric wrapper
    // hyphens like `-218650-`.
    let left_char = before.chars().next_back();
    let right_char = after.chars().next();
    if left_char == Some('-')
        && right_char != Some('-')
        && before[..before.len() - 1]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric())
    {
        return None;
    }
    if right_char == Some('-')
        && left_char != Some('-')
        && after[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric())
    {
        return None;
    }

    // Reject dates (`09.12.2026`, `2026-12-10`, `12/10/2026`), times (`14:30:00`),
    // decimals/prices (`12,99`, `12.99`), IP addresses (`192.168.1.1`), phone numbers (`+49...`).
    if matches!(
        left_char,
        Some('.' | '/' | ':' | ',' | '+' | '#' | '$' | '€' | '£')
    ) {
        // Exception: `#123456` is rejected (PR/order/invoice/ticket), UNLESS
        // preceded by an explicit OTP cue? Still safer to reject `#123456`.
        return None;
    }
    if matches!(
        right_char,
        Some('.' | '/' | ':' | ',' | '%' | '$' | '€' | '£')
    ) {
        // A trailing period at the end of a sentence (`lautet 123456.` or `ist 5077.`)
        // or comma (`Use OTP 123456, to login`) is valid! Only reject `.`/`,` when
        // immediately followed by a digit (date/decimal/IP) or letter (domain).
        if matches!(right_char, Some('.' | ',')) {
            if after[1..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric())
            {
                return None;
            }
        } else {
            return None;
        }
    }

    let before_trim = before_lower.trim_end();
    let after_trim = after_lower.trim_start();

    // Reject explicit non-OTP prefixes right before the token.
    const BAD_PREFIXES: &[&str] = &[
        "#",
        "nr.",
        "nr:",
        "no.",
        "no:",
        "order",
        "bestell",
        "rechnung",
        "invoice",
        "beleg",
        "receipt",
        "hrb",
        "hra",
        "plz",
        "tel",
        "fax",
        "phone",
        "telefon",
        "iban",
        "bic",
        "ust",
        "vat",
        "ticket",
        "case",
        "issue",
        "pr",
        "ref",
        "tracking",
        "sendung",
        "paket",
        "eur",
        "usd",
        "chf",
        "gbp",
        "©",
        "copyright",
        "straße",
        "strasse",
        "str.",
        "gasse",
        "weg",
        "platz",
        "port",
        "error",
        "fehler",
        "status",
        "http",
        "zip",
        "postleitzahl",
        "kundennummer",
        "customer id",
        "account id",
        "member id",
        "booking",
        "buchungsnummer",
        "reservierung",
    ];
    if BAD_PREFIXES
        .iter()
        .any(|p| ends_with_word_or_punct(before_trim, p))
    {
        return None;
    }

    // Reject explicit non-OTP suffixes right after the token (units, currencies,
    // durations, street/city names).
    const BAD_SUFFIXES: &[&str] = &[
        "eur",
        "usd",
        "chf",
        "gbp",
        "euro",
        "min",
        "min.",
        "minute",
        "minutes",
        "minuten",
        "sec",
        "sek",
        "second",
        "seconds",
        "sekunden",
        "hour",
        "hours",
        "stunde",
        "stunden",
        "day",
        "days",
        "tag",
        "tage",
        "tagen",
        "px",
        "pt",
        "em",
        "rem",
        "mb",
        "gb",
        "kb",
        "kg",
        "km",
        "%",
        "freispiele",
        "willow",
        "nürnberg",
        "berlin",
        "münchen",
        "hamburg",
        "köln",
        "frankfurt",
        "stuttgart",
    ];
    if BAD_SUFFIXES.iter().any(|s| starts_with_word(after_trim, s)) {
        return None;
    }

    // Direct adjacency cues immediately before or after the candidate.
    let direct_before = has_direct_label_before(before_trim);
    let direct_after = has_direct_label_after(after_trim);

    // 4-digit years (`1990..=2035`) are notorious false positives — only accept
    // them when immediately labeled as the code (`Verifizierungscode: 2026`).
    if is_numeric && code.len() == 4 {
        if let Ok(num) = code.parse::<u32>() {
            if (1990..=2035).contains(&num) && !direct_before && !direct_after {
                return None;
            }
        }
    }

    // Alphanumeric codes must be directly labeled or standalone on their own line.
    if !is_numeric && !direct_before && !direct_after && !is_standalone_code_line(line) {
        return None;
    }

    // Base score by shape.
    let mut score: i32 = if is_numeric {
        match code.len() {
            6 => 50,
            4 | 5 | 8 => 42,
            7 => 36,
            _ => 20,
        }
    } else {
        32
    };

    if grouped {
        score += 10;
    }
    if direct_before {
        score += 40;
    }
    if direct_after {
        score += 36;
    }
    if cue_on_line && !direct_before && !direct_after {
        score += 12;
    }
    // Wrapped in brackets or symmetric hyphens (`[600442]`, `-218650-`).
    if (left_char == Some('[') && right_char == Some(']'))
        || (left_char == Some('-') && right_char == Some('-'))
    {
        score += 14;
    }

    Some(score)
}

fn ends_with_word_or_punct(haystack: &str, suffix: &str) -> bool {
    let trimmed = haystack.trim_end_matches([':', '#', '-', ' ']);
    let target = if suffix == "#" { haystack } else { trimmed };
    if !target.ends_with(suffix) {
        return false;
    }
    let idx = target.len() - suffix.len();
    if idx == 0 {
        return true;
    }
    let prev = target[..idx].chars().next_back().unwrap();
    !prev.is_alphanumeric() || !suffix.chars().next().unwrap().is_alphanumeric()
}

fn starts_with_word(haystack: &str, prefix: &str) -> bool {
    if !haystack.starts_with(prefix) {
        return false;
    }
    let rest = &haystack[prefix.len()..];
    rest.chars().next().is_none_or(|c| !c.is_alphanumeric())
}

fn has_direct_label_before(before_trim: &str) -> bool {
    // Strip optional wrappers like `:`, `[`, `-`, `"`, `*` right before the token.
    let stripped = before_trim
        .trim_end_matches([':', '[', '(', '-', '–', '—', '"', '\'', '*'])
        .trim_end();
    const LABELS: &[&str] = &[
        "code",
        "code is",
        "code lautet",
        "passcode",
        "passcode is",
        "passcode lautet",
        "passwort",
        "passwort lautet",
        "passwort ist",
        "password",
        "password is",
        "otp",
        "otp is",
        "tan",
        "lautet",
        "is",
        "ist",
        "enter",
        "use",
    ];
    // For generic words like `is`/`ist`/`enter`/`use`, require an OTP word earlier
    // on the same line so "Today is 2026" doesn't get the direct bonus.
    for label in LABELS {
        if ends_with_word_or_punct(stripped, label) {
            if matches!(*label, "is" | "ist" | "enter" | "use") {
                return has_strong_otp_cue(stripped)
                    || stripped.contains("code")
                    || stripped.contains("otp")
                    || stripped.contains("passcode")
                    || stripped.contains("passwort");
            }
            return true;
        }
    }
    // Also handle German compounds like `Verifizierungscode:` or `DHL:` when cue is earlier.
    stripped.ends_with("code")
        || stripped.ends_with("passcode")
        || stripped.ends_with("passwort")
        || stripped.ends_with("otp")
        || (before_trim.ends_with(':') && has_strong_otp_cue(stripped))
}

fn has_direct_label_after(after_trim: &str) -> bool {
    let stripped = after_trim
        .trim_start_matches([']', ')', '-', '–', '—', '"', '\'', '*'])
        .trim_start();
    const AFTER: &[&str] = &[
        "ist ihr", "ist dein", "ist der", "is your", "is the", "dein ", "ihr ", "your ",
    ];
    AFTER.iter().any(|p| stripped.starts_with(p)) && has_strong_otp_cue(stripped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_subject_codes_across_en_and_de_templates() {
        let cases = [
            ("Anmeldecode für DHL: 095958", "095958", "095 958"),
            ("917917 ist Ihr Einmalcode", "917917", "917 917"),
            ("101716 ist dein Bestätigungscode", "101716", "101 716"),
            ("Ihr Link-Verifizierungscode: 769 374", "769374", "769 374"),
            (
                "UPS: [600442] ist Ihr Verifizierungscode",
                "600442",
                "600 442",
            ),
            (
                "811643\u{00a0}– dein Spotify Anmeldecode",
                "811643",
                "811 643",
            ),
            ("Dein Verifizierungscode: 5077", "5077", "5077"),
            (
                "Dein Sicherheitscode lautet 31605805",
                "31605805",
                "3160 5805",
            ),
            (
                "WG: Ihr Sicherheitscode lautet: 99775 - Viato Suite",
                "99775",
                "99775",
            ),
            (
                "Hansestadt Breckerfeld  – Authentifizierungscode lautet -218650-",
                "218650",
                "218 650",
            ),
            (
                "Your Mentimeter verification code is TNXRR4",
                "TNXRR4",
                "TNXRR4",
            ),
            (
                "Hinge: 106930 is your Verification Code",
                "106930",
                "106 930",
            ),
        ];

        for (subject, expected_code, expected_display) in cases {
            let otp = extract_otp(subject, None, None)
                .unwrap_or_else(|| panic!("expected OTP for subject: {subject}"));
            assert_eq!(otp.code, expected_code, "subject={subject}");
            assert_eq!(otp.display, expected_display, "subject={subject}");
        }
    }

    #[test]
    fn extracts_body_codes_including_grouped_and_punctuation() {
        // Stripe XXX-XXX
        let otp = extract_otp(
            "Ihr Stripe-Verifizierungscode",
            Some("Geben Sie diesen Verifizierungscode ein:\n\n482-910\n\nPlattform: Chrome"),
            None,
        )
        .unwrap();
        assert_eq!(otp.code, "482910");
        assert_eq!(otp.display, "482 910");

        // TH Köln inline with comma
        let otp = extract_otp(
            "Anmelde-Einmalpasswort",
            Some("Use OTP 734912, to login as user from OSP"),
            None,
        )
        .unwrap();
        assert_eq!(otp.code, "734912");

        // Amazon delivery OTP with period, ignoring earlier product number
        let otp = extract_otp(
            "Zustellung heute: Für Ihre Amazon-Lieferung ist ein Einmal-Passwort erforderlich",
            Some("Ihr Paket mit WD_BLACK SN850X wird zugestellt.\nIhr Einmal-Passwort lautet 629104.\nWeitere Infos: https://www.amazon.de/gp/help?nodeId=201910060"),
            None,
        )
        .unwrap();
        assert_eq!(otp.code, "629104");

        // 3RPMS: must pick the 6-digit OTP and NOT the 5-digit postal code / HRB in footer
        let otp = extract_otp(
            "Ihr 3RPMS-Bestätigungscode",
            Some("Hier ist Ihr Bestätigungscode:\n\n551209\n\nGültig 10 Minuten.\nBauerngasse 12\n90402 Nürnberg\nAmtsgericht Nürnberg HRB 12345"),
            None,
        )
        .unwrap();
        assert_eq!(otp.code, "551209");
    }

    #[test]
    fn extracts_split_html_digit_boxes() {
        // Table-cell boxes (<td>4</td><td>8</td>...)
        let html_td = r#"
            <html><head><style>.box { font-size: 32px; color: #123456; }</style></head>
            <body>
                <p>Enter this verification code to sign in:</p>
                <table><tr>
                    <td class="box">4</td><td class="box">8</td><td class="box">2</td>
                    <td class="box">9</td><td class="box">1</td><td class="box">0</td>
                </tr></table>
                <p>Valid for 10 minutes.</p>
            </body></html>
        "#;
        let otp = extract_otp("Your login code", None, Some(html_td)).unwrap();
        assert_eq!(otp.code, "482910");

        // Nested <div><span> boxes with a hyphen cell in the middle
        let html_div = r#"
            <div>Ihr Sicherheitscode lautet:</div>
            <div class="digits">
                <div><span>7</span></div>
                <div><span>3</span></div>
                <div><span>9</span></div>
                <div><span>-</span></div>
                <div><span>2</span></div>
                <div><span>0</span></div>
                <div><span>4</span></div>
            </div>
        "#;
        let otp = extract_otp("Sicherheitscode", None, Some(html_div)).unwrap();
        assert_eq!(otp.code, "739204");

        // IKEA-style glued plain text recovered via HTML
        let plain_glued = "HejEnter the below six-digits in the view where you requested the IKEA One-time code.604812Please do not share.";
        let html_clean = "<p>Hej</p><p>Enter the below six-digits in the view where you requested the IKEA One-time code.</p><p><b>604812</b></p><p>Please do not share.</p>";
        let otp = extract_otp(
            "One-time code to access your IKEA account.",
            Some(plain_glued),
            Some(html_clean),
        )
        .unwrap();
        assert_eq!(otp.code, "604812");

        // Disney+ heavy preheader padding before the code
        let padding = "&nbsp;\u{200c}".repeat(300);
        let html_padded = format!(
            "<html><body><div>Here’s your one-time passcode for Disney+</div><div>{padding}</div><p>Use this passcode to verify your account. It will expire in 15 minutes.</p><p>918273</p></body></html>"
        );
        let otp = extract_otp(
            "Your one-time passcode for Disney+",
            None,
            Some(&html_padded),
        )
        .unwrap();
        assert_eq!(otp.code, "918273");
    }

    #[test]
    fn rejects_false_positives() {
        // GitLab pipeline commit hash with "codebase" in subject
        assert_eq!(
            extract_otp(
                "Divekit CLI | Failed pipeline for chore/codebase-hygiene-block-a | 82371686",
                Some("Pipeline #82371686 failed on commit 82371686."),
                None,
            ),
            None
        );

        // GitHub commit hash matching `2fa` substring
        assert_eq!(
            extract_otp(
                "[org/repo] PR run failed: iOS build (1d1a2fa)",
                Some("Run 123456 failed."),
                None,
            ),
            None
        );

        // Promo / voucher / coupon codes
        assert_eq!(
            extract_otp(
                "200 Freispiele reserviert: Dein Code MALINA200",
                Some("Löse deinen Code MALINA200 jetzt ein!"),
                None,
            ),
            None
        );
        assert_eq!(
            extract_otp(
                "Der exklusive Gutscheincode für den Black Friday verfällt in Kürze",
                Some("Dein Gutscheincode: 482910. Mindestbestellwert 50 EUR."),
                None,
            ),
            None
        );
        assert_eq!(
            extract_otp(
                "Dein Code wurde noch nicht eingelöst, Torben.",
                Some("Nutze deinen Gutscheincode 556677 im Warenkorb."),
                None,
            ),
            None
        );

        // Receipt / order confirmation
        assert_eq!(
            extract_otp(
                "Ihr Zahlungsbeleg [#1297-0866] von OpenCode",
                Some("Betrag: 20,00 EUR. Belegnummer 1297-0866."),
                None,
            ),
            None
        );
        assert_eq!(
            extract_otp(
                "Ihre Amazon.de Bestellung von Source Code: Meine Anfänge.",
                Some("Order #D01-1234567-1234567"),
                None,
            ),
            None
        );

        // Link-only OTP email must NOT extract digits from a URL query string
        assert_eq!(
            extract_otp(
                "Your Netflix temporary access code",
                Some("Click Get Code: https://example.com/account/travel/verify?ref=123456"),
                None,
            ),
            None
        );

        // Password changed notice with copyright year & street address
        assert_eq!(
            extract_otp(
                "Das Passwort für dein Meta-Konto wurde aktualisiert",
                Some("Hallo, dein Passwort wurde aktualisiert. © 2026 Meta, 1601 Willow Rd."),
                None,
            ),
            None
        );

        // Zoom meeting invite / signature with bare "Passcode:" must NOT match
        assert_eq!(
            extract_otp(
                "Canceled event: Sprintmeeting @ Wed 14:30",
                Some("Join Zoom Meeting\nMeeting ID: 987 6543 2100\nPasscode: 482910\nOne tap mobile"),
                None,
            ),
            None
        );

        // Meeting invite with Zoom dial-in "Access code" / "Zugangscode"
        assert_eq!(
            extract_otp(
                "[team] Kennenlerngespräch",
                Some("An Zoom-Meeting teilnehmen\nMeeting-ID: 987 6543 2100\nZugangscode: 4829"),
                None,
            ),
            None
        );

        // URL containing `/2fa` and German phone number `040-325 325 555` must NOT match
        assert_eq!(
            extract_otp(
                "DAK-Gesundheit - Meine DAK - Sie haben Post",
                Some("Nähere Informationen unter www.dak.de/2fa\nRufen Sie uns an unter 040-325 325 555."),
                None,
            ),
            None
        );

        // Incorrect verification code alert (no code in email)
        assert_eq!(
            extract_otp(
                "Attempted sign in to gitlab.com using an incorrect verification code",
                Some("Someone tried to sign in at 2026-12-01 14:30:22 UTC from 192.168.1.1."),
                None,
            ),
            None
        );
    }
}
