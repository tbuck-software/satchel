/// Shared with the composer, which preserves prefix kind and correspondent spelling.
pub const REPLY_PREFIXES: &[&str] = &include!("reply-prefixes.json");
pub const FORWARD_PREFIXES: &[&str] = &include!("forward-prefixes.json");

/// Strip localized reply/forward chains while retaining the subject's display case.
pub fn normalized_subject(subject: &str) -> String {
    let mut rest = subject.trim();
    while let Some((label, tail)) = rest.split_once(':') {
        let mut token = label.trim();
        if token.ends_with(']') || token.ends_with(')') {
            let opener = if token.ends_with(']') { '[' } else { '(' };
            let Some((prefix, counter)) = token.split_once(opener) else {
                break;
            };
            let digits = counter[..counter.len() - 1].trim();
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                break;
            }
            token = prefix.trim();
        }
        let lower = token.to_lowercase();
        if !REPLY_PREFIXES.contains(&lower.as_str()) && !FORWARD_PREFIXES.contains(&lower.as_str())
        {
            break;
        }
        rest = tail.trim_start();
    }
    rest.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Reply or forward prefixes at the head of a subject and the text behind them.
///
/// Mirrors `splitSubjectPrefixes` in `src/utils/subjectPrefixes.ts`: a prefix
/// is letters, an optional `[n]`/`(n)` counter and a colon; the first word
/// that is not a known prefix ends the chain.
fn split_prefixes(subject: &str) -> (Vec<(bool, String)>, String) {
    let mut found = Vec::new();
    let mut rest = subject.trim();
    loop {
        let after = rest.trim_start();
        let letters: String = after.chars().take_while(|c| c.is_alphabetic()).collect();
        if letters.is_empty() {
            break;
        }
        let mut tail = after[letters.len()..].trim_start();
        if let Some(open) = tail.chars().next().filter(|c| matches!(c, '[' | '(')) {
            let close = if open == '[' { ']' } else { ')' };
            let Some(end) = tail.find(close) else { break };
            let digits = tail[1..end].trim();
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                break;
            }
            tail = tail[end + 1..].trim_start();
        }
        let Some(after_colon) = tail.strip_prefix(':') else {
            break;
        };
        let lower = letters.to_lowercase();
        let is_reply = REPLY_PREFIXES.contains(&lower.as_str());
        if !is_reply && !FORWARD_PREFIXES.contains(&lower.as_str()) {
            break;
        }
        found.push((is_reply, letters));
        rest = after_colon.trim_start();
    }
    (found, rest.trim().to_string())
}

/// The subject of a reply, by the composer's rules (`prefixSubject`): the
/// correspondent's own reply prefix is kept, a carried forward prefix stays,
/// and an empty subject becomes `empty_fallback`.
pub fn reply_subject(subject: &str, empty_fallback: &str) -> String {
    let (prefixes, base) = split_prefixes(subject);
    if base.is_empty() {
        return empty_fallback.to_string();
    }
    let head = prefixes
        .iter()
        .find(|(is_reply, _)| *is_reply)
        .map(|(_, label)| label.as_str())
        .unwrap_or("Re");
    let carried = prefixes.iter().any(|(is_reply, _)| !*is_reply);
    let mut parts = vec![head];
    if carried {
        parts.push("Fwd");
    }
    parts.push(&base);
    parts.join(": ")
}

/// Threading compares the same display subject without case distinctions.
pub fn subject_key(subject: &str) -> String {
    normalized_subject(subject).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_localized_prefix_has_the_same_display_and_threading_base() {
        for prefix in REPLY_PREFIXES.iter().chain(FORWARD_PREFIXES) {
            let subject = format!("{prefix}: Fw: SV: RE[2]: AW(3):  Quarterly  Plan ");
            assert_eq!(normalized_subject(&subject), "Quarterly Plan");
            assert_eq!(subject_key(&subject), "quarterly plan");
        }
    }

    #[test]
    fn preserves_unknown_labels_and_invalid_counters() {
        for value in [
            "R: Update",
            "Ref: Update",
            "Wichtig: lesen",
            "Re[x]: Update",
            "Re[2): Update",
        ] {
            assert_eq!(normalized_subject(value), value);
        }
        assert_eq!(normalized_subject("  RE :\u{a0}Facture  "), "Facture");
        assert_eq!(normalized_subject("Re: AW:"), "");
    }

    #[test]
    fn normalization_is_idempotent() {
        let once = normalized_subject("Odp: vs: Antw: Re: Über den Plan");
        assert_eq!(once, "Über den Plan");
        assert_eq!(normalized_subject(&once), once);
        assert_eq!(subject_key(&once), "über den plan");
    }

    #[test]
    fn reply_subject_follows_the_composer_rules() {
        assert_eq!(reply_subject("Lunch", "Reply"), "Re: Lunch");
        assert_eq!(reply_subject("Re: Re: Lunch", "Reply"), "Re: Lunch");
        assert_eq!(reply_subject("AW: Mittag", "Antwort"), "AW: Mittag");
        assert_eq!(reply_subject("Re[2]: Lunch", "Reply"), "Re: Lunch");
        assert_eq!(reply_subject("Fwd: Lunch", "Reply"), "Re: Fwd: Lunch");
        assert_eq!(
            reply_subject("Wichtig: lesen", "Antwort"),
            "Re: Wichtig: lesen"
        );
        assert_eq!(reply_subject("  ", "Antwort"), "Antwort");
        assert_eq!(reply_subject("Re:", "Reply"), "Reply");
    }
}
